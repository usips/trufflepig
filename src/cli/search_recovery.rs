//! Advice for an incomplete search. The warning belongs to coverage. The
//! command is optional, generated only for delivery and never clipped to fit.
use super::{Arguments, usage_hints::scoped_command};
use anyhow::Result;
use serde_json::Value;
use tp_kernel::output_format::{
    OutputFormat,
    lines_format::{HINT_KEY, TRUNCATED_LINE, without_lanes},
};
use tp_runtime::output::OutputBudget;

/// Indexed source gaps. Optional model availability is independent of these.
pub(crate) const UNSEARCHED: [(&str, &str); 7] = [
    ("walk_failures", "walk_error"),
    ("truncated_files", "fact_limit"),
    ("live_read_failures", "read_error"),
    ("live_walk_failures", "walk_error"),
    ("live_unscanned_files", "deadline"),
    ("current_source_unsearched", "current_source_recheck"),
    ("damaged_files", "damaged_contents"),
];

pub(crate) fn partial_coverage(coverage: &Value) -> bool {
    UNSEARCHED
        .iter()
        .any(|(key, _)| coverage[key].as_u64().is_some_and(|n| n > 0))
        || [
            "worktree_reextraction",
            "live_scan",
            "current_source_recheck",
        ]
        .iter()
        .any(|stage| coverage[stage]["status"] == "incomplete")
}

/// Freeze the effective scope when the retry switches to current source.
#[derive(Clone, Copy)]
pub(crate) enum RetryScope {
    Original,
    ImplicitHome,
    Widened,
}

impl RetryScope {
    /// The scanner supplies data, never shell text. A search miss rechecks the
    /// whole scope after rendering. Partial hits may narrow to a directory.
    pub(crate) fn prepare_stateless(
        self,
        options: &Arguments,
        coverage: &mut Value,
        selector: Option<&str>,
    ) -> bool {
        let Some(verb) = options.words.first() else {
            return false;
        };
        let subject = coverage
            .as_object_mut()
            .and_then(|fields| fields.remove("follow_up_subject"));
        if verb == "search" && coverage["absence"] == "not_proven" {
            return true;
        }
        if let Some(Value::String(mut subject)) = subject {
            if verb == "search" && coverage["source"] == "current_source_refs" {
                subject.insert_str(0, "refs:");
            }
            if let Some(selector) = selector {
                subject = format!("{selector} {subject}");
            }
            if let Some(command) = self.scoped_read(options, verb, subject) {
                coverage["next_step"] = command.into();
            }
        }
        false
    }

    fn command(self, options: &Arguments) -> Option<String> {
        let (verb, words) = options.words.split_first()?;
        if verb != "search" {
            return None;
        }
        self.scoped_read(options, verb, words.join(" "))
    }

    fn scoped_read(self, options: &Arguments, verb: &str, text: String) -> Option<String> {
        let query = match self {
            Self::Original => text,
            Self::ImplicitHome => format!("ws:home {text}"),
            Self::Widened => format!("ws:all {text}"),
        };
        let mut retry = options.clone();
        retry.no_cache = true;
        scoped_command(&retry, verb, &query)
    }

