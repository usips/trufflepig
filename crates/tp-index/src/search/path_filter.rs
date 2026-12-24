//! `file:` filters. Repeated `file:` values OR together and `-file:` values
//! exclude. An include value matches paths it prefixes from the root when some
//! indexed path continues it at a component or stem boundary; otherwise it
//! matches at any path-component start (`script/host` finds
//! `crates/a/src/script/host.rs`). Excludes always match at any component start.
//! [`BoundPathFilter`] is the one matcher SQL lanes and live walks share.
mod filter_diagnosis;
mod path_needle;
#[cfg(test)]
mod tests;

pub use filter_diagnosis::diagnose_empty_filters;

use crate::index_error::Result;
use path_needle::{PathNeedle, WILDCARDS};
use rusqlite::{Connection, OptionalExtension, params};
use std::fmt::Write;

/// Unbound `file:` and `-file:` values in query order, encoded like indexed paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathFilter {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl PathFilter {
    /// A filter of one include value, as `map PREFIX` uses.
    pub fn prefix(value: &str) -> Self {
        let mut filter = Self::default();
        filter.include(value);
        filter
    }

    /// Adds a `file:` value; an empty value (the whole root) adds nothing.
    pub fn include(&mut self, value: &str) {
        if let Some(value) = encoded_value(value) {
            self.include.push(value);
        }
    }

    /// Adds a `-file:` value.
    pub fn exclude(&mut self, value: &str) {
        if let Some(value) = encoded_value(value) {
            self.exclude.push(value);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    pub fn includes(&self) -> &[String] {
        &self.include
    }

    pub fn excludes(&self) -> &[String] {
        &self.exclude
    }

    /// Whether some indexed path matches a `file:` value; false without any.
    pub fn includes_indexed_path(&self, conn: &Connection) -> Result<bool> {
        if self.include.is_empty() {
            return Ok(false);
        }
        let included = Self {
            include: self.include.clone(),
            exclude: Vec::new(),
        }
        .bind(conn)?;
        Ok(conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM files f WHERE 1{})",
                included.sql_clause("f.path")
            ),
            [],
            |row| row.get(0),
        )?)
    }

    /// Fixes each include value to root-prefix matching when an indexed path
    /// continues it at `/`, `.`, or its end, else to component matching.
    pub fn bind(&self, conn: &Connection) -> Result<BoundPathFilter> {
        let mut include = Vec::with_capacity(self.include.len());
        for value in &self.include {
            let rooted = PathNeedle::new(value, true);
            let anchored = if rooted.glob {
                any_indexed_path(conn, &rooted)?
            } else {
                anchors_at_root(conn, value)?
            };
            include.push(PathNeedle { anchored, ..rooted });
        }
        Ok(BoundPathFilter {
            include,
            exclude: self
                .exclude
                .iter()
                .map(|value| PathNeedle::new(value, false))
                .collect(),
        })
    }

    /// The one indexed path this filter matches, if exactly one does; `map`
    /// uses it to list a named file's members.
    pub fn resolve_single_file(&self, conn: &Connection) -> Result<Option<String>> {
        if let [value] = self.include.as_slice()
            && self.exclude.is_empty()
        {
            let exact = conn
                .query_row("SELECT path FROM files WHERE path=?1", [value], |row| {
                    row.get(0)
                })
                .optional()?;
            if exact.is_some() {
                return Ok(exact);
            }
        }
        let bound = self.bind(conn)?;
        if bound.include.is_empty() {
            return Ok(None);
        }
        let mut statement = conn.prepare(&format!(
            "SELECT path FROM files f WHERE 1{} ORDER BY path LIMIT 2",
            bound.sql_clause("f.path")
        ))?;
        let paths = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(match <[String; 1]>::try_from(paths) {
            Ok([path]) if names_file(&path, &self.include) => Some(path),
            _ => None,
        })
    }
}

/// Whether a value ends inside `path`'s basename, at its end or before a `.`
/// suffix: `host.rs` and `script/host` name a file, `src/` does not.
fn names_file(path: &str, values: &[String]) -> bool {
    values.iter().any(|value| {
        let end = if path.starts_with(value.as_str()) {
            value.len()
        } else {
            match path.find(&format!("/{value}")) {
                Some(start) => start + 1 + value.len(),
                None => return false,
            }
        };
        let rest = &path[end..];
        (rest.is_empty() || rest.starts_with('.')) && !rest.contains('/')
    })
}

