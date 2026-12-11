//! Verbatim comparisons of cleaned sections, with offsets into each version.

use std::collections::HashMap;
use std::ops::Range;

use serde::Serialize;
use similar::{Algorithm, DiffTag, capture_diff_slices};
use unicode_segmentation::UnicodeSegmentation;

const MAX_BYTES: usize = 1_000_000;
const MAX_LINES: usize = 8_000;
const CHANGES_PER_PAGE: usize = 4;
const MAX_QUOTE_CHARS: usize = 2_000;
const QUOTES_PER_SIDE: usize = 2;

#[derive(Serialize)]
pub struct Change {
    pub kind: &'static str,
    pub before: Option<Quote>,
    pub after: Option<Quote>,
}

#[derive(Serialize)]
pub struct Quote {
    pub text: String,
    /// Character offsets within the Item, as accepted by read_section.
    pub offset: usize,
    pub end: usize,
    /// End of this changed passage. If greater than end, this quote is an excerpt.
    pub passage_end: usize,
}

impl Quote {
    fn new(passage: &str, offset: usize) -> Self {
        let cut = passage.char_indices().nth(MAX_QUOTE_CHARS).map_or(passage.len(), |(byte, _)| byte);
        let text = &passage[..cut];
        Self {
            text: text.to_owned(),
            offset,
            end: offset + text.chars().count(),
            passage_end: offset + passage.chars().count(),
        }
    }
}

pub struct DiffPage {
    pub changes: Vec<Change>,
    pub total_changes: usize,
    pub next_offset: Option<usize>,
}

struct Lines<'a> {
    source: &'a str,
    keys: Vec<String>,
    positions: Vec<(usize, usize)>,
}

impl<'a> Lines<'a> {
    fn new(source: &'a str) -> Result<Self, String> {
        let too_large = || "this section is too large to compare; read the two sections individually".to_owned();
        if source.len() > MAX_BYTES {
            return Err(too_large());
        }
        let mut keys = Vec::new();
        let mut positions = Vec::new();
        let mut byte_offset = 0;
        let mut char_offset = 0;
        for line in source.split_inclusive('\n') {
            let key = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if !key.is_empty() {
                if keys.len() == MAX_LINES {
                    return Err(too_large());
                }
                keys.push(key);
                positions.push((byte_offset, char_offset));
            }
            byte_offset += line.len();
            char_offset += line.chars().count();
        }
        positions.push((byte_offset, char_offset));
        Ok(Self { source, keys, positions })
    }

    fn quote(&self, range: Range<usize>) -> Option<Quote> {
        if range.is_empty() {
            return None;
        }
        let (start_byte, offset) = self.positions[range.start];
        let (end_byte, _) = self.positions[range.end];
        let passage = self.source[start_byte..end_byte].trim_end();
        Some(Quote::new(passage, offset))
    }
}

pub fn compare(before: &str, after: &str, offset: usize) -> Result<DiffPage, String> {
    let before = Lines::new(before)?;
    let after = Lines::new(after)?;
    let ops = capture_diff_slices(Algorithm::Patience, &before.keys, &after.keys);
    let mut edits = ops.into_iter().filter(|op| op.tag() != DiffTag::Equal);
    let total_changes = edits.clone().count();
    if offset > total_changes {
        return Err(format!("offset {offset} is past the {total_changes} changes"));
    }
    let changes: Vec<_> = edits
        .by_ref()
        .skip(offset)
        .take(CHANGES_PER_PAGE)
        .map(|op| Change {
            kind: match op.tag() {
                DiffTag::Insert => "added",
                DiffTag::Delete => "removed",
                DiffTag::Replace => "rewritten",
                DiffTag::Equal => unreachable!(),
            },
            before: before.quote(op.old_range()),
            after: after.quote(op.new_range()),
        })
        .collect();
    let end = offset + changes.len();
    Ok(DiffPage { changes, total_changes, next_offset: (end < total_changes).then_some(end) })
}

#[derive(Serialize)]
pub struct FocusChange {
    pub phrase: String,
    pub before: Vec<Quote>,
    pub after: Vec<Quote>,
    pub before_matches: usize,
    pub after_matches: usize,
    pub omitted_before: usize,
    pub omitted_after: usize,
}

struct Sentence<'a> {
    text: &'a str,
    offset: usize,
    key: String,
    lowercase_key: String,
}

fn sentences(source: &str) -> Vec<Sentence<'_>> {
    let mut offset = 0;
    let mut sentences = Vec::new();
    for span in source.split_sentence_bounds() {
        let text = span.trim();
        if !text.is_empty() {
            let key = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let lowercase_key = key.to_lowercase();
            let leading_chars = span[..span.len() - span.trim_start().len()].chars().count();
            sentences.push(Sentence { text, offset: offset + leading_chars, key, lowercase_key });
        }
        offset += span.chars().count();
    }
    sentences
}

pub fn validate_focus(phrases: &[String]) -> Result<(), String> {
    if !(1..=4).contains(&phrases.len()) || phrases.iter().any(|p| p.trim().is_empty() || p.chars().count() > 120) {
        return Err("focus needs one to four nonblank phrases of at most 120 characters each".into());
    }
    Ok(())
}

