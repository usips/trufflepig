//! `refs NAME [file:P] [lang:L] [kind:K]`: occurrence sites ordered declaration
//! first, then other non-test sites, imports, and test sites, each tier in path
//! order. Sites sharing a `path:line` collapse into one row marked `×N`.
use super::{definition_target, site_filter::SiteFilter};
use crate::{
    index_error::Result,
    results::{self, MAX_HITS, ResultSet},
    search::{
        BoundPathFilter, HitColumns, HitRowReader, Query, path_class::is_test_path,
        qualified_name::QualifiedName, snippets,
    },
    store::{OccurrenceLookup, OccurrenceSite, Store},
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Parses `refs` words (or a `refs:NAME ...` search) as one query, so unquoted
/// `file:`, `lang:` and `kind:` words after the name filter the sites.
pub fn reference_query(text: &str) -> Result<Query> {
    let mut query = Query::parse(text)?;
    if let Some(name) = query.text.strip_prefix("refs:") {
        query.text = name.trim().to_owned();
    }
    Ok(query)
}

/// Final identifier segment searched by a `refs` query.
pub fn reference_target_name(query: &Query) -> &str {
    query
        .text
        .rsplit("::")
        .map(str::trim)
        .find(|segment| !segment.is_empty())
        .unwrap_or("")
}

/// Whether `refs` depends on cross-file target definitions that one current
/// file cannot prove on its own (`refs A::b` or definition-kind `kind:` filters).
pub fn refs_requires_cross_file_resolution(query: &Query) -> bool {
    QualifiedName::parse(&query.text).is_qualified()
        || (!query.kind.is_empty()
            && !matches!(
                query.kind.as_str(),
                "declaration"
                    | "call"
                    | "import"
                    | "read"
                    | "write"
                    | "type_reference"
                    | "parent_call"
                    | "parent_type"
            ))
}

/// Recomputes `reference_sites` and `reference_files` after current-source updates.
pub fn update_reference_counts(hits: &[crate::results::Hit], coverage: &mut serde_json::Value) {
    let sites: usize = hits
        .iter()
        .map(|hit| hit.repeats_usize().unwrap_or(1))
        .sum();
    let files = hits
        .iter()
        .map(|hit| hit.path.as_ref())
        .collect::<HashSet<_>>()
        .len();
    coverage["reference_sites"] = sites.into();
    coverage["reference_files"] = files.into();
}

/// Priority tier of one reference hit: 0 declaration, 1 code, 2 import, 3 test.
pub fn reference_hit_tier(hit: &crate::results::Hit) -> u8 {
    if is_test_path(&hit.path) {
        3
    } else if hit.kind.as_ref() == "declaration" {
        0
    } else if hit.kind.as_ref() == "import" {
        2
    } else {
        1
    }
}

/// Occurrences named by `query.text`; `kind:` matches the occurrence role
/// (`call`, `import`, ...) or the kind of its resolved or candidate target.
pub fn references(store: &Store, query: &Query) -> Result<ResultSet> {
    references_with_limit(store, query, MAX_HITS)
}

/// Returns sites ordered by declaration/code/import/test priority, applying
/// ownership and priority before the result cap.
fn references_with_limit(store: &Store, query: &Query, max_sites: usize) -> Result<ResultSet> {
    let name = QualifiedName::parse(&query.text);
    if name.name.is_empty() {
        return Err(coded!(Usage, "refs NAME").into());
    }
    let snapshot = store.conn.unchecked_transaction()?;
    let generation = store.generation()?;
    let mut coverage = serde_json::to_value(store.coverage()?)?;
    let paths = query.path.bind(&store.conn)?;
    let (mut sites, mut truncated) =
        collect_priority_sites(store, query, &name, &paths, max_sites)?;
    let files = sites
        .iter()
        .map(|site| site.hit.path.as_ref())
        .collect::<HashSet<_>>()
        .len();
    coverage["reference_sites"] = sites.len().into();
    coverage["reference_files"] = files.into();
    if truncated {
        coverage["reference_sites_truncated"] = true.into();
    }
    sites.sort_by_key(Site::tier);
    let mut hits = collapse_site_rows(store, sites, &mut truncated)?;
    snippets::attach(store, &snippets::preview_terms(&name.name), &mut hits)?;
    if generation > 0 && store.root == store.index_root() {
        let deadline = store
            .query_deadline()
            .cloned()
            .unwrap_or_else(tp_runtime::query_deadline::QueryDeadline::start);
        crate::search::current_candidate_reads::recheck_references(
            store,
            query,
            &mut hits,
            &mut coverage,
            &mut truncated,
            &deadline,
        )?;
        update_reference_counts(&hits, &mut coverage);
    }
    snapshot.commit()?;
    Ok(ResultSet {
        generation,
        coverage,
        truncated,
        hits,
    })
}

fn collect_priority_sites(
    store: &Store,
    query: &Query,
    name: &QualifiedName,
    paths: &BoundPathFilter,
    max_sites: usize,
) -> Result<(Vec<Site>, bool)> {
    let mut lookup = OccurrenceLookup::new(&store.conn, &name.name)?;
    let mut filter = SiteFilter::new(&store.conn, &query.kind, name.owner_hint());
    let mut hit_rows = HitRowReader::new(store)?;
    let result_cap = max_sites.saturating_add(1);
    let mut priority_sites: [Vec<Site>; 4] = std::array::from_fn(|_| Vec::new());
    let mut retained = 0usize;
    let mut truncated = false;
    'files: for file in lookup.files(&paths.sql_clause("f.path"), &query.language)? {
        for occurrence in lookup.sites(&file)? {
            if !filter.accepts(&occurrence)? {
                continue;
            }
            if name.is_qualified() && !site_matches_qualifier(store, name, &occurrence)? {
                continue;
            }
            let priority = site_tier(
                &occurrence.role,
                &file.path,
                occurrence.in_test_module,
                occurrence.target_kind.as_deref(),
            );
            let full = retained == result_cap;
            if full {
                truncated = true;
                let worst = (0..priority_sites.len())
                    .rev()
                    .find(|tier| !priority_sites[*tier].is_empty());
                let Some(worst) = worst.filter(|worst| *worst > 0) else {
                    // The buffer already contains cap+1 declarations, the best
                    // possible tier, in path order; later rows cannot improve it.
                    break 'files;
                };
                if priority as usize >= worst {
                    continue;
                }
                priority_sites[worst].pop();
            }
            // Only retained sites need source bytes, for their line numbers.
            let hit = hit_rows.hit(&HitColumns {
                path: &file.path,
                revision: &file.revision,
                start: occurrence.start as usize,
                end: occurrence.end as usize,
                name: &name.name,
                kind: &occurrence.role,
                container: None,
                provenance: &occurrence.provenance,
            })?;
            priority_sites[priority as usize].push(Site {
                hit,
                target: occurrence.target,
                in_test_module: occurrence.in_test_module,
                target_kind: occurrence.target_kind,
                candidate_ids: occurrence.candidates,
            });
            retained += usize::from(!full);
        }
    }
    let mut sites: Vec<Site> = priority_sites.into_iter().flatten().collect();
    truncated |= sites.len() > max_sites;
    sites.truncate(max_sites);
    Ok((sites, truncated))
}

