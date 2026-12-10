# Parsec Hosted Pilot

Run the existing Rust MCP server behind HTTPS at `https://mcp.pars.ec/mcp`. The website and Stripe handle invitations and checkout. An operator approves accounts after payment, using the OAuth subject issued to each customer.

## Identity Provider

Use a managed OAuth authorization server with authorization code + PKCE and MCP client registration, such as CIMD or pre-registered clients. Configure it to issue **RS256 access tokens** with a stable subject, the exact issuer, audience `https://mcp.pars.ec/mcp`, an expiry, and `filings:read` in the space-delimited `scope` claim. Test the actual access token in each client. A browser login or an ID token alone is insufficient.

[MCP authorization specification](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization) · [Keycloak MCP configuration](https://www.keycloak.org/securing-apps/mcp-authz-server)

Serve the provider's authorization server metadata at its standard discovery URL. Download its public JWKS to `/etc/parsec-hosted/jwks.json`. Replace the file atomically when rotating signing keys. Distribute the new public key before the provider begins signing with it. Both the JWKS and the entitlement file are read on every request.

## Run the Server

1. Build for the Linux host with `cargo build --release --locked -p parsec-edgar-cli`. Install `target/release/parsec-edgar` at `/usr/local/bin/parsec-edgar`.
2. Create a non-login system user and group named `parsec-hosted`. Create `/etc/parsec-hosted` and the files below. Make the JWKS and access file readable by that group and writable only by the operator. Start with an empty `access.txt`.
3. Set the following values in `/etc/parsec-hosted/server.env`. Use the real OAuth issuer and a monitored SEC contact.

   ```dotenv
   PARSEC_EDGAR_USER_AGENT="Parsec EDGAR dev@pars.ec"
   PARSEC_HOSTED_RESOURCE=https://mcp.pars.ec/mcp
   PARSEC_HOSTED_ISSUER=https://auth.example.com
   PARSEC_HOSTED_JWKS_FILE=/etc/parsec-hosted/jwks.json
   PARSEC_HOSTED_ACCESS_FILE=/etc/parsec-hosted/access.txt
   ```

4. Install the [systemd service](parsec-hosted.service), then run `systemctl daemon-reload` and `systemctl enable --now parsec-hosted`.
5. Point DNS for `mcp.pars.ec` at the HTTPS proxy and add the [Caddy configuration](Caddyfile). Expose the proxy only. The Rust server listens on loopback. Keep one instance for the pilot so all customers share the same persistent filing cache and 5 requests/second SEC budget.
6. Verify discovery returns the configured issuer and resource, `/healthz` returns 204, and `/mcp` returns a 401 with the OAuth discovery challenge for an unauthenticated request. Sign in and verify 403 before approval and a successful tool call after approval. Verify a second client can connect from outside the server's network before sharing the checkout link.

Each approved account can make 60 MCP requests per minute. These transient limits reset when the server restarts. Check the service logs for failures, the disk for cache growth, and EDGAR for throttling. Keep proxy logging limited to operation and error metrics.

## Grant and Revoke Access

1. Invite a customer to the pilot and send them the checkout code. Use the same email for their identity-provider account and Stripe checkout.
2. Confirm an active paid $19 monthly subscription in Stripe. Locate the customer's **OAuth subject** in the identity provider and add that exact value on a line by itself to `/etc/parsec-hosted/access.txt`. Prepare the replacement file privately and rename it into place on the same filesystem. The server applies changes immediately.
3. Give the customer the URL `https://mcp.pars.ec/mcp` and the instructions for adding a remote MCP server in their client. If their client uses a pre-registered OAuth client, provide the matching public client ID. Give them the Microsoft comparison below as their first task.
4. Check the Stripe subscription list during the pilot. Remove the subject at the end of a canceled subscription or on a refund or payment failure that ends access. Handle billing through the Stripe customer portal or manually.

Start checkout in test mode. Verify payment, manual activation, the cited 10-K comparison, and revocation with a test customer. Open live checkout after these pass. Keep the pilot invite secret in the Pages environment.

## First Pilot Task

Ask the client to run `what_changed` once and quote the changed wording about Microsoft's datacenter capacity and AI security risks, with links to both SEC filings. Use these arguments.

```json
{
  "company": "MSFT",
  "section": "1A",
  "earlier_accession": "0000950170-25-100235",
  "later_accession": "0001193125-26-323660",
  "focus": ["buildable land", "attack surfaces"]
}
```

Read `earlier.url` and `later.url` for the original filings. Each phrase has `before` and `after` lists of changed sentences. Quote their `text` verbatim. For other comparisons, the matched and omitted counts show when a phrase had no matches, unchanged matches, or more quotes than the response could fit. If `passage_end` exceeds `end`, use `read_section` with the matching accession and `end` to continue the quote. Use `compare_sections` to page through all changes without a focus phrase.
