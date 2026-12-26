//! Explains an empty answer with the one change that would have found
//! something: another letter case, no `kind:`, a wider scope, or `refs`.
//! Each question runs once and stops after a few files.
use super::{
    BoundPathFilter, PathFilter, Query, QueryMode, declarations, file_hits, fts_terms,
    lexical_hits, live, path_filter,
};
use crate::{
    index_error::Result,
    results::Hit,
    store::{OccurrenceLookup, Store},
};
use rusqlite::params;
use std::path::Path;
use tp_runtime::query_deadline::QueryDeadline;

/// Example paths one explanation names.
const EXAMPLE_FILES: usize = 3;

/// Coverage text for a complete search without hits, or `None` when neither the
/// filters nor a wider search explain it. `selector` (`in:NAME`) is repeated in
/// the suggested command.
pub fn explain_empty(
    store: &Store,
    query: &Query,
    selector: Option<&str>,
    cache: &Path,
    deadline: &QueryDeadline,
) -> Result<Option<String>> {
    let paths = query.path.bind(&store.conn)?;
    let filters = path_filter::diagnose_empty_filters(&store.conn, &paths, &query.language)?;
    let budget = live::probe_budget(deadline);
    let probe = EmptyProbe {
        store,
        query,
        paths: &paths,
        selector,
        cache,
        budget: &budget,
    };
    let advice = if query.text.is_empty() {
        None
    } else {
        probe.advice()?
    };
    let parts: Vec<String> = filters.into_iter().chain(advice).collect();
    Ok((!parts.is_empty()).then(|| parts.join("; ")))
}

struct EmptyProbe<'a> {
    store: &'a Store,
    query: &'a Query,
    paths: &'a BoundPathFilter,
    selector: Option<&'a str>,
    cache: &'a Path,
    /// Shared by every live scan of this explanation.
    budget: &'a QueryDeadline,
}

impl EmptyProbe<'_> {
    fn advice(&self) -> Result<Option<String>> {
        match self.query.mode {
            QueryMode::Regex => self.regex_advice(),
            QueryMode::ExactSymbol => self.symbol_advice(),
            QueryMode::FreeText => self.text_advice(),
        }
    }

    fn regex_advice(&self) -> Result<Option<String>> {
        let query = self.query;
        if query.kind == "file" {
            return Ok(None);
        }
        let regex = live::compile(&query.text)?;
        if !query.kind.is_empty() {
            let found = self.files_matching(&regex, self.paths)?;
            if !found.is_empty() {
                return Ok(Some(self.found("without kind:", &found, &Rewrite::NoKind)));
            }
        }
        if !query.text.contains("(?i") && query.text.chars().any(char::is_alphabetic) {
            let any_case = live::compile(&format!("(?i){}", query.text))?;
            let found = self.files_matching(&any_case, self.paths)?;
            if !found.is_empty() {
                return Ok(Some(self.found(
                    "in another letter case",
                    &found,
                    &Rewrite::AnyCase,
                )));
            }
        }
        if query.path.is_empty() {
            return Ok(None);
        }
        let found = self.files_matching(&regex, &BoundPathFilter::default())?;
        Ok((!found.is_empty()).then(|| self.found("outside file:", &found, &Rewrite::NoPath)))
    }

    fn files_matching(
        &self,
        regex: &regex::bytes::Regex,
        paths: &BoundPathFilter,
    ) -> Result<Vec<String>> {
        live::files_matching(
            self.store,
            self.query,
            paths,
            self.cache,
            regex,
            EXAMPLE_FILES,
            self.budget,
        )
    }

    fn symbol_advice(&self) -> Result<Option<String>> {
        let anywhere = BoundPathFilter::default();
        if !self.query.path.is_empty() {
            let hits = declarations::declaration_hits(self.store, self.query, &anywhere)?.hits;
            if !hits.is_empty() {
                return Ok(Some(self.found(
                    "outside file:",
                    &example_paths(&hits),
                    &Rewrite::NoPath,
                )));
            }
        }
        if !self.query.kind.is_empty() {
            let any_kind = self.rewritten(&Rewrite::NoKind);
            let hits = declarations::declaration_hits(self.store, &any_kind, self.paths)?.hits;
            if !hits.is_empty() {
                return Ok(Some(self.found(
                    "without kind:",
                    &example_paths(&hits),
                    &Rewrite::NoKind,
                )));
            }
        }
        let name = super::reference_target_name(self.query);
        let mut lookup = OccurrenceLookup::new(&self.store.conn, name)?;
        let mut uses = 0;
        for file in lookup.files("", "")? {
            let spans = super::unless_unreadable(self.store, &file, lookup.spans(&file))?;
            uses += spans.map_or(0, |spans| spans.len());
        }
        if uses > 0 {
            let plural = if uses == 1 { "" } else { "s" };
            return Ok(Some(format!(
                "no definition, but `{name}` has {uses} indexed use{plural}: `refs {name}`"
            )));
        }
        let mut statement = self.store.conn.prepare(
            "SELECT DISTINCT n.name FROM names n CROSS JOIN definition_rows d ON d.name_id=n.id
             JOIN definition_kinds k ON k.id=d.kind_id
             WHERE n.name=?1 COLLATE NOCASE AND k.kind NOT IN ('import','variable','parameter')
             ORDER BY n.name LIMIT ?2",
        )?;
        let spelled = statement
            .query_map(params![name, EXAMPLE_FILES as i64], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((!spelled.is_empty()).then(|| {
            let commands: Vec<_> = spelled
                .iter()
                .map(|name| format!("`search 'sym:{name}'`"))
                .collect();
            format!("defined in another letter case: {}", commands.join(", "))
        }))
    }

    fn text_advice(&self) -> Result<Option<String>> {
        let terms = fts_terms(&self.query.text);
        let hits = |query: &Query, paths: &BoundPathFilter| -> Result<Vec<String>> {
            let mut hits = if terms.is_empty() {
                Vec::new()
            } else {
                lexical_hits(self.store, query, paths, &terms)?.hits
            };
            if hits.is_empty() {
                hits = file_hits(self.store, query, paths)?.hits;
            }
            Ok(example_paths(&hits))
        };
        if !self.query.kind.is_empty() {
            let found = hits(&self.rewritten(&Rewrite::NoKind), self.paths)?;
            if !found.is_empty() {
                return Ok(Some(self.found("without kind:", &found, &Rewrite::NoKind)));
            }
        }
        if self.query.path.is_empty() {
            return Ok(None);
        }
        let found = hits(self.query, &BoundPathFilter::default())?;
        Ok((!found.is_empty()).then(|| self.found("outside file:", &found, &Rewrite::NoPath)))
    }

    fn found(&self, difference: &str, paths: &[String], rewrite: &Rewrite) -> String {
        format!(
            "found {difference} in {}: `search {}`",
            paths.join(", "),
            shell_quoted(&command_text(&self.rewritten(rewrite), self.selector))
        )
    }

    fn rewritten(&self, rewrite: &Rewrite) -> Query {
        let query = self.query;
        Query {
            text: match rewrite {
                Rewrite::AnyCase => format!("(?i){}", query.text),
                Rewrite::NoKind | Rewrite::NoPath => query.text.clone(),
            },
            path: match rewrite {
                Rewrite::NoPath => PathFilter::default(),
                Rewrite::AnyCase | Rewrite::NoKind => query.path.clone(),
            },
            language: query.language.clone(),
            kind: match rewrite {
                Rewrite::NoKind => String::new(),
                Rewrite::AnyCase | Rewrite::NoPath => query.kind.clone(),
            },
            mode: query.mode,
        }
    }
}