    pub(crate) fn suggest(
        self,
        options: &Arguments,
        budget: &OutputBudget,
        mut page: String,
    ) -> Result<String> {
        let Some(command) = self.command(options) else {
            return Ok(page);
        };
        match budget.format {
            OutputFormat::Json => {
                let mut value: Value = serde_json::from_str(&page)?;
                value["retry"] = command.into();
                let advised = budget.encode(&value)?;
                if budget.fits(&advised) {
                    page = advised;
                }
            }
            OutputFormat::Lines => {
                let visible = without_lanes(&page);
                let offset = visible
                    .strip_suffix('\n')
                    .and_then(|s| s.strip_suffix(TRUNCATED_LINE))
                    .map_or(visible.len(), str::len);
                let hint = format!("{HINT_KEY}recheck current source with `{command}`\n");
                page.insert_str(offset, &hint);
                if !budget.fits(without_lanes(&page)) {
                    page.replace_range(offset..offset + hint.len(), "");
                }
            }
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli;

    fn parse_suggestion(retry: &str) -> Arguments {
        // Only fixed test data goes through the shell. Print the parsed arguments
        // so running this test never starts an external Trufflepig.
        let output = std::process::Command::new("sh")
            .args(["-c", &format!("printf '%s\\n' {retry}")])
            .output()
            .unwrap();
        assert!(output.status.success());
        let args = String::from_utf8(output.stdout).unwrap();
        let args: Vec<_> = args.lines().map(str::to_owned).collect();
        cli::parse(&args).unwrap()
    }

    #[test]
    fn suggested_search_is_one_quoted_query_in_the_original_checkout() {
        let query = "re:can't|can file:lib/*.rs -file:vendor/ lang:rust";
        let options = cli::parse(
            &[
                "--root",
                "path with spaces",
                "--workspace",
                "cfg.toml",
                "--member",
                "engine",
                "--sem",
                "--rerank",
                "search",
                query,
            ]
            .map(str::to_owned),
        )
        .unwrap();
        let retry = RetryScope::Original.command(&options).unwrap();
        let parsed = parse_suggestion(&retry);
        assert_eq!(parsed.root, options.root);
        assert_eq!(parsed.member, options.member);
        assert_eq!(parsed.workspace, options.workspace);
        assert_eq!(parsed.words, options.words);
        assert!(parsed.sem && parsed.rerank);
        assert!(parsed.no_cache);
    }

    #[test]
    fn partial_scan_commands_quote_the_subject_and_preserve_checkout_options() {
        for (verb, subject) in [
            ("map", "src/a'b;$(printf injected)"),
            ("refs", "thing file:src/a'b;$(printf)/"),
            ("search", "re:a|b file:src/a'b;$(printf)/"),
        ] {
            let options = cli::parse(
                &[
                    "--root",
                    "repo's tree",
                    "--workspace",
                    "cfg;test.toml",
                    "--cache",
                    "cache $HOME",
                    "--member",
                    "engine",
                    verb,
                    "source",
                ]
                .map(str::to_owned),
            )
            .unwrap();
            let mut coverage = serde_json::json!({
                "complete":false, "follow_up_subject":subject
            });
            assert!(!RetryScope::Original.prepare_stateless(&options, &mut coverage, None));
            assert!(coverage.get("follow_up_subject").is_none());
            let parsed = parse_suggestion(coverage["next_step"].as_str().unwrap());
            assert_eq!(parsed.words, [verb, subject]);
            assert_eq!(parsed.root, options.root);
            assert_eq!(parsed.workspace, options.workspace);
            assert_eq!(parsed.member, options.member);
            assert_eq!(parsed.cache, options.cache);
            assert!(parsed.no_cache);
        }
    }

    #[test]
    fn partial_search_refs_keeps_the_alias_and_explicit_selector() {
        let options = Arguments {
            words: vec!["search".into(), "refs:thing ws:all".into()],
            ..Arguments::default()
        };
        let mut coverage = serde_json::json!({
            "source":"current_source_refs", "follow_up_subject":"thing file:src/inner/"
        });
        RetryScope::Original.prepare_stateless(&options, &mut coverage, Some("ws:all"));
        let parsed = parse_suggestion(coverage["next_step"].as_str().unwrap());
        assert_eq!(
            parsed.words,
            ["search", "ws:all refs:thing file:src/inner/"]
        );
    }

    #[test]
    fn a_short_budget_keeps_the_warning_and_never_splits_a_retry() {
        let options = Arguments {
            words: vec!["search".into(), "long_word ".repeat(100)],
            ..Arguments::default()
        };
        let text = "coverage: indexed 2/3; absence=not_proven\ntruncated: true\nlanes: {}\n";
        let budget = OutputBudget::new(40)
            .unwrap()
            .with_format(OutputFormat::Lines);
        let page = RetryScope::Original
            .suggest(&options, &budget, text.into())
            .unwrap();
        assert_eq!(page, text);
    }
}
