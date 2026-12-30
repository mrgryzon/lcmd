//! Multi-rename: masks, search and replace, case, steps, scripts, plans and undo.
//!
//! - [`RenamePipeline`]: steps ([`RenameSpec`], each with name and extension masks,
//!   counter, search and replace and case) and an optional Rhai script; compile it
//!   with a [`ScriptEngine`] and build a [`RenamePlan`] for the items in the order
//!   the caller wants (the counter follows it, see [`order`]).
//! - [`RenamePlan`]: the new names, with an error per item; [`RenameLog`] executes
//!   plans and undoes the last batch, [`MultiRename`] and [`UndoMultiRename`] do so
//!   as jobs. A new name with `/` moves the item into
//!   (created) folders below its folder, never outside it (see [`paths`]).
//! - [`RenameConfig`]: named presets and scripts saved in the configuration.
//!
//! The mask syntax is described in `docs/MULTI_RENAME.md`.

mod changed;
mod counter;
mod execute;
mod job;
mod mask;
mod media;
mod paths;
mod pipeline;
mod preset;
mod samples;
mod search;

#[cfg(test)]
pub(crate) use mask::MASK_VARIABLES;
#[cfg(test)]
pub(crate) use pipeline::SCRIPT_VARIABLES;

pub mod order;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use changed::changed_span;
pub use counter::RenameCounter;
pub use job::{MultiRename, RenameResult, RenameResults, UndoMultiRename};
pub use mask::{Mask, MaskError};
pub use media::{MediaCache, MediaKey, MediaOutcome, read_media, read_media_batch};
pub use pipeline::{CompiledPipeline, MaskPart, PipelineError, RenamePipeline};
pub use preset::{
    DEFAULT_PRESET_NAME, PresetError, RenameConfig, RenamePreset, RenameScript, RenameStepConfig,
};
pub use samples::{SAMPLE_PREFIX, sample_presets, sample_scripts};
pub use search::{MissingGroup, SearchError, SearchReplace};

use execute::{Change, End, Unwatched};

