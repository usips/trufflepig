//! Turns guessed commands and options into the exact command that does the job.

/// What an unknown first word most likely meant, given the words after it.
pub(super) fn unknown_command_hint(command: &str, rest: &[String]) -> String {
    let argument = rest.first().map(|word| word.trim_matches('*'));
    match command {
        "next" | "page" | "cursor" | "continue" => {
            return "page with `more CURSOR`, the footer's `next: more CURSOR` line".to_owned();
        }
        "files" | "file" | "find" | "ls" | "glob" => {
            return match argument {
                Some(path) if path.contains('/') => {
                    format!("list files with `search 'file:{path} kind:file'`")
                }
                name => format!(
                    "find files with `search '{} kind:file'`",
                    name.unwrap_or("NAME")
                ),
            };
        }
        "read" | "cat" | "open" | "view" => {
            return format!(
                "read a file with `show path:{}`",
                argument.unwrap_or("FILE")
            );
        }
        "outline" | "symbols" => {
            return format!("outline a file with `map {}`", argument.unwrap_or("FILE"));
        }
        "grep" | "rg" => {
            return format!(
                "match text with `search 're:{}'`",
                argument.unwrap_or("REGEX")
            );
        }
        "lookup" | "def" | "definition" => {
            return format!(
                "read a definition with `show 'sym:{}'`",
                argument.unwrap_or("NAME")
            );
        }
        _ => {}
    }
    if command.parse::<tp_kernel::identity::ResultCursor>().is_ok() {
        format!("use `more {command}` to page")
    } else if command.parse::<tp_kernel::identity::ResultHandle>().is_ok() {
        format!("use `show {command}` to read a hit")
    } else if let Some(words) = command.strip_prefix("search ") {
        format!("pass the command and its query as separate words: `search '{words}'`")
    } else if command.contains(char::is_whitespace) {
        format!("use `search '{command}'` for a free-form query")
    } else {
        format!("use `search {command}` for a free-form query")
    }
}

/// The working command for an option the parser refused, or `None` for options that
/// have no known meaning here.
pub(super) fn refused_option_hint(args: &[String]) -> Option<String> {
    let verb = args
        .iter()
        .position(|arg| matches!(arg.as_str(), "search" | "refs" | "map" | "show"));
    let subject = verb.map_or(&[][..], |index| &args[index + 1..]);
    let subject: Vec<&str> = subject
        .iter()
        .map(String::as_str)
        .take_while(|arg| !arg.starts_with('-'))
        .collect();
    let query = if subject.is_empty() {
        "QUERY".to_owned()
    } else {
        subject.join(" ")
    };
    args.iter().enumerate().find_map(|(index, arg)| {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
        let value = inline.or_else(|| args.get(index + 1).map(String::as_str));
        let search =
            |filter: String| format!("put filters in the query: `search '{query} {filter}'`");
        Some(match flag {
            "--page" | "--next" | "--cursor" | "--offset" => {
                "page with `more CURSOR`, the footer's `next: more CURSOR` line".to_owned()
            }
            "--path" | "--file" | "--dir" | "--directory" | "--include" | "--in" | "-p" | "-f" => {
                let path = value.unwrap_or("PATH");
                if verb.is_some_and(|index| args[index] == "show") {
                    format!("read a file with `show path:{path}`")
                } else {
                    search(format!("file:{path}"))
                }
            }
            "--exclude" => search(format!("-file:{}", value.unwrap_or("PATH"))),
            "--glob" | "-g" | "--type" | "-t" | "--ext" => {
                format!(
                    "{}; `file:` takes a path or directory, never a glob",
                    search(glob_filter(value.unwrap_or("PATH")))
                )
            }
            "--repo" | "--project-dir" => search(format!("in:{}", value.unwrap_or("MEMBER"))),
            "--range" | "--lines" => format!(
                "read lines with `show path:FILE:{}`",
                value.unwrap_or("START-END")
            ),
            "--files" if verb.is_some_and(|index| args[index] == "search") => {
                search("kind:file".to_owned())
            }
            _ => return None,
        })
    })
}

/// The query filter nearest to a glob: `lang:` for a known extension, else `file:`
/// with the longest literal piece; `!` excludes.
fn glob_filter(glob: &str) -> String {
    let (sign, glob) = match glob.strip_prefix('!') {
        Some(rest) => ("-", rest),
        None => ("", glob),
    };
    let extension = glob.rsplit(['*', '/']).next().unwrap_or(glob);
    let language = match extension.trim_start_matches('.') {
        "rs" | "rust" => "rust",
        "ts" | "tsx" => "ts",
        "js" | "jsx" | "mjs" => "js",
        "cs" => "csharp",
        "php" => "php",
        "luau" | "lua" => "luau",
        "dm" => "dm",
        _ => "",
    };
    if sign.is_empty() && !language.is_empty() {
        return format!("lang:{language}");
    }
    let literal = glob
        .split('*')
        .map(|piece| piece.trim_matches('/'))
        .max_by_key(|piece| piece.len())
        .filter(|piece| !piece.is_empty())
        .unwrap_or("PATH");
    format!("{sign}file:{literal}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &[&str]) -> Vec<String> {
        text.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn guessed_verbs_name_the_command_that_does_the_job() {
        for (command, rest, expected) in [
            (
                "files",
                &["domain_mail"][..],
                "`search 'domain_mail kind:file'`",
            ),
            (
                "files",
                &["crates/a/migrations"],
                "`search 'file:crates/a/migrations kind:file'`",
            ),
            (
                "files",
                &["*identity_mail*"],
                "`search 'identity_mail kind:file'`",
            ),
            ("read", &["src/a.rs"], "`show path:src/a.rs`"),
            ("outline", &["src/a.rs"], "`map src/a.rs`"),
            ("grep", &["fn main"], "`search 're:fn main'`"),
            ("lookup", &["Sim"], "`show 'sym:Sim'`"),
            ("search context_at", &[], "`search 'context_at'`"),
            ("in:lunatic mount", &[], "`search 'in:lunatic mount'`"),
            ("bogus", &[], "`search bogus`"),
        ] {
            let hint = unknown_command_hint(command, &words(rest));
            assert!(hint.contains(expected), "{command}: {hint}");
        }
    }

    #[test]
    fn guessed_options_become_query_filters_around_the_same_query() {
        for (args, expected) in [
            (
                &["search", "re:Chat|chat", "--path", "docs/plans"][..],
                "`search 're:Chat|chat file:docs/plans'`",
            ),
            (
                &["search", "re:hidden", "--glob", "!*.sqlx*"],
                "`search 're:hidden -file:.sqlx'`",
            ),
            (
                &["search", "door", "--glob=**/*.rs"],
                "`search 'door lang:rust'`",
            ),
            (
                &["search", "context_at", "--in", "crates/app"],
                "`search 'context_at file:crates/app'`",
            ),
            (
                &["search", "staff_letter", "--files"],
                "`search 'staff_letter kind:file'`",
            ),
            (&["show", "a.rs", "--range", "1-9"], "`show path:FILE:1-9`"),
            (&["search", "x", "--page", "2"], "`more CURSOR`"),
        ] {
            let hint = refused_option_hint(&words(args)).unwrap();
            assert!(hint.contains(expected), "{args:?}: {hint}");
        }
        assert!(refused_option_hint(&words(&["search", "x", "--frobnicate"])).is_none());
    }
}
