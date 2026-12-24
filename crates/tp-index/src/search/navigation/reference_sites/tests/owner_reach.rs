//! Uses that cannot refer to `A::b` are not counted as undecided.
use super::*;

fn undecided(store: &Store, name: &str) -> u64 {
    let set = references(store, &reference_query(name).unwrap()).unwrap();
    set.coverage["reference_sites_undecided"]
        .as_u64()
        .unwrap_or(0)
}

#[test]
fn uses_in_languages_that_cannot_name_the_owner_are_ruled_out() {
    let call = b"function go(value) { value.save(); }\n";
    let files: [(&str, &[u8]); 6] = [
        ("Job.php", b"<?php class Job { function save() {} }"),
        ("job.ts", b"export class Task { save() {} }\n"),
        ("use.php", b"<?php function go($value) { $value->save(); }"),
        ("use.js", call),
        ("use.ts", call),
        ("use.rs", b"fn go(value: Value) { value.save(); }\n"),
    ];
    let (_root, _cache, store) = fixture(&files);
    assert_eq!(undecided(&store, "Job::save"), 1, "the PHP call");
    // Scripts share names and take every declaration as a candidate.
    assert_eq!(undecided(&store, "Task::save"), 0);
    let set = references(&store, &reference_query("Task::save").unwrap()).unwrap();
    let paths: Vec<_> = set.hits.iter().map(|hit| hit.path.as_ref()).collect();
    assert_eq!(paths, ["job.ts", "use.js", "use.ts"]);
    // Nothing is known of an owner without a definition.
    assert!(undecided(&store, "Absent::save") >= 1);
}

#[test]
fn php_property_reads_are_ruled_out_for_methods_only() {
    let (_root, _cache, store) = fixture(&[
        ("a.php", b"<?php class Method { function data() {} }"),
        (
            "b.php",
            b"<?php function go($value) { $value->data(); return $value->data; }",
        ),
    ]);
    assert_eq!(undecided(&store, "Method::data"), 1, "only the call");
    assert_eq!(undecided(&store, "Absent::data"), 2);
}
