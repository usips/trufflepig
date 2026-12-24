//! `show 'sym:NAME [file:P] [lang:L] [kind:K]'`: reads the best-ranked
//! definition as a verified handle read and lists its namesakes. An import that
//! outranks every declaration is followed to the declaration it names.
use super::AcquiredSource;
use super::stale_symbol::acquire_symbol_entry;
use crate::{
    index_error::{IndexError, Result},
    results::{self, Hit, ResultEntry, ResultSet},
    search::{ImportHop, InvocationDirectory, Query},
    store::Store,
};

/// Other same-named definitions listed after a `sym:` read.
const SYMBOL_ALTERNATIVES: usize = 5;

/// The candidates behind a `sym:` read: declaration and import counts,
/// `PATH:START-END KIND` locators for up to `SYMBOL_ALTERNATIVES` others
/// (tied declarations, then the ranked rest), and the import trail when the
/// best row was an import.
#[derive(Debug)]
pub struct SymbolSelection {
    pub declarations: usize,
    pub imports: usize,
    pub also: Vec<String>,
    pub import: Option<ImportNote>,
}

/// Imports a `sym:` read passed through, whether they reached the shown
/// declaration, and how many declarations tied for it (1 when unique).
#[derive(Debug)]
pub struct ImportNote {
    pub hops: Vec<ImportHop>,
    pub followed: bool,
    pub candidates: usize,
}

/// The `show` target in command words: a `sym:` target takes every following
/// word as part of its query (`show sym:X file:src/`); others take one word.
pub fn show_target(words: &[String]) -> Option<String> {
    let first = words.get(1)?;
    Some(if first.starts_with("sym:") {
        words[1..].join(" ")
    } else {
        first.clone()
    })
}

pub(super) fn acquire_symbol(
    store: &Store,
    target: &str,
    origin: &InvocationDirectory,
) -> Result<AcquiredSource> {
    let query = Query::parse(target)?;
    let found = crate::search::definitions(store, &query, origin)?;
    read_symbol(store, &query, found, origin, |handle, hit| {
        acquire_symbol_entry(store, handle, ResultEntry::LiveSource(hit))
    })
}

/// Shows the best of `found` (definitions of `query` in rank order, from the
/// index or brought up to a worktree): follows a leading import, saves the
/// candidates, and reads the shown row with `read_first(handle, hit)`.
pub fn read_symbol<E>(
    store: &Store,
    query: &Query,
    found: ResultSet,
    origin: &InvocationDirectory,
    read_first: impl FnOnce(&str, Hit) -> std::result::Result<AcquiredSource, E>,
) -> std::result::Result<AcquiredSource, E>
where
    E: From<IndexError>,
{
    let generation = found.generation;
    let coverage = found.coverage;
    let truncated = found.truncated;
    let chosen = choose_symbol(store, query, found.hits, origin)?;
    let set = results::save_entries(
        store,
        generation,
        coverage,
        chosen
            .shown
            .into_iter()
            .map(ResultEntry::LiveSource)
            .collect(),
        truncated,
    )?;
    let handle = format!("{set}:1");
    let mut source = read_first(&handle, chosen.first)?;
    source.definitions = Some(chosen.selection);
    Ok(source)
}

/// Reads the chosen current definition without saving a result set.
pub(crate) fn read_symbol_without_cache(
    store: &Store,
    query: &Query,
    found: ResultSet,
    origin: &InvocationDirectory,
) -> Result<AcquiredSource> {
    let chosen = choose_symbol(store, query, found.hits, origin)?;
    let first = chosen.first;
    let target = format!(
        "path:{}:{}-{}",
        first.path, first.start_line, first.end_line
    );
    let mut source = super::acquire_current_path_without_cache(store, &target, None, origin)?;
    if let Some(expected) = first.revision()
        && expected != source.revision.to_string()
    {
        return Err(coded!(
            StaleSource,
            "current file changed during cache-free symbol read; search again"
        )
        .into());
    }
    source.definitions = Some(chosen.selection);
    Ok(source)
}

struct ChosenSymbol {
    first: Hit,
    shown: Vec<Hit>,
    selection: SymbolSelection,
}

