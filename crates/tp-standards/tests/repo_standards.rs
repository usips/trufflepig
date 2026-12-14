//! Repository standards gates (`AGENTS.md` and `rust-standards`).
//! One child module per rule; every failure names the fix and owning rule.

mod repo_standards {
    mod build_cache;
    mod crate_layout;
    mod debt;
    mod docs;
    mod layout;
    mod lines;
    mod names;
    mod orphans;
    mod tree;
    mod tuples;
}
