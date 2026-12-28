//! The operation policy: which user operations a file system allows, decided from
//! the [`FsInfo`]s of the locations involved, with a user-facing reason when not.
//!
//! Every check here is pure: it looks only at capabilities, traits, read-only reasons
//! and labels, never at the [`Location`] variant, so a new backend influences the
//! policy only through the `FsInfo` it reports. Jobs call the policy before they
//! touch anything ([`VfsRegistry::check`], failing with
//! [`VfsError::Denied`](crate::VfsError::Denied)) and per entry while copying
//! ([`check_name`], [`check_file`]); the UI uses the same checks to make commands
//! insensitive and to explain why.
//!
//! **Blocking.** [`check`] does no I/O. [`VfsRegistry::check`] calls
//! [`VfsRegistry::info`], which is cheap for local, archive and virtual locations but
//! may block on the network for `GioVfs` on a cache miss (bounded, see
//! `lcmd-gio/src/info.rs`). Code on the GTK thread uses the `FsInfo` the listing
//! worker already resolved for a panel ([`crate::state::TabState::fs_info`], delivered
//! by [`crate::Msg::ListingInfo`]) with the pure [`check`].
//!
//! See "Operation policy" in docs/ARCHITECTURE.md.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::sync::Arc;

use crate::i18n::{Fill, gettext, ngettext};
use crate::vfs::{CaseSensitivity, FsInfo, FsKind, NameProblem, PathStyle, Vfs, VfsCaps};
use crate::{Location, VfsRegistry};
pub use lcmd_vfs::denial::{Denial, DenialCode, plural, plural_mid, read_only, short_name};

/// Which attributes a [`FsOperation::SetAttributes`] changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttributeChange {
    /// Unix permission bits (or the read-only attribute): [`VfsCaps::PERMISSIONS`].
    Permissions,
    /// Owner and group: [`VfsCaps::OWNERSHIP`].
    Ownership,
    /// Modification and access times: [`VfsCaps::SET_TIMES`].
    Times,
    /// Windows-style attributes: [`VfsCaps::SET_ATTRIBUTES`].
    WindowsAttributes,
}

impl AttributeChange {
    const fn capability(self) -> VfsCaps {
        match self {
            Self::Permissions => VfsCaps::PERMISSIONS,
            Self::Ownership => VfsCaps::OWNERSHIP,
            Self::Times => VfsCaps::SET_TIMES,
            Self::WindowsAttributes => VfsCaps::SET_ATTRIBUTES,
        }
    }
}

