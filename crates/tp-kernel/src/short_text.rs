//! Shortens error texts that travel with an answer, so they cannot crowd out its hits.

/// Longest `semantic_reason`, `rerank_reason`, or preparation error in coverage.
/// Dynamic-loader messages name the library first and the cause last.
const LANE_REASON_CHARS: usize = 200;
/// Longest reason of a member, scan, or recovery that did not answer.
pub const REASON_CHARS: usize = 120;

/// The first `max_chars` characters of `text`, with an ellipsis for the rest.
pub fn ellipsize(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Why a retrieval lane did not run, as every page reports it.
pub fn lane_reason(text: &str) -> String {
    ellipsize(text, LANE_REASON_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_longer_text_is_cut_and_never_inside_a_character() {
        assert_eq!(ellipsize("abc", 3), "abc");
        assert_eq!(ellipsize("äöü", 2), "äö…");
        assert_eq!(lane_reason(&"x".repeat(5_000)).chars().count(), 201);
    }
}
