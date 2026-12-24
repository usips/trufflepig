//! `map PATH`. A file lists its types, functions, methods and constants in
//! source order, then folded rows (fields, variants, properties, `mod x;`); the
//! whole-file module row and `extern` block signatures are omitted. A directory
//! prefix lists one row per file naming its top-level items. A path with no
//! indexed file fails with `no_indexed_path` and up to three nearest paths.
use crate::{
    index_error::Result,
    results::{Hit, MAX_HITS, ResultSet},
    search::{BoundPathFilter, HitRowReader, PathFilter, leave_out_unreadable, snippets},
    store::Store,
};
use rusqlite::params;
use tp_extract::Definition;

/// Longest item-name list a directory row carries before summarizing as `+N`.
const DIRECTORY_ROW_NAMES: usize = 90;

/// Outlines `path`. A path with no indexed file yields an empty set whose
/// coverage carries the `no_indexed_path` message (see [`map_miss`]).
pub fn map(store: &Store, path: &str) -> Result<ResultSet> {
    let snapshot = store.conn.unchecked_transaction()?;
    let generation = store.generation()?;
    let mut coverage = serde_json::to_value(store.coverage()?)?;
    let filter = PathFilter::prefix(path);
    // A path naming exactly one indexed file lists that file's members.
    let single_file = filter.resolve_single_file(&store.conn)?;
    let mut hits = match &single_file {
        Some(file) => file_outline(store, file)?,
        None => directory_outline(store, &filter.bind(&store.conn)?)?,
    };
    if hits.is_empty() && single_file.is_none() {
        let nearest = nearest_paths(store, path)?;
        coverage[MAP_MISS_KEY] = format!(
            "no indexed file under `{path}`; nearest: {}",
            if nearest.is_empty() {
                "none".to_owned()
            } else {
                nearest.join(", ")
            }
        )
        .into();
    }
    let mut truncated = hits.len() > MAX_HITS;
    truncated |= leave_out_unreadable(store, &mut hits, &mut coverage);
    hits.truncate(MAX_HITS);
    snippets::attach(store, &[], &mut hits)?;
    snapshot.commit()?;
    Ok(ResultSet {
        generation,
        coverage,
        truncated,
        hits,
    })
}

const MAP_MISS_KEY: &str = "no_indexed_path";

/// The `no_indexed_path` error of a `map` result whose path matched no file.
pub fn map_miss(set: &ResultSet) -> Option<tp_kernel::coded_error::CodedError> {
    set.coverage[MAP_MISS_KEY]
        .as_str()
        .map(|detail| coded!(NoIndexedPath, "{detail}"))
}

/// Kinds a file outline lists.
#[rustfmt::skip]
const OUTLINE_KINDS: [&str; 23] = [
    "addon", "module", "namespace", "struct", "class", "trait", "type", "enum", "impl",
    "interface", "record", "delegate", "xenforo_class_extension", "function", "method",
    "constructor", "property", "field", "event", "constant", "enum_case", "variant", "macro",
];
/// Outline kinds folded after the rest (members and `mod x;` rows).
const FOLDED_KINDS: [&str; 6] = [
    "field",
    "enum_case",
    "variant",
    "property",
    "event",
    "module",
];

