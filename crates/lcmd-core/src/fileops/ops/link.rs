//! Symbolic and hard links as a job ("Create link…").
//!
//! [`Link`] creates one link per [`LinkItem`] in local folders. An existing
//! name is a conflict like in a copy: the job asks (or follows its
//! [`ConflictPolicy`]) and replaces the old item by creating the new link under
//! a temporary name and renaming it over the old one, so the old name is never
//! missing. Folders are never replaced.
//!
//! Hard links to folders and hard links across file systems are refused with a
//! clear message. On Windows a symbolic link needs a privilege (Developer Mode
//! or an elevated process); the error says so.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Compared, rule_allows};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{
    Answer, ConflictOffers, ConflictPolicy, JobCtx, JobError, JobKind, Operation, Outcome, Plan,
};
use crate::policy::{self, FsOperation, OpContext};
use crate::{Location, VfsError};

/// Which kind of link to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// A symbolic link: a small file holding the path of its target.
    Symbolic,
    /// A hard link: a second name of the same file, on the same file system.
    Hard,
}

/// How a symbolic link names its target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TargetStyle {
    /// The full path of the target; the link keeps working when it is moved.
    #[default]
    Absolute,
    /// The path from the folder of the link; the link keeps working when the
    /// folder tree holding both is moved.
    Relative,
}

/// One link to create: `link` is the new name, `target` the item it refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkItem {
    pub target: PathBuf,
    pub link: PathBuf,
}

/// Why a link could not be created; the message is user-facing.
#[derive(Debug)]
pub enum LinkError {
    /// The link would replace the item it points to.
    SamePath,
    /// A hard link needs an existing target.
    MissingTarget(PathBuf),
    /// Folders cannot have hard links.
    HardLinkToFolder,
    /// A hard link must stay on the file system of its target.
    DifferentFileSystem,
    /// Windows without the privilege (or Developer Mode) for symbolic links.
    Privilege,
    /// The name is taken by a folder, which is never replaced.
    FolderExists,
    /// The name is taken and replacing was not asked for.
    Exists,
    /// The file system or platform has no such links.
    Unsupported(LinkKind),
    /// Any other error of the system.
    Io(io::Error),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::SamePath => gettext("A link cannot replace the item it points to"),
            Self::MissingTarget(path) => {
                gettext("The link target does not exist: {path}").fill(&[("path", &path.display())])
            }
            Self::HardLinkToFolder => gettext("Hard links to folders are not possible"),
            Self::DifferentFileSystem => gettext(
                "A hard link must be on the same file system as its target; use a symbolic link instead",
            ),
            Self::Privilege => link_privilege_message(),
            Self::FolderExists => gettext("A folder with this name exists and is not replaced"),
            Self::Exists => gettext("An item with this name exists"),
            Self::Unsupported(LinkKind::Symbolic) => {
                gettext("This file system does not support symbolic links")
            }
            Self::Unsupported(LinkKind::Hard) => {
                gettext("This file system does not support hard links")
            }
            Self::Io(error) => error.to_string(),
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for LinkError {}

impl From<&LinkError> for FailureText {
    fn from(error: &LinkError) -> Self {
        match error {
            LinkError::Io(error) => Self::of_io(error),
            error => error.to_string().into(),
        }
    }
}

/// Lexically normalizes an absolute path: drops `.` and applies `..`.
fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() && !path.has_root() {
                    result.push("..");
                }
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// The path of `target` as seen from the folder `link_dir`, both absolute and
/// free of symbolic links in their directory part (see [`symlink_target_text`]).
/// On Windows, a target on another drive stays absolute.
#[must_use]
pub fn relative_target(link_dir: &Path, target: &Path) -> PathBuf {
    let from_path = normalize(link_dir);
    let from: Vec<Component<'_>> = from_path.components().collect();
    let to_path = normalize(target);
    let to: Vec<Component<'_>> = to_path.components().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    // No common root or prefix (another drive): nothing relative to say.
    if common == 0 {
        return to_path;
    }
    let mut result = PathBuf::new();
    for _ in common..from.len() {
        result.push("..");
    }
    for component in &to[common..] {
        result.push(component.as_os_str());
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

/// The directory part of `path` with symbolic links resolved (when it exists),
/// then the file name unchanged: the target itself may be a link, and the link
/// must point at it, not through it.
fn resolved(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let path = normalize(&path);
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            std::fs::canonicalize(parent).map_or_else(|_| path.clone(), |parent| parent.join(name))
        }
        _ => path,
    }
}

/// The text a symbolic link at `link` stores to point at `target`.
///
/// `Relative` is computed between the real folder of the link and the real
/// folder of the target, so a symbolic link in either path cannot make it
/// point elsewhere.
#[must_use]
pub fn symlink_target_text(target: &Path, link: &Path, style: TargetStyle) -> PathBuf {
    match style {
        TargetStyle::Absolute => {
            let absolute = std::path::absolute(target).unwrap_or_else(|_| target.to_path_buf());
            normalize(&absolute)
        }
        TargetStyle::Relative => {
            let link = std::path::absolute(link).unwrap_or_else(|_| link.to_path_buf());
            let directory = link.parent().map_or_else(
                || PathBuf::from("."),
                |parent| std::fs::canonicalize(parent).unwrap_or_else(|_| normalize(parent)),
            );
            relative_target(&directory, &resolved(target))
        }
    }
}

/// Creates the symbolic link `link` with the target `text`. Windows has two kinds
/// of links: `text` is resolved from the folder of the link, as Windows does it,
/// to find out whether it is a folder.
#[cfg(unix)]
pub(super) fn make_symlink(text: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(text, link)
}

#[cfg(windows)]
pub(super) fn make_symlink(text: &Path, link: &Path) -> io::Result<()> {
    let resolved = link
        .parent()
        .map_or_else(|| text.to_path_buf(), |parent| parent.join(text));
    if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(text, link)
    } else {
        std::os::windows::fs::symlink_file(text, link)
    }
}