fn collapse_site_rows(
    store: &Store,
    sites: Vec<Site>,
    truncated: &mut bool,
) -> Result<Vec<crate::results::Hit>> {
    let mut hits: Vec<crate::results::Hit> = Vec::with_capacity(sites.len().min(128));
    let mut rows: HashMap<SiteKey, usize> = HashMap::with_capacity(sites.len());
    let mut bytes = 0usize;
    for site in sites {
        let key = SiteKey {
            path: site.hit.path.clone(),
            line: site.hit.start_line,
            role: site.hit.kind.clone(),
            target: site.target,
            candidates: Rc::clone(&site.candidate_ids),
        };
        if let Some(&index) = rows.get(&key) {
            let row = &mut hits[index];
            let count = row.repeats_usize().unwrap_or(1) + 1;
            row.set_repeats(Some(count));
            continue;
        }
        let mut hit = site.hit;
        let resolution = if site.target.is_some() {
            "resolved"
        } else if !site.candidate_ids.is_empty() {
            "candidate"
        } else {
            "unresolved"
        };
        let target = site
            .target
            .map(|id| definition_target(store, id))
            .transpose()?;
        let mut candidates = Vec::with_capacity(site.candidate_ids.len());
        for id in site
            .candidate_ids
            .iter()
            .filter(|id| Some(**id) != site.target)
        {
            candidates.push(definition_target(store, *id)?);
        }
        let extras = hit.extras_mut();
        extras.resolution = Some(resolution.into());
        extras.target = target;
        extras.candidates = candidates.into_boxed_slice();
        bytes += serde_json::to_vec(&hit)?.len();
        if bytes > results::MAX_BYTES {
            *truncated = true;
            break;
        }
        rows.insert(key, hits.len());
        hits.push(hit);
    }
    Ok(hits)
}

