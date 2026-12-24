//! Keeps a workspace's models loaded while agents use it. Loading takes seconds,
//! far beyond a query's deadlines, so any read call warms them for the next
//! free-text search. Only the coordinator does this: preparation, Board calls and
//! notice polls never reach it.
use super::WorkspaceConfig;
use crate::cli::Arguments;
use std::{
    path::Path,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Shortest time between two warm requests of one workspace; well below any
/// useful idle limit, which each of them restarts.
const WARM_INTERVAL: Duration = Duration::from_secs(30);

/// One workspace's last warm request.
#[derive(Default)]
pub(super) struct ModelWarmup {
    last_sent: Mutex<Option<Instant>>,
}

impl ModelWarmup {
    /// Warms the models for `options` on a detached thread. The call it comes
    /// from neither waits for that nor learns whether it worked.
    pub(super) fn on_call(&self, config: &WorkspaceConfig, options: &Arguments) {
        if uses_models(config, options) && self.is_due(Instant::now()) {
            let identity = config.path.clone();
            detach(move || send(&identity));
        }
    }

    /// Whether a request may go out at `now`, which then counts as sent.
    fn is_due(&self, now: Instant) -> bool {
        let mut last_sent = self
            .last_sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let due = last_sent.is_none_or(|sent| now.saturating_duration_since(sent) >= WARM_INTERVAL);
        if due {
            *last_sent = Some(now);
        }
        due
    }
}

/// Whether the call reads the index of a workspace that opted in to a model.
fn uses_models(config: &WorkspaceConfig, options: &Arguments) -> bool {
    let reads = options
        .words
        .first()
        .is_some_and(|verb| matches!(verb.as_str(), "search" | "show" | "refs" | "map"));
    let semantic = config.semantic.enabled;
    let rerank = config.semantic.rerank && !options.no_rerank;
    cfg!(feature = "semantic")
        && reads
        && (semantic || rerank)
        && !options.no_sem
        && !options.no_daemon
}

fn detach(work: impl FnOnce() + Send + 'static) {
    // Without a thread to spare, the next free-text search loads the models.
    let _ = std::thread::Builder::new()
        .name("model-warmup".into())
        .spawn(work);
}

#[cfg(feature = "semantic")]
fn send(identity: &Path) {
    let _ = tp_semantic::worker::warm(identity);
}

#[cfg(not(feature = "semantic"))]
fn send(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cli, workspace::test_fixture::Fixture};
    use std::sync::mpsc;

    fn config(semantic: &str) -> WorkspaceConfig {
        let fixture = Fixture::new();
        let text = std::fs::read_to_string(&fixture.config).unwrap();
        std::fs::write(&fixture.config, format!("{text}[semantic]\n{semantic}\n")).unwrap();
        WorkspaceConfig::load(&fixture.config).unwrap()
    }

    fn options(words: &[&str]) -> Arguments {
        let words: Vec<_> = words.iter().map(|word| (*word).to_owned()).collect();
        cli::parse(&words).unwrap()
    }

    #[test]
    fn only_reads_of_an_opted_in_workspace_use_models() {
        let built = cfg!(feature = "semantic");
        for semantic in ["enabled = true", "rerank = true"] {
            let config = config(semantic);
            for words in [
                &["search", "re:x"][..],
                &["show", "path:lib.rs"],
                &["refs", "x"],
                &["map", "lib.rs"],
            ] {
                assert_eq!(uses_models(&config, &options(words)), built, "{words:?}");
            }
            for words in [
                &["--no-sem", "search", "x"][..],
                &["--no-daemon", "search", "x"],
                &["semantic", "prepare"],
                &["semantic", "status"],
                &["status"],
                &["index"],
            ] {
                assert!(!uses_models(&config, &options(words)), "{words:?}");
            }
        }
        let plain = config("enabled = false");
        assert!(!uses_models(&plain, &options(&["search", "x"])));
        let rerank = config("rerank = true");
        assert!(!uses_models(
            &rerank,
            &options(&["--no-rerank", "search", "x"])
        ));
    }

    #[test]
    fn requests_are_spaced_per_workspace() {
        let warmup = ModelWarmup::default();
        let start = Instant::now();
        assert!(warmup.is_due(start));
        assert!(!warmup.is_due(start + WARM_INTERVAL / 2));
        // A refused call does not push the next request back.
        assert!(warmup.is_due(start + WARM_INTERVAL));
        assert!(ModelWarmup::default().is_due(start));
    }

    #[test]
    fn a_stuck_worker_does_not_hold_the_call() {
        let (release, held) = mpsc::channel::<()>();
        let (finished, done) = mpsc::channel();
        detach(move || {
            let _ = held.recv();
            finished.send(()).unwrap();
        });
        // Reached while the work is still blocked.
        assert!(done.try_recv().is_err());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(10)).unwrap();
    }
}