#[cfg(not(any(unix, windows)))]
pub(super) fn make_symlink(_text: &Path, _link: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Removes the file or link `path` to put something else in its place. Windows
/// removes a link to a folder (also a junction) as a folder is removed, which
/// leaves what it leads to alone; a real folder is refused.
pub(super) fn remove_file_or_link(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if std::fs::symlink_metadata(path)?
            .file_type()
            .is_symlink_dir()
        {
            return std::fs::remove_dir(path);
        }
    }
    std::fs::remove_file(path)
}

/// `ERROR_PRIVILEGE_NOT_HELD`: Windows refuses symbolic links without the privilege.
pub(super) fn is_privilege_error(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(1314)
}

/// What the user is told when Windows does not let them create a symbolic link.
/// Every job that makes links says it in these words, so a summary of a job can
/// tell these failures from others.
#[must_use]
pub fn link_privilege_message() -> String {
    gettext(
        "Windows lets only administrators and accounts with Developer Mode create symbolic links. To turn it on, search for “Developer Mode” in Windows Settings.",
    )
}

/// `error` from creating a link, in plain words where Windows refuses the user
/// ([`link_privilege_message`]).
#[cfg(windows)]
pub(super) fn explained_link_error(error: io::Error) -> io::Error {
    if is_privilege_error(&error) {
        io::Error::other(crate::error::Refused(link_privilege_message()))
    } else {
        error
    }
}

fn map_io(error: io::Error, kind: LinkKind) -> LinkError {
    if is_privilege_error(&error) {
        return LinkError::Privilege;
    }
    match error.kind() {
        io::ErrorKind::AlreadyExists => LinkError::Exists,
        io::ErrorKind::CrossesDevices => LinkError::DifferentFileSystem,
        io::ErrorKind::Unsupported => LinkError::Unsupported(kind),
        _ => LinkError::Io(error),
    }
}

static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// A name for the temporary link next to `link`, used while replacing.
fn temporary_sibling(link: &Path) -> PathBuf {
    let name = link
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let tail = format!(
        ".lcmd-link-{}-{}",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    );
    link.with_file_name(format!(
        ".{}{tail}",
        super::transfer::shortened(&name, tail.len() + 1)
    ))
}

/// Creates one link. With `replace` an existing file or link of that name is
/// replaced atomically; an existing folder never is.
///
/// # Errors
/// A [`LinkError`] with a user-facing message.
pub fn create_link(
    item: &LinkItem,
    kind: LinkKind,
    style: TargetStyle,
    replace: bool,
) -> Result<(), LinkError> {
    let absolute =
        |path: &Path| normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    if absolute(&item.link) == absolute(&item.target) {
        return Err(LinkError::SamePath);
    }
    if kind == LinkKind::Hard {
        match std::fs::symlink_metadata(&item.target) {
            Ok(metadata) if metadata.is_dir() => return Err(LinkError::HardLinkToFolder),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(LinkError::MissingTarget(item.target.clone()));
            }
            Err(error) => return Err(LinkError::Io(error)),
        }
    }
    let text = symlink_target_text(&item.target, &item.link, style);
    let make = |to: &Path| match kind {
        LinkKind::Symbolic => make_symlink(&text, to),
        LinkKind::Hard => std::fs::hard_link(&item.target, to),
    };
    if !replace {
        return make(&item.link).map_err(|error| map_io(error, kind));
    }
    if std::fs::symlink_metadata(&item.link).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(LinkError::FolderExists);
    }
    let temporary = temporary_sibling(&item.link);
    make(&temporary).map_err(|error| map_io(error, kind))?;
    if let Err(error) = std::fs::rename(&temporary, &item.link) {
        let _ = std::fs::remove_file(&temporary);
        return Err(map_io(error, kind));
    }
    // Renaming a hard link over another name of the same file does nothing and
    // leaves the temporary name behind.
    let _ = std::fs::remove_file(&temporary);
    Ok(())
}

/// [`symlink_target_text`] without asking the file system (for paths lcmd's own
/// process may not be allowed to look at: an elevated session): links in the
/// folders are not resolved.
fn lexical_target_text(target: &Path, link: &Path, style: TargetStyle) -> PathBuf {
    let absolute =
        |path: &Path| normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    match style {
        TargetStyle::Absolute => absolute(target),
        TargetStyle::Relative => {
            let link = absolute(link);
            let directory = link
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
            relative_target(&directory, &absolute(target))
        }
    }
}

fn map_vfs(error: crate::VfsError, kind: LinkKind) -> LinkError {
    match error {
        crate::VfsError::Io { source, .. } => map_io(source, kind),
        crate::VfsError::Unsupported => LinkError::Unsupported(kind),
        other => LinkError::Io(io::Error::other(other.to_string())),
    }
}