/// Applies the shared declaration ranking and import-following rules once.
fn choose_symbol(
    store: &Store,
    query: &Query,
    hits: Vec<Hit>,
    origin: &InvocationDirectory,
) -> Result<ChosenSymbol> {
    if hits.is_empty() {
        return Err(coded!(NoDefinition, "{}", no_definition(store, query, origin)?).into());
    }
    let imports = hits
        .iter()
        .filter(|hit| hit.kind.as_ref() == "import")
        .count();
    let declarations = hits.len() - imports;
    let trail = if hits[0].kind.as_ref() == "import" {
        crate::search::trace_import(store, &hits[0], query, origin)?
    } else {
        None
    };
    // Saved order: the reached declaration and its ties (when followed), then
    // the ranked namesakes. `also:` skips the shown row and a followed import.
    let mut shown: Vec<Hit> = Vec::with_capacity(hits.len() + 1);
    let mut import = None;
    if let Some(trail) = trail {
        let followed = trail.declaration.is_some();
        import = Some(ImportNote {
            hops: trail.hops,
            followed,
            candidates: 1 + trail.ties.len(),
        });
        shown.extend(trail.declaration);
        shown.extend(trail.ties);
    }
    let lead = shown.len();
    shown.extend(hits);
    let also = shown
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 0 && !(lead > 0 && *index == lead))
        .take(SYMBOL_ALTERNATIVES)
        .map(|(_, hit)| {
            format!(
                "{}:{}-{} {}",
                hit.path, hit.start_line, hit.end_line, hit.kind
            )
        })
        .collect();
    let first = shown[0].clone();
    Ok(ChosenSymbol {
        first,
        shown,
        selection: SymbolSelection {
            declarations,
            imports,
            also,
            import,
        },
    })
}

/// The `no_definition` message naming the active filters and, when they excluded every
/// namesake, how many exist without them and where the best one is.
fn no_definition(store: &Store, query: &Query, origin: &InvocationDirectory) -> Result<String> {
    let name = &query.text;
    let filters: Vec<String> = query
        .path
        .includes()
        .iter()
        .map(|value| format!("file:{value}"))
        .chain(
            query
                .path
                .excludes()
                .iter()
                .map(|value| format!("-file:{value}")),
        )
        .chain(
            [("lang:", &query.language), ("kind:", &query.kind)]
                .into_iter()
                .filter(|(_, value)| !value.is_empty())
                .map(|(key, value)| format!("{key}{value}")),
        )
        .collect();
    let mut message = format!("no indexed definition named `{name}`");
    if !filters.is_empty() {
        message.push_str(&format!(" matching {}", filters.join(" ")));
        let unfiltered = Query {
            text: name.clone(),
            mode: crate::search::QueryMode::ExactSymbol,
            ..Query::default()
        };
        let others = crate::search::definitions(store, &unfiltered, origin)?.hits;
        if let Some(best) = others.first() {
            message.push_str(&format!(
                "; {} without filters, best {}:{}-{} {}",
                others.len(),
                best.path,
                best.start_line,
                best.end_line,
                best.kind
            ));
        }
    }
    match name.rsplit_once("::") {
        Some((owner, member)) => {
            message.push_str(&qualified_miss_advice(store, owner, member, origin)?);
        }
        None => message.push_str(&format!("; try `refs {name}` or `search '{name}'`")),
    }
    Ok(message)
}

/// Owners or members listed when a qualified name has no definition.
const QUALIFIED_SUGGESTIONS: usize = 4;

/// For a missing `OWNER::MEMBER`: the owners that do define `MEMBER`, then the members
/// of `OWNER` whose names share the most words with it.
fn qualified_miss_advice(
    store: &Store,
    owner: &str,
    member: &str,
    origin: &InvocationDirectory,
) -> Result<String> {
    let named = Query {
        text: member.to_owned(),
        mode: crate::search::QueryMode::ExactSymbol,
        ..Query::default()
    };
    let mut elsewhere: Vec<String> = Vec::with_capacity(QUALIFIED_SUGGESTIONS);
    for hit in crate::search::definitions(store, &named, origin)?.hits {
        if matches!(hit.kind.as_ref(), "import" | "variable" | "parameter") {
            continue;
        }
        let target = match crate::search::owner_name(hit.container()) {
            Some(owner) => format!("`show 'sym:{owner}::{member}'`"),
            None => format!(
                "`show path:{}:{}-{}`",
                hit.path, hit.start_line, hit.end_line
            ),
        };
        if !elsewhere.contains(&target) {
            elsewhere.push(target);
        }
        if elsewhere.len() == QUALIFIED_SUGGESTIONS {
            break;
        }
    }
    let owner = owner.rsplit("::").next().unwrap_or(owner);
    let similar = crate::search::similar_members(store, owner, member, QUALIFIED_SUGGESTIONS)?;
    let mut advice = String::new();
    if !elsewhere.is_empty() {
        advice.push_str(&format!(
            "; `{member}` is defined elsewhere: {}",
            elsewhere.join(", ")
        ));
    }
    if !similar.is_empty() {
        advice.push_str(&format!("; `{owner}` has {}", similar.join(", ")));
    }
    if advice.is_empty() {
        advice = format!("; try `search '{member}'`");
    }
    Ok(advice)
}
