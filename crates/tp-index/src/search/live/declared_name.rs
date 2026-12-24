//! Recognizes lines that declare a name by their leading keywords, so ordering
//! regex hits needs neither an extraction nor the index. Declarations without a
//! keyword (C# methods, object keys) read as ordinary lines.
use std::ops::Range;

/// Words that may precede a declaration keyword.
const MODIFIERS: [&str; 24] = [
    "pub",
    "export",
    "default",
    "declare",
    "async",
    "unsafe",
    "extern",
    "abstract",
    "final",
    "public",
    "private",
    "protected",
    "internal",
    "readonly",
    "partial",
    "sealed",
    "override",
    "virtual",
    "local",
    "mut",
    "inline",
    "global",
    "auto",
    "safe",
];
/// Words the declared name follows; `const` and `static` may also precede another.
const KEYWORDS: [&str; 18] = [
    "fn",
    "struct",
    "enum",
    "trait",
    "type",
    "union",
    "mod",
    "macro_rules",
    "class",
    "interface",
    "function",
    "namespace",
    "record",
    "const",
    "static",
    "module",
    "def",
    "proc",
];
/// Words between `CREATE` and the object it names.
const SQL_WORDS: [&str; 17] = [
    "create",
    "or",
    "replace",
    "temp",
    "temporary",
    "unlogged",
    "unique",
    "materialized",
    "table",
    "view",
    "index",
    "trigger",
    "function",
    "type",
    "concurrently",
    "if",
    "not",
];

/// Whether `matched` covers all of the name its first line declares.
pub(super) fn covered_by(source: &[u8], matched: Range<usize>) -> bool {
    let line_start = source[..matched.start]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |index| index + 1);
    let line_end = source[matched.start..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(source.len(), |index| matched.start + index);
    declared_name(&source[line_start..line_end]).is_some_and(|name| {
        matched.start <= line_start + name.start && line_start + name.end <= matched.end
    })
}

/// Span of the last segment of the name `line` declares (`b` in `function a.b(`).
fn declared_name(line: &[u8]) -> Option<Range<usize>> {
    let sql = next_word(line, 0).is_some_and(|word| line[word].eq_ignore_ascii_case(b"create"));
    let mut position = 0;
    let mut keyword_seen = false;
    loop {
        let word = next_word(line, position)?;
        let text = std::str::from_utf8(&line[word.clone()]).ok()?;
        position = word.end;
        if sql {
            let lower = text.to_ascii_lowercase();
            if SQL_WORDS.contains(&lower.as_str()) || lower == "exists" {
                continue;
            }
            return Some(last_segment(line, word));
        }
        if KEYWORDS.contains(&text) {
            keyword_seen = true;
        } else if !MODIFIERS.contains(&text) {
            return keyword_seen.then(|| last_segment(line, word));
        }
        position = skip_qualifier(line, position);
    }
}

/// Skips `(crate)` after `pub`, `"C"` after `extern`, and `!` or `*`.
fn skip_qualifier(line: &[u8], position: usize) -> usize {
    let rest = &line[position..];
    let blanks = rest.iter().take_while(|&&byte| byte == b' ').count();
    let close = match rest.get(blanks) {
        Some(b'(') => b')',
        Some(b'"') => b'"',
        Some(b'!' | b'*') => return position + blanks + 1,
        _ => return position,
    };
    rest[blanks + 1..]
        .iter()
        .position(|&byte| byte == close)
        .map_or(line.len(), |index| position + blanks + index + 2)
}

/// The next identifier-like word after blanks or an opening quote; `None` when
/// other punctuation comes first.
fn next_word(line: &[u8], from: usize) -> Option<Range<usize>> {
    let start = from
        + line[from..]
            .iter()
            .position(|byte| !matches!(byte, b' ' | b'\t' | b'"' | b'`'))?;
    let length = line[start..]
        .iter()
        .take_while(|&&byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'$' | b'.' | b':')
                || byte >= 0x80
        })
        .count();
    (length > 0).then(|| start..start + length)
}

fn last_segment(line: &[u8], word: Range<usize>) -> Range<usize> {
    let text = &line[word.clone()];
    let end = text
        .iter()
        .rposition(|byte| !matches!(byte, b'.' | b':'))
        .map_or(0, |index| index + 1);
    let start = text[..end]
        .iter()
        .rposition(|byte| matches!(byte, b'.' | b':'))
        .map_or(0, |index| index + 1);
    word.start + start..word.start + end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(line: &str) -> Option<&str> {
        declared_name(line.as_bytes()).map(|span| &line[span])
    }

    #[test]
    fn keywords_and_modifiers_lead_to_the_declared_name() {
        for (line, expected) in [
            ("pub(crate) struct Player<T> {", "Player"),
            ("    pub async fn boot(prefix: &str) -> Self {", "boot"),
            ("pub const fn bit(self) -> u8 {", "bit"),
            ("pub const MAX: usize = 1;", "MAX"),
            ("pub unsafe extern \"C\" fn raw() {", "raw"),
            ("macro_rules! coded {", "coded"),
            ("export default class Panel {", "Panel"),
            ("export function* walk() {", "walk"),
            ("local function is_lit(tool: Handle)", "is_lit"),
            ("function fall.answer(ev)", "answer"),
            ("export type Config = {", "Config"),
            (
                "CREATE UNIQUE INDEX IF NOT EXISTS member_name ON member(name);",
                "member_name",
            ),
            ("create table audit.entry (", "entry"),
        ] {
            assert_eq!(name(line), Some(expected), "{line}");
        }
        for line in [
            "let player = Player::new();",
            "impl Player {",
            "// struct Player",
            "use crate::Player;",
            "    player: Player,",
            "return function() end",
            "",
        ] {
            assert_eq!(name(line), None, "{line}");
        }
    }

    #[test]
    fn a_match_must_cover_the_whole_name() {
        let source = b"x\npub struct TileIndex;\n";
        let at = |text: &str| {
            let start = std::str::from_utf8(source).unwrap().find(text).unwrap();
            covered_by(source, start..start + text.len())
        };
        assert!(at("TileIndex"));
        assert!(at("struct TileIndex"));
        assert!(!at("Tile"));
        assert!(!at("struct"));
    }
}