/// [`create_link`] through the backend `vfs` of the local files instead of
/// `std::fs`: in an elevated session, the elevation helper creates the link.
///
/// # Errors
/// A [`LinkError`] with a user-facing message.
pub fn create_link_with(
    vfs: &dyn crate::Vfs,
    item: &LinkItem,
    kind: LinkKind,
    style: TargetStyle,
    replace: bool,
) -> Result<(), LinkError> {
    let absolute =
        |path: &Path| normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    if absolute(&item.link) == absolute(&item.target) {
        return Err(LinkError::SamePath);
    }
    let target = Location::local(&item.target);
    if kind == LinkKind::Hard {
        match vfs.stat(&target) {
            Ok(entry) if entry.is_dir() => return Err(LinkError::HardLinkToFolder),
            Ok(_) => {}
            Err(missing) if missing.is_not_found() => {
                return Err(LinkError::MissingTarget(item.target.clone()));
            }
            Err(error) => return Err(map_vfs(error, kind)),
        }
    }
    let text = lexical_target_text(&item.target, &item.link, style);
    let make = |to: &Location| match kind {
        LinkKind::Symbolic => vfs.create_symlink(to, &text),
        LinkKind::Hard => vfs.hard_link(&target, to),
    };
    let link = Location::local(&item.link);
    if !replace {
        return make(&link).map_err(|error| map_vfs(error, kind));
    }
    if vfs.stat(&link).is_ok_and(|entry| entry.is_dir()) {
        return Err(LinkError::FolderExists);
    }
    let temporary = Location::local(temporary_sibling(&item.link));
    make(&temporary).map_err(|error| map_vfs(error, kind))?;
    if let Err(error) = vfs.rename(&temporary, &link) {
        let _ = vfs.remove(&temporary, false);
        return Err(map_vfs(error, kind));
    }
    // Renaming a hard link over another name of the same file does nothing and
    // leaves the temporary name behind.
    let _ = vfs.remove(&temporary, false);
    Ok(())
}

/// Why the text of the "Create link" dialog does not describe links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// No link name (or folder) was typed.
    EmptyName,
    /// No target was typed.
    EmptyTarget,
    /// Several items are linked into a folder that does not exist.
    NotAFolder(PathBuf),
    /// The item has no name to give its link (the root folder).
    NoName(PathBuf),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::EmptyName => gettext("Enter a name for the link"),
            Self::EmptyTarget => gettext("Enter what the link points to"),
            Self::NotAFolder(path) => gettext("The folder for the links does not exist: {path}")
                .fill(&[("path", &path.display())]),
            Self::NoName(path) => {
                gettext("There is no name for a link to {path}").fill(&[("path", &path.display())])
            }
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for PlanError {}

