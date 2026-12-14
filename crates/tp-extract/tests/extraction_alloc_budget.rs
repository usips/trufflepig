//! Warm allocation-budget gate for `tp-extract` hot extraction paths.
//! Runs in its own integration-test binary so the counting global allocator
//! measures single-threaded extraction without interference.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};
use tp_extract::{ExtractionStatus, SourceLanguage, extract};

struct CountingAlloc;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

#[expect(
    unsafe_code,
    reason = "test-only counting GlobalAlloc forwarding directly to std::alloc::System"
)]
// SAFETY: CountingAlloc delegates all allocation invariants directly to std::alloc::System.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: delegates directly to System with the exact caller-provided layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: delegates directly to System with the exact pointer and layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: delegates directly to System with the exact caller-provided arguments.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc;

fn measure_allocs<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let before = ALLOC_COUNT.load(Ordering::SeqCst);
    let value = run();
    let after = ALLOC_COUNT.load(Ordering::SeqCst);
    (value, after.saturating_sub(before))
}

#[test]
fn warm_extraction_stays_within_allocation_budget() {
    let rust = br#"
pub struct Engine { count: u32 }
impl Engine {
    pub fn step(&mut self, delta: u32) -> u32 {
        self.count = self.count.saturating_add(delta);
        helper(self.count)
    }
}
fn helper(value: u32) -> u32 { value + 1 }
"#;
    let ts = br#"
import { readFile } from "node:fs";
export class Service {
    run(input: string): string {
        const cleaned = normalize(input);
        readFile(cleaned);
        return cleaned;
    }
}
function normalize(text: string): string { return text.trim(); }
"#;
    let php = br#"<?php
namespace Acme;
class Repo {
    public function load(string $id): string {
        return $this->fetch($id);
    }
    private function fetch(string $key): string { return $key; }
}
"#;
    let dm = b"/obj/device\n\tvar/active = 0\n\tproc/toggle(flag)\n\t\tvar/next = flag\n\t\treturn next\n";

    // Warm up once before measuring.
    let _ = extract("engine.rs", rust);
    let _ = extract("service.ts", ts);
    let _ = extract("repo.php", php);
    let _ = extract("device.dm", dm);

    let cases: &[(&str, &[u8], SourceLanguage, ExtractionStatus, usize)] = &[
        (
            "engine.rs",
            rust,
            SourceLanguage::Rust,
            ExtractionStatus::Complete,
            600,
        ),
        (
            "service.ts",
            ts,
            SourceLanguage::TypeScript,
            ExtractionStatus::Complete,
            600,
        ),
        (
            "repo.php",
            php,
            SourceLanguage::Php,
            ExtractionStatus::Complete,
            600,
        ),
        (
            "device.dm",
            dm,
            SourceLanguage::DreamMaker,
            ExtractionStatus::Recovered,
            250,
        ),
    ];

    for &(path, bytes, expected_lang, expected_status, budget) in cases {
        let (extracted, allocs) = measure_allocs(|| extract(path, bytes));
        assert_eq!(extracted.language, expected_lang, "{path}");
        assert_eq!(extracted.status, expected_status, "{path}");
        assert!(!extracted.definitions.is_empty(), "{path}");
        assert!(
            allocs <= budget,
            "{path}: warm extraction used {allocs} allocations (budget {budget})"
        );
    }
}
