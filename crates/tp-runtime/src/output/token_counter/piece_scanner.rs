//! Splits text the way the `o200k_base` pattern does, without a regex engine.
//! With `A = [\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]`, `B = [\p{Ll}\p{Lm}\p{Lo}\p{M}]`,
//! `P = [^\r\n\p{L}\p{N}]` and `C = (?i:'s|'t|'re|'ve|'m|'ll|'d)`, its
//! alternatives in order are `P?A*B+C?`, `P?A+B*C?`, `\p{N}{1,3}`,
//! ` ?[^\s\p{L}\p{N}]+[\r\n/]*`, `\s*[\r\n]+`, `\s+(?!\S)` and `\s+`.

use super::vocabulary_layout::{CASELESS, LOWER, MARK, NEWLINE, NUMBER, OTHER, SPACE, UPPER};

static CLASS_INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/character_class_index.bin"));
static CLASS_BLOCKS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/character_class_blocks.bin"));

fn class(character: char) -> u8 {
    let code = character as usize;
    CLASS_BLOCKS[usize::from(CLASS_INDEX[code >> 8]) << 8 | code & 0xFF]
}

/// Iterates the pattern's matches, which cover the whole text.
pub(super) struct PieceScanner<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> PieceScanner<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    /// The class of the character at `at` and the offset after it.
    fn peek(&self, at: usize) -> Option<(u8, usize)> {
        let character = self.text[at..].chars().next()?;
        Some((class(character), at + character.len_utf8()))
    }

    /// Offset after the run from `at` whose classes satisfy `member`.
    fn run(&self, mut at: usize, member: impl Fn(u8) -> bool) -> usize {
        while let Some((class, next)) = self.peek(at)
            && member(class)
        {
            at = next;
        }
        at
    }

    /// `A*B+` from `at`: when no lowercase letter follows the `A` run, the match
    /// backs off to the run's last character that is also in `B`.
    fn lower_word(&self, mut at: usize) -> Option<usize> {
        let mut last_shared = None;
        while let Some((class, next)) = self.peek(at) {
            match class {
                UPPER => {}
                CASELESS | MARK => last_shared = Some(next),
                LOWER => {
                    return Some(self.run(next, |class| matches!(class, LOWER | CASELESS | MARK)));
                }
                _ => break,
            }
            at = next;
        }
        last_shared
    }

    /// `A+B*` from `at`, reached only when `lower_word` failed there, so no `B` follows.
    fn upper_word(&self, at: usize) -> Option<usize> {
        let end = self.run(at, |class| class == UPPER);
        (end > at).then_some(end)
    }

    /// Either word alternative with its optional prefix and contraction.
    fn word(&self, at: usize, class: u8, next: usize) -> Option<usize> {
        let after_prefix = matches!(class, SPACE | MARK | OTHER).then_some(next);
        let starts = || after_prefix.into_iter().chain([at]);
        let end = starts()
            .find_map(|start| self.lower_word(start))
            .or_else(|| starts().find_map(|start| self.upper_word(start)))?;
        Some(end + contraction(&self.text[end..]))
    }

    fn whitespace(&self, at: usize) -> usize {
        let (mut end, mut last_start, mut after_newline) = (at, at, None);
        while let Some((class, next)) = self.peek(end)
            && matches!(class, SPACE | NEWLINE)
        {
            last_start = end;
            end = next;
            if class == NEWLINE {
                after_newline = Some(end);
            }
        }
        // `\s+(?!\S)` leaves the last character to a following word.
        after_newline.unwrap_or(if end == self.text.len() || last_start == at {
            end
        } else {
            last_start
        })
    }
}

/// Bytes of a leading `(?i:'s|'t|'re|'ve|'m|'ll|'d)`; `s` also folds to `ſ`.
fn contraction(rest: &str) -> usize {
    let mut characters = rest.chars();
    if characters.next() != Some('\'') {
        return 0;
    }
    let first = characters
        .next()
        .map(|character| character.to_ascii_lowercase());
    let second = characters
        .next()
        .map(|character| character.to_ascii_lowercase());
    match (first, second) {
        (Some('ſ'), _) => 1 + 'ſ'.len_utf8(),
        (Some('s' | 't' | 'm' | 'd'), _) => 2,
        (Some('r' | 'v'), Some('e')) | (Some('l'), Some('l')) => 3,
        _ => 0,
    }
}

impl<'a> Iterator for PieceScanner<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let start = self.at;
        let (class, next) = self.peek(start)?;
        let symbol = |class: u8| matches!(class, OTHER | MARK);
        let end = if let Some(end) = self.word(start, class, next) {
            end
        } else if class == NUMBER {
            let second = self.peek(next).filter(|(class, _)| *class == NUMBER);
            let third = second
                .and_then(|(_, at)| self.peek(at))
                .filter(|(class, _)| *class == NUMBER);
            third.or(second).map_or(next, |(_, at)| at)
        } else if symbol(class)
            || self.text.as_bytes()[start] == b' '
                && self.peek(next).is_some_and(|(class, _)| symbol(class))
        {
            let mut end = self.run(next, symbol);
            while matches!(self.text.as_bytes().get(end), Some(b'\r' | b'\n' | b'/')) {
                end += 1;
            }
            end
        } else {
            self.whitespace(start)
        };
        self.at = end;
        Some(&self.text[start..end])
    }
}
