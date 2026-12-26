use super::*;
use crate::cli::parse;

mod executable_retries;

fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|word| (*word).to_owned()).collect()
}

#[test]
fn guessed_verbs_keep_patterns_and_name_the_read() {
    for (args, expected) in [
        (
            &["files", "domain_mail"][..],
            "search 'domain_mail kind:file'",
        ),
        (&["files"], "search 'kind:file'"),
        (
            &["files", "needle -file:tests/"],
            "search 'needle -file:tests/ kind:file'",
        ),
        (
            &["files", "needle", "file:src/"],
            "search 'needle file:src/ kind:file'",
        ),
        (
            &["files", "needle file:src/"],
            "search 'needle file:src/ kind:file'",
        ),
        (
            &["files", "my sources/*.rs"],
            "search 'file:my%20sources/*.rs kind:file'",
        ),
        (
            &["files", "*identity_mail*"],
            "search 'file:*identity_mail* kind:file'",
        ),
        (&["read", "src/a.rs"], "show path:src/a.rs"),
        (&["outline", "src/a.rs"], "map src/a.rs"),
        (&["grep", "fn main"], "search 're:fn main'"),
        (&["lookup", "Sim"], "show 'sym:Sim'"),
        (&["search context_at"], "search 'context_at'"),
        (&["in:lunatic mount"], "search 'in:lunatic mount'"),
        (&["bogus"], "search 'bogus'"),
    ] {
        let options = parse(&words(args)).unwrap();
        let hint = unknown_command_hint(&options);
        assert!(hint.contains(expected), "{args:?}: {hint}");
    }
}

#[test]
fn repairs_keep_queries_filters_and_ranges() {
    for (args, expected) in [
        (
            &["search", "re:Chat|chat", "--path", "docs/plans"][..],
            "search 're:Chat|chat file:docs/plans'",
        ),
        (
            &["search", "re:hidden", "--glob", "!*.sqlx*"],
            "search 're:hidden -file:*.sqlx*'",
        ),
        (
            &["search", "door", "--glob=**/*.rs"],
            "search 'door file:**/*.rs'",
        ),
        (
            &["search", "--in", "crates/app", "context_at"],
            "search 'context_at file:crates/app'",
        ),
        (
            &["search", "staff_letter", "--files"],
            "search 'staff_letter kind:file'",
        ),
        (
            &["search", "needle -file:tests/", "--files"],
            "search 'needle -file:tests/ kind:file'",
        ),
        (
            &["search", "needle", "-file:tests/", "--files"],
            "search 'needle -file:tests/ kind:file'",
        ),
        (
            &["search", "re:needle file:src/main.rs", "--glob", "*.rs"],
            "search 're:needle file:src/main.rs'",
        ),
        (
            &[
                "search",
                "re:needle file:src/ -file:tests/",
                "--glob",
                "./src/cli/*.rs",
            ],
            "search 're:needle -file:tests/ file:src/cli/*.rs'",
        ),
        (
            &["files", "--glob", "!tests/"],
            "search -- '-file:tests/ kind:file'",
        ),
        (
            &["search", "term", "-file:tests/"],
            "search 'term -file:tests/'",
        ),
        (&["refs", "--path=src/", "read"], "refs 'read file:src/'"),
        (
            &["show", "sym:read", "--path", "src/"],
            "show 'sym:read file:src/'",
        ),
        (&["show", "a.rs", "--range", "1-9"], "show path:a.rs:1-9"),
        (&["search", "x", "--page", "2"], "more CURSOR"),
    ] {
        let hint = refused_option_hint(&words(args)).unwrap();
        assert!(hint.contains(expected), "{args:?}: {hint}");
    }
    for args in [
        &["search", "x", "--frobnicate"][..],
        &["search", "x", "--glob"],
        &["search", "x", "--path", "--glob", "*.rs"],
        &["search", "re:x file:src/main.rs", "--glob", "*.py"],
        &["search", "re:x file:src", "--glob", "*.rs"],
        &["search", "re:x file:src/*.rs", "--glob", "*main*"],
        &["search", "re:x file:src/", "--glob", "other/*.rs"],
        &["search", "re:x file:src/", "--glob", "src2/*.rs"],
        &["search", "re:x file:src/", "--glob", "/outside/*.rs"],
        &["board", "post", "P3", "--glob", "private"],
        &["search", "--", "--path", "src"],
        &["search", "x\nre:y", "--path", "src"],
    ] {
        assert!(refused_option_hint(&words(args)).is_none(), "{args:?}");
    }
}