/// A typed path: absolute as typed, else relative to `base`.
fn typed(base: &Path, text: &str) -> PathBuf {
    let text = crate::platform::winpath::typed_path(text);
    let path = Path::new(text.as_ref());
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// The links the dialog asks for.
///
/// One item: `link_text` is the path of the link (an existing folder means "in
/// that folder, named like the target") and `target_text` what it points to
/// (the item, unless edited). Several items: `link_text` is the folder that
/// receives one link per item, named like the item. Relative text is resolved
/// against `base`, the folder of the active panel.
///
/// # Errors
/// A [`PlanError`] with a user-facing message.
pub fn plan_links(
    sources: &[PathBuf],
    link_text: &str,
    target_text: &str,
    base: &Path,
) -> Result<Vec<LinkItem>, PlanError> {
    if link_text.trim().is_empty() {
        return Err(PlanError::EmptyName);
    }
    let location = typed(base, link_text.trim());
    if let [source] = sources {
        let target = if target_text.trim().is_empty() {
            return Err(PlanError::EmptyTarget);
        } else {
            typed(base, target_text.trim())
        };
        let link = if location.is_dir() {
            let name = target
                .file_name()
                .or_else(|| source.file_name())
                .ok_or_else(|| PlanError::NoName(target.clone()))?;
            location.join(name)
        } else {
            location
        };
        return Ok(vec![LinkItem { target, link }]);
    }
    if !location.is_dir() {
        return Err(PlanError::NotAFolder(location));
    }
    sources
        .iter()
        .map(|source| {
            let name = source
                .file_name()
                .ok_or_else(|| PlanError::NoName(source.clone()))?;
            Ok(LinkItem {
                target: source.clone(),
                link: location.join(name),
            })
        })
        .collect()
}

/// Creates links in local folders ("Create link…"); see the module documentation.
pub struct Link {
    pub items: Vec<LinkItem>,
    pub kind: LinkKind,
    pub style: TargetStyle,
    pub conflict_policy: ConflictPolicy,
    apply_all: Mutex<Option<Answer>>,
    undo: Option<crate::undo::UndoRecorder>,
}

impl Link {
    #[must_use]
    pub fn new(items: Vec<LinkItem>, kind: LinkKind) -> Self {
        Self {
            items,
            kind,
            style: TargetStyle::default(),
            conflict_policy: ConflictPolicy::Ask,
            apply_all: Mutex::new(None),
            undo: None,
        }
    }

    fn operation(&self) -> FsOperation {
        match self.kind {
            LinkKind::Symbolic => FsOperation::CreateSymlink,
            LinkKind::Hard => FsOperation::CreateHardlink,
        }
    }

    /// The answer to a conflict: remembered, from the policy, or asked.
    fn answer(&self, item: &LinkItem, ctx: &JobCtx) -> Answer {
        if let Some(answer) = self.apply_all.lock().ok().and_then(|answer| answer.clone()) {
            return answer;
        }
        let answer = self.conflict_policy.answer().unwrap_or_else(|| {
            let target = Location::local(&item.target);
            let link = Location::local(&item.link);
            let vfs = ctx.registry.resolve(&link);
            ctx.ask_conflict_offering(
                target.clone(),
                link.clone(),
                super::metadata_summary(&target, ctx),
                super::metadata_summary_with_vfs(&link, vfs.as_ref()),
                ConflictOffers {
                    sizes: true,
                    ..ConflictOffers::default()
                },
            )
        });
        match answer {
            Answer::ApplyToAll(answer) => {
                if let Ok(mut remembered) = self.apply_all.lock() {
                    *remembered = Some(*answer.clone());
                }
                *answer
            }
            answer => answer,
        }
    }

    /// Whether the conditional `answer` ("if newer", "if smaller", "if larger")
    /// lets the link replace what is there. The two sides are those the
    /// question shows: the item the link points to, and what has the name of
    /// the link. As for files, a time or size that is not known does not meet
    /// the rule; a folder has no size to compare.
    fn rule_holds(answer: &Answer, vfs: &dyn crate::Vfs, item: &LinkItem) -> bool {
        let compared = |path: &Path| {
            let entry = vfs.stat(&Location::local(path)).ok()?;
            Some(Compared {
                is_dir: entry.is_dir(),
                size: entry.size.filter(|_| !entry.is_dir()),
                modified: entry.modified,
            })
        };
        let (Some(new), Some(old)) = (compared(&item.target), compared(&item.link)) else {
            return false;
        };
        let sizes_known = new.size.is_some() && old.size.is_some();
        !old.is_dir
            && (sizes_known || matches!(answer, Answer::OverwriteOlder))
            && rule_allows(answer, &new, &old)
    }
}

impl Operation for Link {
    fn kind(&self) -> JobKind {
        JobKind::Link
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        let first = self.items.first()?;
        Some(crate::jobs::Route {
            source: Location::local(&first.target),
            items: self.items.len() as u64,
            destination: Some(Location::local(&first.link)),
        })
    }

    fn set_undo(&mut self, recorder: crate::undo::UndoRecorder) {
        self.undo = Some(recorder);
    }

    fn locations(&self) -> Option<Vec<Location>> {
        let mut locations = Vec::new();
        for item in &self.items {
            locations.push(Location::local(&item.link));
            if let Some(parent) = item.link.parent() {
                locations.push(Location::local(parent));
            }
        }
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        let mut checked: Vec<&Path> = Vec::new();
        for item in &self.items {
            let Some(parent) = item.link.parent() else {
                continue;
            };
            if checked.contains(&parent) {
                continue;
            }
            checked.push(parent);
            let info = ctx.registry.info(&Location::local(parent));
            policy::check(self.operation(), &OpContext::at(&info)).map_err(VfsError::Denied)?;
        }
        Ok(Plan {
            files: self.items.len() as u64,
            bytes: 0,
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let mut errors = Vec::new();
        let mut skipped = Vec::new();
        for mut item in self.items.clone() {
            if ctx.cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            ctx.wait_if_paused();
            let link_location = Location::local(&item.link);
            let mut error = |message: FailureText, location: &Location| {
                errors.push(JobError {
                    location: location.clone(),
                    message,
                });
            };
            if let Some(parent) = item.link.parent()
                && let Some(name) = item.link.file_name()
                && let Err(denial) =
                    policy::check_name(name, &ctx.registry.info(&Location::local(parent)))
            {
                error(denial.reason.into(), &link_location);
                continue;
            }
            // Elevated: the helper looks and creates (`std::fs` only for native paths).
            let vfs = ctx.registry.resolve(&link_location);
            let native = vfs.native_paths();
            let exists = if native {
                std::fs::symlink_metadata(&item.link).is_ok()
            } else {
                vfs.stat(&link_location).is_ok()
            };
            let mut replace = false;
            if exists {
                match self.answer(&item, ctx) {
                    // It is offered for links by no question.
                    Answer::Skip | Answer::Resume | Answer::SkipSame => {
                        skipped.push(link_location);
                        continue;
                    }
                    answer @ (Answer::OverwriteOlder
                    | Answer::OverwriteSmaller
                    | Answer::OverwriteLarger) => {
                        if !Self::rule_holds(&answer, vfs.as_ref(), &item) {
                            skipped.push(link_location);
                            continue;
                        }
                        replace = true;
                    }
                    Answer::Overwrite | Answer::Retry => replace = true,
                    Answer::Rename(name) | Answer::RenameExisting(name) => {
                        let renamed = if name.is_empty() {
                            super::auto_rename(&link_location, vfs.as_ref())
                        } else {
                            super::rename_sibling(&link_location, &name)
                        };
                        match renamed {
                            Ok(Location::Local(path)) => item.link = path,
                            Ok(_) => continue,
                            Err(failure) => {
                                error(FailureText::of(&failure), &link_location);
                                continue;
                            }
                        }
                    }
                    Answer::Abort
                    | Answer::Delete
                    | Answer::CopyTargets
                    | Answer::TargetOwner
                    | Answer::OriginalOwner
                    | Answer::ApplyToAll(_)
                    | Answer::Password(_) => {
                        return Outcome::Cancelled;
                    }
                }
            }
            let created = if native {
                create_link(&item, self.kind, self.style, replace)
            } else {
                create_link_with(vfs.as_ref(), &item, self.kind, self.style, replace)
            };
            match created {
                Ok(()) => {
                    if replace {
                        ctx.replaced(&Location::local(&item.link));
                    }
                    // A replaced link or file is gone for good: only new ones are journaled.
                    if !replace && let Some(recorder) = &self.undo {
                        recorder.created(
                            ctx,
                            crate::undo::Action::Link,
                            &Location::local(&item.link),
                        );
                    }
                    let mut progress = ctx.progress();
                    progress.files_done = progress.files_done.saturating_add(1);
                    progress.current = Some(Location::local(&item.link));
                    ctx.set_progress(progress);
                }
                Err(failure) => error((&failure).into(), &Location::local(&item.link)),
            }
        }
        Outcome::from_results(errors, skipped)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::jobs::{JobEvent, JobManager, JobQuestion, JobState};
    use std::time::Duration;

    fn item(target: &Path, link: &Path) -> LinkItem {
        LinkItem {
            target: target.to_path_buf(),
            link: link.to_path_buf(),
        }
    }

    /// Runs the job; `answer` replies to conflict questions.
    fn run(link: Link, answer: Option<&Answer>) -> Outcome {
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit(link);
        loop {
            match events.recv_timeout(Duration::from_secs(10)).unwrap() {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return outcome,
                JobEvent::Question {
                    question: JobQuestion::Conflict { .. },
                    reply,
                    ..
                } => {
                    let _ = reply.send(answer.cloned().expect("unexpected conflict question"));
                }
                _ => {}
            }
        }
    }

    #[test]
    fn plan_for_one_item_takes_a_path_or_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir(base.join("other")).unwrap();
        let source = base.join("file.txt");
        let one = |link: &str, target: &str| {
            plan_links(std::slice::from_ref(&source), link, target, base)
        };
        let target = source.to_string_lossy().into_owned();
        // A new name, relative to the active folder.
        assert_eq!(
            one("other/alias", &target).unwrap(),
            [item(&source, &base.join("other/alias"))]
        );
        // An existing folder receives a link named like the target.
        assert_eq!(
            one(&base.join("other").to_string_lossy(), &target).unwrap(),
            [item(&source, &base.join("other/file.txt"))]
        );
        // The target can be edited, also to a relative path.
        assert_eq!(
            one("alias", "elsewhere/data.bin").unwrap(),
            [item(&base.join("elsewhere/data.bin"), &base.join("alias"))]
        );
        assert_eq!(one("  ", &target), Err(PlanError::EmptyName));
        assert_eq!(one("alias", " "), Err(PlanError::EmptyTarget));
    }

    #[test]
    fn plan_for_several_items_makes_one_link_each_in_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir(base.join("out")).unwrap();
        let sources = [base.join("a"), base.join("sub/b")];
        assert_eq!(
            plan_links(&sources, "out", "ignored", base).unwrap(),
            [
                item(&base.join("a"), &base.join("out/a")),
                item(&base.join("sub/b"), &base.join("out/b")),
            ]
        );
        assert_eq!(
            plan_links(&sources, "missing", "", base),
            Err(PlanError::NotAFolder(base.join("missing")))
        );
        let many = [PathBuf::from("/"), base.join("x")];
        assert!(matches!(
            plan_links(&many, &base.join("out").to_string_lossy(), "", base),
            Err(PlanError::NoName(_))
        ));
    }

    #[test]
    fn relative_targets_climb_and_descend() {
        let relative = |dir: &str, target: &str| relative_target(Path::new(dir), Path::new(target));
        assert_eq!(relative("/a/b", "/a/b/c"), Path::new("c"));
        assert_eq!(relative("/a/b", "/a/c/d"), Path::new("../c/d"));
        assert_eq!(relative("/a/b/c", "/x"), Path::new("../../../x"));
        assert_eq!(relative("/a/b", "/a/b"), Path::new("."));
        assert_eq!(relative("/a/./b/../c", "/a/c/f"), Path::new("f"));
    }

    #[test]
    fn symbolic_link_absolute_and_relative() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("dst")).unwrap();
        std::fs::write(root.join("src/file.txt"), "data").unwrap();
        let target = root.join("src/file.txt");

        let absolute = root.join("dst/abs");
        create_link(
            &item(&target, &absolute),
            LinkKind::Symbolic,
            TargetStyle::Absolute,
            false,
        )
        .unwrap();
        assert_eq!(std::fs::read_link(&absolute).unwrap(), target);
        assert_eq!(std::fs::read_to_string(&absolute).unwrap(), "data");

        let relative = root.join("dst/rel");
        create_link(
            &item(&target, &relative),
            LinkKind::Symbolic,
            TargetStyle::Relative,
            false,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_link(&relative).unwrap(),
            Path::new("../src/file.txt")
        );
        assert_eq!(std::fs::read_to_string(&relative).unwrap(), "data");
    }

    #[test]
    fn relative_link_goes_through_the_real_folder_of_a_linked_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("real/deep")).unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        // `via` is a link to a deeper folder: "via/.." is not the root.
        std::os::unix::fs::symlink(root.join("real/deep"), root.join("via")).unwrap();
        let link = root.join("via/link");
        create_link(
            &item(&root.join("file"), &link),
            LinkKind::Symbolic,
            TargetStyle::Relative,
            false,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "x");
    }

    #[test]
    fn a_link_to_a_link_points_at_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        std::os::unix::fs::symlink("file", root.join("first")).unwrap();
        create_link(
            &item(&root.join("first"), &root.join("second")),
            LinkKind::Symbolic,
            TargetStyle::Relative,
            false,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_link(root.join("second")).unwrap(),
            Path::new("first")
        );
    }

    #[test]
    fn dangling_symbolic_links_are_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("dangling");
        create_link(
            &item(&dir.path().join("missing"), &link),
            LinkKind::Symbolic,
            TargetStyle::Relative,
            false,
        )
        .unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("missing"));
    }

    #[test]
    fn hard_link_shares_the_file() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("file");
        std::fs::write(&target, "data").unwrap();
        let link = dir.path().join("hard");
        create_link(
            &item(&target, &link),
            LinkKind::Hard,
            TargetStyle::Absolute,
            false,
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(&target).unwrap().ino(),
            std::fs::metadata(&link).unwrap().ino()
        );
        assert_eq!(std::fs::metadata(&target).unwrap().nlink(), 2);
    }

    #[test]
    fn hard_links_to_folders_and_missing_targets_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        let error = create_link(
            &item(&dir.path().join("folder"), &dir.path().join("link")),
            LinkKind::Hard,
            TargetStyle::Absolute,
            false,
        )
        .unwrap_err();
        assert!(matches!(error, LinkError::HardLinkToFolder), "{error}");
        let error = create_link(
            &item(&dir.path().join("none"), &dir.path().join("link")),
            LinkKind::Hard,
            TargetStyle::Absolute,
            false,
        )
        .unwrap_err();
        assert!(matches!(error, LinkError::MissingTarget(_)), "{error}");
        assert!(!dir.path().join("link").exists());
    }

    #[test]
    fn cross_device_hard_link_has_a_clear_error() {
        // /dev/shm is a tmpfs on Linux containers; skip where it is the same
        // device as the temporary directory.
        use std::os::unix::fs::MetadataExt;
        let shm = Path::new("/dev/shm");
        let dir = tempfile::tempdir().unwrap();
        let (Ok(a), Ok(b)) = (std::fs::metadata(shm), std::fs::metadata(dir.path())) else {
            return;
        };
        if a.dev() == b.dev() {
            return;
        }
        let Ok(other) = tempfile::tempdir_in(shm) else {
            return;
        };
        std::fs::write(dir.path().join("file"), "x").unwrap();
        let error = create_link(
            &item(&dir.path().join("file"), &other.path().join("hard")),
            LinkKind::Hard,
            TargetStyle::Absolute,
            false,
        )
        .unwrap_err();
        assert!(matches!(error, LinkError::DifferentFileSystem), "{error}");
        assert!(error.to_string().contains("symbolic link"));
    }

    #[test]
    fn a_link_cannot_replace_its_own_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, "keep").unwrap();
        for kind in [LinkKind::Symbolic, LinkKind::Hard] {
            let error =
                create_link(&item(&path, &path), kind, TargetStyle::Absolute, true).unwrap_err();
            assert!(matches!(error, LinkError::SamePath), "{error}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
    }

    #[test]
    fn replacing_keeps_folders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "x").unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        let error = create_link(
            &item(&dir.path().join("file"), &dir.path().join("folder")),
            LinkKind::Symbolic,
            TargetStyle::Absolute,
            true,
        )
        .unwrap_err();
        assert!(matches!(error, LinkError::FolderExists), "{error}");
        assert!(dir.path().join("folder").is_dir());
        // No temporary link is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn existing_name_without_replace_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "x").unwrap();
        std::fs::write(dir.path().join("taken"), "y").unwrap();
        let error = create_link(
            &item(&dir.path().join("file"), &dir.path().join("taken")),
            LinkKind::Symbolic,
            TargetStyle::Absolute,
            false,
        )
        .unwrap_err();
        assert!(matches!(error, LinkError::Exists), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("taken")).unwrap(),
            "y"
        );
    }

    #[test]
    fn job_creates_one_link_per_item() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("out")).unwrap();
        let mut items = Vec::new();
        for name in ["a", "b", "c"] {
            std::fs::write(root.join(name), name).unwrap();
            items.push(item(&root.join(name), &root.join("out").join(name)));
        }
        let outcome = run(Link::new(items, LinkKind::Symbolic), None);
        assert_eq!(outcome, Outcome::Ok);
        for name in ["a", "b", "c"] {
            assert_eq!(
                std::fs::read_link(root.join("out").join(name)).unwrap(),
                root.join(name)
            );
        }
    }

    #[test]
    fn job_conflicts_follow_the_policy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        std::fs::write(root.join("taken"), "old").unwrap();
        let job = |policy| {
            let mut link = Link::new(
                vec![item(&root.join("file"), &root.join("taken"))],
                LinkKind::Symbolic,
            );
            link.conflict_policy = policy;
            link
        };
        // Skip leaves the old item and reports it as skipped.
        let outcome = run(job(ConflictPolicy::Skip), None);
        assert!(matches!(outcome, Outcome::Partial { ref skipped, .. } if skipped.len() == 1));
        assert_eq!(std::fs::read_to_string(root.join("taken")).unwrap(), "old");
        // Auto-rename makes "taken (1)".
        assert_eq!(run(job(ConflictPolicy::AutoRename), None), Outcome::Ok);
        assert!(
            root.join("taken (1)")
                .symlink_metadata()
                .unwrap()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(root.join("taken")).unwrap(), "old");
        // Overwrite replaces it by the link.
        assert_eq!(run(job(ConflictPolicy::Overwrite), None), Outcome::Ok);
        assert!(root.join("taken").symlink_metadata().unwrap().is_symlink());
    }

    /// "Overwrite if newer", "if smaller" and "if larger" compare the item the
    /// link points to with what is there, as for files.
    #[test]
    fn job_conflicts_hold_to_their_rule() {
        use std::time::SystemTime;

        let set_time = |path: &Path, seconds: u64| {
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(time))
                .unwrap();
        };
        // The policy, the target (text and time) and whether it replaces
        // "taken" ("12345", time 1000).
        let cases = [
            (ConflictPolicy::OverwriteOlder, "x", 2000, true),
            (ConflictPolicy::OverwriteOlder, "x", 1000, false),
            (ConflictPolicy::OverwriteOlder, "x", 500, false),
            (ConflictPolicy::OverwriteSmaller, "1234567", 500, true),
            (ConflictPolicy::OverwriteSmaller, "x", 500, false),
            (ConflictPolicy::OverwriteLarger, "x", 500, true),
            (ConflictPolicy::OverwriteLarger, "1234567", 500, false),
        ];
        for (policy, text, time, replaced) in cases {
            for asked in [false, true] {
                for kind in [LinkKind::Symbolic, LinkKind::Hard] {
                    let case = format!("{policy:?} {text} {time} asked {asked} {kind:?}");
                    let dir = tempfile::tempdir().unwrap();
                    let root = dir.path().canonicalize().unwrap();
                    std::fs::write(root.join("file"), text).unwrap();
                    set_time(&root.join("file"), time);
                    std::fs::write(root.join("taken"), "12345").unwrap();
                    set_time(&root.join("taken"), 1000);
                    let mut link =
                        Link::new(vec![item(&root.join("file"), &root.join("taken"))], kind);
                    if !asked {
                        link.conflict_policy = policy;
                    }
                    let answer = policy.answer();
                    let outcome = run(link, answer.as_ref().filter(|_| asked));
                    let now = std::fs::read_to_string(root.join("taken")).unwrap();
                    if replaced {
                        assert_eq!(outcome, Outcome::Ok, "{case}");
                        assert_eq!(now, text, "{case}");
                    } else {
                        assert!(
                            matches!(&outcome, Outcome::Partial { skipped, errors, .. }
                                if skipped.len() == 1 && errors.is_empty()),
                            "{case}: {outcome:?}"
                        );
                        assert_eq!(now, "12345", "{case}");
                    }
                }
            }
        }
    }

    /// A target that is not there has no time and no size, and a folder has no
    /// size: nothing is known that would let the link replace the file.
    #[test]
    fn job_conflicts_with_nothing_to_compare_keep_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("taken"), "old").unwrap();
        std::fs::create_dir(root.join("folder")).unwrap();
        for (target, policy) in [
            ("missing", ConflictPolicy::OverwriteOlder),
            ("missing", ConflictPolicy::OverwriteSmaller),
            ("missing", ConflictPolicy::OverwriteLarger),
            ("folder", ConflictPolicy::OverwriteSmaller),
            ("folder", ConflictPolicy::OverwriteLarger),
        ] {
            let mut link = Link::new(
                vec![item(&root.join(target), &root.join("taken"))],
                LinkKind::Symbolic,
            );
            link.conflict_policy = policy;
            let outcome = run(link, None);
            assert!(
                matches!(&outcome, Outcome::Partial { skipped, .. } if skipped.len() == 1),
                "{target} {policy:?}: {outcome:?}"
            );
            assert_eq!(std::fs::read_to_string(root.join("taken")).unwrap(), "old");
        }
    }

    #[test]
    fn job_asks_about_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        std::fs::write(root.join("taken"), "old").unwrap();
        let link = Link::new(
            vec![item(&root.join("file"), &root.join("taken"))],
            LinkKind::Symbolic,
        );
        assert_eq!(run(link, Some(&Answer::Overwrite)), Outcome::Ok);
        assert_eq!(
            std::fs::read_link(root.join("taken")).unwrap(),
            root.join("file")
        );
        let link = Link::new(
            vec![item(&root.join("file"), &root.join("taken"))],
            LinkKind::Symbolic,
        );
        assert_eq!(run(link, Some(&Answer::Abort)), Outcome::Cancelled);
    }

    #[test]
    fn job_reports_errors_per_item_and_continues() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        std::fs::create_dir(root.join("folder")).unwrap();
        let mut link = Link::new(
            vec![
                item(&root.join("folder"), &root.join("hard-folder")),
                item(&root.join("file"), &root.join("hard-file")),
            ],
            LinkKind::Hard,
        );
        link.conflict_policy = ConflictPolicy::Skip;
        let Outcome::Partial { errors, .. } = run(link, None) else {
            panic!("expected a partial outcome");
        };
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].message.contains("folders"),
            "{}",
            errors[0].message
        );
        assert!(root.join("hard-file").exists());
    }

    #[test]
    fn job_refuses_names_the_file_system_cannot_store() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        let name = "x".repeat(300);
        let link = Link::new(
            vec![item(&root.join("file"), &root.join(name))],
            LinkKind::Symbolic,
        );
        let outcome = run(link, None);
        assert!(matches!(outcome, Outcome::Partial { ref errors, .. } if errors.len() == 1));
    }
}

