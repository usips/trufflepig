//! One name's occurrences as its file's own facts resolve them.
use crate::index_error::Result;
use crate::store::definition_id::definition_id;
use crate::store::facts::{FactDefinition, FactOccurrence, FactOccurrences, FactsView};
use std::borrow::Cow;
use std::rc::Rc;
use tp_extract::DefinitionKind;

/// One occurrence with its resolution. Equal candidate lists are shared.
#[derive(Clone, Debug)]
pub(crate) struct OccurrenceSite {
    pub(crate) candidates: Rc<[i64]>,
    pub(crate) role: Cow<'static, str>,
    pub(crate) provenance: Box<str>,
    pub(crate) target_kind: Option<Box<str>>,
    pub(crate) target: Option<i64>,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(super) ordinal: u32,
    /// The list was cut at its limit, so an absent definition proves nothing.
    pub(crate) candidates_cut: bool,
    /// Inside a module named `test` or `tests`.
    pub(crate) in_test_module: bool,
}

const _: () = assert!(size_of::<OccurrenceSite>() <= 104);

/// The role and span of one occurrence.
#[derive(Debug)]
pub(crate) struct OccurrenceSpan {
    pub(crate) role: Cow<'static, str>,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(super) ordinal: u32,
}

const _: () = assert!(size_of::<OccurrenceSpan>() <= 40);

/// The candidate list of the previous row, which most rows repeat.
struct SharedCandidates {
    positions: Vec<u32>,
    ids: Rc<[i64]>,
}

pub(super) fn extracted_sites(
    view: &FactsView<'_>,
    file_id: i64,
    name: &str,
    none: &Rc<[i64]>,
) -> Result<Vec<OccurrenceSite>> {
    let found = view.occurrences_named(name)?;
    let definitions = view.definitions()?;
    let test_names = [view.find("test")?, view.find("tests")?];
    let tests: Vec<&FactDefinition> = definitions
        .iter()
        .filter(|definition| {
            definition.kind == DefinitionKind::Module && test_names.contains(&Some(definition.name))
        })
        .collect();
    let mut sites = Vec::with_capacity(found.rows.len());
    let mut shared = SharedCandidates {
        positions: Vec::new(),
        ids: Rc::clone(none),
    };
    for row in &found.rows {
        let target = row
            .target
            .and_then(|index| definitions.get(index.index()).map(|found| (index, found)));
        let provenance = view.provenance(row)?;
        sites.push(OccurrenceSite {
            candidates_cut: is_cut(&provenance),
            candidates: shared_candidates(&found, row, file_id, &mut shared),
            role: Cow::Borrowed(view.role(row)?.as_str()),
            provenance: provenance.as_str().into(),
            target_kind: target.map(|(_, definition)| definition.kind.as_str().into()),
            target: target.map(|(index, _)| definition_id(file_id, index.as_u32())),
            start: row.start,
            end: row.end,
            ordinal: row.ordinal,
            in_test_module: tests
                .iter()
                .any(|test| test.start <= row.start && row.end <= test.end),
        });
    }
    Ok(sites)
}

/// Extractors and resolvers record a cut list in its provenance.
pub(super) fn is_cut(provenance: &str) -> bool {
    provenance.contains("truncated")
}

/// The row's candidates as definition ids, reusing the previous row's list.
fn shared_candidates(
    found: &FactOccurrences,
    row: &FactOccurrence,
    file_id: i64,
    shared: &mut SharedCandidates,
) -> Rc<[i64]> {
    let own = found.candidates(row);
    if own != shared.positions {
        let ids = own.iter().map(|&index| definition_id(file_id, index));
        *shared = SharedCandidates {
            positions: own.to_vec(),
            ids: ids.collect(),
        };
    }
    Rc::clone(&shared.ids)
}
