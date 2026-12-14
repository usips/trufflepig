//! Allocation budget regression gate for warm indexed retrieval paths.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tp_index::{
    search::{InvocationDirectory, Query, definitions, references, search_prepared, telemetry},
    store::Store,
};
use tp_runtime::query_deadline::QueryDeadline;

struct CountingAllocator;

static ARMED: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[expect(
    unsafe_code,
    reason = "GlobalAlloc requires an unsafe impl delegating directly to std::alloc::System"
)]
// SAFETY: Every method delegates directly to `std::alloc::System` with unchanged
// arguments and only bumps relaxed atomic counters when armed.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Caller upholds `GlobalAlloc::alloc` layout invariants for `System`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was allocated by `System` with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` layout invariants for `System`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Caller upholds `GlobalAlloc::realloc` invariants for `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

struct ArmGuard;

impl Drop for ArmGuard {
    fn drop(&mut self) {
        ARMED.store(false, Ordering::SeqCst);
    }
}

fn measure_allocations<T>(run: impl FnOnce() -> T) -> (u64, T) {
    ALLOCATIONS.store(0, Ordering::SeqCst);
    ARMED.store(true, Ordering::SeqCst);
    let guard = ArmGuard;
    let result = black_box(run());
    drop(guard);
    let count = ALLOCATIONS.load(Ordering::SeqCst);
    (count, result)
}

const FIXTURE_FILES: &[(&str, &str)] = &[
    (
        "src/budget.rs",
        "pub struct TokenBudget {\n    pub remaining: u32,\n    pub capacity: u32,\n}\n\n\
         impl TokenBudget {\n    pub fn refill_budget(&mut self, amount: u32) -> u32 {\n\
             self.remaining = (self.remaining + amount).min(self.capacity);\n\
             self.remaining\n    }\n}\n",
    ),
    (
        "src/ledger.rs",
        "use crate::budget::TokenBudget;\n\npub fn refill_budget(budget: &mut TokenBudget) -> u32 {\n\
             budget.refill_budget(16)\n}\n",
    ),
    (
        "src/engine.rs",
        "use crate::budget::TokenBudget;\n\npub fn step_scheduler(budget: &mut TokenBudget) -> u32 {\n\
             // Refill token budget before dispatching queued jobs.\n\
             budget.refill_budget(8)\n}\n",
    ),
    (
        "src/metrics.rs",
        "pub struct BudgetSnapshot {\n    pub refill_count: u64,\n    pub token_total: u64,\n}\n\n\
         pub fn record_budget_refill(snapshot: &mut BudgetSnapshot, tokens: u64) {\n\
             snapshot.refill_count += 1;\n    snapshot.token_total += tokens;\n}\n",
    ),
    (
        "src/router.rs",
        "pub fn route_request(path: &str) -> &'static str {\n\
             if path.starts_with(\"/budget\") { \"budget\" } else { \"default\" }\n}\n",
    ),
    (
        "src/cache.rs",
        "pub struct EntryCache {\n    pub entries: Vec<String>,\n}\n\n\
         impl EntryCache {\n    pub fn clear(&mut self) { self.entries.clear(); }\n}\n",
    ),
    (
        "src/parser.rs",
        "pub fn parse_header(line: &str) -> Option<(&str, &str)> {\n    line.split_once(':')\n}\n",
    ),
    (
        "src/worker.rs",
        "use crate::ledger::refill_budget;\nuse crate::budget::TokenBudget;\n\n\
         pub fn run_worker(budget: &mut TokenBudget) -> u32 {\n    refill_budget(budget)\n}\n",
    ),
    (
        "web/budget_panel.ts",
        "export interface BudgetView { remaining: number; capacity: number; }\n\
         export function formatTokenBudget(view: BudgetView): string {\n\
             return `${view.remaining}/${view.capacity}`;\n}\n",
    ),
    (
        "docs/budget.md",
        "# Token Budget\n\nEach scheduler tick can refill token budget up to capacity.\n",
    ),
    (
        "tests/budget_tests.rs",
        "fn refill_budget() {}\nfn check_budget() { refill_budget(); }\n",
    ),
];

