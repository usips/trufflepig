//! A call on a value stays a candidate for its file's class and undecided for others.
use super::super::call_receiver::on_value;
use super::*;

#[test]
fn receivers_are_read_from_the_source() {
    let values = [
        ("php", "$job->"),
        ("php", "$job?->"),
        ("php", "$this->job->"),
        ("php", "make()->"),
        ("php", "(new Job)->"),
        ("php", "$jobs[0] -> "),
        ("php", "$class::"),
        ("php", "make()::"),
        ("php", "$not_this->"),
        ("rust", "job."),
        ("rust", "self.job."),
        ("rust", "Job::new()\n    ."),
        ("rust", "job?."),
        ("typescript", "job?."),
        ("javascript", "this.job."),
        ("javascript", "job.self."),
        ("csharp", "job."),
        ("luau", "job:"),
        ("luau", "self.job:"),
        ("luau", "jobs."),
    ];
    for (language, text) in values {
        assert!(
            on_value(language, text.as_bytes(), text.len()),
            "{language} {text}"
        );
    }
    let others = [
        ("php", "$this->"),
        ("php", "$this?->"),
        ("php", "$this::"),
        ("php", "Job::"),
        ("php", "\\App\\Job::"),
        ("php", "self::"),
        ("php", "parent::"),
        ("php", ""),
        ("php", "return "),
        ("rust", "self."),
        ("rust", "Job::"),
        ("rust", "0.."),
        ("typescript", "this."),
        ("javascript", "super."),
        ("javascript", "[..."),
        ("csharp", "base."),
        ("csharp", "this?."),
        ("luau", "self:"),
        ("luau", "'a'.."),
        ("text", "job."),
    ];
    for (language, text) in others {
        assert!(
            !on_value(language, text.as_bytes(), text.len()),
            "{language} {text}"
        );
    }
}

/// Two files that each declare `run`; the second also calls it on itself and on a value.
#[test]
fn every_language_keeps_calls_on_values_open() {
    let cases = [
        (
            "rs",
            "pub struct Job;\nimpl Job { pub fn run(&self) {} }\n",
            "pub struct Local;\nimpl Local {\n  pub fn run(&self) {}\n  fn again(&self) { self.run(); }\n}\nfn drive(job: Other) { job.run(); }\n",
        ),
        (
            "ts",
            "export class Job { run() {} }\n",
            "class Local {\n  run() {}\n  again() { this.run(); }\n}\nfunction drive(job) { job.run(); }\n",
        ),
        (
            "js",
            "export class Job { run() {} }\n",
            "class Local {\n  run() {}\n  again() { this.run(); }\n}\nfunction drive(job) { job.run(); }\n",
        ),
        (
            "cs",
            "class Job { void run() {} }\n",
            "class Local {\n  void run() {}\n  void again() { this.run(); }\n  void drive(Other job) { job.run(); }\n}\n",
        ),
        (
            "luau",
            "local Job = {}\nfunction Job:run() end\n",
            "local Local = {}\nfunction Local:run() end\nfunction Local:again() self:run() end\nlocal function drive(job) job:run() end\n",
        ),
    ];
    for (extension, elsewhere, local) in cases {
        let paths = ["elsewhere", "local"].map(|stem| format!("{stem}.{extension}"));
        let (_root, _cache, store) = fixture(&[
            (paths[0].as_str(), elsewhere.as_bytes()),
            (paths[1].as_str(), local.as_bytes()),
        ]);
        let count = |name: &str| {
            let set = references(&store, &reference_query(name).unwrap()).unwrap();
            let undecided = &set.coverage["reference_sites_undecided"];
            (
                set.coverage["reference_sites"].as_u64().unwrap(),
                undecided.as_u64().unwrap_or(0),
            )
        };
        assert_eq!(count("run"), (4, 0), "{extension}");
        assert_eq!(count("Local::run"), (3, 0), "{extension}");
        // Its declaration; `self.run()` is Local's and `job.run()` may be Job's.
        assert_eq!(count("Job::run"), (1, 1), "{extension}");
    }
}

#[test]
fn a_call_that_writes_a_type_of_its_file_is_settled() {
    let (_root, _cache, store) = fixture(&[
        ("a.luau", b"local Job = {}\nfunction Job.make() end\n"),
        (
            "b.luau",
            b"local Local = {}\nfunction Local.make() end\nLocal.make()\nunknown.make()\n",
        ),
    ]);
    let set = references(&store, &reference_query("Job::make").unwrap()).unwrap();
    assert_eq!(set.coverage["reference_sites"], 1);
    assert_eq!(set.coverage["reference_sites_undecided"], 1);
}
