//! PHP `refs A::b`: every use of `b` is listed, omitted, undecided, or shown to be another class's.
use super::super::{reference_query, references, references_with_limit, site_owner::on_php_value};
use crate::{
    results::{MAX_HITS, omitted_hits},
    search::tests::fixture,
    store::{MAX_CANDIDATES, Store},
};

/// Site counts of one `refs` answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tally {
    owned: u64,
    undecided: u64,
}

fn tally(store: &Store, name: &str) -> Tally {
    let query = reference_query(name).unwrap();
    let [full, capped] = [MAX_HITS, 1].map(|limit| {
        let set = references_with_limit(store, &query, limit).unwrap();
        let listed: u64 = set
            .hits
            .iter()
            .map(|hit| hit.repeats_usize().unwrap_or(1) as u64)
            .sum();
        let owned = set.coverage["reference_sites"].as_u64().unwrap();
        assert_eq!(
            listed + omitted_hits(&set.coverage),
            owned,
            "{name}, limit {limit}"
        );
        let undecided = &set.coverage["reference_sites_undecided"];
        Tally {
            owned,
            undecided: undecided.as_u64().unwrap_or(0),
        }
    });
    assert_eq!(full, capped, "{name}: a limit changes no count");
    full
}

/// Checks `refs OWNER::METHOD`, where `elsewhere` uses of METHOD are shown to be
/// another class's, against all uses of METHOD.
fn assert_tally(store: &Store, owner: &str, method: &str, expected: Tally, elsewhere: u64) {
    let every = tally(store, method);
    assert_eq!(every.undecided, 0);
    let name = format!("{owner}::{method}");
    let found = tally(store, &name);
    assert_eq!(found, expected, "{name}");
    assert_eq!(
        found.owned + found.undecided + elsewhere,
        every.owned,
        "{name}"
    );
}

/// `count` classes that each declare `run`, and one call on an unknown value.
fn crowd(count: usize) -> String {
    let mut source = String::from("<?php\n");
    for index in 0..count {
        source.push_str(&format!(
            "class C{index} {{ public function run() {{}} }}\n"
        ));
    }
    source.push_str("function drive($job) { $job->run(); }\n");
    source
}

#[test]
fn a_call_with_a_cut_candidate_list_is_undecided() {
    let source = crowd(MAX_CANDIDATES + 6);
    let (_root, _cache, store) = fixture(&[("many.php", source.as_bytes())]);
    // Neither a class inside the kept 64 nor one beyond them can claim the call.
    for owner in ["C3", "C69"] {
        let expected = Tally {
            owned: 1,
            undecided: 1,
        };
        assert_tally(&store, owner, "run", expected, MAX_CANDIDATES as u64 + 5);
    }
}

#[test]
fn a_list_of_exactly_the_limit_is_complete() {
    let source = crowd(MAX_CANDIDATES);
    let (_root, _cache, store) = fixture(&[("many.php", source.as_bytes())]);
    for owner in ["C0", "C63"] {
        let expected = Tally {
            owned: 2,
            undecided: 0,
        };
        assert_tally(&store, owner, "run", expected, MAX_CANDIDATES as u64 - 1);
    }
}

