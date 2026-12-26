//! Translate guessed read options and let the real CLI parse every other word.
use super::{Arguments, PAGE_HINT, file_filter, files_query, scoped_command};
use tp_index::search::{Query, language_filter};

#[derive(Default)]
struct Repairs<'a> {
    paths: Vec<&'a str>,
    globs: Vec<String>,
    filters: Vec<String>,
    lines: Option<&'a str>,
    files: bool,
}

pub(in crate::cli) fn refused_option_hint(args: &[String]) -> Option<String> {
    let mut repairs = Repairs::default();
    let mut kept = Vec::with_capacity(args.len());
    let mut words = args.iter();
    while let Some(arg) = words.next() {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
        let mut value = || {
            inline
                .or_else(|| words.next().map(String::as_str))
                .filter(|value| !value.is_empty() && !value.starts_with('-'))
        };
        match flag {
            "--" => {
                kept.push(arg.clone());
                kept.extend(words.cloned());
                break;
            }
            "--page" | "--next" | "--cursor" | "--offset" => return Some(PAGE_HINT.to_owned()),
            "--path" | "--file" | "--dir" | "--directory" | "--include" | "--in" | "-p" | "-f" => {
                repairs.paths.push(value()?);
            }
            "--exclude" => repairs.filters.push(format!("-{}", file_filter(value()?)?)),
            "--glob" | "-g" => match value()? {
                glob if glob.starts_with('!') => {
                    repairs
                        .filters
                        .push(format!("-{}", file_filter(&glob[1..])?));
                }
                glob => repairs.globs.push(glob.to_owned()),
            },
            "--type" | "-t" | "--lang" | "--language" => {
                let language = value()?;
                if matches!(language, "python" | "py") {
                    repairs.globs.push("*.py".to_owned());
                } else {
                    let language = language_filter::canonical_language(language).ok()?;
                    repairs.filters.push(format!("lang:{language}"));
                }
            }
            "--ext" => repairs
                .globs
                .push(format!("*.{}", value()?.trim_start_matches('.'))),
            "--repo" | "--project-dir" => {
                let member = value()?;
                if member.contains('/') {
                    repairs.paths.push(member);
                } else if !member.contains(char::is_whitespace) {
                    kept.push(format!("--member={member}"));
                } else {
                    return None;
                }
            }
            "--range" | "--lines" => repairs.lines = Some(value()?),
            "--files" if inline.is_none() => repairs.files = true,
            _ if arg.starts_with("-file:") => repairs.filters.push(arg.to_owned()),
            _ => kept.push(arg.to_owned()),
        }
    }
    if kept == args {
        return None;
    }
    let options = crate::cli::parse(&kept).ok()?;
    let suggested = repairs.command(&options)?;
    Some(format!("try `{suggested}`"))
}

impl Repairs<'_> {
    fn command(mut self, options: &Arguments) -> Option<String> {
        let (verb, rest) = options.words.split_first()?;
        if (verb == "show" && !options.is_symbol_show()) || verb == "map" {
            return self.path_read(options, verb, rest);
        }
        if self.lines.is_some() {
            return None;
        }
        let file_listing = matches!(verb.as_str(), "files" | "file" | "find" | "ls" | "glob")
            || (verb == "search" && self.files);
        let mut subject = match verb.as_str() {
            _ if file_listing => files_query(rest)?,
            "search" | "refs" | "show" if !self.files => rest.join(" "),
            _ => return None,
        };
        self.add_paths(&mut subject)?;
        if file_listing {
            self.filters.push("kind:file".to_owned());
        }
        for filter in self.filters {
            if !subject.is_empty() {
                subject.push(' ');
            }
            subject.push_str(&filter);
        }
        let verb = match verb.as_str() {
            "refs" | "show" => verb.as_str(),
            _ => "search",
        };
        let parsed = Query::parse(&subject).ok()?;
        if verb == "refs" && parsed.text.is_empty() {
            return None;
        }
        scoped_command(options, verb, &subject)
    }

    /// Repeated file filters are a union. Combine a directory with its globs
    /// before rendering so that a retry cannot search every Rust file instead.
    fn add_paths(&mut self, subject: &mut String) -> Option<()> {
        if self.globs.is_empty() {
            for path in &self.paths {
                self.filters.push(file_filter(path)?);
            }
            return Some(());
        }
        let mut paths = self.paths.clone();
        let mut rest = String::with_capacity(subject.len());
        for chunk in subject.split_inclusive(char::is_whitespace) {
            if let Some(path) = chunk.trim_end().strip_prefix("file:") {
                paths.push(path);
            } else {
                rest.push_str(chunk);
            }
        }
        for glob in &self.globs {
            let filter = file_filter(glob)?;
            if paths.is_empty() {
                self.filters.push(filter);
            } else {
                let glob = filter.strip_prefix("file:")?;
                for path in &paths {
                    self.filters.push(intersect_glob(path, glob)?);
                }
            }
        }
        *subject = rest.trim_end().to_owned();
        Some(())
    }

    fn path_read(&self, options: &Arguments, verb: &str, rest: &[String]) -> Option<String> {
        if !self.globs.is_empty() || !self.filters.is_empty() || self.files {
            return None;
        }
        let path = match (rest, self.paths.as_slice()) {
            ([], [path]) => *path,
            ([path], []) => path.strip_prefix("path:").unwrap_or(path),
            _ => return None,
        };
        if verb == "map" {
            return if self.lines.is_none() {
                scoped_command(options, verb, path)
            } else {
                None
            };
        }
        let mut target = format!("path:{path}");
        if let Some(lines) = self.lines {
            let (first, last) = lines.split_once('-').unwrap_or((lines, lines));
            let first = first.parse::<usize>().ok()?;
            if first == 0 || last.parse::<usize>().ok()? < first {
                return None;
            }
            target.push(':');
            target.push_str(lines);
        }
        scoped_command(options, verb, &target)
    }
}

/// A basename glob applies inside the directory. A path glob must already
/// name that directory, since concatenating two path prefixes guesses a scope.
fn intersect_glob(path: &str, glob: &str) -> Option<String> {
    let filter = file_filter(path)?;
    let path = filter.strip_prefix("file:")?;
    if path.ends_with('/') && !path.contains(['*', '?']) {
        if glob.starts_with(path) {
            return Some(format!("file:{glob}"));
        }
        return (!glob.contains('/')).then(|| format!("{filter}{glob}"));
    }
    matches_explicit_file(path, glob).then_some(filter)
}

/// Only keep a literal file when the glob demonstrably accepts its name.
fn matches_explicit_file(path: &str, glob: &str) -> bool {
    if path == glob {
        return true;
    }
    if path.contains(['*', '?']) || glob.contains('?') {
        return false;
    }
    let name = if glob.contains('/') {
        path
    } else {
        path.rsplit('/').next().unwrap_or(path)
    };
    match glob.split_once('*') {
        Some((prefix, suffix)) if !suffix.contains('*') => name
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.ends_with(suffix)),
        _ => name == glob,
    }
}
