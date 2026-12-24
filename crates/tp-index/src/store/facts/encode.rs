//! Writes the facts encoding. Equal extractions encode to equal bytes.
use super::wire::{put, put_delta};
use super::{
    CHECKSUM_BYTES, DYNAMIC_PROVENANCE, FLAG_BITS, FORMAT, HAS_CANDIDATES, HAS_LENGTH, HAS_TARGET,
    HEADER_BYTES, MAX_CANDIDATES, checksum,
};
use std::collections::{BTreeMap, BTreeSet};
use tp_extract::{Definition, Extraction, Occurrence, Provenance, Relationship};

/// Encodes `extraction`. References to missing definitions and candidates past
/// [`MAX_CANDIDATES`] are dropped, so a decoded blob never holds them.
pub(crate) fn encode_extraction(extraction: &Extraction) -> Vec<u8> {
    let strings = StringIndex::collect(extraction);
    let sections = [
        strings.encode(),
        encode_definitions(&extraction.definitions, &strings),
        encode_occurrences(extraction, &strings),
        encode_relationships(extraction, &strings),
    ];
    let payload: usize = sections.iter().map(Vec::len).sum();
    let mut blob = Vec::with_capacity(HEADER_BYTES + 24 + payload);
    blob.push(FORMAT);
    blob.extend_from_slice(&[0; CHECKSUM_BYTES]);
    blob.push(extraction.language.code());
    blob.push(extraction.status.code());
    for section in &sections {
        put(&mut blob, section.len() as u64);
    }
    for section in &sections {
        blob.extend_from_slice(section);
    }
    let sum = checksum(&blob[HEADER_BYTES..]);
    blob[1..HEADER_BYTES].copy_from_slice(&sum);
    blob
}

/// Every name, container, and dynamic provenance, sorted, by position.
struct StringIndex<'a>(BTreeMap<&'a str, u64>);

impl<'a> StringIndex<'a> {
    fn collect(extraction: &'a Extraction) -> Self {
        let mut strings = BTreeSet::new();
        for definition in &extraction.definitions {
            strings.insert(definition.name.as_ref());
            strings.extend(definition.container.as_deref());
        }
        for occurrence in &extraction.occurrences {
            strings.insert(occurrence.name.as_ref());
            strings.extend(dynamic_payload(&occurrence.provenance));
        }
        for relationship in &extraction.relationships {
            strings.extend(dynamic_payload(&relationship.provenance));
        }
        Self(strings.into_iter().zip(0..).collect())
    }

    /// The position of a collected string.
    fn position(&self, value: &str) -> u64 {
        self.0.get(value).copied().unwrap_or_default()
    }

    fn encode(&self) -> Vec<u8> {
        let bytes: usize = self.0.keys().map(|value| value.len() + 1).sum();
        let mut output = Vec::with_capacity(bytes + 4);
        put(&mut output, self.0.len() as u64);
        for value in self.0.keys() {
            put(&mut output, value.len() as u64);
            output.extend_from_slice(value.as_bytes());
        }
        output
    }

    fn put_provenance(&self, output: &mut Vec<u8>, provenance: &Provenance) {
        match provenance.static_code() {
            Some(code) => output.push(code),
            None => {
                output.push(DYNAMIC_PROVENANCE);
                put(output, self.position(provenance.as_str()));
            }
        }
    }
}

fn dynamic_payload(provenance: &Provenance) -> Option<&str> {
    match provenance {
        Provenance::Dynamic(_) => Some(provenance.as_str()),
        _ => None,
    }
}

fn encode_definitions(definitions: &[Definition], strings: &StringIndex<'_>) -> Vec<u8> {
    let mut output = Vec::with_capacity(definitions.len() * 8 + 4);
    put(&mut output, definitions.len() as u64);
    let mut start = 0;
    for definition in definitions {
        put(&mut output, strings.position(&definition.name));
        output.push(definition.kind.code());
        put_delta(&mut output, &mut start, definition.start);
        put_delta(&mut output, &mut { definition.start }, definition.end);
        let container = definition.container.as_deref();
        put(
            &mut output,
            container.map_or(0, |value| strings.position(value) + 1),
        );
    }
    output
}

/// One occurrence within its name's group.
struct GroupedOccurrence<'a> {
    occurrence: &'a Occurrence,
    /// Position of its (role, provenance) pair.
    tag: u64,
    ordinal: u32,
}

