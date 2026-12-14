//! Positional and unique-content matching passes for declaration correspondence.

use super::correspondence::{DeclarationRelation, MatchFact, position};
use std::{collections::HashMap, hash::Hash};
use tp_runtime::line_diff::SourceDiff;

pub(super) fn match_mapped_positions<K: Copy + Eq + Hash, C: ?Sized + Eq + Hash>(
    before: &[MatchFact<'_, K, C>],
    after: &[MatchFact<'_, K, C>],
    before_offsets: &[usize],
    after_offsets: &[usize],
    diff: &SourceDiff,
    matches: &mut [Option<(usize, DeclarationRelation)>],
    used_after: &mut [bool],
) {
    // Exact mapped positions disambiguate repeated names without collapsing occurrences.
    let mut before_positions = HashMap::with_capacity(before.len());
    for fact in before {
        *before_positions
            .entry((fact.key, position(before_offsets, fact.start)))
            .or_insert(0usize) += 1;
    }
    let mut after_positions = HashMap::with_capacity(after.len());
    for (index, definition) in after.iter().enumerate() {
        after_positions
            .entry((definition.key, position(after_offsets, definition.start)))
            .or_insert_with(Vec::new)
            .push(index);
    }
    for (index, definition) in before.iter().enumerate() {
        let (line, column) = position(before_offsets, definition.start);
        if before_positions.get(&(definition.key, (line, column))) != Some(&1) {
            continue;
        }
        let Some(mapped) = diff.map_before_line(line) else {
            continue;
        };
        let Some(candidates) = after_positions.get(&(definition.key, (mapped, column))) else {
            continue;
        };
        if let [candidate] = candidates.as_slice()
            && !used_after[*candidate]
        {
            let equal = definition
                .content
                .zip(after[*candidate].content)
                .is_some_and(|(left, right)| left == right);
            matches[index] = Some((
                *candidate,
                if equal {
                    DeclarationRelation::Unchanged
                } else {
                    DeclarationRelation::Modified
                },
            ));
            used_after[*candidate] = true;
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal multi-pass matcher sharing borrowed index tables and match buffers"
)]
pub(super) fn match_group_edits_and_moves<K: Copy + Eq + Hash, C: ?Sized + Eq + Hash>(
    before: &[MatchFact<'_, K, C>],
    after: &[MatchFact<'_, K, C>],
    before_groups: &HashMap<K, Vec<usize>>,
    after_groups: &HashMap<K, Vec<usize>>,
    before_offsets: &[usize],
    after_offsets: &[usize],
    diff: &SourceDiff,
    matches: &mut [Option<(usize, DeclarationRelation)>],
    used_after: &mut [bool],
) {
    for (declaration_key, before_indexes) in before_groups {
        let Some(after_indexes) = after_groups.get(declaration_key) else {
            continue;
        };
        if let ([left], [right]) = (before_indexes.as_slice(), after_indexes.as_slice())
            && matches[*left].is_none()
            && !used_after[*right]
        {
            let before_line = position(before_offsets, before[*left].start).0;
            let after_line = position(after_offsets, after[*right].start).0;
            if diff.shares_change(before_line, after_line) {
                matches[*left] = Some((*right, DeclarationRelation::Modified));
                used_after[*right] = true;
            }
        }
        // A move requires exact content unique on both sides, even among matched rows.
        let mut before_content = HashMap::with_capacity(before_indexes.len());
        let mut after_content = HashMap::with_capacity(after_indexes.len());
        for &index in before_indexes {
            if let Some(bytes) = before[index].content {
                before_content
                    .entry(bytes)
                    .or_insert_with(Vec::new)
                    .push(index);
            }
        }
        for &index in after_indexes {
            if let Some(bytes) = after[index].content {
                after_content
                    .entry(bytes)
                    .or_insert_with(Vec::new)
                    .push(index);
            }
        }
        for (bytes, lefts) in before_content {
            let Some(rights) = after_content.get(bytes) else {
                continue;
            };
            if let ([left], [right]) = (lefts.as_slice(), rights.as_slice())
                && matches[*left].is_none()
                && !used_after[*right]
            {
                matches[*left] = Some((*right, DeclarationRelation::Moved));
                used_after[*right] = true;
            }
        }
    }
}
