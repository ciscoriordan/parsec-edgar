//! OAuth resource server and manually managed access for the hosted pilot.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jsonwebtoken::jwk::{JwkSet, KeyAlgorithm, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use parsec_edgar::Error;
use serde::Deserialize;
use tokio::sync::Semaphore;

const SCOPE: &str = "filings:read";
const WINDOW: Duration = Duration::from_secs(60);
const REQUESTS_PER_WINDOW: u32 = 60;
const MAX_IN_FLIGHT: usize = 16;

pub struct Pilot {
    resource: String,
    issuer: String,
    discovery_url: String,
    keys: PathBuf,
    access: PathBuf,
    validation: Validation,
    in_flight: Semaphore,
    requests: Mutex<HashMap<String, (Instant, u32)>>,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(default)]
    scope: String,
}

impl Pilot {
    pub async fn from_env() -> Result<Self, Error> {
        let resource = required("PARSEC_HOSTED_RESOURCE")?;
        let issuer = required("PARSEC_HOSTED_ISSUER")?;
        let resource_url = https_url(&resource, "PARSEC_HOSTED_RESOURCE")?;
        https_url(&issuer, "PARSEC_HOSTED_ISSUER")?;
        if resource_url.path() != "/mcp" {
            return Err(Error::Invalid("PARSEC_HOSTED_RESOURCE must end in /mcp".into()));
        }
        let authority = resource_url.authority().expect("validated HTTPS URL");
        let discovery_url = format!("https://{authority}/.well-known/oauth-protected-resource/mcp");
        let keys = PathBuf::from(required("PARSEC_HOSTED_JWKS_FILE")?);
        let access = PathBuf::from(required("PARSEC_HOSTED_ACCESS_FILE")?);
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_required_spec_claims(&["exp", "iss", "sub", "aud"]);
        validation.set_issuer(&[&issuer]);
        validation.set_audience(&[&resource]);
        validation.validate_nbf = true;
        validation.leeway = 15;

        let initial = tokio::fs::read(&keys).await?;
        let keys_loaded: JwkSet = serde_json::from_slice(&initial)
            .map_err(|_| Error::Invalid("PARSEC_HOSTED_JWKS_FILE must be an OAuth provider JWKS".into()))?;
        if !keys_loaded.keys.iter().any(|key| key.common.key_id.is_some() && DecodingKey::from_jwk(key).is_ok()) {
            return Err(Error::Invalid("PARSEC_HOSTED_JWKS_FILE has no usable key".into()));
        }
        tokio::fs::read_to_string(&access).await?;

        Ok(Self {
            resource,
            issuer,
            discovery_url,
            keys,
            access,
            validation,
            in_flight: Semaphore::new(MAX_IN_FLIGHT),
            requests: Mutex::new(HashMap::new()),
        })
    }

    pub fn protect(self, mcp: Router) -> Router {
        let state = Arc::new(self);
        let discovery = Router::new()
            .route("/.well-known/oauth-protected-resource/mcp", get(metadata))
            .route("/.well-known/oauth-protected-resource", get(metadata))
            .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
            .with_state(state.clone());
        mcp.layer(middleware::from_fn_with_state(state, authorize)).merge(discovery)
    }

    fn can_call(&self, subject: String) -> bool {
        let now = Instant::now();
        let mut requests = self.requests.lock().expect("request counts");
        requests.retain(|_, (started, _)| now.duration_since(*started) < WINDOW);
        let (_, count) = requests.entry(subject).or_insert((now, 0));
        *count += 1;
        *count <= REQUESTS_PER_WINDOW
    }
}

async fn metadata(State(pilot): State<Arc<Pilot>>) -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "resource": pilot.resource,
        "resource_name": "Parsec EDGAR",
        "authorization_servers": [pilot.issuer],
        "scopes_supported": [SCOPE],
        "bearer_methods_supported": ["header"],
    }))
}

async fn authorize(State(pilot): State<Arc<Pilot>>, request: Request, next: Next) -> Response {
    let Some(token) = bearer(request.headers()) else {
        return challenge(&pilot.discovery_url, "");
    };
    let Ok(_permit) = pilot.in_flight.try_acquire() else {
        return overloaded();
    };
    let Ok(keys) = tokio::fs::read(&pilot.keys).await else {
        return unavailable();
    };
    let Ok(keys) = serde_json::from_slice::<JwkSet>(&keys) else {
        return unavailable();
    };
    let Some(claims) = validated_claims(token, &keys, &pilot.validation) else {
        return challenge(&pilot.discovery_url, ", error=\"invalid_token\"");
    };
    if !claims.scope.split_ascii_whitespace().any(|scope| scope == SCOPE) {
        return (
            StatusCode::FORBIDDEN,
            [(header::WWW_AUTHENTICATE, "Bearer error=\"insufficient_scope\", scope=\"filings:read\"")],
            "Grant the filings:read scope to connect Parsec.",
        )
            .into_response();
    }
    let Ok(access) = tokio::fs::read_to_string(&pilot.access).await else {
        return unavailable();
    };
    if !access.lines().map(str::trim).any(|line| !line.starts_with('#') && line == claims.sub) {
        return (StatusCode::FORBIDDEN, "This account does not have Parsec Hosted access.").into_response();
    }
    if !pilot.can_call(claims.sub) {
        return overloaded();
    }
    next.run(request).await
}

fn validated_claims(token: &str, keys: &JwkSet, validation: &Validation) -> Option<Claims> {
    let header = decode_header(token).ok()?;
    if header.alg != Algorithm::RS256 {
        return None;
    }
    let key = keys.find(header.kid.as_deref()?)?;
    if key.common.public_key_use.as_ref().is_some_and(|usage| *usage != PublicKeyUse::Signature)
        || key.common.key_algorithm.is_some_and(|algorithm| algorithm != KeyAlgorithm::RS256)
    {
        return None;
    }
    let signed = decode::<Claims>(token, &DecodingKey::from_jwk(key).ok()?, validation).ok()?;
    (!signed.claims.sub.is_empty()).then_some(signed.claims)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty() && token.len() <= 8_192).then_some(token)
}

fn challenge(metadata_url: &str, error: &str) -> Response {
    let value = HeaderValue::from_str(&format!("Bearer resource_metadata=\"{metadata_url}\"{error}"))
        .expect("validated metadata URL");
    (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, value)], "Sign in to connect Parsec.").into_response()
}

fn overloaded() -> Response {
    (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "60")], "Parsec Hosted request limit reached.")
        .into_response()
}

fn unavailable() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "Parsec Hosted access is temporarily unavailable.").into_response()
}

fn required(name: &str) -> Result<String, Error> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| Error::Invalid(format!("{name} is required for --hosted")))
}

fn https_url(value: &str, name: &str) -> Result<Uri, Error> {
    let url = value.parse::<Uri>().ok().filter(|url| {
        url.scheme_str() == Some("https")
            && url.authority().is_some_and(|authority| !authority.as_str().contains(['@', '"']))
            && url.query().is_none()
            && !value.contains('#')
    });
    url.ok_or_else(|| Error::Invalid(format!("{name} must be an HTTPS URL without credentials or a query")))
}
