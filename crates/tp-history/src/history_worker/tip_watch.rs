//! Decides when a worker reads tips and when it writes. Ref watches report moved
//! tips; a slow poll covers missed events. Views another process scheduled are found
//! by a query on the one connection the worker keeps open.
use super::POLL_INTERVAL;
use crate::{History, Result};
use notify::{EventKind, RecursiveMode, Watcher};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError, sync_channel},
    time::{Duration, Instant},
};
use tp_kernel::{coded_error::ErrorChain, identity::GitOid};
use tp_runtime::git_runner::GitRepository;

/// Longest time a moved tip stays unnoticed when no ref event reported it.
const TIP_RECHECK: Duration = Duration::from_secs(30);
/// Wait before a view that failed or made no progress is tried again.
const FAILED_RETRY: Duration = Duration::from_secs(60);

pub(super) struct TipWatch<'a> {
    cache: &'a Path,
    roots: Vec<(PathBuf, Option<GitRepository>)>,
    history: Option<History>,
    hints: Option<(notify::RecommendedWatcher, Receiver<()>)>,
    /// A ref event arrived after the last check.
    hinted: bool,
    /// `None` makes the next pass check every tip.
    checked: Option<Instant>,
    retry_after: HashMap<GitOid, Instant>,
}

impl<'a> TipWatch<'a> {
    pub(super) fn new(cache: &'a Path) -> Self {
        Self {
            cache,
            roots: Vec::new(),
            history: None,
            hints: None,
            hinted: false,
            checked: None,
            retry_after: HashMap::new(),
        }
    }

    /// Serves exactly `roots`, which are sorted.
    pub(super) fn follow(&mut self, roots: &[PathBuf]) {
        if self.roots.iter().map(|(root, _)| root).eq(roots) {
            return;
        }
        self.roots = roots.iter().map(|root| (root.clone(), None)).collect();
        // A new worktree may have created directories the watches do not cover.
        self.hints = None;
        self.checked = None;
    }

    /// Checks tips when due, then indexes one batch. Returns whether it progressed,
    /// so the caller continues without waiting.
    pub(super) fn advance(&mut self) -> bool {
        let due = self.checked.is_none_or(|checked| {
            let age = checked.elapsed();
            age >= TIP_RECHECK || (self.hinted && age >= POLL_INTERVAL)
        });
        if due {
            self.hinted = false;
            self.checked = Some(Instant::now());
            for index in 0..self.roots.len() {
                report(self.check_tip(index));
            }
        }
        report(self.index_pending()).unwrap_or(false)
    }

    /// Waits for a ref event or the next poll.
    pub(super) fn wait(&mut self) {
        let since_check = self.checked.map_or(Duration::ZERO, |at| at.elapsed());
        match &self.hints {
            Some((_, events)) if !self.hinted => match events.recv_timeout(POLL_INTERVAL) {
                Ok(()) => {
                    self.hinted = true;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.hints = None,
            },
            // Events may arrive in bursts; tips are read at most once per interval.
            Some(_) => std::thread::sleep(POLL_INTERVAL.saturating_sub(since_check)),
            None => {
                self.hinted = true;
                std::thread::sleep(POLL_INTERVAL);
            }
        }
    }

    /// Schedules the root's current tip, or renews its view when that is due.
    fn check_tip(&mut self, index: usize) -> Result<()> {
        let (root, repository) = &mut self.roots[index];
        let repository = match repository {
            Some(repository) => repository.clone(),
            None => repository.insert(GitRepository::discover(root)?).clone(),
        };
        if self.hints.is_none() {
            self.hints = ref_hints(&repository.common_dir);
        }
        let tip = repository.resolve("HEAD")?;
        if self.history.is_none() {
            self.history = Some(History::open(root, self.cache)?);
        }
        if let Some(history) = &mut self.history {
            history.repository = repository;
            history.tip = tip;
            history.schedule()?;
        }
        Ok(())
    }

    fn index_pending(&mut self) -> Result<bool> {
        let Some(history) = &mut self.history else {
            return Ok(false);
        };
        let now = Instant::now();
        self.retry_after.retain(|_, retry| *retry > now);
        let Some(tip) = history.next_pending(|tip| self.retry_after.contains_key(tip))? else {
            return Ok(false);
        };
        let progressed = history.advance_pending(&tip);
        if !matches!(progressed, Ok(true)) {
            self.retry_after.insert(tip, now + FAILED_RETRY);
        }
        progressed
    }
}

#[expect(
    clippy::print_stderr,
    reason = "background history worker indexing failure diagnostic"
)]
fn report<T>(result: Result<T>) -> Option<T> {
    result
        .inspect_err(|error| {
            eprintln!("trufflepig: history indexing failed: {}", ErrorChain(error));
        })
        .ok()
}

fn ref_hints(common_dir: &Path) -> Option<(notify::RecommendedWatcher, Receiver<()>)> {
    let (send, receive) = sync_channel(1);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|event| !matches!(event.kind, EventKind::Access(_))) {
            let _ = send.try_send(());
        }
    })
    .ok()?;
    watcher
        .watch(common_dir, RecursiveMode::NonRecursive)
        .ok()?;
    for child in ["refs", "worktrees"] {
        let path = common_dir.join(child);
        if path.exists() {
            let _ = watcher.watch(&path, RecursiveMode::Recursive);
        }
    }
    Some((watcher, receive))
}