/// A user operation whose availability depends on the file systems involved.
///
/// (Named `FsOperation` because [`crate::Operation`] is the job trait.)
///
/// [`OpContext::sources`] are the locations the operation reads or changes in place
/// (the selected entries, or the panel's folder); [`OpContext::target`] is the folder
/// it creates entries in (the other panel, a destination, the folder for a new
/// directory). [`OpContext::at`] fills both with one folder for operations in the
/// current panel. Commands that do not depend on a file system (navigation, view
/// settings, tabs) are not operations here and are always available.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FsOperation {
    /// Copy the sources into the target (F5, paste after copy, drop as copy). Sources
    /// need `READ`; the target `WRITE` (and `CREATE_DIR` with
    /// [`OpContext::directories`]).
    Copy,
    /// Move the sources into the target (F6, paste after cut, drop as move): like
    /// `Copy` plus `REMOVE` on the sources, or `MOVE` on both within one file system.
    Move,
    /// Rename an entry within its folder: `RENAME` on the source.
    Rename,
    /// Delete permanently: `REMOVE` on the sources.
    Delete,
    /// Move to the trash: `TRASH` on the sources.
    Trash,
    /// Create a folder in the target: `CREATE_DIR`.
    CreateDir,
    /// Create a file in the target: `WRITE`.
    CreateFile,
    /// Open a source in the external editor: `READ` and native paths (`LOCAL_PATH`).
    Edit,
    /// Show a source in the built-in viewer: `READ`.
    View,
    /// Open a source with its default or a chosen application: `READ` and either
    /// native paths or URIs applications can open ([`PathStyle::Uri`]).
    Open,
    /// Change attributes of the sources (properties dialog, "Change attributes").
    SetAttributes(AttributeChange),
    /// Create a symbolic link in the target: `SYMLINK`.
    CreateSymlink,
    /// Create a hard link in the target to a source: `HARDLINK`, same file system.
    CreateHardlink,
    /// Write an archive of the sources into the target folder. The packer reads and
    /// writes native paths: `READ` + `LOCAL_PATH` on the sources, `WRITE` +
    /// `LOCAL_PATH` on the target.
    Pack,
    /// Extract the source archive (or selected members) into the target folder:
    /// `READ` + `LOCAL_PATH` on the archive file's location, `WRITE` + `CREATE_DIR` +
    /// `LOCAL_PATH` on the target.
    Unpack,
    /// Add entries to or delete entries from an archive file in place. The source is
    /// the archive file's location (on its containing file system, not inside the
    /// archive): `READ` + `WRITE` + `LOCAL_PATH`. Whether the format can be rewritten
    /// (ZIP, TAR yes; RAR no) is the job's own check.
    UpdateArchive,
    /// Test the source archive's integrity: `READ` + `LOCAL_PATH`.
    TestArchive,
    /// Open the terminal or run a command line in the source folder: `LOCAL_PATH`.
    OpenTerminal,
    /// Calculate folder sizes, list a folder, enter an archive, branch view: `READ`.
    Browse,
    /// Search in the source folders: `READ`, and native paths or an archive (the
    /// searcher walks local trees and archive indexes).
    Search,
    /// Compare (and synchronise) the source and the target folders: `READ` on both.
    /// Applying a synchronisation is checked per direction as `Copy`/`Delete` (see
    /// [`crate::sync::check_actions`]).
    Compare,
    /// Restore trash entries to where they were deleted from: `TRASH_BIN` on the
    /// trash they are in (see [`crate::trash`]).
    Restore,
    /// Delete everything in the trash: `TRASH_BIN` and `REMOVE`.
    EmptyTrash,
}

impl FsOperation {
    /// The name of the operation as the subject of a sentence ("Packing works only
    /// …").
    fn action(self) -> String {
        // Translators: the name of a user operation as the subject of a sentence,
        // e.g. "Packing works only in local folders, not in ...".
        match self {
            Self::Copy => gettext("Copying"),
            Self::Move => gettext("Moving"),
            Self::Rename => gettext("Renaming"),
            Self::Delete => gettext("Deleting"),
            Self::Trash => gettext("Moving to the trash"),
            Self::CreateDir => gettext("Creating folders"),
            Self::CreateFile => gettext("Creating files"),
            Self::Edit => gettext("The external editor"),
            Self::View => gettext("Viewing"),
            Self::Open => gettext("Opening with an application"),
            Self::SetAttributes(_) => gettext("Changing attributes"),
            Self::CreateSymlink => gettext("Creating symbolic links"),
            Self::CreateHardlink => gettext("Creating hard links"),
            Self::Pack => gettext("Packing"),
            Self::Unpack => gettext("Unpacking"),
            Self::UpdateArchive => gettext("Changing archives"),
            Self::TestArchive => gettext("Testing archives"),
            Self::OpenTerminal => gettext("The terminal"),
            Self::Browse => gettext("Browsing"),
            Self::Search => gettext("Search"),
            Self::Compare => gettext("Comparing folders"),
            Self::Restore => gettext("Restoring"),
            Self::EmptyTrash => gettext("Emptying the trash"),
        }
    }
}

/// The file systems an operation involves; see [`FsOperation`] for the roles.
///
/// A missing target (or no sources) skips that side, so the UI can ask "can the
/// selection be copied at all" before a destination is chosen.
#[derive(Clone, Debug, Default)]
pub struct OpContext<'a> {
    pub sources: Vec<&'a FsInfo>,
    pub target: Option<&'a FsInfo>,
    /// Sources and target are on one file system of one backend (enables `MOVE`
    /// instead of copy + delete, and hard links). [`VfsRegistry::check`] sets it
    /// when all locations resolve to the same backend with the same kind and label
    /// (best effort: two mounts of one type look alike).
    pub same_file_system: bool,
    /// The sources include folders, so the target also needs `CREATE_DIR`.
    pub directories: bool,
}