/// Strips `./` and percent-encodes raw bytes as [`tp_kernel::path_codec::encode_path`]
/// does; valid `%HH` escapes pass through with uppercase hexadecimal digits.
fn encoded_value(value: &str) -> Option<String> {
    let mut value = value;
    while let Some(rest) = value.strip_prefix("./") {
        value = rest;
    }
    if value.is_empty() {
        return None;
    }
    let bytes = value.as_bytes();
    let mut encoded = String::with_capacity(value.len());
    let mut cursor = 0;
    while cursor < bytes.len() {
        let byte = bytes[cursor];
        if byte == b'%' {
            if let Some((&high, &low)) = bytes.get(cursor + 1).zip(bytes.get(cursor + 2))
                && high.is_ascii_hexdigit()
                && low.is_ascii_hexdigit()
            {
                encoded.push('%');
                encoded.push(char::from(high.to_ascii_uppercase()));
                encoded.push(char::from(low.to_ascii_uppercase()));
                cursor += 3;
                continue;
            }
            let _ = write!(encoded, "%{byte:02X}");
        } else if (0x21..=0x7e).contains(&byte) && !matches!(byte, b':' | b'@') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
        cursor += 1;
    }
    Some(encoded)
}

fn any_indexed_path(conn: &Connection, needle: &PathNeedle) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM files WHERE {})",
            needle.sql("path")
        ),
        [],
        |row| row.get(0),
    )?)
}

/// Whether an indexed path starts with `value` where a component or stem ends.
fn anchors_at_root(conn: &Connection, value: &str) -> Result<bool> {
    let exists = |low: &str, high: &str| -> Result<bool> {
        Ok(conn
            .query_row(
                "SELECT 1 FROM files WHERE path>=?1 AND path<?2 LIMIT 1",
                params![low, high],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    };
    if value.ends_with('/') {
        return exists(value, &upper_bound(value));
    }
    // `.` (0x2e) and `/` (0x2f) are adjacent, so one range covers `VALUE.` and
    // `VALUE/`; paths are printable ASCII, so `[VALUE, VALUE\x01)` is VALUE alone.
    Ok(exists(&format!("{value}."), &format!("{value}0"))?
        || exists(value, &format!("{value}\u{1}"))?)
}

/// The least string greater than every string starting with `prefix`; filter
/// values are ASCII, so incrementing the final scalar suffices.
fn upper_bound(prefix: &str) -> String {
    let mut out = prefix.to_owned();
    if let Some(last) = out.pop() {
        out.push(char::from_u32(u32::from(last) + 1).unwrap_or(last));
    }
    out
}

fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A [`PathFilter`] with every include value's matching mode fixed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoundPathFilter {
    include: Vec<PathNeedle>,
    exclude: Vec<PathNeedle>,
}

impl BoundPathFilter {
    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    /// Whether a root-relative indexed path passes the filter.
    pub fn matches(&self, path: &str) -> bool {
        (self.include.is_empty() || self.include.iter().any(|needle| needle.matches(path)))
            && !self.exclude.iter().any(|needle| needle.matches(path))
    }

    /// Whether a walk must open `directory` (root-relative, no trailing `/`).
    pub(super) fn may_hold(&self, directory: &str) -> bool {
        let directory = format!("{directory}/");
        (self.include.is_empty()
            || self
                .include
                .iter()
                .any(|needle| needle.may_hold(&directory)))
            && !self.exclude.iter().any(|needle| needle.covers(&directory))
    }

    /// ` AND PREDICATE` equal to [`Self::matches`] on `column`, or nothing when
    /// the filter is empty. Values are inlined as escaped SQL literals.
    pub fn sql_clause(&self, column: &str) -> String {
        let mut clause = String::new();
        if !self.include.is_empty() {
            let alternatives: Vec<_> = self
                .include
                .iter()
                .map(|needle| needle.sql(column))
                .collect();
            let _ = write!(clause, " AND ({})", alternatives.join(" OR "));
        }
        for needle in &self.exclude {
            let _ = write!(clause, " AND NOT {}", needle.sql(column));
        }
        clause
    }
}
