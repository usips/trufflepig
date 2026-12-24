//! `Job::run` finds a Luau table's members in every form that declares them.
use super::*;
use crate::search::{Query, search};

#[test]
fn table_members_are_found_by_their_table() {
    let (_root, cache, store) = fixture(&[
        (
            "work/tasks.luau",
            b"local Job = {}\nfunction Job:run() end\nfunction Job.make() end\nJob.stop = function() end\nreturn Job\n",
        ),
        (
            "work/other.luau",
            b"local Pump = {}\nfunction Pump:run() end\nfunction Pump.make() end\nPump.stop = function() end\n",
        ),
        (
            "use.luau",
            b"local Job = require(\"./work/tasks\")\nlocal job = Job.make()\nJob.stop()\njob:run()\n",
        ),
    ]);
    for (name, line, uses) in [
        ("run", 2, &[][..]),
        ("make", 3, &["use.luau:2 call candidate"]),
        ("stop", 4, &["use.luau:3 call candidate"]),
    ] {
        let mut expected = vec![format!("work/tasks.luau:{line} declaration resolved")];
        expected.extend(uses.iter().map(|site| (*site).to_owned()));
        // The declarations of both tables are candidates of an unwritten owner.
        if name == "run" {
            expected.push("use.luau:4 call candidate".to_owned());
        }
        assert_eq!(sites(&store, &format!("Job::{name}")), expected, "{name}");
        let query = Query::parse(&format!("sym:Job::{name}")).unwrap();
        let found = search(&store, &query, false, cache.path()).unwrap();
        let hits: Vec<_> = found
            .hits
            .iter()
            .map(|hit| (hit.path.as_ref(), hit.start_line))
            .collect();
        assert_eq!(hits, [("work/tasks.luau", line)], "sym:Job::{name}");
    }
}

#[test]
fn sites_that_write_the_table_come_before_other_candidates() {
    let (_root, _cache, store) = fixture(&[
        (
            "controls.luau",
            b"local controls = {}\nfunction controls.record() end\nreturn controls\n",
        ),
        ("a_ledger.luau", b"ledger.record()\nledger.record()\n"),
        ("tests/panel.luau", b"controls.record()\n"),
    ]);
    assert_eq!(
        sites(&store, "controls::record"),
        [
            "controls.luau:2 declaration resolved",
            "tests/panel.luau:1 call candidate",
            "a_ledger.luau:1 call candidate",
            "a_ledger.luau:2 call candidate",
        ]
    );
    let capped = references_with_limit(&store, &reference_query("controls::record").unwrap(), 2);
    let kept: Vec<_> = capped
        .unwrap()
        .hits
        .iter()
        .map(|hit| hit.path.to_string())
        .collect();
    assert_eq!(kept, ["controls.luau", "tests/panel.luau"]);
}
