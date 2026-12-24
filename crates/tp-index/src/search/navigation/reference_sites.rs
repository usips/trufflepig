//! `refs NAME [file:P] [lang:L] [kind:K]`: occurrence sites ordered declaration
//! first, then other non-test sites, imports, and test sites, each tier in path
//! order. Sites sharing a `path:line` collapse into one row marked `×N`.
mod call_receiver;
mod owner_reach;
mod site_owner;

use super::{definition_target, site_filter::SiteFilter};
use crate::{
    index_error::Result,
    results::{self, DefinitionTarget, MAX_HITS, ResultSet},
    search::{
        BoundPathFilter, HitColumns, HitRowReader, Query, leave_out_unreadable,
        path_class::is_test_path, qualified_name::QualifiedName, snippets, unless_unreadable,
    },
    store::{OccurrenceLookup, Store},
};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

use site_owner::{SiteOwner, SiteOwners};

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
    let omitted = results::omitted_hits(coverage);
    coverage["reference_sites"] = (sites as u64 + omitted).into();
    if omitted > 0 {
        // Files holding only omitted sites are counted when the sites are collected.
        return;
    }
    let files = hits
        .iter()
        .map(|hit| hit.path.as_ref())
        .collect::<HashSet<_>>()
        .len();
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
    let CollectedSites {
        sites,
        total,
        files,
        undecided,
    } = collect_priority_sites(store, query, &name, &paths, max_sites)?;
    let mut truncated = sites.len() < total;
    coverage["reference_sites"] = total.into();
    coverage["reference_files"] = files.into();
    if undecided > 0 {
        coverage["reference_sites_undecided"] = undecided.into();
        coverage["reference_name"] = name.name.as_str().into();
    }
    results::record_omitted_hits(&mut coverage, total - sites.len());
    let mut hits = collapse_site_rows(store, sites)?;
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
    if leave_out_unreadable(store, &mut hits, &mut coverage) {
        truncated = true;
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

/// The best `max_sites` sites by tier, owner evidence and path, and the exact size of the full answer.
struct CollectedSites {
    sites: Vec<Site>,
    total: usize,
    files: usize,
    /// Sites outside `total`: nothing shows whether the qualifier owns them.
    undecided: usize,
}

fn collect_priority_sites(
    store: &Store,
    query: &Query,
    name: &QualifiedName,
    paths: &BoundPathFilter,
    max_sites: usize,
) -> Result<CollectedSites> {
    let mut lookup = OccurrenceLookup::new(&store.conn, &name.name)?;
    let mut filter = SiteFilter::new(&store.conn, &query.kind, name.owner_hint());
    let mut hit_rows = HitRowReader::new(store)?;
    let mut owners = SiteOwners::new(store, name);
    let mut undecided = 0usize;
    let mut priority_sites: [Vec<Site>; 8] = std::array::from_fn(|_| Vec::new());
    let mut retained = 0usize;
    let mut total = 0usize;
    let mut files = 0usize;
    for file in lookup.files(&paths.sql_clause("f.path"), &query.language)? {
        let counted = total;
        let Some(sites) = unless_unreadable(store, &file, lookup.sites(&file))? else {
            continue;
        };
        for occurrence in sites {
            if !filter.accepts(&occurrence)? {
                continue;
            }
            let mut by_candidate = false;
            if name.is_qualified() {
                let mut unread = false;
                let owner = owners.judge(&file, &occurrence, || {
                    let source = hit_rows.source(&file.path, &file.revision)?;
                    unread = source.is_empty();
                    Ok(source)
                })?;
                // Without its source, a site that names the owner looks like any other.
                if unread && matches!(owner, SiteOwner::Other | SiteOwner::Unknown) {
                    store.note_unreadable(&file.path, &file.revision, true);
                }
                match owner {
                    SiteOwner::Named => {}
                    SiteOwner::Candidate => by_candidate = true,
                    SiteOwner::Other => continue,
                    SiteOwner::Unknown => {
                        undecided += 1;
                        continue;
                    }
                }
            }
            total += 1;
            let tier = site_tier(
                &occurrence.role,
                &file.path,
                occurrence.in_test_module,
                occurrence.target_kind.as_deref(),
            );
            // Sites that name the owner precede those that only may.
            let priority = tier + 4 * u8::from(by_candidate);
            if retained < max_sites {
                retained += 1;
            } else if let Some(worst) = (usize::from(priority) + 1..priority_sites.len())
                .rev()
                .find(|tier| !priority_sites[*tier].is_empty())
            {
                priority_sites[worst].pop();
            } else {
                continue;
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
            priority_sites[usize::from(priority)].push(Site {
                hit,
                target: occurrence.target,
                candidate_ids: occurrence.candidates,
            });
        }
        files += usize::from(total > counted);
    }
    Ok(CollectedSites {
        sites: priority_sites.into_iter().flatten().collect(),
        total,
        files,
        undecided,
    })
}

/// Definitions the rows of one `refs` answer resolve to, read once each. Rows
/// with the same candidates share one list.
#[derive(Default)]
struct ResolvedDefinitions {
    targets: HashMap<i64, DefinitionTarget>,
    lists: HashMap<Rc<[i64]>, Arc<[DefinitionTarget]>>,
}

impl ResolvedDefinitions {
    fn target(&mut self, store: &Store, id: i64) -> Result<DefinitionTarget> {
        if let Some(known) = self.targets.get(&id) {
            return Ok(known.clone());
        }
        let target = definition_target(store, id)?;
        self.targets.insert(id, target.clone());
        Ok(target)
    }

    fn list(&mut self, store: &Store, ids: Rc<[i64]>) -> Result<Arc<[DefinitionTarget]>> {
        if let Some(known) = self.lists.get(&ids) {
            return Ok(Arc::clone(known));
        }
        let list: Arc<[DefinitionTarget]> = ids
            .iter()
            .map(|id| self.target(store, *id))
            .collect::<Result<_>>()?;
        self.lists.insert(ids, Arc::clone(&list));
        Ok(list)
    }
}

fn collapse_site_rows(store: &Store, sites: Vec<Site>) -> Result<Vec<crate::results::Hit>> {
    let mut hits: Vec<crate::results::Hit> = Vec::with_capacity(sites.len().min(128));
    let mut rows: HashMap<SiteKey, usize> = HashMap::with_capacity(sites.len());
    let mut definitions = ResolvedDefinitions::default();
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
            .map(|id| definitions.target(store, id))
            .transpose()?;
        let mut others = site.candidate_ids;
        if site.target.is_some_and(|target| others.contains(&target)) {
            others = others
                .iter()
                .copied()
                .filter(|id| Some(*id) != site.target)
                .collect();
        }
        let extras = hit.extras_mut();
        extras.resolution = Some(resolution.into());
        extras.target = target;
        extras.candidates = definitions.list(store, others)?;
        rows.insert(key, hits.len());
        hits.push(hit);
    }
    Ok(hits)
}

/// Coverage keys a `refs` result carries; workspace member coverage copies them.
pub const REFERENCE_COVERAGE_KEYS: [&str; 4] = [
    "reference_sites",
    "reference_files",
    "reference_sites_undecided",
    "reference_name",
];

/// `refs T sites in F files` from a `refs` result's coverage: the exact totals,
/// including any sites counted under [`results::OMITTED_HITS_KEY`].
pub fn reference_summary(coverage: &serde_json::Value) -> Option<String> {
    let sites = coverage["reference_sites"].as_u64()?;
    let files = coverage["reference_files"].as_u64().unwrap_or(0);
    let plural = |count: u64| if count == 1 { "" } else { "s" };
    let mut summary = format!(
        "refs {sites} site{} in {files} file{}",
        plural(sites),
        plural(files)
    );
    if let (Some(undecided), Some(name)) = (
        coverage["reference_sites_undecided"].as_u64(),
        coverage["reference_name"].as_str(),
    ) {
        summary.push_str(&format!(
            ", {undecided} unresolved `{name}` site{} left out: `refs {name}`",
            plural(undecided)
        ));
    }
    Some(summary)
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
    /// By path and position, and shared by sites with equal lists.
    candidate_ids: Rc<[i64]>,
}

/// 0 declaration, 1 other code, 2 import, 3 any test site (tests go last
/// whatever their role). A `use` binding's declaration counts as an import.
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

#[cfg(test)]
mod tests;
