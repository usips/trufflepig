use super::super::build_slots::tests::eventually;
use super::*;

/// A daemon without an index, sharing the build slots of `base`.
struct Waiting {
    daemon: RootDaemon,
    root: PathBuf,
    cache: PathBuf,
    base: tempfile::TempDir,
    _root: tempfile::TempDir,
}

impl Waiting {
    fn new() -> Self {
        let root = tp_test_support::scratch_dir();
        let base = tp_test_support::scratch_dir();
        let cache = base.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        std::fs::write(root.path().join("lib.rs"), "pub fn queued() {}\n").unwrap();
        let options = parse(&["--diagnostics".to_owned(), "off".to_owned()]).unwrap();
        let mut daemon = RootDaemon::open(root.path(), &cache, &options);
        daemon.build = Some(Mutex::new(BuildQueue::new(base.path())));
        Self {
            daemon,
            root: root.path().canonicalize().unwrap(),
            cache: cache.canonicalize().unwrap(),
            base,
            _root: root,
        }
    }

    /// A search that meets the missing index, and a refused try to build it.
    fn stand_in_line(&self) {
        ask(
            &self.daemon,
            &self.root,
            &self.cache,
            &["search", "sym:queued"],
        )
        .unwrap_err();
        assert!(!self.daemon.may_reconcile());
    }

    fn all_slots(&self) -> [BuildSlot; 2] {
        [(); 2].map(|()| eventually(|| BuildSlots::new(self.base.path()).try_take(false)))
    }
}

#[test]
fn an_index_built_by_another_process_ends_the_wait_for_a_slot() {
    let waiting = Waiting::new();
    let others = waiting.all_slots();
    waiting.stand_in_line();
    // `trufflepig index` takes no slot.
    Store::open(&waiting.root, &waiting.cache)
        .unwrap()
        .index()
        .unwrap();
    assert!(waiting.daemon.may_reconcile());
    assert!(!waiting.daemon.waiting_to_build.load(Ordering::Acquire));
    drop(others);
    drop(waiting.all_slots());
}

#[test]
fn a_daemon_that_stops_leaves_the_line() {
    let waiting = Waiting::new();
    let others = waiting.all_slots();
    waiting.stand_in_line();
    waiting.daemon.maintenance_ended();
    drop(others);
    drop(waiting.all_slots());
}

#[test]
fn a_daemon_takes_no_slot_while_another_process_writes_its_index() {
    let waiting = Waiting::new();
    let lease = std::fs::File::create(waiting.cache.join("index.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lease).unwrap();
    waiting.stand_in_line();
    drop(waiting.all_slots());
    drop(lease);
    eventually(|| waiting.daemon.may_reconcile().then_some(()));
    let _other = eventually(|| BuildSlots::new(waiting.base.path()).try_take(false));
    assert!(
        BuildSlots::new(waiting.base.path())
            .try_take(false)
            .is_none(),
        "the daemon has the second slot"
    );
}

#[test]
fn a_first_build_waits_for_a_slot_and_an_incremental_pass_does_not() {
    let root = tp_test_support::scratch_dir();
    let base = tp_test_support::scratch_dir();
    let cache = base.path().join("cache");
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(root.path().join("lib.rs"), "pub fn queued() {}\n").unwrap();
    let options = parse(&["--diagnostics".to_owned(), "off".to_owned()]).unwrap();
    let mut daemon = RootDaemon::open(root.path(), &cache, &options);
    daemon.build = Some(Mutex::new(BuildQueue::new(base.path())));
    let (root, cache) = (
        root.path().canonicalize().unwrap(),
        cache.canonicalize().unwrap(),
    );
    let builders = || [(); 2].map(|()| eventually(|| BuildSlots::new(base.path()).try_take(false)));

    let others = builders();
    assert!(!daemon.may_reconcile());
    let error = ask(&daemon, &root, &cache, &["search", "sym:queued"]).unwrap_err();
    assert!(is_index_warming(&error), "{error:#}");
    assert!(
        format!("{error:#}").contains("waiting for another index build"),
        "{error:#}"
    );
    ask(&daemon, &root, &cache, &["show", "lib.rs"]).unwrap();
    assert!(!daemon.may_reconcile());
    drop(others);
    assert!(
        BuildSlots::new(base.path()).try_take(false).is_none(),
        "the search put this daemon ahead of background builds"
    );

    eventually(|| daemon.may_reconcile().then_some(()));
    daemon.reconcile().unwrap();
    let _others = builders();
    std::fs::write(root.join("lib.rs"), "pub fn edited() {}\n").unwrap();
    assert!(daemon.may_reconcile(), "an incremental pass needs no slot");
    daemon.reconcile().unwrap();
    ask(&daemon, &root, &cache, &["search", "sym:edited"]).unwrap();
}
