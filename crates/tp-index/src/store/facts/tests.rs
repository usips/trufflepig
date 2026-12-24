use super::*;
use tp_extract::{DefIndex, Occurrence, Provenance, extract};

fn samples() -> Vec<Extraction> {
    let sources: [(&str, &str); 6] = [
        (
            "lib.rs",
            "mod tests { fn a() { beta(); } }\nstruct S { x: u8 }\nimpl S { fn beta(&self) -> u8 { self.x } }\nfn beta() {}\n",
        ),
        (
            "a.ts",
            "import { b } from './b';\nexport function run() { return b(run); }\n",
        ),
        (
            "m.luau",
            "local x = require('./y')\nreturn function(a) return x(a) end\n",
        ),
        (
            "P.php",
            "<?php\nnamespace A\\B;\nuse C\\D;\nclass P extends D { function f() { parent::f(); return new D(); } }\n",
        ),
        ("notes.md", "plain text"),
        ("empty.rs", ""),
    ];
    sources
        .iter()
        .map(|(path, source)| extract(path, source.as_bytes()))
        .collect()
}

fn json(extraction: &Extraction) -> serde_json::Value {
    serde_json::to_value(extraction).unwrap()
}

/// Reads everything a query can read; only the absence of a panic matters.
fn read_all(view: &FactsView<'_>) -> Result<(), FactsError> {
    let strings = view.strings()?;
    for name in &strings {
        let found = view.occurrences_named(name)?;
        for row in &found.rows {
            view.role(row)?;
            view.provenance(row)?;
            found.candidates(row);
        }
    }
    view.occurrence_names()?;
    for row in view.relationships()? {
        view.relationship_provenance(&row)?;
    }
    view.to_extraction().map(drop)
}

/// Replaces the checksum, so structural checks are reached.
fn reseal(blob: &mut [u8]) {
    if blob.len() >= HEADER_BYTES {
        let sum = checksum(&blob[HEADER_BYTES..]);
        blob[1..HEADER_BYTES].copy_from_slice(&sum);
    }
}

#[test]
fn every_language_round_trips() {
    for extraction in samples() {
        let blob = encode_extraction(&extraction);
        assert_eq!(json(&decode_extraction(&blob).unwrap()), json(&extraction));
        assert_eq!(blob, encode_extraction(&extraction));
    }
}

#[test]
fn a_name_lookup_returns_exactly_that_names_occurrences() {
    for extraction in samples() {
        let blob = encode_extraction(&extraction);
        let view = FactsView::parse(&blob).unwrap();
        for wanted in &extraction.occurrences {
            let expected: Vec<_> = (0_u32..)
                .zip(&extraction.occurrences)
                .filter(|(_, occurrence)| occurrence.name == wanted.name)
                .map(|(ordinal, occurrence)| {
                    (
                        ordinal,
                        occurrence.start,
                        occurrence.end,
                        occurrence.role,
                        occurrence.provenance.clone(),
                        occurrence.target,
                        occurrence.candidates.to_vec(),
                    )
                })
                .collect();
            let found = view.occurrences_named(&wanted.name).unwrap();
            let actual: Vec<_> = found
                .rows
                .iter()
                .map(|row| {
                    (
                        row.ordinal,
                        row.start,
                        row.end,
                        view.role(row).unwrap(),
                        view.provenance(row).unwrap(),
                        row.target,
                        found.candidates(row).to_vec(),
                    )
                })
                .collect();
            assert_eq!(actual, expected);
        }
        assert!(
            view.occurrences_named("absent_name")
                .unwrap()
                .rows
                .is_empty()
        );
    }
}

#[test]
fn references_to_missing_definitions_are_not_stored() {
    let mut extraction = extract("lib.rs", b"fn a() { b(); }\n");
    let occurrence = Occurrence {
        name: "b".into(),
        candidates: (0..100).map(|index| index % 2).collect(),
        provenance: Provenance::from("custom;payload"),
        target: DefIndex::from_usize(500),
        start: 9,
        end: 90,
        role: tp_extract::OccurrenceRole::Call,
    };
    extraction.occurrences = vec![occurrence];
    let decoded = decode_extraction(&encode_extraction(&extraction)).unwrap();
    let [stored] = decoded.occurrences.as_slice() else {
        panic!("one occurrence expected");
    };
    assert_eq!(stored.target, None);
    assert!(stored.candidates.iter().all(|index| *index == 0));
    assert_eq!(stored.provenance.as_str(), "custom;payload");
    assert_eq!((stored.start, stored.end), (9, 90));
}

#[test]
fn every_truncation_and_bit_flip_is_an_error() {
    for extraction in samples() {
        let blob = encode_extraction(&extraction);
        for length in 0..blob.len() {
            assert!(
                FactsView::parse(&blob[..length]).is_err(),
                "length {length}"
            );
        }
        for position in 0..blob.len() {
            for bit in 0..8 {
                let mut damaged = blob.clone();
                damaged[position] ^= 1 << bit;
                assert!(FactsView::parse(&damaged).is_err(), "byte {position}");
            }
        }
        let mut extended = blob.clone();
        extended.push(0);
        assert!(FactsView::parse(&extended).is_err());
    }
}

/// A valid checksum over damaged structure must still never panic or read out
/// of bounds; it may decode to other facts, since the checksum vouches for it.
#[test]
fn resealed_damage_never_panics() {
    for extraction in samples() {
        let blob = encode_extraction(&extraction);
        for length in HEADER_BYTES..blob.len() {
            let mut damaged = blob[..length].to_vec();
            reseal(&mut damaged);
            assert!(FactsView::parse(&damaged).is_err(), "length {length}");
        }
        for position in HEADER_BYTES..blob.len() {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut damaged = blob.clone();
                damaged[position] = value;
                reseal(&mut damaged);
                let _ = FactsView::parse(&damaged).and_then(|view| read_all(&view));
            }
        }
    }
}

#[test]
fn foreign_encodings_name_their_reason() {
    assert_eq!(FactsView::parse(b"").err(), Some(FactsError::Truncated));
    assert_eq!(
        FactsView::parse(b"{}").err(),
        Some(FactsError::Format(b'{'))
    );
    assert_eq!(
        FactsView::parse(&[FORMAT]).err(),
        Some(FactsError::Truncated)
    );
}
