//! Reads occurrences: a name's posting list picks the files, and each file's
//! facts give its rows. Resolver results replace what a file's own facts say,
//! and unresolved names get their global candidates here
//! ([occurrence reads](../../docs/index-layout-contract.md#occurrence-reads)).
mod extracted_sites;

use super::facts::MAX_CANDIDATES;
use super::facts_reader::{FactsKey, FactsReader};
use super::interning::known_name;
use crate::index_error::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

pub(crate) use extracted_sites::{OccurrenceSite, OccurrenceSpan};
use extracted_sites::{extracted_sites, is_cut};

/// Ends the provenance of a site whose candidates come from the whole index.
pub(crate) const GLOBAL_CANDIDATES: &str = ";global_name_candidates";

/// One file that has occurrences of the looked-up name.
#[derive(Debug)]
pub(crate) struct NamedFile {
    pub(crate) id: i64,
    pub(crate) path: Box<str>,
    pub(crate) revision: Box<str>,
    pub(crate) language: Box<str>,
    facts_id: Option<i64>,
}

const _: () = assert!(size_of::<NamedFile>() <= 72);

impl NamedFile {
    fn facts_key(&self) -> FactsKey<'_> {
        FactsKey {
            path: &self.path,
            revision: &self.revision,
            facts_id: self.facts_id,
        }
    }
}

/// What a resolver stored for one occurrence.
struct Resolution {
    target: Option<i64>,
    candidates: Rc<[i64]>,
    provenance: Box<str>,
}

/// Definitions of the looked-up name that one language may refer to.
#[derive(Clone)]
struct GlobalCandidates {
    ids: Rc<[i64]>,
    /// More definitions exist than were kept.
    cut: bool,
}

/// Looks one name up across the index.
pub(crate) struct OccurrenceLookup<'conn> {
    conn: &'conn Connection,
    name: &'conn str,
    /// `None` when no row uses the name, so no file has it.
    name_id: Option<i64>,
    facts: FactsReader<'conn>,
    /// Global candidates by the language that asks.
    global: HashMap<Box<str>, GlobalCandidates>,
    none: Rc<[i64]>,
}

impl<'conn> OccurrenceLookup<'conn> {
    pub(crate) fn new(conn: &'conn Connection, name: &'conn str) -> Result<Self> {
        Ok(Self {
            conn,
            name,
            name_id: known_name(conn, name)?,
            facts: FactsReader::new(conn)?,
            global: HashMap::new(),
            none: Rc::from([]),
        })
    }

