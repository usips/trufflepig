//! Containers of Luau table members.
use super::*;

#[test]
fn luau_members_are_contained_by_their_table() {
    let source = br#"local Job = {}
function Job:run(speed) end
function Job.make() end
Job.stop = function(self) end
function Job.inner.deep() end
local function setup()
    Job.late = function() end
end
make().odd = function() end
Job.limit = 3
Job.a, Job.b = one, two
"#;
    let extracted = extract("job.luau", source);
    assert_eq!(extracted.status, "complete");
    let functions: Vec<_> = extracted
        .definitions
        .iter()
        .filter(|definition| definition.kind == "function")
        .map(|definition| (definition.name.as_ref(), definition.container.as_deref()))
        .collect();
    assert_eq!(
        functions,
        [
            ("run", Some("Job")),
            ("make", Some("Job")),
            ("stop", Some("Job")),
            ("deep", Some("Job.inner")),
            ("setup", None),
            ("late", Some("setup::Job")),
            ("odd", None),
        ]
    );
    let speed = extracted
        .definitions
        .iter()
        .find(|definition| definition.name.as_ref() == "speed")
        .unwrap();
    assert_eq!(speed.container.as_deref(), Some("Job.run"));
    // A member is reached through its table, never by its bare name.
    assert!(
        extracted
            .occurrences
            .iter()
            .filter(|occurrence| occurrence.role != "declaration")
            .all(|occurrence| occurrence.target.is_none()
                || occurrence.name.as_ref() == "Job"
                || occurrence.name.as_ref() == "self")
    );
}
