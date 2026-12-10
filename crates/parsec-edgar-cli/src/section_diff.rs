use std::ops::Range;

use serde::Serialize;
use similar::{Algorithm, DiffTag, capture_diff_slices};

const MAX_BYTES: usize = 1_000_000;
const MAX_LINES: usize = 8_000;
const CHANGES_PER_PAGE: usize = 4;
const MAX_QUOTE_CHARS: usize = 2_000;

#[derive(Serialize)]
pub struct Change {
    kind: &'static str,
    before: Option<Quote>,
    after: Option<Quote>,
}

#[derive(Serialize)]
struct Quote {
    text: String,
    /// Character offsets within the Item, as accepted by read_section.
    offset: usize,
    end: usize,
    /// End of this changed passage. If greater than end, this quote is an excerpt.
    passage_end: usize,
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
        let cut = passage.char_indices().nth(MAX_QUOTE_CHARS).map_or(passage.len(), |(byte, _)| byte);
        let text = &passage[..cut];
        Some(Quote {
            text: text.to_owned(),
            offset,
            end: offset + text.chars().count(),
            passage_end: offset + passage.chars().count(),
        })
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
}
