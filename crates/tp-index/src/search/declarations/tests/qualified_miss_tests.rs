use super::{fixture, show};

#[test]
fn a_missing_method_names_its_real_owners_and_similar_members() {
    let (_root, _cache, store) = fixture(&[
        (
            "src/stream.rs",
            b"pub struct Stream;\nimpl Stream {\n    pub fn push_frame(&self) {}\n    pub fn close(&self) {}\n}\n",
        ),
        (
            "src/queue.rs",
            b"pub struct Queue;\nimpl Queue {\n    pub fn push(&self) {}\n}\n",
        ),
    ]);
    let error = show(&store, "sym:Stream::push").unwrap_err().to_string();
    assert!(error.contains("`sym:Queue::push`"), "{error}");
    assert!(error.contains("`Stream` has `push_frame`"), "{error}");
    assert!(!error.contains("`close`"), "{error}");
    assert!(!error.contains("search 'Stream::push'"), "{error}");
    assert!(show(&store, "sym:Queue::push").is_ok(), "the advice works");

    let nowhere = show(&store, "sym:Stream::zzz").unwrap_err().to_string();
    assert!(
        nowhere.contains("`Stream::zzz`") && !nowhere.contains("search "),
        "{nowhere}"
    );
}
