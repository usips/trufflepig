//! Cached Git registration, invalidated by local HEAD and ref storage metadata.
use super::{
    BTreeMap, Duration, Instant, Path, PathBuf, PlanId, RepoKey, RepoRegistration, Result,
    output_path, register_repository_with_overrides, remaining,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;
use tp_kernel::coded_error::{CodedContext, ErrorChain};

const REGISTRATION_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
pub struct RegistrationProbe {
    pub registration: Option<RepoRegistration>,
    pub warning: Option<String>,
    pub status: Option<String>,
}

/// Shared by request threads. No lock is held while Git runs: a root's first
/// caller probes it, callers for the same root wait for that answer, and other
/// roots proceed.
#[derive(Default)]
pub struct RepoIdentityCache {
    probes: Mutex<RegistrationProbes>,
    probed: Condvar,
}

#[derive(Default)]
struct RegistrationProbes {
    entries: HashMap<PathBuf, CachedRegistration>,
    /// Roots some caller is probing now.
    running: BTreeSet<PathBuf>,
    warned: BTreeSet<PathBuf>,
}

struct CachedRegistration {
    fingerprint: HeadFingerprint,
    overrides: BTreeMap<String, RepoKey>,
    expires: Instant,
    registration: Option<RepoRegistration>,
    status: Option<String>,
}

/// The registration a probe found, or why it found none.
type RegistrationOutcome = (Option<RepoRegistration>, Option<String>);

type HeadFingerprint = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

enum ProbeTurn {
    Cached(Box<RegistrationOutcome>),
    /// This caller must probe the root, whose stamp was read before Git runs.
    Claimed(HeadFingerprint),
}

/// Ends a probe on every exit, so a failed or panicking caller strands no waiter.
struct RunningProbe<'a> {
    cache: &'a RepoIdentityCache,
    root: &'a Path,
}

impl Drop for RunningProbe<'_> {
    fn drop(&mut self) {
        self.cache.lock().running.remove(self.root);
        self.cache.probed.notify_all();
    }
}

impl RepoIdentityCache {
    pub fn register(
        &self,
        directory: &Path,
        host: &str,
        plan_id: Option<PlanId>,
        overrides: &BTreeMap<String, RepoKey>,
        timeout: Duration,
    ) -> Result<RegistrationProbe> {
        let deadline = Instant::now() + timeout;
        let root = directory
            .canonicalize()
            .with_coded_context(|| coded!(BoardScan, "canonicalize repository root"))?;
        let (mut registration, status) = match self.cached_or_claimed(&root, overrides, deadline)? {
            ProbeTurn::Cached(outcome) => *outcome,
            ProbeTurn::Claimed(fingerprint) => {
                self.probe(&root, fingerprint, host, overrides, deadline)?
            }
        };
        if let Some(registration) = &mut registration {
            registration.host = host.to_owned();
            registration.plan_id = plan_id;
        }
        let warning = status
            .as_ref()
            .filter(|_| self.lock().warned.insert(root))
            .cloned();
        Ok(RegistrationProbe {
            registration,
            warning,
            status,
        })
    }

    /// Waits for another caller's probe of the same root before claiming one.
    fn cached_or_claimed(
        &self,
        root: &Path,
        overrides: &BTreeMap<String, RepoKey>,
        deadline: Instant,
    ) -> Result<ProbeTurn> {
        loop {
            // Read again after a wait: HEAD may have moved during that probe. A
            // commit made while Git runs leaves the older stamp, which misses later.
            let fingerprint = head_fingerprint(root);
            let mut probes = self.lock();
            if let Some(entry) = probes.entries.get(root).filter(|entry| {
                entry.expires > Instant::now()
                    && entry.overrides == *overrides
                    && entry.fingerprint == fingerprint
            }) {
                return Ok(ProbeTurn::Cached(Box::new((
                    entry.registration.clone(),
                    entry.status.clone(),
                ))));
            }
            if probes.running.insert(root.to_owned()) {
                return Ok(ProbeTurn::Claimed(fingerprint));
            }
            drop(
                self.probed
                    .wait_timeout(probes, remaining(deadline)?)
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }

    /// Runs Git for a root this caller has claimed and publishes the answer.
    fn probe(
        &self,
        root: &Path,
        fingerprint: HeadFingerprint,
        host: &str,
        overrides: &BTreeMap<String, RepoKey>,
        deadline: Instant,
    ) -> Result<RegistrationOutcome> {
        let _running = RunningProbe { cache: self, root };
        let probed =
            register_repository_with_overrides(root, host, None, overrides, remaining(deadline)?);
        let (registration, status) = match probed {
            Ok(registration) => (registration, None),
            Err(error) => (
                None,
                Some(format!("repository registration: {}", ErrorChain(&error))),
            ),
        };
        self.lock().entries.insert(
            root.to_owned(),
            CachedRegistration {
                fingerprint,
                overrides: overrides.clone(),
                expires: Instant::now() + REGISTRATION_TTL,
                registration: registration.clone(),
                status: status.clone(),
            },
        );
        Ok((registration, status))
    }

    fn lock(&self) -> MutexGuard<'_, RegistrationProbes> {
        self.probes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn head_fingerprint(root: &Path) -> HeadFingerprint {
    let Some(git_dir) = local_git_dir(root) else {
        return Vec::new();
    };
    let common = bounded_metadata(&git_dir.join("commondir"))
        .map(output_path)
        .map(|path| git_dir.join(path))
        .and_then(|path| path.canonicalize().ok())
        .unwrap_or_else(|| git_dir.clone());
    let mut paths = vec![
        git_dir.join("HEAD"),
        common.join("packed-refs"),
        common.join("config"),
        common.join("shallow"),
        common.join("reftable/tables.list"),
    ];
    if let Some(head) =
        bounded_metadata(&git_dir.join("HEAD")).and_then(|bytes| String::from_utf8(bytes).ok())
        && let Some(reference) = head.trim().strip_prefix("ref: ")
    {
        paths.push(common.join(reference));
    }
    paths
        .into_iter()
        .map(|path| {
            let stamp = std::fs::metadata(&path).ok().and_then(|metadata| {
                metadata
                    .modified()
                    .ok()
                    .map(|modified| (modified, metadata.len()))
            });
            (path, stamp)
        })
        .collect()
}

fn local_git_dir(root: &Path) -> Option<PathBuf> {
    for ancestor in root.ancestors() {
        let path = ancestor.join(".git");
        if path.is_dir() {
            return path.canonicalize().ok();
        }
        if path.is_file() {
            let bytes = bounded_metadata(&path)?;
            let git_dir = output_path(bytes.strip_prefix(b"gitdir: ")?.to_vec());
            return ancestor.join(git_dir).canonicalize().ok();
        }
    }
    root.join("HEAD").is_file().then(|| root.to_owned())
}

fn bounded_metadata(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    if !std::fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let mut bytes = Vec::with_capacity(128);
    std::fs::File::open(path)
        .ok()?
        .take(4097)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= 4096).then_some(bytes)
}

#[cfg(test)]
mod tests;
