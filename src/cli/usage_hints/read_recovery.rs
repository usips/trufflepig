//! Build suggestions from the original read, never from relayed diagnostic text.
use super::{Arguments, file_filter, scoped_command};
use crate::cli_errors::{CodeDetailExt, error_code};
use tp_index::{
    search::{Query, QueryMode, command_text, literal_pattern},
    source::{acquisition, normalize_relative},
};
use tp_kernel::{
    coded_error::{CodeDetail, ErrorCode},
    path_codec::{decode_path, encode_path},
};

pub(in crate::cli) fn read_error_hint(
    options: &Arguments,
    error: &anyhow::Error,
) -> Option<String> {
    let (verb, rest) = options.words.split_first()?;
    if options.side.is_some() {
        return None;
    }
    let code = error_code(error)?;
    if code == ErrorCode::NoIndexedPath && verb == "map" {
        let [target] = rest else { return None };
        return path_retry(options, target, code);
    }
    if !matches!(verb.as_str(), "show" | "refs" | "search") {
        return None;
    }
    match code {
        ErrorCode::InvalidMember | ErrorCode::InvalidScope | ErrorCode::WorkspaceRequired => {
            repair_selector(options, verb, rest)
        }
        ErrorCode::UnknownLanguage => python_search(options, verb, rest),
        ErrorCode::NoDefinition if options.is_symbol_show() => {
            literal_search(options, &rest.join(" "))
        }
        ErrorCode::SourceUnavailable | ErrorCode::InvalidRange if options.is_show() => {
            let [target] = rest else { return None };
            if CodeDetail::NotRegularFile.is_anywhere_in(error) {
                let raw = target.strip_prefix("path:").unwrap_or(target);
                let path = encode_path(&relative_read_path(raw)?);
                let command = scoped_command(options, "map", &path)?;
                return Some(format!("outline a directory with `{command}`"));
            }
            path_retry(options, target, code)
        }
        _ => None,
    }
}

/// A current read runs in one owner. Keep an empty retry from widening to
/// another workspace member when the original command used the implicit home.
fn scoped_search(options: &Arguments, query: &str) -> Option<String> {
    if (options.is_show() || options.words.first().is_some_and(|verb| verb == "map"))
        && options.member.is_none()
        && !options.no_workspace
        && !query.split_whitespace().any(is_selector)
        && crate::workspace::resolve(options).ok()?.is_some()
    {
        return scoped_command(options, "search", &format!("{query} ws:home"));
    }
    scoped_command(options, "search", query)
}

fn is_selector(word: &str) -> bool {
    word.starts_with("in:") || matches!(word, "ws:home" | "ws:all")
}

fn literal_search(options: &Arguments, subject: &str) -> Option<String> {
    let mut selector = None;
    let mut words = Vec::with_capacity(subject.split_whitespace().count());
    for word in subject.split_whitespace() {
        if is_selector(word) {
            if selector.is_some_and(|old| old != word) {
                return None;
            }
            selector = Some(word);
        } else {
            words.push(word);
        }
    }
    let mut query = Query::parse(&words.join(" ")).ok()?;
    query.mode = QueryMode::Regex;
    query.text = literal_pattern(&query.text);
    let command = scoped_search(options, &command_text(&query, selector))?;
    Some(format!("search for the literal text with `{command}`"))
}

fn path_retry(options: &Arguments, target: &str, code: ErrorCode) -> Option<String> {
    if !acquisition::is_current_path_target(target) || target.starts_with("read:") {
        return None;
    }
    let raw = target.strip_prefix("path:").unwrap_or(target);
    if raw.contains("::") {
        let command = scoped_command(options, "show", &format!("sym:{raw}"))?;
        return Some(format!("if this is a symbol, try `{command}`"));
    }
    let relative = relative_read_path(raw)?;
    if code == ErrorCode::InvalidRange {
        let target = format!("path:{}", encode_path(&relative));
        let command = scoped_command(options, "show", &target)?;
        return Some(format!("read without a range with `{command}`"));
    }
    let name = encode_path(std::path::Path::new(relative.file_name()?));
    let pattern = literal_pattern(&name);
    let end = if code == ErrorCode::NoIndexedPath {
        "(/|$)"
    } else {
        "$"
    };
    let command = scoped_search(options, &format!("re:(^|/){pattern}{end} kind:file"))?;
    Some(format!("find matching paths with `{command}`"))
}

fn relative_read_path(raw: &str) -> Option<std::path::PathBuf> {
    let path = match raw.rsplit_once(':') {
        Some((path, range)) => {
            let (first, last) = range.split_once('-').unwrap_or((range, range));
            first.parse::<usize>().ok()?;
            last.parse::<usize>().ok()?;
            path
        }
        None => raw,
    };
    normalize_relative(&decode_path(path).ok()?)
}

/// Only a path-like selector has an unambiguous replacement. Never guess
/// between two named members or replay an invalid `--member`.
fn repair_selector(options: &Arguments, verb: &str, rest: &[String]) -> Option<String> {
    if verb == "show" && !options.is_symbol_show() {
        return None;
    }
    let mut repaired = options.clone();
    let subject = rest.join(" ");
    let mut query = String::with_capacity(subject.len() + 4);
    for chunk in subject.split_inclusive(char::is_whitespace) {
        let word = chunk.trim_end();
        if let Some(path) = word
            .strip_prefix("in:")
            .filter(|path| path.contains(['/', '*', '?']))
        {
            query.push_str(&file_filter(path)?);
            query.push_str(&chunk[word.len()..]);
        } else {
            query.push_str(chunk);
        }
    }
    if let Some(member) = &options.member
        && member.contains(['/', '*', '?'])
    {
        repaired.member = None;
        query.push(' ');
        query.push_str(&file_filter(member)?);
    }
    if query == subject {
        return None;
    }
    let command = scoped_command(&repaired, verb, &query)?;
    Some(format!("filter by path with `{command}`"))
}

/// Python is indexed as text. Narrow folders in place because appending an
/// additional `file:` would union the two scopes.
fn python_search(options: &Arguments, verb: &str, rest: &[String]) -> Option<String> {
    if verb == "show" && !options.is_symbol_show() {
        return None;
    }
    let mut python = false;
    let mut has_path = false;
    let mut words = Vec::with_capacity(rest.len() + 2);
    let text = rest.join(" ");
    for word in text.split_whitespace() {
        if word.eq_ignore_ascii_case("lang:python") || word.eq_ignore_ascii_case("lang:py") {
            python = true;
            words.push("lang:text".to_owned());
        } else if let Some(path) = word.strip_prefix("file:") {
            has_path = true;
            if path.ends_with('/') {
                words.push(format!("{word}*.py"));
            } else if path.ends_with(".py") {
                words.push(word.to_owned());
            } else {
                return None;
            }
        } else {
            words.push(word.to_owned());
        }
    }
    if !python {
        return None;
    }
    if !has_path {
        words.push("file:*.py".to_owned());
    }
    let query = words.join(" ");
    let first = words.iter().find(|word| {
        !is_selector(word)
            && !["file:", "-file:", "kind:", "lang:"]
                .iter()
                .any(|prefix| word.starts_with(prefix))
    });
    if verb != "search" || first.is_some_and(|word| word.starts_with("sym:")) {
        return literal_search(options, &query);
    }
    let command = scoped_command(options, "search", &query)?;
    Some(format!("search Python as text with `{command}`"))
}
