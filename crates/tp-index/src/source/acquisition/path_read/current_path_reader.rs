//! A current-path request resolves every component relative to one held directory.
use super::{PathResultStorage, acquire_path_continuation, acquire_path_with_storage};
use crate::{
    index_error::Result,
    search::InvocationDirectory,
    source::{AcquiredSource, SourceSide, acquisition::is_current_path_target, read_contained_at},
};
use std::{
    fs::File,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use tp_kernel::coded_error::CodedContext;
use tp_runtime::{query_deadline::QueryDeadline, workspace_config::MemberIdentity};

pub struct CurrentPathReader<'a> {
    pub(super) root: &'a Path,
    directory: File,
    pub(super) hints: Option<IndexHints<'a>>,
}

pub(super) struct IndexHints<'a> {
    pub cache: &'a Path,
    pub deadline: &'a QueryDeadline,
}

impl<'a> CurrentPathReader<'a> {
    /// Pin the selected canonical checkout. Workspace callers also supply the
    /// identity captured when the configured member or worktree was selected.
    pub fn open(root: &'a Path, owner: Option<&MemberIdentity>) -> Result<Self> {
        let selected = root.symlink_metadata()?;
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)
            .with_coded_context(|| coded!(SourceUnavailable, "cannot open repository root"))?;
        let held = directory.metadata()?;
        if selected.dev() != held.dev()
            || selected.ino() != held.ino()
            || root.canonicalize()? != root
            || owner.is_some_and(|id| id.device != held.dev() || id.inode != held.ino())
        {
            return Err(coded!(InvalidRoot, "selected repository root changed").into());
        }
        Ok(Self {
            root,
            directory,
            hints: None,
        })
    }

    /// Permit a bounded published-index lookup only when diagnosing a missing path.
    pub fn with_index_hints(mut self, cache: &'a Path, deadline: &'a QueryDeadline) -> Self {
        self.hints = Some(IndexHints { cache, deadline });
        self
    }

    /// Read a current file or validate its continuation without storing results.
    pub fn acquire(
        &self,
        target: &str,
        side: Option<SourceSide>,
        origin: &InvocationDirectory,
    ) -> Result<AcquiredSource> {
        if !is_current_path_target(target) {
            return Err(coded!(
                InvalidTarget,
                "cache-independent reads require a current path target"
            )
            .into());
        }
        if side.is_some() {
            return Err(coded!(InvalidSide, "current path reads have no historical side").into());
        }
        if let Some(cursor) = target.strip_prefix("read:") {
            let (identity, offset) = cursor
                .rsplit_once('@')
                .with_coded_context(|| coded!(InvalidCursor, "expected read:HANDLE@BYTE_OFFSET"))?;
            let offset = offset
                .parse::<usize>()
                .with_coded_context(|| coded!(InvalidCursor, "invalid byte offset"))?;
            return acquire_path_continuation(self, identity, offset);
        }
        acquire_path_with_storage(self, target, origin, PathResultStorage::Disabled)
    }

    pub(super) fn read(&self, relative: &Path, limit: usize) -> Result<Vec<u8>> {
        read_contained_at(&self.directory, relative, limit)
    }
}