use crate::i18n::{Fill, gettext, ngettext};
use crate::script::ScriptEngine;
use crate::vfs::FsInfo;
use crate::{Entry, Location, VfsRegistry};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenameCase {
    Lower,
    Upper,
    Title,
    /// Also what an unknown value in the configuration means.
    #[default]
    #[serde(other)]
    Keep,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionMode {
    Rename,
    /// Also what an unknown value in the configuration means.
    #[default]
    #[serde(other)]
    Preserve,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameSpec {
    /// Name mask (see `docs/MULTI_RENAME.md`).
    pub mask: String,
    /// Extension mask; `None` keeps the extension (unless `extension_mode` renames).
    pub extension_mask: Option<String>,
    pub counter: RenameCounter,
    pub search_replace: Option<SearchReplace>,
    /// Applied to the name after search and replace (not to the extension).
    pub case: RenameCase,
    pub extension_mode: ExtensionMode,
    /// Search and replace also covers the extension.
    pub search_extension: bool,
    /// "Subst.": search and replace replaces the whole name with the replacement.
    pub substitute: bool,
    /// "1x": search and replace changes only the first match of each search.
    pub first_only: bool,
}

impl Default for RenameSpec {
    fn default() -> Self {
        Self {
            mask: "[N]".into(),
            extension_mask: None,
            counter: RenameCounter::default(),
            search_replace: None,
            case: RenameCase::Keep,
            extension_mode: ExtensionMode::Preserve,
            search_extension: false,
            substitute: false,
            first_only: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameItem {
    pub from: PathBuf,
    pub to: PathBuf,
    pub error: Option<String>,
    /// Why the item keeps its name although the pipeline would change it: the
    /// file lacks a value the name needs. Not an error of the plan.
    pub skipped: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenamePlan {
    pub items: Vec<RenameItem>,
}

#[derive(Debug, Error)]
pub enum RenameError {
    #[error("{}", crate::i18n::gettext("rename plan contains invalid entries: {list}").fill(&[("list", .0)]))]
    Invalid(String),
    #[error("{}", io_message(.path, .source))]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{primary}; {}", rollback_details(.failures, .kept_dirs, *.still_renamed))]
    Rollback {
        #[source]
        primary: Box<RenameError>,
        failures: Vec<RenameRollbackFailure>,
        /// Folders the batch created that could not be removed again.
        kept_dirs: Vec<PathBuf>,
        /// How many items keep their new names because the rollback was cancelled.
        still_renamed: usize,
    },
    #[error("{}", crate::i18n::gettext("nothing to undo"))]
    NothingToUndo,
    #[error("{}", crate::i18n::gettext("the rename was cancelled"))]
    Cancelled,
}

/// The sentence for a path that another program holds (Windows), as other jobs
/// say it; `None` for any other error.
fn in_use_message(path: &Path, error: &std::io::Error, windows: bool) -> Option<String> {
    crate::error::is_in_use_for(error, windows).then(|| {
        // Translators: another program has the file {path} open, so it cannot be changed.
        crate::i18n::gettext("“{path}” is in use by another program.")
            .fill(&[("path", &path.display())])
    })
}

/// What [`RenameError::Io`] says.
fn io_message(path: &Path, error: &std::io::Error) -> String {
    in_use_message(path, error, cfg!(windows)).unwrap_or_else(|| {
        crate::i18n::gettext("could not rename {path}: {error}")
            .fill(&[("path", &path.display()), ("error", &error)])
    })
}

#[derive(Debug, Error)]
#[error("{} -> {}: {source}", from.display(), to.display())]
pub struct RenameRollbackFailure {
    pub from: PathBuf,
    pub to: PathBuf,
    #[source]
    pub source: std::io::Error,
}

fn rollback_details(
    failures: &[RenameRollbackFailure],
    kept_dirs: &[PathBuf],
    still_renamed: usize,
) -> String {
    let mut parts = Vec::new();
    if !failures.is_empty() {
        // Translators: {list} is a semicolon-separated list of failed renames.
        parts.push(
            gettext("rollback failed: {list}").fill(&[(
                "list",
                &failures
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            )]),
        );
    }
    if !kept_dirs.is_empty() {
        // Translators: {list} is a comma-separated list of folder paths.
        parts
            .push(gettext("created folders kept: {list}").fill(&[("list", &path_list(kept_dirs))]));
    }
    if still_renamed > 0 {
        parts.push(ngettext(
            "rollback cancelled: {n} item keeps its new name",
            "rollback cancelled: {n} items keep their new names",
            still_renamed as u64,
        ));
    }
    parts.join("; ")
}

fn path_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameRecord {
    pub changes: Vec<(PathBuf, PathBuf)>,
    /// Folders the batch created for new names with `/`, outermost first; undo
    /// removes them again when they are empty.
    pub created_dirs: Vec<PathBuf>,
}

impl RenameRecord {
    /// The changes that undo the batch.
    fn reversed(&self) -> Result<Vec<Change>, RenameError> {
        self.changes
            .iter()
            .map(|(from, to)| Change::new(to.clone(), from.clone(), from))
            .collect()
    }

    /// Lines "old name → new name" of the batch, for display, copying or saving.
    pub fn result_list(&self) -> String {
        result_list(self.changes.iter().map(|(from, to)| (from, to)))
    }
}

/// What [`RenameLog::undo_last`] left behind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameUndoReport {
    /// Folders the batch had created that are no longer empty (or no longer plain
    /// folders), so undo kept them.
    pub kept_dirs: Vec<PathBuf>,
}

impl RenameUndoReport {
    /// A sentence for the status line.
    pub fn message(&self) -> String {
        match self.kept_dirs.as_slice() {
            [] => gettext("Last rename undone"),
            // Translators: {folder} is a folder path.
            [dir] => {
                gettext("Last rename undone; the folder {folder} was kept because it is not empty")
                    .fill(&[("folder", &dir.display())])
            }
            // Translators: {list} is a comma-separated list of folder paths.
            dirs => ngettext(
                "Last rename undone; {n} folder was kept because it is not empty: {list}",
                "Last rename undone; {n} folders were kept because they are not empty: {list}",
                dirs.len() as u64,
            )
            .fill(&[("list", &path_list(dirs))]),
        }
    }
}

/// The performed batches, newest last. The caller owns it, so it can outlive the
/// dialog that applied a plan and a later dialog can still undo.
#[derive(Default)]
pub struct RenameLog {
    records: Vec<RenameRecord>,
}

impl RenameLog {
    /// The performed batches, oldest first.
    pub fn records(&self) -> &[RenameRecord] {
        &self.records
    }

    /// The batch [`Self::undo_last`] would undo.
    pub fn last_record(&self) -> Option<&RenameRecord> {
        self.records.last()
    }

    pub fn can_undo(&self) -> bool {
        !self.records.is_empty()
    }

    pub fn apply(&mut self, plan: &RenamePlan) -> Result<(), RenameError> {
        self.apply_with(plan, &crate::LocalVfs)
    }

    /// [`Self::apply`] with `local` as the backend of the local files (the
    /// registry's [`VfsRegistry::local`]: in an elevated session the elevation
    /// helper renames and checks the paths).
    pub fn apply_with(
        &mut self,
        plan: &RenamePlan,
        local: &dyn crate::Vfs,
    ) -> Result<(), RenameError> {
        let record = plan.execute_with_fs(paths::RenameFs(local))?;
        self.records.push(record);
        Ok(())
    }

    /// Restores the last batch and removes the folders it created when they are
    /// empty; the report lists the ones that were kept. On failure the batch stays
    /// in the log.
    pub fn undo_last(&mut self) -> Result<RenameUndoReport, RenameError> {
        self.undo_last_with(&crate::LocalVfs)
    }

    /// [`Self::undo_last`] with `local` as the backend of the local files (see
    /// [`Self::apply_with`]).
    pub fn undo_last_with(
        &mut self,
        local: &dyn crate::Vfs,
    ) -> Result<RenameUndoReport, RenameError> {
        let fs = paths::RenameFs(local);
        let Some(record) = self.records.last().cloned() else {
            return Err(RenameError::NothingToUndo);
        };
        let (result, end) =
            job::take_back(fs, &record, &mut |from, to| fs.rename(from, to), &Unwatched);
        self.settle(&record, result.record);
        match end {
            End::Complete => Ok(RenameUndoReport {
                kept_dirs: result.kept_dirs,
            }),
            End::Cancelled => Err(RenameError::Cancelled),
            End::Failed(error) => Err(error),
        }
    }
}

impl RenameItem {
    /// The new name relative to the item's folder (`sub/name.txt` when the item
    /// moves into a subfolder), for display.
    pub fn new_name(&self) -> String {
        paths::relative_name(&self.from, &self.to)
    }
}

/// The file-system description of a folder from the default registry (local folders
/// with their mount's rules, archives, unsupported locations).
fn default_info(location: &Location) -> FsInfo {
    static REGISTRY: OnceLock<VfsRegistry> = OnceLock::new();
    REGISTRY.get_or_init(VfsRegistry::default).info(location)
}

impl RenamePlan {
    /// The plan of one step on the default engine (UTC dates, no local time).
    #[allow(clippy::needless_pass_by_value)]
    pub fn build(entries: &[Entry], spec: RenameSpec) -> Self {
        Self::build_pipeline(entries, &RenamePipeline::single(spec), default_engine())
    }

    /// The plan of `pipeline` for `entries`, in this order. A pipeline that does not
    /// compile gives every item the error. File systems are described by the default
    /// registry (see [`Self::build_compiled_with`]).
    pub fn build_pipeline(
        entries: &[Entry],
        pipeline: &RenamePipeline,
        engine: &ScriptEngine,
    ) -> Self {
        Self::build_pipeline_with(entries, pipeline, engine, &default_info)
    }

    /// [`Self::build_pipeline`] with the file-system descriptions of `info_of`.
    pub fn build_pipeline_with(
        entries: &[Entry],
        pipeline: &RenamePipeline,
        engine: &ScriptEngine,
        info_of: &dyn Fn(&Location) -> FsInfo,
    ) -> Self {
        match pipeline.compile(engine) {
            Ok(compiled) => Self::build_compiled_with(entries, &compiled, info_of),
            Err(error) => Self {
                items: entries
                    .iter()
                    .map(|entry| {
                        let from = match &entry.location {
                            crate::Location::Local(path) => path.clone(),
                            _ => PathBuf::new(),
                        };
                        RenameItem {
                            to: from.clone(),
                            from,
                            error: Some(error.to_string()),
                            skipped: None,
                        }
                    })
                    .collect(),
            },
        }
    }

    /// The plan of an already compiled pipeline (reuse it while the user only
    /// changes the item list or the order).
    pub fn build_compiled(entries: &[Entry], pipeline: &CompiledPipeline) -> Self {
        Self::build_compiled_with(entries, pipeline, &default_info)
    }

    /// [`Self::build_compiled`] with the file-system descriptions of `info_of`
    /// (`|location| registry.info(location)`; asked once per folder). They decide the
    /// name rules, case sensitivity, path separators and the policy checks
    /// ([`FsOperation::Rename`](crate::FsOperation::Rename), and
    /// [`FsOperation::CreateDir`](crate::FsOperation::CreateDir) for new folders).
    /// Only local items can be renamed; others get the policy's reason or "works only
    /// in local folders".
    pub fn build_compiled_with(
        entries: &[Entry],
        pipeline: &CompiledPipeline,
        info_of: &dyn Fn(&Location) -> FsInfo,
    ) -> Self {
        let names = pipeline.new_names(entries, None);
        Self {
            items: paths::plan_items(entries, names, info_of),
        }
    }

    /// [`Self::build_compiled_with`] for a pipeline that
    /// [uses photo, music or video details](CompiledPipeline::uses_media);
    /// `media` must hold those of every local item.
    pub fn build_compiled_media(
        entries: &[Entry],
        pipeline: &CompiledPipeline,
        info_of: &dyn Fn(&Location) -> FsInfo,
        media: &MediaCache,
    ) -> Self {
        let names = pipeline.new_names(entries, Some(media));
        Self {
            items: paths::plan_items(entries, names, info_of),
        }
    }

    /// Lines "old name → new name" for the items that change, for display or saving.
    pub fn result_list(&self) -> String {
        result_list(
            self.items
                .iter()
                .filter(|item| item.from != item.to)
                .map(|item| (&item.from, &item.to)),
        )
    }

    pub fn is_valid(&self) -> bool {
        !self.items.is_empty() && self.items.iter().all(|item| item.error.is_none())
    }

    /// Renames the items, creating the folders new names with `/` need. Each change
    /// stays below the item's folder; the folder chain is checked again right before
    /// every step. On failure everything done so far is rolled back and the created
    /// folders are removed. [`MultiRename`] does the same as a job.
    pub fn execute(&self) -> Result<RenameRecord, RenameError> {
        self.execute_with_fs(paths::RenameFs::NATIVE)
    }

    fn execute_with_fs(&self, fs: paths::RenameFs<'_>) -> Result<RenameRecord, RenameError> {
        self.execute_in(fs, &mut |from, to| fs.rename(from, to))
    }

    #[cfg(test)]
    fn execute_with(
        &self,
        rename: &mut impl FnMut(&Path, &Path) -> std::io::Result<()>,
    ) -> Result<RenameRecord, RenameError> {
        self.execute_in(paths::RenameFs::NATIVE, rename)
    }

    fn execute_in(
        &self,
        fs: paths::RenameFs<'_>,
        rename: &mut impl FnMut(&Path, &Path) -> std::io::Result<()>,
    ) -> Result<RenameRecord, RenameError> {
        let (result, end) = job::apply(fs, self, rename, &Unwatched);
        match end {
            End::Complete => Ok(result.record.unwrap_or_default()),
            End::Cancelled => Err(RenameError::Cancelled),
            End::Failed(error) => Err(error),
        }
    }

    /// The renames of a valid plan.
    fn changes(&self) -> Result<Vec<Change>, RenameError> {
        if !self.is_valid() {
            let message = self
                .items
                .iter()
                .filter_map(|item| item.error.as_deref())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(RenameError::Invalid(message));
        }
        self.items
            .iter()
            .filter(|item| item.from != item.to)
            .map(|item| Change::new(item.from.clone(), item.to.clone(), &item.from))
            .collect()
    }
}

fn default_engine() -> &'static ScriptEngine {
    static ENGINE: OnceLock<ScriptEngine> = OnceLock::new();
    ENGINE.get_or_init(ScriptEngine::new)
}

fn result_list<'a>(changes: impl Iterator<Item = (&'a PathBuf, &'a PathBuf)>) -> String {
    let mut text = String::new();
    for (from, to) in changes {
        let old = from
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let _ = writeln!(text, "{old} \u{2192} {}", paths::relative_name(from, to));
    }
    text
}

fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(0) | None => (name, ""),
        Some(index) => (&name[..index], &name[index + 1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attrs, EntryKind, Location};
    use proptest::prelude::*;
    use std::collections::HashSet;
    use std::fs;
    use std::time::UNIX_EPOCH;

    fn entry(path: &Path) -> Entry {
        Entry {
            name: path.file_name().unwrap_or_default().to_os_string(),
            location: Location::local(path),
            kind: EntryKind::File,
            size: Some(0),
            modified: Some(UNIX_EPOCH),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        }
    }

    fn basic_spec(mask: &str) -> RenameSpec {
        RenameSpec {
            mask: mask.into(),
            ..RenameSpec::default()
        }
    }

    #[test]
    fn mask_tokens_and_counter_are_rendered() {
        let temp = tempfile::tempdir().unwrap();
        let entries = ["first.txt", "second.txt", "third.txt"]
            .iter()
            .map(|name| entry(&temp.path().join(name)))
            .collect::<Vec<_>>();
        let plan = RenamePlan::build(
            &entries,
            RenameSpec {
                mask: "photo_[C:3]_[N1-2].[E]".into(),
                ..RenameSpec::default()
            },
        );
        assert_eq!(
            plan.items
                .iter()
                .map(|item| item.to.file_name().unwrap().to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            ["photo_001_fi.txt", "photo_002_se.txt", "photo_003_th.txt"]
        );
    }

    #[test]
    fn search_regex_case_and_extension_are_applied() {
        let temp = tempfile::tempdir().unwrap();
        let entries = vec![entry(&temp.path().join("Old-name.TxT"))];
        let plan = RenamePlan::build(
            &entries,
            RenameSpec {
                mask: "[N]".into(),
                search_replace: Some(SearchReplace {
                    search: "old".into(),
                    replace: "new".into(),
                    regex: false,
                    case_sensitive: false,
                }),
                case: RenameCase::Upper,
                extension_mode: ExtensionMode::Preserve,
                ..RenameSpec::default()
            },
        );
        assert_eq!(plan.items[0].to.file_name().unwrap(), "NEW-NAME.TxT");
        let regex_plan = RenamePlan::build(
            &entries,
            RenameSpec {
                mask: "[N]".into(),
                search_replace: Some(SearchReplace {
                    search: "[a-z]+".into(),
                    replace: "item".into(),
                    regex: true,
                    case_sensitive: true,
                }),
                ..RenameSpec::default()
            },
        );
        assert_eq!(
            regex_plan.items[0].to.file_name().unwrap(),
            "Oitem-item.TxT"
        );
    }

    #[test]
    fn validates_regex_illegal_separator_and_component_length() {
        let temp = tempfile::tempdir().unwrap();
        let entries = vec![entry(&temp.path().join("input"))];
        let bad_regex = RenamePlan::build(
            &entries,
            RenameSpec {
                mask: "[N]".into(),
                search_replace: Some(SearchReplace {
                    search: "[".into(),
                    replace: String::new(),
                    regex: true,
                    case_sensitive: true,
                }),
                ..RenameSpec::default()
            },
        );
        assert!(
            bad_regex.items[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("regular expression"))
        );
        // A separator moves the item into a subfolder (see `paths::tests`).
        let separator = RenamePlan::build(&entries, basic_spec("nested/name"));
        assert_eq!(separator.items[0].error, None);
        assert_eq!(
            separator.items[0].to,
            temp.path().join("nested").join("name")
        );
        assert_eq!(
            separator.items[0].new_name(),
            Path::new("nested").join("name").display().to_string()
        );
        for name in ["bad\0name", "nested/bad\0name"] {
            let plan = RenamePlan::build(&entries, basic_spec(name));
            assert!(
                plan.items[0]
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("not allowed")),
                "{:?}",
                plan.items[0].error
            );
        }
        let too_long = RenamePlan::build(&entries, basic_spec(&"x".repeat(256)));
        assert!(
            too_long.items[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("at most 255"))
        );
    }

    #[test]
    fn extension_mask_is_independent_from_base_mask() {
        let temp = tempfile::tempdir().unwrap();
        let entries = vec![entry(&temp.path().join("image.jpeg"))];
        let plan = RenamePlan::build(
            &entries,
            RenameSpec {
                mask: "photo_[N]".into(),
                extension_mask: Some("webp".into()),
                extension_mode: ExtensionMode::Rename,
                ..RenameSpec::default()
            },
        );
        assert_eq!(plan.items[0].to.file_name().unwrap(), "photo_image.webp");
    }

    #[test]
    fn detects_duplicate_and_external_collisions() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("one.txt");
        let second = temp.path().join("two.txt");
        let occupied = temp.path().join("occupied.txt");
        fs::write(&first, "").unwrap();
        fs::write(&second, "").unwrap();
        fs::write(&occupied, "").unwrap();
        let entries = vec![entry(&first), entry(&second)];
        assert!(
            RenamePlan::build(&entries, basic_spec("same"))
                .items
                .iter()
                .all(|item| item.error.is_some())
        );
        let collision = RenamePlan::build(&entries[..1], basic_spec("occupied"));
        assert_eq!(
            collision.items[0].error.as_deref(),
            Some("A file or folder with the new name already exists")
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_filename_is_rejected_without_changing_bytes() {
        use std::os::unix::ffi::OsStringExt;

        let temp = tempfile::tempdir().unwrap();
        let source = temp
            .path()
            .join(std::ffi::OsString::from_vec(b"bad-\xff.txt".to_vec()));
        fs::write(&source, b"original").unwrap();
        for mask in ["[N]", "renamed_[C]"] {
            let plan = RenamePlan::build(&[entry(&source)], basic_spec(mask));
            assert_eq!(plan.items[0].from, source);
            assert_eq!(plan.items[0].to, source);
            assert_eq!(
                plan.items[0].error.as_deref(),
                Some("filename is not valid UTF-8")
            );
            assert!(!plan.is_valid());
            assert!(matches!(plan.execute(), Err(RenameError::Invalid(_))));
        }
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_parent_is_preserved_but_cannot_be_used_in_masks() {
        use std::os::unix::ffi::OsStringExt;

        let temp = tempfile::tempdir().unwrap();
        let parent = temp
            .path()
            .join(std::ffi::OsString::from_vec(b"dir-\xff".to_vec()));
        fs::create_dir(&parent).unwrap();
        let source = parent.join("source.txt");
        fs::write(&source, b"original").unwrap();
        let plan = RenamePlan::build(&[entry(&source)], basic_spec("renamed"));
        assert!(plan.is_valid());
        assert_eq!(plan.items[0].to, parent.join("renamed.txt"));
        for spec in [
            basic_spec("[P]_[N]"),
            RenameSpec {
                extension_mask: Some("[P]".into()),
                ..basic_spec("[N]")
            },
        ] {
            let plan = RenamePlan::build(&[entry(&source)], spec);
            assert_eq!(
                plan.items[0].error.as_deref(),
                Some("parent folder name is not valid UTF-8")
            );
        }
    }

    #[test]
    fn staging_failure_reports_primary_and_all_rollback_failures() {
        let temp = tempfile::tempdir().unwrap();
        let entries = ["one", "two", "three"].map(|name| entry(&temp.path().join(name)));
        let plan = RenamePlan::build(&entries, basic_spec("renamed_[C]"));
        for item in &plan.items {
            fs::write(&item.from, b"original").unwrap();
        }
        let mut calls = 0;
        let error = plan
            .execute_with(&mut |from, to| {
                calls += 1;
                match calls {
                    1 | 2 => fs::rename(from, to),
                    3 => Err(std::io::Error::other("primary staging failure")),
                    _ => Err(std::io::Error::other("injected rollback failure")),
                }
            })
            .unwrap_err();
        let message = error.to_string();
        let RenameError::Rollback {
            primary, failures, ..
        } = error
        else {
            panic!("expected typed rollback error");
        };
        assert!(matches!(*primary, RenameError::Io { .. }));
        assert_eq!(failures.len(), 2);
        assert_eq!(calls, 5);
        for failure in failures {
            assert!(message.contains(&failure.from.display().to_string()));
            assert!(message.contains(&failure.to.display().to_string()));
            assert_eq!(fs::read(failure.from).unwrap(), b"original");
        }
        assert!(message.contains("primary staging failure"));
        assert!(message.contains("injected rollback failure"));
    }

    #[test]
    fn commit_failure_rolls_back_a_partially_completed_swap() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();
        let plan = RenamePlan {
            items: vec![
                RenameItem {
                    from: a.clone(),
                    to: b.clone(),
                    error: None,
                    skipped: None,
                },
                RenameItem {
                    from: b.clone(),
                    to: a.clone(),
                    error: None,
                    skipped: None,
                },
            ],
        };
        let mut calls = 0;
        let error = plan
            .execute_with(&mut |from, to| {
                calls += 1;
                if calls == 4 {
                    Err(std::io::Error::other("primary commit failure"))
                } else {
                    fs::rename(from, to)
                }
            })
            .unwrap_err();
        assert!(matches!(error, RenameError::Io { .. }));
        assert_eq!(fs::read(&a).unwrap(), b"A");
        assert_eq!(fs::read(&b).unwrap(), b"B");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[test]
    fn failed_swap_rollback_preserves_stranded_and_staged_files() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();
        let plan = RenamePlan {
            items: vec![
                RenameItem {
                    from: a.clone(),
                    to: b.clone(),
                    error: None,
                    skipped: None,
                },
                RenameItem {
                    from: b.clone(),
                    to: a,
                    error: None,
                    skipped: None,
                },
            ],
        };
        let mut calls = 0;
        let error = plan
            .execute_with(&mut |from, to| {
                calls += 1;
                if calls == 4 || calls == 5 {
                    Err(std::io::Error::other(format!("injected failure {calls}")))
                } else {
                    fs::rename(from, to)
                }
            })
            .unwrap_err();
        let message = error.to_string();
        let RenameError::Rollback { failures, .. } = error else {
            panic!("expected typed rollback error");
        };
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[1].source.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&b).unwrap(), b"A");
        assert_eq!(fs::read(&failures[1].from).unwrap(), b"B");
        assert!(message.contains("injected failure 4"));
        assert!(message.contains("injected failure 5"));
        assert!(message.contains("staged file preserved"));
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_counts_as_an_existing_collision() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.txt");
        let occupied = temp.path().join("target.txt");
        fs::write(&source, "").unwrap();
        std::os::unix::fs::symlink(temp.path().join("missing"), &occupied).unwrap();
        let plan = RenamePlan::build(&[entry(&source)], basic_spec("target"));
        assert_eq!(
            plan.items[0].error.as_deref(),
            Some("A file or folder with the new name already exists")
        );
    }

    #[test]
    fn swap_and_undo_restore_original_files() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a.txt");
        let b = temp.path().join("b.txt");
        fs::write(&a, "A").unwrap();
        fs::write(&b, "B").unwrap();
        let plan = RenamePlan {
            items: vec![
                RenameItem {
                    from: a.clone(),
                    to: b.clone(),
                    error: None,
                    skipped: None,
                },
                RenameItem {
                    from: b.clone(),
                    to: a.clone(),
                    error: None,
                    skipped: None,
                },
            ],
        };
        let mut log = RenameLog::default();
        log.apply(&plan).unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "B");
        assert_eq!(fs::read_to_string(&b).unwrap(), "A");
        log.undo_last().unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "A");
        assert_eq!(fs::read_to_string(&b).unwrap(), "B");
    }

    #[test]
    fn date_tokens_have_utc_calendar_values() {
        let mut item = entry(Path::new("/nonexistent-lcmd/a.txt"));
        item.modified = Some(UNIX_EPOCH + std::time::Duration::from_hours(473_352));
        let plan = RenamePlan::build(&[item], basic_spec("[Y]-[M]-[D]_[h][m][s]"));
        assert_eq!(
            plan.items[0].to.file_name().unwrap(),
            "2024-01-01_000000.txt"
        );
    }

    #[test]
    fn result_lists_name_the_changes() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a.txt");
        let b = temp.path().join("b.txt");
        fs::write(&a, "").unwrap();
        fs::write(&b, "").unwrap();
        let plan = RenamePlan::build(&[entry(&a), entry(&b)], basic_spec("n[C]"));
        let expected = "a.txt \u{2192} n001.txt\nb.txt \u{2192} n002.txt\n";
        assert_eq!(plan.result_list(), expected);
        let mut log = RenameLog::default();
        assert!(log.last_record().is_none());
        log.apply(&plan).unwrap();
        assert_eq!(log.records().len(), 1);
        assert_eq!(log.last_record().unwrap().result_list(), expected);
        // A log outlives plans and can undo from a later owner.
        log.undo_last().unwrap();
        assert_eq!(log.records(), []);
        assert!(a.exists() && b.exists());
    }

    proptest! {
        #[test]
        fn valid_counter_masks_always_produce_unique_names(count in 1usize..20) {
            let temp = tempfile::tempdir().unwrap();
            let entries = (0..count)
                .map(|index| entry(&temp.path().join(format!("{index}.dat"))))
                .collect::<Vec<_>>();
            let plan = RenamePlan::build(&entries, basic_spec("renamed_[C]"));
            prop_assert!(plan.items.iter().all(|item| item.error.is_none()));
            let names = plan.items.iter().map(|item| item.to.clone()).collect::<HashSet<_>>();
            prop_assert_eq!(names.len(), count);
        }

        #[test]
        fn rename_then_undo_restores_generated_files(contents in prop::collection::vec(any::<u8>(), 1..8)) {
            let temp = tempfile::tempdir().unwrap();
            let mut entries = Vec::new();
            let mut originals = Vec::new();
            for (index, content) in contents.iter().enumerate() {
                let path = temp.path().join(format!("source-{index}.dat"));
                fs::write(&path, [*content]).unwrap();
                originals.push((path.clone(), [*content]));
                entries.push(entry(&path));
            }
            let plan = RenamePlan::build(&entries, basic_spec("batch_[C]"));
            prop_assert!(plan.is_valid());
            let mut log = RenameLog::default();
            log.apply(&plan).unwrap();
            log.undo_last().unwrap();
            for (path, expected) in originals {
                prop_assert_eq!(fs::read(path).unwrap(), expected);
            }
        }
    }

    /// Windows says in the system's language that a file is in use, or that a
    /// part of it is locked; lcmd has its own sentence for both.
    #[test]
    fn a_path_in_use_is_said_in_our_words() {
        let path = Path::new("folder/a.txt");
        for code in [32, 33] {
            let error = std::io::Error::from_raw_os_error(code);
            assert_eq!(
                in_use_message(path, &error, true).unwrap(),
                "“folder/a.txt” is in use by another program."
            );
            assert_eq!(in_use_message(path, &error, false), None);
        }
        let denied = std::io::Error::from_raw_os_error(5);
        assert_eq!(in_use_message(path, &denied, true), None);
    }
}
