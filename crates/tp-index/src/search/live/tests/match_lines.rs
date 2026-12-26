use super::{complete, fixture};
use crate::source;
use std::{fs, time::Instant};

#[test]
fn live_spans_agree_with_source_for_multiline_and_empty_matches() {
    let (root, _cache, store) = fixture(&[
        ("src/current.txt", b"old\n"),
        ("src/excluded.txt", b"a\nb\n"),
        ("other/current.txt", b"a\nb\n"),
    ]);
    let bytes = b"\xfea a\r\nb \xffa a\nb\n\na\xff\nb\n";
    fs::write(root.path().join("src/current.txt"), bytes).unwrap();
    for pattern in [
        r"a",
        r"a\r?\nb",
        r"a\r?\n",
        r"^",
        r"$",
        r"\b",
        r"a|a?",
        r"(?-u:\xFF)",
    ] {
        let query = format!("re:{pattern} file:src/*.txt -file:src/excluded.txt");
        let found = complete(&store, &query);
        assert!(!found.truncated);
        assert_eq!(found.coverage["live_checked_files"], 1);
        let mut expected = super::super::compile(pattern)
            .unwrap()
            .find_iter(bytes)
            .map(|matched| {
                let lines = source::line_span(bytes, matched.start(), matched.end());
                (matched.range(), lines)
            })
            .collect::<Vec<_>>();
        expected.dedup_by_key(|(_, (start, _))| *start);
        assert_eq!(found.hits.len(), expected.len(), "{pattern}");
        for (hit, (range, lines)) in found.hits.iter().zip(expected) {
            assert_eq!(&*hit.path, "src/current.txt");
            assert_eq!(hit.start_usize()..hit.end_usize(), range, "{pattern}");
            assert_eq!(
                (hit.start_line_usize(), hit.end_line_usize()),
                lines,
                "{pattern}"
            );
        }
    }
}

#[test]
fn a_rejected_match_does_not_hide_a_later_definition_on_the_same_line() {
    let (_root, _cache, store) = fixture(&[(
        "lib.rs",
        b"struct Needle; fn Needle() {}\nfn Other() { Needle(); }\n",
    )]);
    let found = complete(&store, "re:Needle kind:function");
    assert_eq!(found.lines(), ["lib.rs:1", "lib.rs:2"]);
    assert_eq!(found.hits[0].container(), Some("Needle"));
    assert_eq!(found.hits[1].container(), Some("Other"));
}

/// Compare the same current-byte scans in two builds with --ignored --nocapture.
#[test]
#[ignore = "manual live regex latency and result parity probe"]
fn live_regex_latency_probe() {
    let (root, _cache, store) = fixture(&[("src/current.txt", b"stale\n")]);
    let line = "needle needle needle needle\n";
    fs::write(root.path().join("src/current.txt"), line.repeat(2_000)).unwrap();
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    for index in 0..1_024 {
        fs::write(other.join(format!("file{index}.txt")), "unrelated\n").unwrap();
    }
    for (query, checked, count) in [
        ("re:needle file:src/", 1, 2_000),
        ("re:needle", 1_025, 2_000),
        ("re:unmatched", 1_025, 0),
    ] {
        let mut elapsed = Vec::with_capacity(7);
        for trial in 0..=7 {
            let start = Instant::now();
            let found = complete(&store, query);
            if trial > 0 {
                elapsed.push(start.elapsed());
            }
            assert_eq!(found.coverage["live_checked_files"], checked);
            assert_eq!(found.coverage["live_read_failures"], 0);
            assert_eq!(found.coverage["live_walk_failures"], 0);
            assert!(!found.truncated);
            assert_eq!(found.hits.len(), count);
            for (index, hit) in found.hits.iter().enumerate() {
                assert_eq!(&*hit.path, "src/current.txt");
                assert_eq!(hit.start_line_usize(), index + 1);
                assert_eq!(hit.end_line_usize(), index + 1);
                assert_eq!(hit.start_usize(), index * line.len());
                assert_eq!(hit.end_usize(), index * line.len() + "needle".len());
            }
        }
        elapsed.sort_unstable();
        eprintln!(
            "{query}: {count} hits, median {:?}, all {elapsed:?}",
            elapsed[3]
        );
    }
}
