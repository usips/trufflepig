//! One `file:` value and how it matches: a prefix, a component, or a glob.
use super::{sql_literal, upper_bound};

/// A value stored as `/VALUE`, so a component match is a substring match of
/// `/PATH` and a root-prefix match is that substring at offset zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PathNeedle {
    pub(super) slashed: String,
    pub(super) anchored: bool,
    pub(super) glob: bool,
}

impl PathNeedle {
    pub(super) fn new(value: &str, anchored: bool) -> Self {
        let mut slashed = String::with_capacity(value.len() + 1);
        slashed.push('/');
        slashed.push_str(value);
        Self {
            slashed,
            anchored,
            glob: value.contains(WILDCARDS),
        }
    }

    pub(super) fn value(&self) -> &str {
        &self.slashed[1..]
    }

    pub(super) fn matches(&self, path: &str) -> bool {
        if self.glob {
            return glob_matches(self.value(), path)
                || (!self.anchored
                    && path
                        .match_indices('/')
                        .any(|(slash, _)| glob_matches(self.value(), &path[slash + 1..])));
        }
        path.starts_with(self.value()) || (!self.anchored && path.contains(&self.slashed))
    }

    /// Whether a path below `directory` (ending in `/`) could match.
    pub(super) fn may_hold(&self, directory: &str) -> bool {
        let literal = self.value().split(WILDCARDS).next().unwrap_or_default();
        !self.anchored || literal.starts_with(directory) || directory.starts_with(literal)
    }

    /// Whether every path below `directory` (ending in `/`) matches.
    pub(super) fn covers(&self, directory: &str) -> bool {
        self.matches(directory)
    }

    /// A root prefix is an index range; a component match adds `instr`.
    pub(super) fn sql(&self, column: &str) -> String {
        if self.glob {
            return self.glob_sql(column);
        }
        let range = format!(
            "({column}>={} AND {column}<{})",
            sql_literal(self.value()),
            sql_literal(&upper_bound(self.value()))
        );
        if self.anchored {
            range
        } else {
            format!(
                "({range} OR instr({column},{})>0)",
                sql_literal(&self.slashed)
            )
        }
    }
}

impl PathNeedle {
    fn glob_sql(&self, column: &str) -> String {
        let value = self.value().replace('[', "[[]");
        let mut patterns = Vec::with_capacity(4);
        for start in ["", "*/"].iter().take(if self.anchored { 1 } else { 2 }) {
            if value.ends_with('/') {
                patterns.push(format!("{start}{value}*"));
            } else {
                patterns.push(format!("{start}{value}"));
                patterns.push(format!("{start}{value}/*"));
            }
        }
        let tests: Vec<_> = patterns
            .iter()
            .map(|pattern| format!("{column} GLOB {}", sql_literal(pattern)))
            .collect();
        format!("({})", tests.join(" OR "))
    }
}

pub(super) const WILDCARDS: [char; 2] = ['*', '?'];

/// The last `*` of a pattern and the path position its run ends at.
struct StarRun {
    at: usize,
    end: usize,
}

/// Whether `pattern` matches `path` up to its end or a component end.
fn glob_matches(pattern: &str, path: &str) -> bool {
    let (pattern, path) = (pattern.as_bytes(), path.as_bytes());
    let mut at = 0;
    let mut position = 0;
    let mut star: Option<StarRun> = None;
    loop {
        if at == pattern.len()
            && (position == path.len() || path[position] == b'/' || pattern.ends_with(b"/"))
        {
            return true;
        }
        if at < pattern.len() && pattern[at] == b'*' {
            star = Some(StarRun { at, end: position });
            at += 1;
        } else if at < pattern.len()
            && position < path.len()
            && (pattern[at] == b'?' || pattern[at] == path[position])
        {
            at += 1;
            position += 1;
        } else if let Some(run) = &mut star
            && run.end < path.len()
        {
            run.end += 1;
            at = run.at + 1;
            position = run.end;
        } else {
            return false;
        }
    }
}