/// Compare sentences that contain each phrase. Cancel unchanged matches even
/// if they moved within the Item, keeping counts for repeated sentences.
pub fn compare_focus(before: &str, after: &str, phrases: Vec<String>) -> Result<Vec<FocusChange>, String> {
    if before.len().max(after.len()) > MAX_BYTES {
        return Err("this section is too large to compare; read the two sections individually".into());
    }
    let before = sentences(before);
    let after = sentences(after);
    Ok(phrases
        .into_iter()
        .map(|phrase| {
            let key = phrase.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
            let before_matches: Vec<_> = before.iter().filter(|s| s.lowercase_key.contains(&key)).collect();
            let after_matches: Vec<_> = after.iter().filter(|s| s.lowercase_key.contains(&key)).collect();
            let (before, omitted_before) = changed_quotes(&before_matches, &after_matches);
            let (after, omitted_after) = changed_quotes(&after_matches, &before_matches);
            FocusChange {
                phrase,
                before,
                after,
                before_matches: before_matches.len(),
                after_matches: after_matches.len(),
                omitted_before,
                omitted_after,
            }
        })
        .collect())
}

fn changed_quotes(matches: &[&Sentence<'_>], other_matches: &[&Sentence<'_>]) -> (Vec<Quote>, usize) {
    let mut unchanged = HashMap::<&str, usize>::new();
    for sentence in other_matches {
        *unchanged.entry(&sentence.key).or_default() += 1;
    }
    let mut quotes = Vec::new();
    let mut omitted = 0;
    for sentence in matches {
        let remaining = unchanged.entry(&sentence.key).or_default();
        if *remaining > 0 {
            *remaining -= 1;
        } else if quotes.len() < QUOTES_PER_SIDE {
            quotes.push(Quote::new(sentence.text, sentence.offset));
        } else {
            omitted += 1;
        }
    }
    (quotes, omitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cites_verbatim_unicode_and_ignores_whitespace() {
        let before = "Fiscal résumé\n\nPrior policy.\nUnchanged  line.\n";
        let after = "Fiscal résumé\nNew policy.\nUnchanged line.\n";
        let page = compare(before, after, 0).unwrap();
        assert_eq!(page.total_changes, 1);
        let change = &page.changes[0];
        assert_eq!(change.kind, "rewritten");
        for (source, quote) in [(before, change.before.as_ref()), (after, change.after.as_ref())] {
            let quote = quote.unwrap();
            assert_eq!(
                quote.text,
                source.chars().skip(quote.offset).take(quote.end - quote.offset).collect::<String>()
            );
        }
    }

    #[test]
    fn pages_changes_and_marks_quotes_that_need_read_section() {
        let before = "anchor one\nanchor two\nanchor three\nanchor four\nanchor five\n";
        let after = format!(
            "new one\nanchor one\nnew two\nanchor two\nnew three\nanchor three\nnew four\nanchor four\n{}\nanchor five\n",
            "ø".repeat(MAX_QUOTE_CHARS + 1)
        );
        let first = compare(before, &after, 0).unwrap();
        assert_eq!(first.total_changes, 5);
        assert_eq!(first.next_offset, Some(4));
        let last = compare(before, &after, 4).unwrap();
        assert_eq!(last.next_offset, None);
        assert!(last.changes[0].before.is_none());
        let quote = last.changes[0].after.as_ref().unwrap();
        assert_eq!(quote.text.chars().count(), MAX_QUOTE_CHARS);
        assert_eq!(quote.passage_end, quote.end + 1);
    }

    #[test]
    fn finds_focused_changes_beyond_the_line_excerpt() {
        let before =
            "Résumé. The shared policy applies. Old datacenters need buildable land. Old AI adds attack surfaces.";
        let after = format!(
            "{} Updated infrastructure needs buildable land. The shared policy applies. New AI adds attack surfaces.",
            "Other text. ".repeat(MAX_QUOTE_CHARS)
        );
        let edits = compare_focus(
            before,
            &after,
            vec![" BUILDABLE   LAND ".into(), "attack surfaces".into(), "shared policy".into(), "tariffs".into()],
        )
        .unwrap();
        assert_eq!(edits[0].before[0].text, "Old datacenters need buildable land.");
        assert_eq!(edits[0].after[0].text, "Updated infrastructure needs buildable land.");
        assert_eq!(edits[1].before[0].text, "Old AI adds attack surfaces.");
        assert_eq!(edits[1].after[0].text, "New AI adds attack surfaces.");
        assert!(edits[1].after[0].offset > MAX_QUOTE_CHARS);
        for (source, quote) in [(before, &edits[0].before[0]), (&after, &edits[1].after[0])] {
            assert_eq!(
                quote.text,
                source.chars().skip(quote.offset).take(quote.end - quote.offset).collect::<String>()
            );
        }
        assert_eq!((edits[2].before_matches, edits[2].after_matches), (1, 1));
        assert!(edits[2].before.is_empty() && edits[2].after.is_empty());
        assert_eq!((edits[3].before_matches, edits[3].after_matches), (0, 0));
    }

    #[test]
    fn counts_omitted_matches_and_repeated_sentences() {
        let before = "Risks persist. Risks persist. Risks spread. Risks grow.";
        let after = "Risks persist.";
        let edits = compare_focus(before, after, vec!["risks".into()]).unwrap();
        let edit = &edits[0];
        assert_eq!(edit.before[0].text, "Risks persist.");
        assert_eq!(edit.before[0].offset, "Risks persist. ".len());
        assert_eq!(edit.before[1].text, "Risks spread.");
        assert_eq!(edit.omitted_before, 1);
        assert!(edit.after.is_empty());
    }
}