fn sql_kinds(kinds: &[&str]) -> String {
    kinds
        .iter()
        .map(|kind| format!("'{kind}'"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A file outline of definitions extracted outside the index (a worktree's
/// current bytes), selected and ordered as [`map`] orders a file's rows.
pub fn outline_extracted(definitions: &mut Vec<Definition>) {
    definitions.retain(|definition| {
        OUTLINE_KINDS.contains(&definition.kind.as_str())
            && definition.container.as_deref() != Some(tp_extract::FOREIGN_ITEM_CONTAINER)
    });
    definitions.sort_by_key(|definition| {
        (
            FOLDED_KINDS.contains(&definition.kind.as_str()),
            definition.start,
        )
    });
}

fn file_outline(store: &Store, path: &str) -> Result<Vec<Hit>> {
    let mut stmt = store.conn.prepare(&format!(
        "SELECT f.path,f.revision,d.start,d.end,d.name,d.kind,d.container,'structural_map'
         FROM definitions d
         JOIN files f ON d.id BETWEEN f.first_definition AND f.last_definition
         JOIN contents c ON c.revision=f.revision
         WHERE f.path=?1
           AND d.kind IN ({})
           AND NOT (d.kind='module' AND d.start=0 AND d.name=f.path AND d.container IS NULL)
           AND coalesce(d.container,'')<>?3
         ORDER BY CASE WHEN d.kind IN ({}) THEN 1 ELSE 0 END,
                  d.start,d.id
         LIMIT ?2",
        sql_kinds(&OUTLINE_KINDS),
        sql_kinds(&FOLDED_KINDS)
    ))?;
    let mut hit_rows = HitRowReader::new(store)?;
    let hits = stmt
        .query_map(
            params![
                path,
                (MAX_HITS + 1) as i64,
                tp_extract::FOREIGN_ITEM_CONTAINER
            ],
            |row| hit_rows.read(row),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(hits)
}

/// One `file` row per indexed file under `prefix`; `name` lists types, then
/// top-level functions, constants and macros, then `mod` declarations.
fn directory_outline(store: &Store, paths: &BoundPathFilter) -> Result<Vec<Hit>> {
    let mut stmt = store.conn.prepare(&format!(
        "WITH scoped AS (
             SELECT f.id,f.path,f.revision,c.length AS size,c.last_line,f.first_definition,
                    f.last_definition
             FROM files f JOIN contents c ON c.revision=f.revision
             WHERE 1{}
             ORDER BY f.path
             LIMIT ?1
         )
         SELECT s.path,s.revision,s.size,s.last_line,n.name
         FROM scoped s
         LEFT JOIN definition_rows d ON d.id BETWEEN s.first_definition AND s.last_definition-1 AND (
             (d.kind_id IN (SELECT id FROM definition_kinds WHERE kind IN (
                  'addon','struct','class','trait','type','enum','interface','record','delegate',
                  'xenforo_class_extension'))
              AND coalesce(d.container_id,0) IS NOT (SELECT id FROM names WHERE name=?2))
             OR (d.container_id IS NULL AND d.kind_id IN (
                  SELECT id FROM definition_kinds
                  WHERE kind IN ('function','constant','macro','module'))))
         LEFT JOIN names n ON n.id=d.name_id
         LEFT JOIN definition_kinds k ON k.id=d.kind_id
         ORDER BY s.path,
                  CASE WHEN k.kind='module' THEN 2
                       WHEN k.kind IN ('function','constant','macro') THEN 1 ELSE 0 END,
                  d.start,d.id",
        paths.sql_clause("f.path")
    ))?;
    let mut rows = stmt.query(params![
        (MAX_HITS + 1) as i64,
        tp_extract::FOREIGN_ITEM_CONTAINER
    ])?;
    let mut hits: Vec<Hit> = Vec::with_capacity(64);
    let mut current_name = String::with_capacity(DIRECTORY_ROW_NAMES + 12);
    let mut hidden = 0usize;
    while let Some(row) = rows.next()? {
        let path = row.get_ref(0)?.as_str()?;
        if hits.last().is_none_or(|hit| hit.path.as_ref() != path) {
            finish_directory_row(hits.last_mut(), &mut current_name, hidden);
            hidden = 0;
            let revision = row.get_ref(1)?.as_str_or_null()?;
            let size = row.get::<_, i64>(2)? as usize;
            let end_line = row.get::<_, i64>(3)?.max(1) as usize;
            hits.push(
                Hit::new(path, 0, size, 1, end_line, "", "file")
                    .with_revision(revision)
                    .with_provenance(Some("structural_map")),
            );
        }
        let Some(item) = row.get_ref(4)?.as_str_or_null()? else {
            continue;
        };
        let separator = if current_name.is_empty() { 0 } else { 2 };
        if hidden == 0 && current_name.len() + separator + item.len() <= DIRECTORY_ROW_NAMES {
            if separator > 0 {
                current_name.push_str(", ");
            }
            current_name.push_str(item);
        } else {
            hidden += 1;
        }
    }
    finish_directory_row(hits.last_mut(), &mut current_name, hidden);
    Ok(hits)
}

fn finish_directory_row(hit: Option<&mut Hit>, name: &mut String, hidden: usize) {
    if let Some(hit) = hit {
        if hidden > 0 {
            use std::fmt::Write;
            let _ = write!(name, " +{hidden}");
        }
        hit.name = name.as_str().into();
        name.clear();
    }
}

/// Up to three indexed paths resembling a missing one: same basename (most
/// shared trailing components first), else the entries under the deepest
/// existing ancestor whose names are closest to the missing component.
pub(crate) fn nearest_paths(store: &Store, path: &str) -> Result<Vec<String>> {
    let trimmed = path.trim_matches('/');
    let basename = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let mut nearest = Vec::with_capacity(3);
    if !basename.is_empty() {
        let mut stmt = store.conn.prepare(
            "SELECT path FROM files
             WHERE path=?1 OR substr(path,-length(?1)-1)='/'||?1
                OR instr(path,'/'||?1||'/')>0 OR substr(path,1,length(?1)+1)=?1||'/'
             ORDER BY path LIMIT 200",
        )?;
        let mut found: Vec<String> = stmt
            .query_map([basename], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|candidate| through_component(&candidate, basename))
            .collect();
        found.dedup();
        found.sort_by_key(|candidate| std::cmp::Reverse(shared_suffix(candidate, trimmed)));
        for candidate in found {
            if !nearest.contains(&candidate) && nearest.len() < 3 {
                nearest.push(candidate);
            }
        }
    }
    let mut ancestor = trimmed;
    while nearest.is_empty() && !ancestor.is_empty() {
        let missing = ancestor.rsplit('/').next().unwrap_or(ancestor);
        ancestor = ancestor.rsplit_once('/').map_or("", |(parent, _)| parent);
        let prefix = if ancestor.is_empty() {
            String::new()
        } else {
            format!("{ancestor}/")
        };
        let mut stmt = store.conn.prepare(
            "SELECT path FROM files WHERE substr(path,1,length(?1))=?1 ORDER BY path LIMIT 5000",
        )?;
        let mut entries: Vec<String> = Vec::with_capacity(64);
        for child in stmt.query_map([&prefix], |row| row.get::<_, String>(0))? {
            let child = child?;
            let entry = match child[prefix.len()..].split_once('/') {
                Some((directory, _)) => format!("{prefix}{directory}/"),
                None => child,
            };
            if entries.last() != Some(&entry) {
                entries.push(entry);
            }
        }
        entries.sort_by_cached_key(|entry| {
            let name = entry[prefix.len()..].trim_end_matches('/');
            let stem = name.split('.').next().unwrap_or(name);
            edit_distance(stem, missing)
        });
        entries.dedup();
        nearest.extend(entries.into_iter().take(3));
    }
    Ok(nearest)
}

/// `candidate` cut after the component equal to `component` (a directory match
/// becomes `dir/`), or unchanged when that component is the file itself.
fn through_component(candidate: &str, component: &str) -> String {
    let mut end = 0;
    for part in candidate.split('/') {
        end += part.len();
        if part == component {
            return if end == candidate.len() {
                candidate.to_owned()
            } else {
                format!("{}/", &candidate[..end])
            };
        }
        end += 1;
    }
    candidate.to_owned()
}

/// Levenshtein distance over characters; names here are short.
fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for (row, left_char) in left.chars().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != *right_char);
            current[column + 1] = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn shared_suffix(candidate: &str, wanted: &str) -> usize {
    candidate
        .trim_end_matches('/')
        .rsplit('/')
        .zip(wanted.rsplit('/'))
        .take_while(|(left, right)| left == right)
        .count()
}

#[cfg(test)]
mod tests;