/// What the Unix tests above check, for the Windows way of making links: a file
/// and a folder symbolic link need the symbolic-link privilege (Developer Mode
/// or an elevated process), which a plain account may not have; those tests
/// then say so and end early instead of failing.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn item(target: &Path, link: &Path) -> LinkItem {
        LinkItem {
            target: target.to_path_buf(),
            link: link.to_path_buf(),
        }
    }

    /// Creates the link, or returns `false` when Windows withholds the privilege.
    fn made(target: &Path, link: &Path, kind: LinkKind, style: TargetStyle, replace: bool) -> bool {
        match create_link(&item(target, link), kind, style, replace) {
            Ok(()) => true,
            Err(LinkError::Privilege) => {
                eprintln!("skipped: no symbolic link privilege (Developer Mode or elevation)");
                false
            }
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn file_and_folder_symbolic_links_are_created() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src/folder")).unwrap();
        std::fs::create_dir_all(root.join("dst")).unwrap();
        std::fs::write(root.join("src/file.txt"), "data").unwrap();
        std::fs::write(root.join("src/folder/inner.txt"), "inner").unwrap();

        let file_link = root.join("dst/file-link");
        if !made(
            &root.join("src/file.txt"),
            &file_link,
            LinkKind::Symbolic,
            TargetStyle::Absolute,
            false,
        ) {
            return;
        }
        assert!(file_link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&file_link).unwrap(), "data");

        let folder_link = root.join("dst/folder-link");
        assert!(made(
            &root.join("src/folder"),
            &folder_link,
            LinkKind::Symbolic,
            TargetStyle::Absolute,
            false,
        ));
        assert!(
            folder_link.is_dir(),
            "a folder link must behave as a folder"
        );
        assert_eq!(
            std::fs::read_to_string(folder_link.join("inner.txt")).unwrap(),
            "inner"
        );
    }

    #[test]
    fn relative_links_go_up_and_down() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src/folder")).unwrap();
        std::fs::create_dir_all(root.join("dst")).unwrap();
        std::fs::write(root.join("src/file.txt"), "data").unwrap();
        std::fs::write(root.join("src/folder/inner.txt"), "inner").unwrap();

        let file_link = root.join("dst/rel-file");
        if !made(
            &root.join("src/file.txt"),
            &file_link,
            LinkKind::Symbolic,
            TargetStyle::Relative,
            false,
        ) {
            return;
        }
        assert_eq!(
            std::fs::read_link(&file_link).unwrap(),
            Path::new(r"..\src\file.txt")
        );
        assert_eq!(std::fs::read_to_string(&file_link).unwrap(), "data");

        let folder_link = root.join("dst/rel-folder");
        assert!(made(
            &root.join("src/folder"),
            &folder_link,
            LinkKind::Symbolic,
            TargetStyle::Relative,
            false,
        ));
        assert!(folder_link.is_dir());
        assert_eq!(
            std::fs::read_to_string(folder_link.join("inner.txt")).unwrap(),
            "inner"
        );
    }

    #[test]
    fn dangling_links_and_replacing_work() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("one"), "1").unwrap();
        std::fs::write(root.join("two"), "2").unwrap();
        let link = root.join("link");
        if !made(
            &root.join("missing"),
            &link,
            LinkKind::Symbolic,
            TargetStyle::Relative,
            false,
        ) {
            return;
        }
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("missing"));
        // Replacing a link (and a plain file) by another link leaves no temporary name.
        assert!(made(
            &root.join("one"),
            &link,
            LinkKind::Symbolic,
            TargetStyle::Relative,
            true,
        ));
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "1");
        assert!(made(
            &root.join("two"),
            &root.join("one"),
            LinkKind::Symbolic,
            TargetStyle::Relative,
            true,
        ));
        assert_eq!(std::fs::read_to_string(root.join("one")).unwrap(), "2");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 3);
    }

    #[test]
    fn a_hard_link_shares_the_file_without_any_privilege() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("file");
        std::fs::write(&target, "data").unwrap();
        let link = dir.path().join("hard");
        create_link(
            &item(&target, &link),
            LinkKind::Hard,
            TargetStyle::Absolute,
            false,
        )
        .unwrap();
        std::fs::write(&target, "changed").unwrap();
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "changed");
        let error = create_link(
            &item(dir.path(), &dir.path().join("folder-link")),
            LinkKind::Hard,
            TargetStyle::Absolute,
            false,
        )
        .unwrap_err();
        assert!(matches!(error, LinkError::HardLinkToFolder), "{error}");
    }

    #[test]
    fn the_missing_privilege_is_reported_as_such() {
        let error = io::Error::from_raw_os_error(1314);
        assert!(matches!(
            map_io(error, LinkKind::Symbolic),
            LinkError::Privilege
        ));
    }
}