struct Fixture {
    _root: tempfile::TempDir,
    cache: tempfile::TempDir,
    store: Store,
}

fn indexed_fixture() -> Fixture {
    let root = tp_test_support::scratch_dir();
    let cache = tp_test_support::scratch_dir();
    for (relative, contents) in FIXTURE_FILES {
        let path = root.path().join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }
    let mut store = Store::open(root.path(), cache.path()).unwrap();
    store.index().unwrap();
    Fixture {
        _root: root,
        cache,
        store,
    }
}

fn run_search(store: &Store, query: &Query, cache: &Path) -> tp_index::results::ResultSet {
    let mut trace = telemetry::RetrievalTrace::disabled();
    let deadline = QueryDeadline::start();
    search_prepared(store, query, cache, None, None, &mut trace, &deadline).unwrap()
}

// Warm baselines on this fixture (~2x headroom to catch layout/per-hit
// regressions without flaking across SQLite or stdlib minor changes):
// exact=172 (4 hits), concept=664 (9 hits), definitions=101 (4 hits).
const EXACT_SYMBOL_ALLOC_BUDGET: u64 = 350;
const FREE_TEXT_CONCEPT_ALLOC_BUDGET: u64 = 1_350;
const DEFINITIONS_ALLOC_BUDGET: u64 = 210;

#[test]
fn warm_search_allocations_stay_within_budget() {
    let fixture = indexed_fixture();
    let exact_query = Query::parse("sym:refill_budget").unwrap();
    let concept_query = Query::parse("refill token budget").unwrap();
    let refs_query = Query::parse("refill_budget").unwrap();
    let origin = InvocationDirectory::root();

    // Warm up SQLite prepared statement caches, page cache, and schema metadata.
    let _ = black_box(run_search(
        &fixture.store,
        &exact_query,
        fixture.cache.path(),
    ));
    let _ = black_box(run_search(
        &fixture.store,
        &concept_query,
        fixture.cache.path(),
    ));
    let _ = black_box(definitions(&fixture.store, &exact_query, &origin).unwrap());
    let _ = black_box(references(&fixture.store, &refs_query).unwrap());

    let (exact_allocs, exact_set) =
        measure_allocations(|| run_search(&fixture.store, &exact_query, fixture.cache.path()));
    let (concept_allocs, concept_set) =
        measure_allocations(|| run_search(&fixture.store, &concept_query, fixture.cache.path()));
    let (defs_allocs, defs_set) =
        measure_allocations(|| definitions(&fixture.store, &exact_query, &origin).unwrap());

    assert_eq!(exact_set.hits.len(), 4, "exact search hit count changed");
    assert!(
        concept_set.hits.len() >= 5,
        "concept search should match across fixture files, got {}",
        concept_set.hits.len()
    );
    assert_eq!(defs_set.hits.len(), 4, "definitions hit count changed");

    assert!(
        exact_allocs <= EXACT_SYMBOL_ALLOC_BUDGET,
        "warm exact symbol search allocated {exact_allocs} times (budget {EXACT_SYMBOL_ALLOC_BUDGET}); inspect per-hit/query heap allocations in tp-index::search"
    );
    assert!(
        concept_allocs <= FREE_TEXT_CONCEPT_ALLOC_BUDGET,
        "warm free-text concept search allocated {concept_allocs} times (budget {FREE_TEXT_CONCEPT_ALLOC_BUDGET}); inspect lane/fusion/snippet heap allocations in tp-index::search"
    );
    assert!(
        defs_allocs <= DEFINITIONS_ALLOC_BUDGET,
        "warm definitions lookup allocated {defs_allocs} times (budget {DEFINITIONS_ALLOC_BUDGET}); inspect declaration lookup heap allocations in tp-index::search::declarations"
    );
}