impl<'a> OpContext<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    /// An operation in one folder: `info` is both the source and the target, on the
    /// same file system (create a folder here, delete here, open a terminal here).
    pub fn at(info: &'a FsInfo) -> Self {
        Self {
            sources: vec![info],
            target: Some(info),
            same_file_system: true,
            directories: false,
        }
    }

    #[must_use]
    pub fn source(mut self, info: &'a FsInfo) -> Self {
        self.sources.push(info);
        self
    }

    #[must_use]
    pub fn target(mut self, info: &'a FsInfo) -> Self {
        self.target = Some(info);
        self
    }

    #[must_use]
    pub fn same_file_system(mut self, same: bool) -> Self {
        self.same_file_system = same;
        self
    }

    #[must_use]
    pub fn directories(mut self, directories: bool) -> Self {
        self.directories = directories;
        self
    }
}

/// What one side of an operation needs.
#[derive(Clone, Copy)]
struct Need {
    caps: VfsCaps,
    /// Accepted instead of `caps` within one file system (`MOVE` for moves).
    same_fs_alternative: Option<VfsCaps>,
    /// The side is modified: a read-only location is refused with its reason.
    modifies: bool,
    locality: Locality,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Locality {
    #[default]
    Any,
    /// `LOCAL_PATH`.
    NativePath,
    /// `LOCAL_PATH` or [`PathStyle::Uri`].
    NativePathOrUri,
    /// `LOCAL_PATH` or an archive (kind family `archive`).
    NativePathOrArchive,
}

const fn reads(caps: VfsCaps) -> Need {
    Need {
        caps: caps.union(VfsCaps::READ),
        same_fs_alternative: None,
        modifies: false,
        locality: Locality::Any,
    }
}

const fn modifies(caps: VfsCaps) -> Need {
    Need {
        caps,
        same_fs_alternative: None,
        modifies: true,
        locality: Locality::Any,
    }
}

const fn local(need: Need, locality: Locality) -> Need {
    Need { locality, ..need }
}

/// The source and target needs of an operation (`None`: the side is not checked).
fn rule(op: FsOperation, context: &OpContext<'_>) -> (Option<Need>, Option<Need>) {
    let write_target = modifies(if context.directories {
        VfsCaps::WRITE.union(VfsCaps::CREATE_DIR)
    } else {
        VfsCaps::WRITE
    });
    match op {
        FsOperation::Copy => (Some(reads(VfsCaps::empty())), Some(write_target)),
        FsOperation::Move => (
            Some(Need {
                same_fs_alternative: Some(VfsCaps::MOVE),
                ..modifies(VfsCaps::READ.union(VfsCaps::REMOVE))
            }),
            Some(Need {
                same_fs_alternative: Some(VfsCaps::MOVE),
                ..write_target
            }),
        ),
        FsOperation::Rename => (Some(modifies(VfsCaps::RENAME)), None),
        FsOperation::Delete => (Some(modifies(VfsCaps::REMOVE)), None),
        FsOperation::Trash => (Some(modifies(VfsCaps::TRASH)), None),
        FsOperation::SetAttributes(change) => (Some(modifies(change.capability())), None),
        FsOperation::CreateDir => (None, Some(modifies(VfsCaps::CREATE_DIR))),
        FsOperation::CreateFile => (None, Some(modifies(VfsCaps::WRITE))),
        FsOperation::CreateSymlink => (None, Some(modifies(VfsCaps::SYMLINK))),
        FsOperation::CreateHardlink => (
            Some(reads(VfsCaps::empty())),
            Some(modifies(VfsCaps::HARDLINK)),
        ),

        FsOperation::View | FsOperation::Browse => (Some(reads(VfsCaps::empty())), None),
        FsOperation::Open => (
            Some(local(reads(VfsCaps::empty()), Locality::NativePathOrUri)),
            None,
        ),
        FsOperation::Pack => (
            Some(local(reads(VfsCaps::empty()), Locality::NativePath)),
            Some(local(modifies(VfsCaps::WRITE), Locality::NativePath)),
        ),
        FsOperation::Unpack => (
            Some(local(reads(VfsCaps::empty()), Locality::NativePath)),
            Some(local(
                modifies(VfsCaps::WRITE.union(VfsCaps::CREATE_DIR)),
                Locality::NativePath,
            )),
        ),
        FsOperation::UpdateArchive => (
            Some(local(
                modifies(VfsCaps::READ.union(VfsCaps::WRITE)),
                Locality::NativePath,
            )),
            None,
        ),
        FsOperation::Edit | FsOperation::TestArchive | FsOperation::OpenTerminal => (
            Some(local(reads(VfsCaps::empty()), Locality::NativePath)),
            None,
        ),
        FsOperation::Search => (
            Some(local(
                reads(VfsCaps::empty()),
                Locality::NativePathOrArchive,
            )),
            None,
        ),
        FsOperation::Compare => (Some(reads(VfsCaps::empty())), Some(reads(VfsCaps::empty()))),
        FsOperation::Restore => (Some(modifies(VfsCaps::TRASH_BIN)), None),
        FsOperation::EmptyTrash => (
            Some(modifies(VfsCaps::TRASH_BIN.union(VfsCaps::REMOVE))),
            None,
        ),
    }
}

/// Whether `op` is allowed on the file systems in `context`. Pure; no I/O.
///
/// Checks the sources first, then the target; per location in this order: no
/// backend ([`DenialCode::Unsupported`]), read-only when modified
/// ([`DenialCode::ReadOnly`]), native paths ([`DenialCode::NotLocal`]), then the
/// capabilities ([`DenialCode::MissingCapability`]).
pub fn check(op: FsOperation, context: &OpContext<'_>) -> Result<(), Denial> {
    let (source, target) = rule(op, context);
    if let Some(need) = source {
        for info in &context.sources {
            check_side(op, need, info, context.same_file_system)?;
        }
    }
    if let (Some(need), Some(info)) = (target, context.target) {
        check_side(op, need, info, context.same_file_system)?;
    }
    if op == FsOperation::CreateHardlink && context.target.is_some() && !context.same_file_system {
        return Err(Denial::new(
            DenialCode::CrossFileSystem,
            gettext("Hard links can only be created on the same file system"),
        ));
    }
    Ok(())
}

fn check_side(op: FsOperation, need: Need, info: &FsInfo, same_fs: bool) -> Result<(), Denial> {
    if info.kind == FsKind::UNSUPPORTED {
        return Err(Denial::new(DenialCode::Unsupported, info.label.clone()));
    }
    if info.allows(VfsCaps::ELEVATED)
        && let Some(denial) = elevated_denial(op)
    {
        return Err(denial);
    }
    if info.kind == FsKind::TRASH && !info.allows(need.caps) {
        return Err(trash_denial(info, need.caps - info.caps));
    }
    if need.modifies
        && let Some(reason) = info.read_only
    {
        return Err(read_only(reason, info));
    }
    let locality = match need.locality {
        Locality::Any => true,
        Locality::NativePath => info.allows(VfsCaps::LOCAL_PATH),
        Locality::NativePathOrUri => {
            info.allows(VfsCaps::LOCAL_PATH) || info.traits.path_style == PathStyle::Uri
        }
        Locality::NativePathOrArchive => {
            info.allows(VfsCaps::LOCAL_PATH) || info.kind.family() == "archive"
        }
    };
    if !locality {
        let only = match need.locality {
            Locality::NativePathOrUri => gettext("local folders and network locations"),
            Locality::NativePathOrArchive => gettext("local folders and archives"),
            Locality::Any | Locality::NativePath => gettext("local folders"),
        };
        return Err(Denial::new(
            DenialCode::NotLocal,
            // Translators: {action} is an operation name such as "Packing", {only}
            // names the supported places (e.g. "local folders"), {place} names the
            // unsupported file systems in the plural (e.g. "ZIP archives").
            gettext("{action} works only in {only}, not in {place}").fill(&[
                ("action", &op.action()),
                ("only", &only),
                ("place", &plural_mid(info)),
            ]),
        ));
    }
    if info.allows(need.caps) {
        return Ok(());
    }
    if same_fs
        && let Some(alternative) = need.same_fs_alternative
        && info.allows(alternative)
    {
        return Ok(());
    }
    let missing = need.caps - info.caps;
    Err(missing_capability(missing, info))
}

/// Why `op` is refused on a location opened with administrator rights
/// ([`VfsCaps::ELEVATED`]), if it is: what runs a program on the files as the user
/// (the external editor, archive tools that read or rewrite an archive in place)
/// could not use them, and the trash would be the administrator's. Opening with an
/// application and the terminal stay available; they run as the user.
fn elevated_denial(op: FsOperation) -> Option<Denial> {
    let reason = match op {
        FsOperation::Trash => gettext(
            "Items opened with administrator rights cannot be moved to the trash; delete them permanently instead",
        ),
        FsOperation::Edit | FsOperation::TestArchive | FsOperation::UpdateArchive => {
            // Translators: {action} is an operation name such as "Testing archives".
            gettext("{action} is not available with administrator rights")
                .fill(&[("action", &op.action())])
        }
        _ => return None,
    };
    Some(Denial::new(DenialCode::Elevated, reason))
}

/// An operation the trash does not allow: things are only taken out of it (restored
/// or deleted), never added to it or changed inside it.
fn trash_denial(info: &FsInfo, missing: VfsCaps) -> Denial {
    let text = if info.read_only.is_some() {
        gettext("Items inside a folder in the trash can only be copied out")
    } else {
        gettext("Items in the trash can only be restored, copied out or deleted")
    };
    Denial::new(DenialCode::MissingCapability(missing), text)
}

pub(crate) fn missing_capability(missing: VfsCaps, info: &FsInfo) -> Denial {
    // Name the first missing flag (declaration order); the code carries all of them.
    let first = missing.iter().next().unwrap_or(missing);
    let subject = plural(info);
    let text = if first == VfsCaps::TRASH_BIN {
        gettext("This works only in the trash")
    } else if first == VfsCaps::TRASH {
        // Translators: {subject} names file systems in the plural, e.g. "FAT file systems".
        gettext("{subject} have no trash").fill(&[("subject", &subject)])
    } else {
        // Translators: a feature a file system lacks, used in "{subject} do not
        // support {feature}"; it follows "support".
        let feature = match first {
            VfsCaps::READ => gettext("reading"),
            VfsCaps::WRITE => gettext("writing files"),
            VfsCaps::CREATE_DIR => gettext("creating folders"),
            VfsCaps::REMOVE => gettext("deleting"),
            VfsCaps::RENAME => gettext("renaming"),
            VfsCaps::MOVE => gettext("moving without copying"),
            VfsCaps::SYMLINK => gettext("symbolic links"),
            VfsCaps::HARDLINK => gettext("hard links"),
            VfsCaps::WATCH => gettext("change notifications"),
            VfsCaps::PERMISSIONS => gettext("permissions"),
            VfsCaps::OWNERSHIP => gettext("changing owners"),
            VfsCaps::SET_TIMES => gettext("changing modification times"),
            VfsCaps::SET_ATTRIBUTES => gettext("file attributes"),
            VfsCaps::SEEK => gettext("random access"),
            VfsCaps::LOCAL_PATH => gettext("local paths"),
            VfsCaps::SERVER_SIDE_COPY => gettext("server-side copies"),
            VfsCaps::ATOMIC_REPLACE => gettext("atomic file replacement"),
            _ => gettext("this operation"),
        };
        // Translators: {subject} names file systems in the plural (e.g. "ZIP
        // archives"); {feature} is a feature such as "deleting" or "hard links".
        gettext("{subject} do not support {feature}")
            .fill(&[("subject", &subject), ("feature", &feature)])
    };
    Denial::new(DenialCode::MissingCapability(missing), text)
}

/// Why folders are neither deleted nor, with `moving`, moved away where
/// [`VfsCaps::KEEPS_FOLDERS`] is set: asked before anything is touched.
#[must_use]
pub fn folders_kept(moving: bool) -> Denial {
    let reason = if moving {
        gettext("Folders cannot be moved from here, because they cannot be deleted here")
    } else {
        gettext("Folders cannot be deleted here")
    };
    Denial::new(
        DenialCode::MissingCapability(VfsCaps::KEEPS_FOLDERS),
        reason,
    )
}

/// Whether `name` can be stored on the file system ([`crate::NameRules::validate`]).
/// The reason quotes the name and names the file system: "“a:b” is not a valid name
/// on Windows shares (SMB): “:” is not allowed".
pub fn check_name(name: impl AsRef<OsStr>, info: &FsInfo) -> Result<(), Denial> {
    let name = name.as_ref();
    info.traits.names.validate_os(name).map_err(|problem| {
        let detail = match &problem {
            NameProblem::Empty => gettext("the name is empty"),
            NameProblem::DotName => gettext("“.” and “..” are reserved"),
            NameProblem::TooLong { max, unit } => {
                let count = u64::try_from(*max).unwrap_or(u64::MAX);
                match *unit {
                    "bytes" => ngettext(
                        "names can have at most 1 byte",
                        "names can have at most {n} bytes",
                        count,
                    ),
                    "characters" => ngettext(
                        "names can have at most 1 character",
                        "names can have at most {n} characters",
                        count,
                    ),
                    other => format!("names can have at most {max} {other}"),
                }
            }
            NameProblem::ForbiddenChar(ch) if u32::from(*ch) < 0x20 => {
                gettext("control characters are not allowed")
            }
            // Translators: {char} is one forbidden character.
            NameProblem::ForbiddenChar(ch) => {
                gettext("“{char}” is not allowed").fill(&[("char", ch)])
            }
            // Translators: {name} is a reserved file name such as "CON".
            NameProblem::Reserved(reserved) => {
                gettext("“{name}” is a reserved name").fill(&[("name", reserved)])
            }
            NameProblem::TrailingDotOrSpace => gettext("names cannot end with a dot or a space"),
            NameProblem::NotUnicode => gettext("names must be valid Unicode"),
        };
        Denial::new(
            DenialCode::InvalidName(problem),
            // Translators: {name} is the file name, {place} names the file systems
            // in the plural (e.g. "FAT file systems"), {detail} is a reason such as
            // "“:” is not allowed".
            gettext("“{name}” is not a valid name on {place}: {detail}").fill(&[
                ("name", &name.to_string_lossy()),
                ("place", &plural_mid(info)),
                ("detail", &detail),
            ]),
        )
    })
}

/// Whether a file of `size` bytes fits ([`crate::FsTraits::max_file_size`]):
/// "FAT file systems cannot store files larger than 4 GiB".
pub fn check_file_size(size: u64, info: &FsInfo) -> Result<(), Denial> {
    match info.traits.max_file_size {
        Some(max) if size > max => Err(Denial::new(
            DenialCode::TooLarge { size, max },
            // Translators: {subject} names file systems in the plural (e.g. "FAT
            // file systems"), {limit} is a size such as "4 GiB".
            gettext("{subject} cannot store files larger than {limit}")
                .fill(&[("subject", &plural(info)), ("limit", &size_limit(max))]),
        )),
        _ => Ok(()),
    }
}

/// The per-file precheck of a copy: the name ([`check_name`]) and the size
/// ([`check_file_size`], then the reason names the file).
pub fn check_file(name: impl AsRef<OsStr>, size: u64, info: &FsInfo) -> Result<(), Denial> {
    let name = name.as_ref();
    check_name(name, info)?;
    check_file_size(size, info).map_err(|denial| Denial {
        // Translators: {name} is a file name, {reason} the explanation, e.g. "FAT
        // file systems cannot store files larger than 4 GiB".
        reason: gettext("“{name}” is too large: {reason}").fill(&[
            ("name", &name.to_string_lossy()),
            ("reason", &denial.reason),
        ]),
        ..denial
    })
}

/// Whether two names refer to the same entry on the file system (its
/// [`CaseSensitivity`]): "Readme" and "README" are the same on FAT and SMB. Use it to
/// detect destination conflicts from listings without asking the backend.
pub fn same_name(left: impl AsRef<OsStr>, right: impl AsRef<OsStr>, info: &FsInfo) -> bool {
    let (left, right) = (left.as_ref(), right.as_ref());
    if left == right {
        return true;
    }
    match (info.traits.case, left.to_str(), right.to_str()) {
        (CaseSensitivity::Sensitive, ..) | (_, None, _) | (_, _, None) => false,
        (case, Some(left), Some(right)) => case.same_name(left, right),
    }
}

/// "4 GiB" for the FAT limit (4 GiB - 1 byte); exact sizes otherwise.
fn size_limit(max: u64) -> String {
    const GIB: u64 = 1 << 30;
    let rounded = max.saturating_add(1);
    if rounded.is_multiple_of(GIB) {
        format!("{} GiB", rounded / GIB)
    } else {
        crate::format_size_iec(max)
    }
}

fn same_backend(left: &Arc<dyn Vfs>, right: &Arc<dyn Vfs>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(left), Arc::as_ptr(right))
}