#[test]
fn a_parent_call_with_a_cut_candidate_list_is_undecided() {
    // Equal order makes every layer a possible parent of every other. With the caller
    // and `Base` that is all a lookup visits, so it stops before it reaches `Root`.
    let layers = MAX_CANDIDATES - 1;
    let mut files = vec![(
        "src/XF/Base.php".to_owned(),
        "<?php namespace XF; class Root { public function run() {} } class Base extends Root {}"
            .to_owned(),
    )];
    let mut xml = String::from("<class_extensions>");
    for index in 0..layers {
        let (space, class) = (format!("Addon\\Layer{index:02}"), format!("Impl{index:02}"));
        files.push((
            format!("src/addons/Layer{index:02}/{class}.php"),
            format!(
                "<?php namespace {space}; class {class} extends XFCP_{class} {{ public function run() {{ parent::run(); }} }}"
            ),
        ));
        xml.push_str(&format!(
            "<extension from_class=\"XF\\Base\" to_class=\"{space}\\{class}\" active=\"1\" execute_order=\"10\"/>"
        ));
    }
    xml.push_str("</class_extensions>");
    files.push(("src/addons/Tied/_data/class_extensions.xml".to_owned(), xml));
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_bytes()))
        .collect();
    let (_root, _cache, store) = fixture(&files);
    let cut: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM occurrence_resolutions r JOIN provenances p ON p.id=r.provenance_id
             WHERE p.value LIKE 'php_parent_call_candidate%php_candidates_truncated'
               AND json_array_length(r.candidates)>0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cut, layers as i64, "the fixture must cut every list");
    let expected = Tally {
        owned: 1,
        undecided: layers as u64,
    };
    assert_tally(&store, "Root", "run", expected, layers as u64);
}

#[test]
fn calls_on_enclosing_class_keywords_are_undecided_without_candidates() {
    for keyword in ["parent", "self", "static", "PARENT"] {
        let caller = format!(
            "<?php\nclass Kid extends Missing {{ function go() {{ {keyword}::boot(); Other::boot(); }} }}\n"
        );
        let (_root, _cache, store) = fixture(&[
            (
                "base.php",
                b"<?php\nclass Base { public static function boot() {} }\n",
            ),
            ("kid.php", caller.as_bytes()),
        ]);
        let expected = Tally {
            owned: 1,
            undecided: 1,
        };
        assert_tally(&store, "Base", "boot", expected, 1);
    }
}

#[test]
fn a_type_named_like_a_php_keyword_still_owns_its_calls() {
    let (_root, _cache, store) = fixture(&[(
        "lib.rs",
        b"fn go() {\n    Parent::ghost();\n    self::ghost();\n    super::ghost();\n}\n",
    )]);
    let expected = Tally {
        owned: 0,
        undecided: 2,
    };
    assert_tally(&store, "Thing", "ghost", expected, 1);
}

#[test]
fn a_call_on_a_value_is_a_candidate_for_its_file_and_undecided_elsewhere() {
    let (_root, _cache, store) = fixture(&[
        (
            "job.php",
            b"<?php\nclass Job { public function run() {} }\n",
        ),
        (
            "local.php",
            b"<?php\nclass Local {\n  public function run() {}\n  function again() { $this->run(); }\n}\nfunction drive($job, $class) {\n  $job->run();\n  $class::run();\n}\n",
        ),
    ]);
    // Local declares it and is a candidate for all three calls.
    let local = Tally {
        owned: 4,
        undecided: 0,
    };
    assert_tally(&store, "Local", "run", local, 1);
    // `$this` is a Local, so only the calls on values may be Job's.
    let job = Tally {
        owned: 1,
        undecided: 2,
    };
    assert_tally(&store, "Job", "run", job, 2);
    let set = references(&store, &reference_query("Local::run").unwrap()).unwrap();
    let resolutions: Vec<_> = set
        .hits
        .iter()
        .map(|hit| (hit.start_line, hit.resolution().unwrap()))
        .collect();
    assert_eq!(
        resolutions,
        [
            (3, "resolved"),
            (4, "candidate"),
            (7, "candidate"),
            (8, "candidate")
        ],
        "one candidate does not resolve a call"
    );
}

#[test]
fn php_receivers_are_read_from_the_source() {
    for text in [
        "$job->",
        "$job?->",
        "$this->job->",
        "make()->",
        "(new Job)->",
        "$jobs[0] -> ",
        "$class::",
        "make()::",
        "$not_this->",
    ] {
        assert!(on_php_value(text.as_bytes(), text.len()), "{text}");
    }
    for text in [
        "$this->",
        "$this?->",
        "$this::",
        "Job::",
        "\\App\\Job::",
        "self::",
        "parent::",
        "",
        "return ",
    ] {
        assert!(!on_php_value(text.as_bytes(), text.len()), "{text}");
    }
}