    /// The files with occurrences of the name, by path. `path_clause` is a
    /// bound path filter on `f.path`; an empty `language` accepts every one.
    pub(crate) fn files(&self, path_clause: &str, language: &str) -> Result<Vec<NamedFile>> {
        let Some(name_id) = self.name_id else {
            return Ok(Vec::new());
        };
        let mut statement = self.conn.prepare(&format!(
            "SELECT f.id,f.path,f.revision,f.language,f.facts_id FROM files f
             WHERE f.id IN (SELECT file_id FROM name_files WHERE name_id=?1
                            UNION ALL SELECT file_id FROM synthetic_occurrences WHERE name_id=?1)
               AND f.revision IS NOT NULL{path_clause}
               AND (?2='' OR f.language=?2)
             ORDER BY f.path"
        ))?;
        let files = statement.query_map(params![name_id, language], |row| {
            Ok(NamedFile {
                id: row.get(0)?,
                path: row.get(1)?,
                revision: row.get(2)?,
                language: row.get(3)?,
                facts_id: row.get(4)?,
            })
        })?;
        Ok(files.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether `file` also has an occurrence of `name`.
    pub(crate) fn file_has(&self, file: &NamedFile, name: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM name_files
                 WHERE name_id=(SELECT id FROM names WHERE name=?1) AND file_id=?2)",
            )?
            .query_row(params![name, file.id], |row| row.get(0))?)
    }

    /// The role and span of each occurrence in `file`, in source order.
    pub(crate) fn spans(&mut self, file: &NamedFile) -> Result<Vec<OccurrenceSpan>> {
        let name = self.name;
        let mut spans = self.facts.visit(&file.facts_key(), |view| {
            let found = view.occurrences_named(name)?;
            let mut spans = Vec::with_capacity(found.rows.len());
            for row in &found.rows {
                spans.push(OccurrenceSpan {
                    role: Cow::Borrowed(view.role(row)?.as_str()),
                    start: row.start,
                    end: row.end,
                    ordinal: row.ordinal,
                });
            }
            Ok(spans)
        })?;
        let synthetic = self.synthetic(file)?.into_iter();
        spans.extend(synthetic.map(|site| OccurrenceSpan {
            role: site.role,
            start: site.start,
            end: site.end,
            ordinal: site.ordinal,
        }));
        spans.sort_unstable_by_key(|span| (span.start, span.ordinal));
        Ok(spans)
    }

    /// Every occurrence in `file` with its resolution, in source order.
    pub(crate) fn sites(&mut self, file: &NamedFile) -> Result<Vec<OccurrenceSite>> {
        let (name, none) = (self.name, &self.none);
        let mut sites = self.facts.visit(&file.facts_key(), |view| {
            extracted_sites(view, file.id, name, none)
        })?;
        sites.extend(self.synthetic(file)?);
        self.apply_resolutions(file, &mut sites)?;
        for site in &mut sites {
            if takes_global_candidates(&file.language, site) {
                let global = self.global_candidates(&file.language)?;
                site.candidates = global.ids;
                site.candidates_cut = global.cut;
                site.provenance = format!("{}{GLOBAL_CANDIDATES}", site.provenance).into();
            }
        }
        sites.sort_unstable_by_key(|site| (site.start, site.ordinal));
        Ok(sites)
    }

    /// Occurrences a resolver added; only XenForo metadata, which is text, has any.
    fn synthetic(&self, file: &NamedFile) -> Result<Vec<OccurrenceSite>> {
        if file.language.as_ref() != "text" {
            return Ok(Vec::new());
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT ordinal,start,start+length,role FROM synthetic_occurrences
             WHERE file_id=?1 AND name_id=?2",
        )?;
        let sites = statement.query_map(params![file.id, self.name_id], |row| {
            Ok(OccurrenceSite {
                candidates: Rc::clone(&self.none),
                role: Cow::Owned(row.get(3)?),
                provenance: Box::default(),
                candidates_cut: false,
                target_kind: None,
                target: None,
                start: row.get(1)?,
                end: row.get(2)?,
                ordinal: row.get(0)?,
                in_test_module: false,
            })
        })?;
        Ok(sites.collect::<rusqlite::Result<_>>()?)
    }

    fn apply_resolutions(&self, file: &NamedFile, sites: &mut [OccurrenceSite]) -> Result<()> {
        let resolvable = matches!(file.language.as_ref(), "php" | "text")
            || sites
                .iter()
                .any(|site| matches!(site.role.as_ref(), "require" | "import_path" | "include"));
        let first = sites.iter().map(|site| site.ordinal).min();
        let last = sites.iter().map(|site| site.ordinal).max();
        let (true, Some(first), Some(last)) = (resolvable, first, last) else {
            return Ok(());
        };
        let mut resolutions = self.resolutions(file.id, first, last)?;
        for site in sites {
            let Some(resolution) = resolutions.remove(&site.ordinal) else {
                continue;
            };
            site.target = resolution.target;
            site.candidates = resolution.candidates;
            site.candidates_cut = is_cut(&resolution.provenance);
            site.provenance = resolution.provenance;
            site.target_kind = match site.target {
                Some(target) => definition_kind(self.conn, target)?,
                None => None,
            };
        }
        Ok(())
    }

    fn resolutions(&self, file_id: i64, first: u32, last: u32) -> Result<HashMap<u32, Resolution>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT r.ordinal,r.target,r.candidates,p.value FROM occurrence_resolutions r
             JOIN provenances p ON p.id=r.provenance_id
             WHERE r.file_id=?1 AND r.ordinal BETWEEN ?2 AND ?3",
        )?;
        let mut rows = statement.query(params![file_id, first, last])?;
        let mut resolutions = HashMap::new();
        while let Some(row) = rows.next()? {
            let candidates: Vec<i64> = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            let resolution = Resolution {
                target: row.get(1)?,
                candidates: candidates.into(),
                provenance: row.get(3)?,
            };
            resolutions.insert(row.get(0)?, resolution);
        }
        Ok(resolutions)
    }

    /// Definitions of the name that a file in `language` may refer to. The
    /// order, and so which ones are kept, depends only on file contents.
    fn global_candidates(&mut self, language: &str) -> Result<GlobalCandidates> {
        if let Some(known) = self.global.get(language) {
            return Ok(known.clone());
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT d.id FROM definition_rows d JOIN files f ON f.id=d.id>>17
             WHERE d.name_id=?1
               AND (f.language=?2 OR (f.language IN ('typescript','javascript')
                                      AND ?2 IN ('typescript','javascript')))
             ORDER BY f.path,d.start,d.length,d.id LIMIT ?3",
        )?;
        let limit = i64::try_from(MAX_CANDIDATES + 1)?;
        let mut ids = statement
            .query_map(params![self.name_id, language, limit], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        let cut = ids.len() > MAX_CANDIDATES;
        ids.truncate(MAX_CANDIDATES);
        let found = GlobalCandidates {
            ids: ids.into(),
            cut,
        };
        self.global.insert(language.into(), found.clone());
        Ok(found)
    }
}

/// Unresolved calls, reads, and types take global candidates, except in PHP,
/// whose resolvers know its namespaces.
fn takes_global_candidates(language: &str, site: &OccurrenceSite) -> bool {
    site.target.is_none()
        && site.candidates.is_empty()
        && language != "php"
        && matches!(site.role.as_ref(), "call" | "read" | "type")
}

fn definition_kind(conn: &Connection, id: i64) -> Result<Option<Box<str>>> {
    Ok(conn
        .prepare_cached("SELECT kind FROM definitions WHERE id=?1")?
        .query_row([id], |row| row.get(0))
        .optional()?)
}