impl VfsRegistry {
    /// [`check`] with the infos of `sources` and of `target`.
    ///
    /// For operations that take entries out of their folder or rename them there
    /// (`Move`, `Rename`, `Delete`, `Trash`) a source's info is that of its parent
    /// folder when the same backend serves it (a symbolic link is removed from the
    /// folder it is in, wherever it points); otherwise, and for the other operations,
    /// that of the location itself. Infos are resolved once per distinct location, and
    /// once for all entries of a folder that its info describes too
    /// ([`Vfs::described_by_folder`]): on Windows each question asks the volume.
    ///
    /// Resolving infos may block on a `GioVfs` cache miss; call this from a worker
    /// (jobs do) and use [`check`] with stored infos on the GTK thread.
    pub fn check(
        &self,
        op: FsOperation,
        sources: &[Location],
        target: Option<&Location>,
    ) -> Result<(), Denial> {
        let in_parent = matches!(
            op,
            FsOperation::Move
                | FsOperation::Rename
                | FsOperation::Delete
                | FsOperation::Trash
                | FsOperation::Restore
        );
        let mut seen: HashSet<Location> = HashSet::new();
        let mut infos: Vec<FsInfo> = Vec::new();
        let mut backends: Vec<Arc<dyn Vfs>> = Vec::new();
        for source in sources {
            // The parent only when the same backend serves it: an exactly registered
            // location (`VfsRegistry::register`) is described by its own backend.
            let own = self.resolve(source);
            let location = match crate::parent_location(source) {
                Some(parent)
                    if same_backend(&self.resolve(&parent), &own)
                        && (in_parent || own.described_by_folder(source)) =>
                {
                    parent
                }
                _ => source.clone(),
            };
            if seen.contains(&location) {
                continue;
            }
            let vfs = self.resolve(&location);
            infos.push(vfs.info(&location));
            backends.push(vfs);
            seen.insert(location);
        }
        let target = target.map(|target| {
            let vfs = self.resolve(target);
            (vfs.info(target), vfs)
        });
        let same_file_system = match &target {
            Some((info, vfs)) => infos.iter().zip(&backends).all(|(source, backend)| {
                same_backend(backend, vfs) && source.kind == info.kind && source.label == info.label
            }),
            None => {
                backends
                    .windows(2)
                    .all(|pair| same_backend(&pair[0], &pair[1]))
                    && infos
                        .windows(2)
                        .all(|pair| pair[0].kind == pair[1].kind && pair[0].label == pair[1].label)
            }
        };
        let context = OpContext {
            sources: infos.iter().collect(),
            target: target.as_ref().map(|(info, _)| info),
            same_file_system,
            directories: false,
        };
        check(op, &context)
    }
}

#[cfg(test)]
mod tests;
