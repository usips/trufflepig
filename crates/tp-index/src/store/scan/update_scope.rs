//! Which files a pass must stage with their facts, because what the index
//! stores for them may change. Every other file keeps its published rows
//! ([update scope](../../../docs/index-storage-contract.md#update-scope)).
use super::tree_observation::{FileSource, ObservedFile, TreeObservation};
use crate::index_error::Result;
use crate::store::contents::undamaged;
use crate::store::module_config::{self, is_module_config};
use crate::store::php_resolver::is_php_input;
use rusqlite::Connection;
use std::path::PathBuf;
use tp_extract::SourceLanguage;
use tp_kernel::path_codec::encode_path;

/// One reason to stage unchanged files; tests switch each off to prove that
/// the rebuild comparison notices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::store) enum ScopeRule {
    /// PHP resolvers derive each member's rows from the whole set.
    PhpSet,
    /// A path gained or lost the module definition that imports may name.
    ModulePaths,
    /// A configuration file that maps module names changed.
    ModuleConfigs,
    /// The Rojo project named by `trufflepig.json` changed.
    RojoProject,
}

#[cfg(test)]
thread_local! {
    /// Test switch: the rule this thread's passes ignore.
    pub(in crate::store) static TEST_DISABLED_RULE: std::cell::Cell<Option<ScopeRule>> =
        const { std::cell::Cell::new(None) };
}

impl ScopeRule {
    fn applies(self, holds: bool) -> bool {
        #[cfg(test)]
        if TEST_DISABLED_RULE.get() == Some(self) {
            return false;
        }
        holds
    }
}

/// What a pass knows about the publication it updates.
#[derive(Clone, Copy)]
pub(in crate::store) struct PublishedState {
    /// This build derives rows from facts as the publication did.
    pub(in crate::store) rows_current: bool,
    pub(in crate::store) walk_failures: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::store) enum UpdateScope {
    /// Every file: nothing is published, or this build derives other rows.
    Everything,
    /// Changed files and the sets their changes reach.
    Changed { php: bool, modules: bool },
}

impl UpdateScope {
    pub(super) fn plan(
        previous: &Connection,
        observation: &TreeObservation,
        published: PublishedState,
    ) -> Result<Self> {
        let changed: Vec<&ObservedFile> = observation
            .files
            .iter()
            .filter(|file| is_changed(file))
            .collect();
        // A pass that got here without a visible change missed its reason.
        let unexplained = changed.is_empty()
            && observation.removed.is_empty()
            && observation.walk_failures == published.walk_failures;
        if !published.rows_current || unexplained {
            return Ok(Self::Everything);
        }
        let removed = observation.removed.iter().map(|file| file.path.as_str());
        let paths: Vec<&str> = changed
            .iter()
            .map(|file| file.path.as_str())
            .chain(removed)
            .collect();
        // Damaged bytes are on disk unless `trufflepig.json` changed, which is
        // a reason of its own.
        let project = undamaged(module_config::rojo_project(previous))?
            .map(|path: PathBuf| encode_path(&path));
        let module_moved = changed.iter().any(|file| moves_module(file))
            || observation
                .removed
                .iter()
                .any(|file| file.had_source && is_module(&file.path));
        Ok(Self::Changed {
            php: ScopeRule::PhpSet.applies(paths.iter().any(|path| is_php_input(path))),
            modules: ScopeRule::ModulePaths.applies(module_moved)
                || ScopeRule::ModuleConfigs
                    .applies(paths.iter().any(|path| is_module_config(path)))
                || ScopeRule::RojoProject
                    .applies(project.is_some_and(|project| paths.contains(&project.as_str()))),
        })
    }

    pub(super) fn contains(self, file: &ObservedFile) -> bool {
        match self {
            Self::Everything => true,
            Self::Changed { php, modules } => {
                is_changed(file)
                    || php && is_php_input(&file.path)
                    || modules
                        && file
                            .published
                            .as_ref()
                            .is_some_and(|published| published.module_references)
            }
        }
    }
}

/// Whether the file's own rows may differ from the published ones. A file not
/// read yet counts as changed.
fn is_changed(file: &ObservedFile) -> bool {
    !file.stands() || matches!(file.source, FileSource::Read(_))
}

/// Whether `path` holds a module definition while its source is readable.
pub(super) fn is_module(path: &str) -> bool {
    tp_extract::source_language(path) != SourceLanguage::Text
}

/// Whether a changed file may have gained or lost its module definition.
fn moves_module(file: &ObservedFile) -> bool {
    let had_source = file
        .published
        .as_ref()
        .is_some_and(|published| published.revision.is_some());
    // A pending file's length and revision are settled only while staging.
    let unsettled = matches!(file.source, FileSource::Pending);
    is_module(&file.path) && (unsettled || had_source != file.revision.is_some())
}
