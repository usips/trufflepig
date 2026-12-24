//! Limits how often a background step that fails on every tick prints its error.
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A lasting error is printed again after this long.
const REPEAT_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The error printed last, with its time.
#[derive(Default)]
pub(super) struct RepeatedError {
    printed: Mutex<Option<PrintedError>>,
}

struct PrintedError {
    text: String,
    at: Instant,
}

impl RepeatedError {
    /// Prints that `step` failed, unless the same error was printed recently.
    #[expect(
        clippy::print_stderr,
        reason = "background daemon failure diagnostic on stderr"
    )]
    pub(super) fn report(&self, step: &str, error: &anyhow::Error) {
        let text = format!("{step} failed: {error:#}");
        if self.should_print(&text, Instant::now()) {
            eprintln!("trufflepig: {text}");
        }
    }

    /// Whether `text` is new, differs from the error printed last, or has lasted
    /// [`REPEAT_INTERVAL`] since; if so, records it as printed at `now`.
    fn should_print(&self, text: &str, now: Instant) -> bool {
        let mut printed = self.printed.lock().unwrap_or_else(PoisonError::into_inner);
        let recent = printed
            .as_ref()
            .is_some_and(|last| last.text == text && now.duration_since(last.at) < REPEAT_INTERVAL);
        if !recent {
            *printed = Some(PrintedError {
                text: text.to_owned(),
                at: now,
            });
        }
        !recent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_prints_when_new_changed_or_lasting() {
        let start = Instant::now();
        let errors = RepeatedError::default();
        assert!(errors.should_print("damaged", start));
        for second in 1..600 {
            let now = start + Duration::from_secs(second);
            assert!(!errors.should_print("damaged", now), "second {second}");
        }
        assert!(errors.should_print("damaged", start + REPEAT_INTERVAL));
        let later = start + REPEAT_INTERVAL + Duration::from_secs(1);
        assert!(!errors.should_print("damaged", later));
        assert!(errors.should_print("disk full", later));
        assert!(!errors.should_print("disk full", later));
    }
}
