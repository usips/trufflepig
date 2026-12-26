//! Recovery commands for rejected CLI input and unsuccessful source reads.
mod read_recovery;
mod rejected_options;
#[cfg(test)]
mod tests;

use super::Arguments;
pub(super) use read_recovery::read_error_hint;
pub(super) use rejected_options::refused_option_hint;
use tp_index::search::{PathFilter, shell_quoted};

const PAGE_HINT: &str = "page with `more CURSOR`, the footer's `next: more CURSOR` line";

/// A copyable read in the caller's checkout. Selectors in query text belong to
/// `subject`. Avoid echoing identity, Board options, or internal forwarding flags.
pub(crate) fn scoped_command(options: &Arguments, verb: &str, subject: &str) -> Option<String> {
    let mut command = String::with_capacity(subject.len() + 64);
    for (flag, path) in [
        ("--root", options.explicit_root.then_some(&options.root)),
        ("--workspace", options.workspace.as_ref()),
        ("--cache", options.cache.as_ref()),
    ] {
        if let Some(path) = path {
            append_option(&mut command, flag, path.to_str()?);
        }
    }
    if let Some(member) = &options.member {
        append_option(&mut command, "--member", member);
    }
    for (enabled, flag) in [
        (options.no_workspace, "--no-workspace "),
        (options.no_cache, "--no-cache "),
        (options.no_daemon, "--no-daemon "),
        (options.sem, "--sem "),
        (options.no_sem, "--no-sem "),
        (options.rerank, "--rerank "),
        (options.no_rerank, "--no-rerank "),
    ] {
        if enabled {
            command.push_str(flag);
        }
    }
    command.push_str(verb);
    if subject.starts_with('-') {
        command.push_str(" --");
    }
    command.push(' ');
    if matches!(verb, "search" | "refs") || subject.starts_with("sym:") {
        command.push_str(&shell_quoted(subject));
    } else {
        append_word(&mut command, subject);
    }
    // Diagnostics are single lines delimited with backticks. Never print a
    // command whose command boundaries would change when rendered.
    (!subject.is_empty() && !command.contains('`') && !command.contains(char::is_control))
        .then_some(command)
}

fn append_option(command: &mut String, flag: &str, value: &str) {
    command.push_str(flag);
    command.push(if value.starts_with('-') { '=' } else { ' ' });
    append_word(command, value);
    command.push(' ');
}

fn append_word(command: &mut String, value: &str) {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-:@%".contains(&b))
    {
        command.push_str(value);
    } else {
        command.push_str(&shell_quoted(value));
    }
}

/// Normalize an option's raw path into one query token, keeping glob operators
/// and already encoded paths intact.
fn file_filter(path: &str) -> Option<String> {
    let filter = PathFilter::prefix(path);
    let value = filter.includes().first()?;
    (!value.starts_with('/')).then(|| format!("file:{value}"))
}

fn files_query(rest: &[String]) -> Option<String> {
    let is_filter = |word: &str| {
        [
            "file:", "-file:", "in:", "ws:", "lang:", "kind:", "re:", "sym:",
        ]
        .iter()
        .any(|prefix| word.starts_with(prefix))
    };
    let mut filters = Vec::with_capacity(rest.len());
    let mut regex = false;
    for argument in rest {
        // A quoted query may contain multiple filters. A lone raw path can
        // contain spaces, so only split an argument with query syntax.
        let query = argument.split_whitespace().any(is_filter);
        if !query && !regex && argument.contains(['/', '*', '?']) {
            filters.push(file_filter(argument)?);
            continue;
        }
        let mut text = String::with_capacity(argument.len());
        for chunk in argument.split_inclusive(char::is_whitespace) {
            let word = chunk.trim_end();
            regex |= word.starts_with("re:");
            if !regex && !is_filter(word) && word.contains(['/', '*', '?']) {
                text.push_str(&file_filter(word)?);
                text.push_str(&chunk[word.len()..]);
            } else {
                text.push_str(chunk);
            }
        }
        filters.push(text);
    }
    Some(filters.join(" "))
}

pub(super) fn unknown_command_hint(options: &Arguments) -> String {
    let command = &options.words[0];
    let rest = &options.words[1..];
    if matches!(command.as_str(), "next" | "page" | "cursor" | "continue") {
        return PAGE_HINT.to_owned();
    }
    guessed_read(options, command, rest)
        .unwrap_or_else(|| "see the query and navigation examples in `--help`".to_owned())
}

fn guessed_read(options: &Arguments, command: &str, rest: &[String]) -> Option<String> {
    let (description, verb, subject) = match command {
        "files" | "file" | "find" | "ls" | "glob" => {
            let mut query = files_query(rest)?;
            if !query.is_empty() {
                query.push(' ');
            }
            query.push_str("kind:file");
            ("find files", "search", query)
        }
        "read" | "cat" | "open" | "view" => {
            ("read a file", "show", format!("path:{}", rest.first()?))
        }
        "outline" | "symbols" => ("outline a file", "map", rest.first()?.clone()),
        "grep" | "rg" if !rest.is_empty() => {
            ("match text", "search", format!("re:{}", rest.join(" ")))
        }
        "lookup" | "def" | "definition" if !rest.is_empty() => (
            "read a definition",
            "show",
            format!("sym:{}", rest.join(" ")),
        ),
        _ if command.parse::<tp_kernel::identity::ResultCursor>().is_ok() => {
            ("page", "more", command.to_owned())
        }
        _ if command.parse::<tp_kernel::identity::ResultHandle>().is_ok() => {
            ("read a hit", "show", command.to_owned())
        }
        _ => (
            "search",
            "search",
            command
                .strip_prefix("search ")
                .unwrap_or(command)
                .to_owned(),
        ),
    };
    let suggested = scoped_command(options, verb, &subject)?;
    Some(format!("{description} with `{suggested}`"))
}