/// Distinct (role, provenance) pairs, then occurrences grouped by name in
/// string order. Each group carries its length so readers can skip it.
fn encode_occurrences(extraction: &Extraction, strings: &StringIndex<'_>) -> Vec<u8> {
    let occurrences = &extraction.occurrences;
    let mut tags = Vec::with_capacity(16);
    let mut groups: BTreeMap<&str, Vec<GroupedOccurrence<'_>>> = BTreeMap::new();
    for (ordinal, occurrence) in (0_u32..).zip(occurrences) {
        let tag = (occurrence.role, &occurrence.provenance);
        let position = tags.iter().position(|known| *known == tag);
        let position = position.unwrap_or_else(|| {
            tags.push(tag);
            tags.len() - 1
        });
        let group = groups.entry(&occurrence.name).or_default();
        group.push(GroupedOccurrence {
            occurrence,
            tag: position as u64,
            ordinal,
        });
    }
    let mut output = Vec::with_capacity(occurrences.len() * 6 + 32);
    put(&mut output, tags.len() as u64);
    for (role, provenance) in &tags {
        output.push(role.code());
        strings.put_provenance(&mut output, provenance);
    }
    put(&mut output, occurrences.len() as u64);
    put(&mut output, groups.len() as u64);
    let mut body = Vec::with_capacity(256);
    for (name, group) in groups {
        body.clear();
        encode_group(&mut body, name, &group, extraction.definitions.len());
        put(&mut output, strings.position(name));
        put(&mut output, body.len() as u64);
        output.extend_from_slice(&body);
    }
    output
}

fn encode_group(
    output: &mut Vec<u8>,
    name: &str,
    group: &[GroupedOccurrence<'_>],
    definitions: usize,
) {
    let (mut start, mut ordinal, mut target) = (0, 0, 0);
    let mut previous: Vec<u32> = Vec::new();
    for grouped in group {
        let occurrence = grouped.occurrence;
        let resolved = occurrence
            .target
            .map(tp_extract::DefIndex::as_u32)
            .filter(|index| (*index as usize) < definitions);
        let candidates: Vec<u32> = occurrence
            .candidates
            .iter()
            .copied()
            .filter(|index| (*index as usize) < definitions)
            .take(MAX_CANDIDATES)
            .collect();
        let named_length =
            occurrence.end.checked_sub(occurrence.start) == u32::try_from(name.len()).ok();
        let mut flags = grouped.tag << FLAG_BITS;
        flags |= if resolved.is_some() { HAS_TARGET } else { 0 };
        flags |= if candidates.is_empty() {
            0
        } else {
            HAS_CANDIDATES
        };
        flags |= if named_length { 0 } else { HAS_LENGTH };
        put(output, flags);
        put_delta(output, &mut start, occurrence.start);
        put_delta(output, &mut ordinal, grouped.ordinal);
        if !named_length {
            put_delta(output, &mut { occurrence.start }, occurrence.end);
        }
        if let Some(resolved) = resolved {
            put_delta(output, &mut target, resolved);
        }
        if candidates.is_empty() {
            continue;
        }
        // Zero repeats the group's previous list, which is the common case.
        if candidates == previous {
            put(output, 0);
            continue;
        }
        put(output, candidates.len() as u64);
        let mut last = 0;
        for &candidate in &candidates {
            put_delta(output, &mut last, candidate);
        }
        previous = candidates;
    }
}

fn encode_relationships(extraction: &Extraction, strings: &StringIndex<'_>) -> Vec<u8> {
    let definitions = extraction.definitions.len();
    let kept: Vec<&Relationship> = extraction
        .relationships
        .iter()
        .filter(|relationship| relationship.source_usize() < definitions)
        .collect();
    let mut output = Vec::with_capacity(kept.len() * 7 + 4);
    put(&mut output, kept.len() as u64);
    let (mut source, mut start) = (0, 0);
    for relationship in kept {
        output.push(relationship.kind.code());
        strings.put_provenance(&mut output, &relationship.provenance);
        put_delta(&mut output, &mut source, relationship.source);
        put_delta(&mut output, &mut start, relationship.evidence_start);
        put_delta(
            &mut output,
            &mut { relationship.evidence_start },
            relationship.evidence_end,
        );
        let target = relationship
            .target
            .map(tp_extract::DefIndex::as_u32)
            .filter(|index| (*index as usize) < definitions);
        put(&mut output, target.map_or(0, |index| u64::from(index) + 1));
    }
    output
}
