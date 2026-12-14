//! Runtime Git version checks for tests that need a newer Git than the
//! product requires. A test whose Git is missing or too old prints why on
//! stderr and returns early, so the build never probes tools on `PATH`.
use std::{process::Command, sync::OnceLock};

/// Parsed `(major, minor)` Git version.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct GitVersion {
    major: u32,
    minor: u32,
}

fn installed() -> Option<GitVersion> {
    static VERSION: OnceLock<Option<GitVersion>> = OnceLock::new();
    *VERSION.get_or_init(|| {
        let output = Command::new("git").arg("--version").output().ok()?;
        output
            .status
            .success()
            .then(|| parse(&output.stdout))
            .flatten()
    })
}

/// True when the installed Git is at least `major.minor`; otherwise reports
/// the skipped `test` on stderr.
#[expect(
    clippy::print_stderr,
    reason = "test skip notice emitted by test-only harness"
)]
pub fn at_least(major: u32, minor: u32, test: &str) -> bool {
    let found = installed();
    let target = GitVersion { major, minor };
    let supported = found.is_some_and(|version| version >= target);
    if !supported {
        let found = found.map_or("none".to_owned(), |v| format!("{}.{}", v.major, v.minor));
        eprintln!("skipped {test}: requires Git >={major}.{minor} (found {found})");
    }
    supported
}

fn parse(bytes: &[u8]) -> Option<GitVersion> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut parts = text.split_whitespace().nth(2)?.split('.');
    Some(GitVersion {
        major: parts.next()?.parse().ok()?,
        minor: parts.next()?.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_version_parses_vendor_suffixes_and_rejects_invalid_output() {
        assert_eq!(
            parse(b"git version 2.55.0.vendor\n"),
            Some(GitVersion {
                major: 2,
                minor: 55
            })
        );
        assert_eq!(parse(b"git version two.55"), None);
        assert_eq!(parse(&[0xff]), None);
    }
}
