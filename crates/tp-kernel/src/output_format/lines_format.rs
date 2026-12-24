//! Shared grammar of the `lines` format: tab-separated hit lines, then a
//! `key: value` footer. Errors never use it; they stay JSON objects.

use crate::identity::ResultHandle;

/// Footer keys that end the hit section of a lines page.
pub const COVERAGE_KEY: &str = "coverage: ";
pub const NEXT_KEY: &str = "next: ";
pub const HINT_KEY: &str = "hint: ";
pub const TRUNCATED_LINE: &str = "truncated: true";
/// Starts the last line of a rendered page: retrieval-lane states as one JSON object.
/// The client removes that line unless its caller audits lanes, so readers never see it.
pub const LANES_KEY: &str = "lanes: {";

/// Page-widening hints; a first page that continues carries the one that applies.
pub const PAGE_SIZE_HINT: &str = "-n N raises the page size";
pub const PAGE_BUDGET_HINT: &str = "-b N raises the token budget";

/// The command that continues a page, printed as `next: VERB CURSOR`.
#[derive(Clone, Debug)]
pub struct NextCommand<'a> {
    pub verb: &'a str,
    pub cursor: &'a str,
    pub hint: Option<&'a str>,
}

/// Appends the continuation command, optional hint, and truncation marker.
pub fn footer(next: Option<&NextCommand<'_>>, truncated: bool, out: &mut String) {
    if let Some(next) = next {
        out.push_str(NEXT_KEY);
        out.push_str(next.verb);
        out.push(' ');
        out.push_str(next.cursor);
        out.push('\n');
        if let Some(hint) = next.hint {
            out.push_str(HINT_KEY);
            out.push_str(hint);
            out.push('\n');
        }
    }
    if truncated {
        out.push_str(TRUNCATED_LINE);
        out.push('\n');
    }
}

/// A rendered page without its trailing lane-state line.
pub fn without_lanes(page: &str) -> &str {
    let body = page.strip_suffix('\n').unwrap_or(page);
    let last = body.rfind('\n').map_or(0, |index| index + 1);
    if body[last..].starts_with(LANES_KEY) {
        &page[..last]
    } else {
        page
    }
}

/// Handles emitted by a lines page, in page order, stopping at the footer.
pub fn emitted_handles(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .take_while(|line| !line.starts_with(COVERAGE_KEY))
        .filter_map(|line| {
            let handle = line.split('\t').next()?;
            handle.parse::<ResultHandle>().ok().map(|_| handle)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emitted_handles_stop_at_coverage_line() {
        let id = crate::identity::ResultSetId::ZERO;
        let text = format!(
            "{id}:1\tsrc/a.rs:1-3\tname\n{id}:2\tsrc/b.rs:4-9\ncoverage: indexed 2/2\n{id}:3\tignored\n"
        );
        let handles: Vec<_> = emitted_handles(&text).collect();
        assert_eq!(handles, vec![format!("{id}:1"), format!("{id}:2")]);
    }

    #[test]
    fn only_a_final_lane_line_is_removed() {
        let page = "a:1\tx.rs:1-1\n  1: lanes: {\ncoverage: indexed 1/1\n";
        assert_eq!(without_lanes(page), page);
        assert_eq!(
            without_lanes(&format!("{page}lanes: {{\"root\":{{}}}}\n")),
            page
        );
        assert_eq!(without_lanes(""), "");
    }

    #[test]
    fn footer_prints_only_present_fields() {
        let mut out = String::new();
        footer(None, false, &mut out);
        assert!(out.is_empty());
        let next = NextCommand {
            verb: "more",
            cursor: "abc@4",
            hint: Some(PAGE_SIZE_HINT),
        };
        footer(Some(&next), true, &mut out);
        assert_eq!(
            out,
            "next: more abc@4\nhint: -n N raises the page size\ntruncated: true\n"
        );
    }
}
