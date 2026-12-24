//! Reads source files on a bounded set of threads with bounded memory.
use crate::{
    index_error::Result,
    source::{self, MAX_READ_BYTES},
};
use std::{
    path::Path,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};
use tp_kernel::{coded_error::ErrorCode, path_codec::decode_path};

/// Most threads one request reads with.
const MAX_WORKERS: usize = 8;
/// Files that justify one more thread.
const FILES_PER_WORKER: usize = 32;
/// Files above this size are read one at a time across all workers, so a
/// request holds at most `MAX_WORKERS` of these plus one of `MAX_READ_BYTES`.
const SHARED_READ_BYTES: usize = 1024 * 1024;

/// Hands out file indices in order. Workers finish what they claim, so the
/// finished files always form a prefix.
#[derive(Default)]
pub(super) struct FileQueue(AtomicUsize);

impl FileQueue {
    pub(super) fn claim(&self) -> usize {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

/// Runs `work` on as many threads as `files` files justify and returns each
/// thread's result; one thread is the caller's.
pub(super) fn on_workers<T: Send>(files: usize, work: impl Fn(&FileQueue) -> T + Sync) -> Vec<T> {
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WORKERS)
        .min(files.div_ceil(FILES_PER_WORKER))
        .max(1);
    let queue = FileQueue::default();
    let mut results = Vec::with_capacity(workers);
    std::thread::scope(|scope| {
        let spawned: Vec<_> = (1..workers).map(|_| scope.spawn(|| work(&queue))).collect();
        results.push(work(&queue));
        for worker in spawned {
            match worker.join() {
                Ok(result) => results.push(result),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    results
}

/// Contained reads that share one slot for large files.
#[derive(Default)]
pub(super) struct SharedReader {
    large: Mutex<()>,
}

impl SharedReader {
    /// Bytes of the file at the encoded root-relative `path`; files over
    /// `MAX_READ_BYTES` fail with `source_excluded`.
    pub(super) fn read(&self, root: &Path, path: &str) -> Result<Vec<u8>> {
        let relative = decode_path(path)?;
        match source::read_contained(root, &relative, SHARED_READ_BYTES) {
            Err(error) if ErrorCode::SourceExcluded.matches(&error) => {
                let _one_at_a_time = self.large.lock().unwrap_or_else(PoisonError::into_inner);
                source::read_contained(root, &relative, MAX_READ_BYTES)
            }
            read => read,
        }
    }
}