/// The part of a query an explanation changes.
enum Rewrite {
    AnyCase,
    NoKind,
    NoPath,
}

/// The first few distinct paths, in rank order.
fn example_paths(hits: &[Hit]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::with_capacity(EXAMPLE_FILES);
    for hit in hits {
        if paths.len() == EXAMPLE_FILES {
            break;
        }
        if !paths.iter().any(|path| path == hit.path.as_ref()) {
            paths.push(hit.path.as_ref().to_owned());
        }
    }
    paths
}

/// `query` as `search` parses it, after an optional workspace selector.
pub fn command_text(query: &Query, selector: Option<&str>) -> String {
    let includes = query.path.includes();
    let excludes = query.path.excludes();
    let mut words = Vec::with_capacity(4 + includes.len() + excludes.len());
    words.extend(selector.map(str::to_owned));
    let prefix = match query.mode {
        QueryMode::ExactSymbol => "sym:",
        QueryMode::Regex => "re:",
        QueryMode::FreeText => "",
    };
    words.push(format!("{prefix}{}", query.text));
    if !query.language.is_empty() {
        words.push(format!("lang:{}", query.language));
    }
    if !query.kind.is_empty() {
        words.push(format!("kind:{}", query.kind));
    }
    words.extend(includes.iter().map(|path| format!("file:{path}")));
    words.extend(excludes.iter().map(|path| format!("-file:{path}")));
    words.join(" ")
}

/// One regex token matching literal text, including spaces that would introduce filters.
pub fn literal_pattern(text: &str) -> String {
    let escaped = regex::escape(text);
    if !text.contains(char::is_whitespace) {
        return escaped;
    }
    let mut token = String::with_capacity(escaped.len());
    for ch in escaped.chars() {
        if ch.is_whitespace() {
            token.push_str(&format!(r"\x{{{:x}}}", u32::from(ch)));
        } else {
            token.push(ch);
        }
    }
    token
}

/// `text` as one single-quoted shell word.
pub fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests;