/// Coverage keys a `refs` result carries; workspace member coverage copies them.
pub const REFERENCE_COVERAGE_KEYS: [&str; 3] = [
    "reference_sites",
    "reference_files",
    "reference_sites_truncated",
];

/// `refs T sites in F files` from a `refs` result's coverage, so a page states
/// how exhaustive it is; `T+` when the site cap was reached.
pub fn reference_summary(coverage: &serde_json::Value) -> Option<String> {
    let sites = coverage["reference_sites"].as_u64()?;
    let files = coverage["reference_files"].as_u64().unwrap_or(0);
    let more = if coverage["reference_sites_truncated"] == true {
        "+"
    } else {
        ""
    };
    let plural = |count: u64| if count == 1 { "" } else { "s" };
    Some(format!(
        "refs {sites}{more} site{} in {files} file{}",
        plural(sites),
        plural(files)
    ))
}

/// Occurrences on one line collapse only when role and resolution agree.
#[derive(Eq, Hash, PartialEq)]
struct SiteKey {
    path: Box<str>,
    line: u32,
    role: Box<str>,
    target: Option<i64>,
    candidates: Rc<[i64]>,
}

struct Site {
    hit: crate::results::Hit,
    target: Option<i64>,
    in_test_module: bool,
    target_kind: Option<Box<str>>,
    /// In content order, and shared by sites with equal lists.
    candidate_ids: Rc<[i64]>,
}

impl Site {
    /// 0 declaration, 1 other code, 2 import, 3 any test site (tests go last
    /// whatever their role). A `use` binding's declaration counts as an import.
    fn tier(&self) -> u8 {
        site_tier(
            &self.hit.kind,
            &self.hit.path,
            self.in_test_module,
            self.target_kind.as_deref(),
        )
    }
}

fn site_tier(role: &str, path: &str, in_test_module: bool, target_kind: Option<&str>) -> u8 {
    let declaration = role == "declaration";
    let imports = role == "import" || declaration && target_kind == Some("import");
    if in_test_module || is_test_path(path) {
        3
    } else if declaration && !imports {
        0
    } else if imports {
        2
    } else {
        1
    }
}

/// A qualified `refs A::b` keeps sites whose target or a candidate is `b` owned by `A`.
fn site_matches_qualifier(
    store: &Store,
    name: &QualifiedName,
    site: &OccurrenceSite,
) -> Result<bool> {
    for id in site.target.iter().chain(site.candidates.iter()) {
        let (path, container): (String, Option<String>) = store.conn.query_row(
            "SELECT f.path,d.container FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if name.matches(&path, container.as_deref()).is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
