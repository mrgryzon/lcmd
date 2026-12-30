//! The operation policy in the UI: which commands are available at the current
//! locations, and why not.
//!
//! [`action_denial`] maps a window action to an [`FsOperation`] and runs the pure
//! [`lcmd_core::policy::check`] with the [`FsInfo`] the listing worker stored for
//! the active panel (the sources) and the other panel (the target). It never
//! blocks: while a panel's `fs_info` is still `None` (listing in progress) the
//! command stays available and the job checks again.
//!
//! [`LcmdWindow::refresh_policy_actions`] disables the denied `win.<action>`s, so
//! the menu, toolbar, function-key bar and palette grey them out, and sets the
//! reason as the tooltip of their buttons. A disabled action would also swallow
//! its accelerator, so the window's shortcut controller asks
//! [`LcmdWindow::refuse_denied_action`] first: keyboard users get a toast with
//! the reason instead of silence.

use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::policy::check;

use crate::i18n::{Fill, gettext};
use lcmd_core::{
    AttributeChange, Denial, DenialCode, FsInfo, FsKind, FsOperation, Location, OpContext,
    ReadOnlyReason, Side, VfsCaps,
};

use crate::window::LcmdWindow;

/// Window actions whose availability the policy decides.
pub(crate) const POLICY_ACTIONS: &[&str] = &[
    "copy",
    "copy-here",
    "move",
    "copy-options",
    "move-options",
    "rename",
    "multi-rename",
    "mkdir",
    "new-file",
    "new-disk-image",
    "link",
    "delete",
    "delete-key",
    "delete-permanent",
    "restore",
    "empty-trash",
    "clipboard-copy",
    "clipboard-cut",
    "clipboard-paste",
    "view",
    "quick-view",
    "external-editor",
    "open-with-other",
    "open-as-document",
    "enter-archive",
    "pack",
    "unpack",
    "test-archive",
    "split",
    "combine",
    "encode",
    "decode",
    "checksum-create",
    "checksum-verify",
    "calc-folder-sizes",
    "branch-view",
    "disk-usage",
    "file-search",
    "synchronize",
    "compare-dirs",
    "find-duplicates",
    "mark-duplicates-but-first",
    "mark-duplicates-but-newest",
    // Context menu items (the menu is built per entry; these decide per panel).
    "context-open",
    "context-paste-folder",
    "context-rename",
    "context-trash",
    "context-delete",
    "context-calculate-size",
    "context-change-attributes",
    // Not a file-system operation: decided by where comments can be kept.
    "edit-comment",
    // Not a file-system operation: available while the journal has something.
    "undo",
];

/// Whether two infos describe the same kind of file system (best effort, as
/// `VfsRegistry::check` does: same kind and label), which allows `MOVE`.
#[must_use]
pub(crate) fn same_file_system(a: &FsInfo, b: &FsInfo) -> bool {
    a.kind == b.kind && a.label == b.label
}

/// The sources side only: the operation on the selection of one panel.
fn on_sources(op: FsOperation, source: &FsInfo) -> Result<(), Denial> {
    check(op, &OpContext::new().source(source))
}

/// A denial with an operation-specific sentence (the policy's generic "ZIP
/// archives are read-only" would be wrong where an archive can be changed in
/// some ways, e.g. deleting members of a ZIP or adding files to it).
pub(crate) fn archive_denial(reason: &str) -> Denial {
    Denial {
        code: DenialCode::ReadOnly(ReadOnlyReason::Format),
        reason: reason.to_owned(),
    }
}

/// Whether the archive's own info decides what can be done inside it: archives
/// changed in place (FAT disk images; see `lcmd_core::vfs::archive::writable`),
/// also when they are read-only for a reason other than their format (a
/// read-only file, an image inside another archive, a volume that needs
/// checking), so the policy gives that reason. Other archives are rewritten as
/// a whole by special jobs, or not at all.
#[must_use]
pub(crate) fn changed_in_place(info: &FsInfo) -> bool {
    changed_inside(info) && !is_plugin_archive(info)
}

/// Whether items can be created and renamed inside the archive one by one:
/// archives [`changed_in_place`], and those that a plugin writes.
#[must_use]
pub(crate) fn changed_inside(info: &FsInfo) -> bool {
    info.kind.family() == "archive" && info.read_only != Some(ReadOnlyReason::Format)
}

/// Whether a plugin reads the archive. Its info says what can be done inside
/// it, from what the plugin's manifest allows. An archive that can be changed is
/// written anew for each change (`lcmd_core::vfs::archive::rewritable`): items are
/// added and deleted by the jobs that take all of them at once, as in a ZIP
/// archive, and nothing is moved into it or out of it.
fn is_plugin_archive(info: &FsInfo) -> bool {
    info.kind.as_str().starts_with("archive/plugin/")
}

/// Whether `op` can be done inside the archive of a plugin at `location`: its
/// info and the folder of the archive file must allow it.
fn in_plugin_archive(
    op: FsOperation,
    location: &Location,
    info: &FsInfo,
    parent_info: ParentInfo<'_>,
) -> Result<(), Denial> {
    check(op, &OpContext::new().target(info).source(info))?;
    let container = lcmd_core::ops::archive::archive_container(location)
        .and_then(|(container, _)| container.parent());
    match container.and_then(parent_info) {
        Some(parent) => check(FsOperation::UpdateArchive, &OpContext::at(&parent)),
        None => Ok(()),
    }
}

/// The translated reason why the local archive file cannot be changed although
/// its format can (`lcmd_core::vfs::archive::update_refusal`: reads 4 bytes, so
/// it is asked only for commands that would change the archive).
fn refusal_message(container: &std::path::Path) -> Option<String> {
    lcmd_core::vfs::archive::update_refusal(container).map(|message| {
        if message == lcmd_core::vfs::archive::SFX_READ_ONLY_MESSAGE {
            gettext("Self-extracting archives are read-only")
        } else {
            gettext("Multipart archives are read-only")
        }
    })
}

/// "New folder" and "New file" inside an archive: refused for every format
/// that cannot have them; ZIP and TAR archives can, so the reason is the
/// archive file's own refusal, if any.
fn creation_denial(location: &Location, kind: &str, generic: String) -> Denial {
    let creatable = kind == "archive/zip" || kind.starts_with("archive/tar");
    let reason = lcmd_core::ops::archive::archive_container(location)
        .filter(|_| creatable)
        .and_then(|(container, _)| refusal_message(container));
    archive_denial(&reason.unwrap_or(generic))
}

/// The folder containing an archive file, as the policy sees it (the info of
/// the file system the archive file lives on), or `None` when unknown.
type ParentInfo<'a> = &'a dyn Fn(&std::path::Path) -> Option<FsInfo>;

/// Whether the archive at `location` can be rewritten in place, to delete
/// members (`deleting`) or add some: ZIP and TAR archives. The archive file's own
/// folder must allow `UpdateArchive` (writable mount).
fn updatable(
    location: &Location,
    info: &FsInfo,
    deleting: bool,
    parent_info: ParentInfo<'_>,
) -> Result<(), Denial> {
    let Some((container, _)) = lcmd_core::ops::archive::archive_container(location) else {
        return Err(archive_denial(&gettext(
            "Nested archives cannot be modified",
        )));
    };
    let kind = info.kind.as_str();
    if kind == "archive/rar" {
        return Err(archive_denial(&gettext("RAR archives are read-only")));
    }
    if matches!(
        kind,
        "archive/iso" | "archive/udf" | "archive/cue" | "archive/bin"
    ) {
        return Err(archive_denial(&gettext("Disc images are read-only")));
    }
    if matches!(
        kind,
        "archive/fat"
            | "archive/vhd"
            | "archive/vdi"
            | "archive/qcow2"
            | "archive/disk"
            | "archive/vhdx"
            | "archive/vmdk"
    ) {
        return Err(archive_denial(&gettext("Disk images are read-only")));
    }
    if kind == "archive/message" {
        return Err(archive_denial(&gettext("E-mail messages are read-only")));
    }
    if kind == "archive/mbox" {
        return Err(archive_denial(&gettext("Mailboxes are read-only")));
    }
    if kind == "archive/squashfs" {
        return Err(archive_denial(&gettext(
            lcmd_core::vfs::archive::vdisk::SQUASHFS_WRITE_MESSAGE,
        )));
    }
    // A multipart set or a program with an archive after it: refused with that reason
    // whatever the format the set is read as (a spanned ZIP may be read by 7-Zip).
    if let Some(reason) = refusal_message(container) {
        return Err(archive_denial(&reason));
    }
    let supported = kind == "archive/zip" || kind.starts_with("archive/tar");
    if !supported {
        return Err(archive_denial(&if deleting {
            gettext("Items can be deleted only inside ZIP and TAR archives")
        } else {
            gettext("Items can be added only to ZIP and TAR archives")
        }));
    }
    match container.parent().and_then(parent_info) {
        Some(parent) => check(FsOperation::UpdateArchive, &OpContext::at(&parent)),
        None => Ok(()),
    }
}

/// Commands in an archive panel that master refused or failed late, with the
/// reason that names the operation; `None` for commands the generic checks
/// decide (copy out, view, unpack, test, pack, edit, ...).
fn in_archive(
    action: &str,
    source: &FsInfo,
    location: &Location,
    parent_info: ParentInfo<'_>,
) -> Option<Result<(), Denial>> {
    let denied = |reason: String| Some(Err(archive_denial(&reason)));
    if is_plugin_archive(source) {
        let op = match action {
            "clipboard-paste" | "context-paste-folder" => FsOperation::Copy,
            "delete" | "delete-key" | "delete-permanent" | "context-delete" => FsOperation::Delete,
            "move" | "clipboard-cut" => return Some(Err(moved_out_of_archive())),
            "link" => return denied(gettext("Links cannot point into archives")),
            // The generic checks say it.
            _ => return None,
        };
        return Some(in_plugin_archive(op, location, source, parent_info));
    }
    match action {
        "mkdir" => Some(Err(creation_denial(
            location,
            source.kind.as_str(),
            gettext("Folders cannot be created inside archives"),
        ))),
        "new-file" | "new-disk-image" => Some(Err(creation_denial(
            location,
            source.kind.as_str(),
            gettext("Files cannot be created inside archives"),
        ))),
        "link" => denied(gettext("Links cannot point into archives")),
        "rename" | "multi-rename" | "context-rename" => {
            denied(gettext("Items cannot be renamed inside archives"))
        }
        "move" | "clipboard-cut" => Some(Err(moved_out_of_archive())),
        // Pasting adds to the archive file, as Copy into it does.
        "clipboard-paste" | "context-paste-folder" => {
            Some(updatable(location, source, false, parent_info))
        }
        "delete" | "delete-key" | "delete-permanent" | "context-delete" | "context-trash" => {
            Some(updatable(location, source, true, parent_info))
        }
        _ => None,
    }
}

fn moved_out_of_archive() -> Denial {
    archive_denial(&gettext("Items cannot be moved out of archives"))
}

/// Whether items can be added to the archive at `target` (one that is not
/// changed in place), for Copy, Move, paste and drop: nothing is moved into it,
/// nothing comes straight from another archive, and its format and file must
/// allow it. The sources' own check ([`FsOperation::Pack`]) is separate.
fn into_archive(
    moving: bool,
    from_archive: bool,
    target: &Location,
    target_info: &FsInfo,
    parent_info: ParentInfo<'_>,
) -> Result<(), Denial> {
    if moving {
        return Err(archive_denial(&gettext(
            "Items cannot be moved into archives",
        )));
    }
    if from_archive {
        return Err(archive_denial(&gettext(
            "Items cannot be copied from one archive into another",
        )));
    }
    if is_plugin_archive(target_info) {
        return in_plugin_archive(FsOperation::Copy, target, target_info, parent_info);
    }
    updatable(target, target_info, false, parent_info)
}

/// The folders `sources` are in, each once.
fn source_folders(sources: &[Location]) -> Vec<Location> {
    let mut seen = std::collections::HashSet::new();
    sources
        .iter()
        .map(|source| lcmd_core::parent_location(source).unwrap_or_else(|| source.clone()))
        .filter(|folder| seen.insert(folder.clone()))
        .collect()
}

/// Why pasted or dropped `sources` cannot be added to the archive at `target`,
/// with the reasons of Copy (F5) and Move (F6).
pub(crate) fn add_to_archive_denial(
    registry: &lcmd_core::VfsRegistry,
    sources: &[Location],
    moving: bool,
    target: &Location,
    target_info: &FsInfo,
) -> Option<Denial> {
    let from_archive = sources
        .iter()
        .any(|source| matches!(source, Location::Archive { .. }));
    into_archive(moving, from_archive, target, target_info, &|folder| {
        Some(registry.info(&Location::local(folder)))
    })
    .and_then(|()| registry.check(FsOperation::Pack, &source_folders(sources), None))
    .err()
}

/// Why `sources`, which may come from anywhere, cannot be moved away from where
/// they are. Each one's own file system decides.
pub(crate) fn move_away_denial(
    registry: &lcmd_core::VfsRegistry,
    sources: &[Location],
) -> Option<Denial> {
    let in_rewritten_archive = source_folders(sources).iter().any(|folder| {
        matches!(folder, Location::Archive { .. }) && !changed_in_place(&registry.info(folder))
    });
    if in_rewritten_archive {
        return Some(moved_out_of_archive());
    }
    registry.check(FsOperation::Move, sources, None).err()
}

/// "Compare folders" marks entries of the two listings: both panels must show
/// real folders (not search results or a usage view) that can be read.
fn compare_dirs_available(
    source: &FsInfo,
    location: &Location,
    target: Option<(&FsInfo, &Location)>,
) -> Result<(), Denial> {
    let virtual_view = |location: &Location| matches!(location, Location::Virtual { .. });
    if virtual_view(location) || target.is_some_and(|(_, other)| virtual_view(other)) {
        return Err(Denial {
            code: DenialCode::Unsupported,
            reason: gettext("Search results and disk usage views cannot be compared as folders"),
        });
    }
    let mut context = OpContext::new().source(source);
    if let Some((info, _)) = target {
        context = context.target(info);
    }
    check(FsOperation::Compare, &context)
}

/// "Create link…": the links go to the other panel's folder when it is a local
/// one (its file system must have links), else to the active panel's own folder.
/// Symbolic or hard links are enough: the dialog offers both kinds.
fn link_available(source: &FsInfo, target: Option<(&FsInfo, &Location)>) -> Result<(), Denial> {
    let destination = match target {
        Some((info, Location::Local(_))) => info,
        Some((_, Location::Archive { .. })) => {
            return Err(archive_denial(&gettext(
                "Links cannot be created inside archives",
            )));
        }
        _ => source,
    };
    check(
        FsOperation::CreateSymlink,
        &OpContext::new().target(destination),
    )
    .or_else(|denial| {
        check(FsOperation::CreateHardlink, &OpContext::at(destination)).map_err(|_| denial)
    })
}

/// The policy decision for `action` given the infos of the active panel
/// (`source`, with its `location`) and the other panel (`target`).
///
/// `None` target: the other panel is still loading. Actions that are not file
/// system operations are always allowed.
#[allow(clippy::too_many_lines)]
pub(crate) fn decide(
    action: &str,
    source: &FsInfo,
    location: &Location,
    target: Option<(&FsInfo, &Location)>,
    parent_info: ParentInfo<'_>,
) -> Result<(), Denial> {
    // "Copy with options" is Copy with its box, and so is Move.
    let action = match action {
        "copy-options" => "copy",
        "move-options" => "move",
        other => other,
    };
    if action == "compare-dirs" {
        return compare_dirs_available(source, location, target);
    }
    // Copy here is a copy into the panel's own folder: the same checks, the
    // same messages (archives that cannot be changed refuse it as Copy does).
    if action == "copy-here" {
        if matches!(location, Location::Virtual { .. }) {
            return Err(Denial {
                code: DenialCode::Unsupported,
                reason: gettext("Not available in search results and similar views"),
            });
        }
        if matches!(location, Location::Archive { .. }) {
            // Translators: the reason Copy here (copy into the same folder under a new name) is refused inside an archive or disk image.
            return Err(archive_denial(&gettext(
                "Copy here is not available inside archives",
            )));
        }
        return decide(
            "copy",
            source,
            location,
            Some((source, location)),
            parent_info,
        );
    }
    let inside_archive = matches!(location, Location::Archive { .. });
    if inside_archive
        && !changed_in_place(source)
        && let Some(result) = in_archive(action, source, location, parent_info)
    {
        return result;
    }
    // The mark helpers need the rows of a duplicate search.
    if matches!(
        action,
        "mark-duplicates-but-first" | "mark-duplicates-but-newest"
    ) {
        return if lcmd_core::duplicates::is_results_location(location) {
            Ok(())
        } else {
            Err(Denial {
                code: DenialCode::Unsupported,
                reason: gettext("Only available in the results of Find duplicates"),
            })
        };
    }
    // The entries of a virtual folder (search results, branch view) are real
    // files elsewhere: the folder's own info says nothing about them, and the
    // jobs check each entry's file system. Only what is created in the folder
    // itself, or copied into the other panel, is decided here.
    if matches!(location, Location::Virtual { .. })
        && !matches!(
            action,
            "mkdir" | "new-file" | "new-disk-image" | "clipboard-paste"
        )
    {
        return match (action, target) {
            ("copy" | "move", Some((info, location)))
                if lcmd_core::ops::archive::archive_container(location).is_none()
                    || changed_in_place(info) =>
            {
                let op = if action == "move" {
                    FsOperation::Move
                } else {
                    FsOperation::Copy
                };
                check(op, &OpContext::new().target(info))
            }
            _ => Ok(()),
        };
    }
    // Splitting, joining, encoding and checksums work on files where they
    // are; in the trash they are refused as a change of the item is.
    if source.kind == FsKind::TRASH
        && matches!(
            action,
            "split" | "combine" | "encode" | "decode" | "checksum-create" | "checksum-verify"
        )
    {
        return on_sources(FsOperation::Rename, source);
    }
    match action {
        "copy" | "move" => {
            let moving = action == "move";
            let op = if moving {
                FsOperation::Move
            } else {
                FsOperation::Copy
            };
            let Some((target_info, target_location)) = target else {
                return on_sources(op, source);
            };
            // Copying into an archive adds to the archive file in place: the
            // packer reads native paths and the format must be rewritable.
            // Archives changed in place are file systems like any other.
            if matches!(target_location, Location::Archive { .. }) && !changed_in_place(target_info)
            {
                into_archive(
                    moving,
                    inside_archive,
                    target_location,
                    target_info,
                    parent_info,
                )?;
                return check(FsOperation::Pack, &OpContext::new().source(source));
            }
            check(
                op,
                &OpContext::new()
                    .source(source)
                    .target(target_info)
                    .same_file_system(same_file_system(source, target_info)),
            )
        }
        // The chosen application gets a temporary copy of a file that no
        // application can read by its address (cloud storage, lcmd's own SFTP
        // and FTP clients, plugins), so the file only has to be read.
        "context-open" | "open-with-other"
            if crate::archives::archive_open::only_through_copy(location) =>
        {
            on_sources(FsOperation::View, source)
        }
        "context-open" | "open-with-other" | "open-as-document" => {
            on_sources(FsOperation::Open, source)
        }
        // lcmd reads the file itself, so no application has to reach it: also on
        // the servers of its own clients and inside archives.
        "enter-archive" => on_sources(FsOperation::Browse, source),
        "context-trash" => on_sources(FsOperation::Trash, source),
        "context-change-attributes" => on_sources(
            FsOperation::SetAttributes(AttributeChange::Permissions),
            source,
        )
        .or_else(|denial| {
            on_sources(
                FsOperation::SetAttributes(AttributeChange::WindowsAttributes),
                source,
            )
            .map_err(|_| denial)
        }),
        "context-rename" | "rename" | "multi-rename" => on_sources(FsOperation::Rename, source),
        "mkdir" => check(FsOperation::CreateDir, &OpContext::at(source)),
        "new-file" | "new-disk-image" => check(FsOperation::CreateFile, &OpContext::at(source)),
        "link" => link_available(source, target),
        "delete" | "delete-key" => {
            // Permanent deletion is the fallback where there is no trash.
            let permanent = on_sources(FsOperation::Delete, source);
            if permanent.is_ok() || on_sources(FsOperation::Trash, source).is_ok() {
                Ok(())
            } else {
                permanent
            }
        }
        "context-delete" | "delete-permanent" => on_sources(FsOperation::Delete, source),
        "restore" => on_sources(FsOperation::Restore, source),
        "empty-trash" => on_sources(FsOperation::EmptyTrash, source),
        "clipboard-copy" => on_sources(FsOperation::Copy, source),
        "clipboard-cut" => on_sources(FsOperation::Move, source),
        // The destination of a paste is the active panel; the sources are not known.
        "clipboard-paste" | "context-paste-folder" => {
            check(FsOperation::Copy, &OpContext::new().target(source))
        }
        "view" | "quick-view" | "checksum-verify" => on_sources(FsOperation::View, source),
        "external-editor" => on_sources(FsOperation::Edit, source),
        "pack" => on_sources(FsOperation::Pack, source),
        // Inside an archive the members are extracted; the archive file's own
        // location is local by construction.
        "unpack" | "test-archive" if inside_archive => Ok(()),
        "unpack" => check(FsOperation::Unpack, &OpContext::new().source(source)),
        "test-archive" => on_sources(FsOperation::TestArchive, source),
        // Reads the files and writes the checksum file next to them, or into the
        // other panel's folder when this one is read-only (the dialog offers it).
        "checksum-create" | "split" | "combine" | "encode" | "decode" => {
            on_sources(FsOperation::View, source)?;
            let here = check(FsOperation::CreateFile, &OpContext::new().target(source));
            match (here, target) {
                (Err(denial), Some((other, _))) => {
                    check(FsOperation::CreateFile, &OpContext::new().target(other))
                        .map_err(|_| denial)
                }
                (here, _) => here,
            }
        }
        "context-calculate-size" | "calc-folder-sizes" | "branch-view" | "disk-usage" => {
            on_sources(FsOperation::Browse, source)
        }
        "file-search" | "find-duplicates" => check(FsOperation::Search, &OpContext::at(source)),
        "synchronize" => {
            let mut context = OpContext::new().source(source);
            if let Some((target_info, _)) = target {
                context = context.target(target_info);
            }
            check(FsOperation::Compare, &context)
        }
        _ => Ok(()),
    }
}

/// `"Title: reason"` for the tooltip of a denied command.
fn tooltip(action: &str, reason: &str) -> String {
    let title = lcmd_app::command_surfaces::COMMANDS
        .iter()
        .find(|command| command.action == action)
        .map_or_else(
            || action.to_owned(),
            lcmd_app::command_surfaces::Command::title,
        );
    // Translators: the tooltip of a command that is not available: the command's name, then the reason.
    gettext("{title}: {reason}").fill(&[("title", &title), ("reason", &reason)])
}

/// Toast text: sentence style, no trailing full stop.
fn toast_text(reason: &str) -> &str {
    reason.trim_end_matches('.')
}

impl LcmdWindow {
    /// The file-system info of the panel's current location, once its listing
    /// worker has reported it.
    #[must_use]
    pub(crate) fn panel_fs_info(&self, side: Side) -> Option<Arc<FsInfo>> {
        self.state_fs_info(side)
    }

    /// Why `action` is refused at the current locations; `None` when it is
    /// allowed, not a file-system operation, or the infos are not known yet.
    #[must_use]
    pub(crate) fn action_denial(&self, action: &str) -> Option<Denial> {
        if !POLICY_ACTIONS.contains(&action) {
            return None;
        }
        // Depends on the journal of finished operations, not on the panels.
        if action == "undo" {
            if self.removal_is_newest() {
                return None;
            }
            return self
                .try_operations()
                .and_then(|operations| operations.undo_denial());
        }
        if action == "edit-comment" {
            return self.comment_denial();
        }
        let side = self.active();
        let source = self.panel_fs_info(side)?;
        let location = self.location(side);
        let other = side.other();
        let target = self
            .panel_fs_info(other)
            .map(|info| (info, self.location(other)));
        let registry = self.registry();
        decide(
            action,
            &source,
            &location,
            target.as_ref().map(|(info, location)| (&**info, location)),
            // The archive file is local, so this is a cheap lookup.
            &|folder| Some(registry.info(&Location::local(folder))),
        )
        .err()
        .or_else(|| self.only_folders_kept(action, side, &source))
    }

    /// Why `action` cannot take a folder of `entries`, shown in the panel
    /// `side`, away: its file system deletes files only. The rows of a virtual
    /// folder are elsewhere; the job asks their file systems.
    pub(crate) fn folders_kept_denial(
        &self,
        side: Side,
        entries: &[std::sync::Arc<lcmd_core::Entry>],
        moving: bool,
    ) -> Option<Denial> {
        let kept = self
            .panel_fs_info(side)
            .is_some_and(|info| info.allows(VfsCaps::KEEPS_FOLDERS));
        (kept && entries.iter().any(|entry| entry.is_dir()))
            .then(|| lcmd_core::policy::folders_kept(moving))
    }

    /// `action` is greyed out when what it would act on is folders only that
    /// cannot be deleted. With files among them it explains itself when used.
    fn only_folders_kept(&self, action: &str, side: Side, source: &FsInfo) -> Option<Denial> {
        let moving = match action {
            "delete" | "delete-key" | "delete-permanent" | "context-delete" => false,
            "move" | "clipboard-cut" => true,
            _ => return None,
        };
        if !source.allows(VfsCaps::KEEPS_FOLDERS) {
            return None;
        }
        let entries = self.operation_entries(side);
        (!entries.is_empty() && entries.iter().all(|entry| entry.is_dir()))
            .then(|| lcmd_core::policy::folders_kept(moving))
    }

    /// Shows `denial` as a toast (replacing a lingering one).
    pub(crate) fn show_denial(&self, denial: &Denial) {
        self.notify(
            crate::window::notice::Notice::new(toast_text(&denial.reason))
                .high()
                .timeout(4),
        );
    }

    /// When `action` is denied by the policy: toasts the reason and returns
    /// true, so a shortcut explains itself instead of doing nothing.
    pub(crate) fn refuse_denied_action(&self, action: &str) -> bool {
        match self.action_denial(action) {
            Some(denial) => {
                self.show_denial(&denial);
                true
            }
            None => false,
        }
    }

    /// Enables or disables the policy-driven window actions and the tooltips of
    /// their toolbar and function-key buttons. Cheap: pure checks on stored infos.
    pub(crate) fn refresh_policy_actions(&self) {
        let mut denied: Vec<(&str, String)> = Vec::new();
        for &action in POLICY_ACTIONS {
            let denial = self.action_denial(action);
            if let Some(simple) = self
                .lookup_action(action)
                .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
            {
                let enabled = denial.is_none();
                if simple.is_enabled() != enabled {
                    simple.set_enabled(enabled);
                }
            }
            if let Some(denial) = denial {
                denied.push((action, denial.reason));
            }
        }
        let slots = [
            self.toolbar_slot().child(),
            self.function_key_bar().map(Cast::upcast),
        ];
        for root in slots.into_iter().flatten() {
            update_tooltips(&root, &denied);
        }
    }
}

/// Sets the tooltip of every button bound to a policy action: the reason while
/// denied, the plain command title otherwise.
fn update_tooltips(widget: &gtk::Widget, denied: &[(&str, String)]) {
    if let Some(button) = widget.downcast_ref::<gtk::Button>()
        && let Some(name) = button
            .action_name()
            .and_then(|name| name.strip_prefix("win.").map(str::to_owned))
        && let Some(action) = POLICY_ACTIONS.iter().find(|action| **action == name)
    {
        let text = match denied.iter().find(|(denied, _)| denied == action) {
            Some((_, reason)) => tooltip(action, reason),
            None => tooltip_title(action),
        };
        if button.tooltip_text().as_deref() != Some(text.as_str()) {
            button.set_tooltip_text(Some(&text));
        }
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        update_tooltips(&current, denied);
        child = current.next_sibling();
    }
}

fn tooltip_title(action: &str) -> String {
    lcmd_app::command_surfaces::COMMANDS
        .iter()
        .find(|command| command.action == action)
        .map_or_else(
            || action.to_owned(),
            lcmd_app::command_surfaces::Command::title,
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcmd_core::{FsKind, LocalVfs, Vfs, VfsCaps};

    fn archive(kind: &'static str, label: &'static str) -> FsInfo {
        FsInfo {
            kind: FsKind::from_static(kind),
            label: label.into(),
            read_only: Some(ReadOnlyReason::Format),
            ..FsInfo::basic(VfsCaps::READ)
        }
    }

    fn location(file: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(format!("/tmp/{file}"))),
            inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
        }
    }

    /// A ZIP after a program and a multipart set are refused before anything is
    /// asked, with their own reason; a plain ZIP is not, and folders in a
    /// format that has none keep the generic reason.
    #[test]
    fn archives_that_cannot_be_rewritten_are_refused_with_their_reason() {
        let dir = std::env::temp_dir().join(format!("lcmd-policy-sfx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut program = b"MZ".to_vec();
        program.resize(64, 0);
        std::fs::write(dir.join("setup.exe"), &program).unwrap();
        std::fs::write(dir.join("set.zip.001"), b"PK\x03\x04").unwrap();
        std::fs::write(dir.join("plain.zip"), b"PK\x03\x04").unwrap();
        // A spanned ZIP (WinZip, Info-ZIP): the `.zip` after its `.z01`.
        std::fs::write(dir.join("span.z01"), b"PK\x03\x04").unwrap();
        std::fs::write(dir.join("span.zip"), b"PK\x03\x04").unwrap();
        let at = |file: &str| Location::Archive {
            container: Box::new(Location::local(dir.join(file))),
            inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
        };
        let zip = archive("archive/zip", "ZIP");
        let parent = |_: &std::path::Path| None;
        for (file, message) in [
            ("setup.exe", "Self-extracting archives are read-only"),
            ("set.zip.001", "Multipart archives are read-only"),
        ] {
            for action in [
                "delete",
                "delete-key",
                "mkdir",
                "new-file",
                "new-disk-image",
            ] {
                let result = decide(action, &zip, &at(file), None, &parent);
                assert_eq!(
                    result.err().map(|d| d.reason).as_deref(),
                    Some(message),
                    "{file} {action}"
                );
            }
            let local = LocalVfs.info(&Location::local(&dir));
            let result = decide(
                "copy",
                &local,
                &Location::local(&dir),
                Some((&zip, &at(file))),
                &parent,
            );
            assert_eq!(
                result.err().map(|d| d.reason).as_deref(),
                Some(message),
                "{file} copy in"
            );
        }
        // Opened through 7-Zip, a spanned ZIP is not of the ZIP kind: the multipart
        // reason still comes first.
        let spanned = archive("archive/7z", "7z archive");
        for action in ["delete", "delete-key"] {
            assert_eq!(
                decide(action, &spanned, &at("span.zip"), None, &parent)
                    .err()
                    .map(|d| d.reason)
                    .as_deref(),
                Some("Multipart archives are read-only"),
                "span.zip {action}"
            );
        }
        assert!(decide("delete", &zip, &at("plain.zip"), None, &parent).is_ok());
        assert_eq!(
            decide("mkdir", &zip, &at("plain.zip"), None, &parent)
                .err()
                .map(|d| d.reason)
                .as_deref(),
            Some("Folders cannot be created inside archives")
        );
        let rar = archive("archive/rar", "RAR");
        assert_eq!(
            decide("mkdir", &rar, &at("setup.exe"), None, &parent)
                .err()
                .map(|d| d.reason)
                .as_deref(),
            Some("Folders cannot be created inside archives")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A disk usage panel is a virtual folder of real files, like search results:
    /// the commands on its items are decided per item by the jobs, only what is
    /// created in the folder itself is refused, and the tool itself is allowed.
    #[test]
    fn disk_usage_panels_act_like_other_virtual_folders() {
        let local = LocalVfs.info(&Location::local(std::env::temp_dir()));
        let info = lcmd_core::disk_usage::UsageVfs::new(
            Arc::new(lcmd_core::disk_usage::UsageCache::default()),
            Arc::new(|_| Arc::new(LocalVfs)),
        )
        .info(&Location::Virtual {
            id: "usage:1".into(),
        });
        let usage = lcmd_core::disk_usage::usage_location(&lcmd_core::disk_usage::UsagePath {
            id: lcmd_core::disk_usage::UsageId(1),
            segments: Vec::new(),
        });
        let parent = |_: &std::path::Path| None;
        let target = Location::local(std::env::temp_dir());
        for action in [
            "copy",
            "move",
            "delete",
            "delete-permanent",
            "rename",
            "view",
            "disk-usage",
            "branch-view",
            "target-source",
        ] {
            assert!(
                decide(action, &info, &usage, Some((&local, &target)), &parent).is_ok(),
                "{action} on a usage panel"
            );
        }
        assert!(decide("mkdir", &info, &usage, None, &parent).is_err());
    }

    /// "Open with" gives an application a temporary copy of a file of cloud
    /// storage, which has neither a local path nor an address to hand over.
    #[test]
    fn open_with_is_offered_for_files_of_cloud_storage() {
        let s3 = FsInfo {
            kind: FsKind::from_static("s3"),
            label: "S3".into(),
            ..FsInfo::basic(VfsCaps::READ)
        };
        let file = Location::Remote {
            uri: "s3://bucket/a.txt".into(),
        };
        let parent = |_: &std::path::Path| None;
        for action in ["open-with-other", "context-open"] {
            assert_eq!(
                decide(action, &s3, &file, None, &parent).err(),
                None,
                "{action}"
            );
        }
        assert!(decide("external-editor", &s3, &file, None, &parent).is_err());
    }

    /// What each command does in an archive panel, per format. Master ran
    /// these as jobs or dialogs (allowed) or refused/failed late (denied):
    /// delete (`DeleteFromZip`) and copy into an archive (`AddToArchive`) work for
    /// ZIP and TAR, copy out, unpack, test and view for every format.
    #[test]
    fn archive_panels_keep_what_master_allowed() {
        let local = LocalVfs.info(&Location::local(std::env::temp_dir()));
        let local_location = Location::local(std::env::temp_dir());
        let parent = |_: &std::path::Path| Some(local.clone());
        // (kind, label, file, delete, add)
        let formats = [
            ("archive/zip", "ZIP archive", "a.zip", true, true),
            ("archive/tar", "TAR archive", "a.tar", true, true),
            ("archive/tar.gz", "TAR archive", "a.tar.gz", true, true),
            ("archive/7z", "7z archive", "a.7z", false, false),
            ("archive/rar", "RAR archive", "a.rar", false, false),
            ("archive/iso", "ISO disc image", "a.iso", false, false),
            ("archive/message", "E-mail message", "a.eml", false, false),
            ("archive/message", "E-mail message", "a.msg", false, false),
            ("archive/mbox", "Mailbox", "a.mbox", false, false),
            ("archive/udf", "UDF disc image", "a.iso", false, false),
            ("archive/cue", "CUE disc image", "a.cue", false, false),
            ("archive/bin", "Raw CD image", "a.bin", false, false),
            ("archive/fat", "FAT disk image", "a.img", false, false),
            ("archive/vhd", "VHD disk image", "a.vhd", false, false),
            ("archive/vdi", "VDI disk image", "a.vdi", false, false),
            ("archive/qcow2", "QCOW2 disk image", "a.qcow2", false, false),
            ("archive/disk", "Raw disk image", "a.img", false, false),
            ("archive/vhdx", "VHDX disk image", "a.vhdx", false, false),
            ("archive/vmdk", "VMDK disk image", "a.vmdk", false, false),
            ("archive/squashfs", "SquashFS image", "a.snap", false, false),
        ];
        for (kind, label, file, delete, add) in formats {
            let info = archive(kind, label);
            let here = location(file);
            let from_archive = |action| {
                decide(
                    action,
                    &info,
                    &here,
                    Some((&local, &local_location)),
                    &parent,
                )
                .is_ok()
            };
            let into_archive = |action| {
                decide(
                    action,
                    &local,
                    &local_location,
                    Some((&info, &here)),
                    &parent,
                )
                .is_ok()
            };
            for action in [
                "copy",
                "view",
                "enter-archive",
                "unpack",
                "test-archive",
                "clipboard-copy",
            ] {
                assert!(from_archive(action), "{action} in {kind}");
            }
            for action in ["delete", "delete-permanent"] {
                assert_eq!(from_archive(action), delete, "{action} in {kind}");
            }
            for action in [
                "move",
                "mkdir",
                "new-file",
                "new-disk-image",
                "link",
                "rename",
                "multi-rename",
                "clipboard-cut",
                "pack",
                "external-editor",
            ] {
                assert!(!from_archive(action), "{action} in {kind}");
            }
            assert_eq!(from_archive("clipboard-paste"), add, "paste into {kind}");
            assert_eq!(into_archive("copy"), add, "copy into {kind}");
            assert!(!into_archive("move"), "move into {kind}");
            // Copy here inside an archive has its own reason.
            let denial = decide("copy-here", &info, &here, None, &parent).unwrap_err();
            assert_eq!(
                denial.reason, "Copy here is not available inside archives",
                "copy here in {kind}"
            );
            // Archive to archive was silently ignored.
            assert!(
                decide("copy", &info, &here, Some((&info, &here)), &parent).is_err(),
                "copy from {kind} into an archive"
            );
        }
    }

    /// "Browse inside" only reads: it works where no application could open the
    /// file by a path or address, as on the servers of the built-in clients.
    #[test]
    fn browse_inside_needs_only_a_readable_file() {
        let server = FsInfo::basic(VfsCaps::READ);
        let here = Location::Remote {
            uri: "sftp://example.invalid/".into(),
        };
        let parent = |_: &std::path::Path| None;
        assert!(decide("enter-archive", &server, &here, None, &parent).is_ok());
        assert!(decide("open-as-document", &server, &here, None, &parent).is_err());
    }

    #[test]
    fn copy_here_needs_a_real_folder_that_takes_files() {
        let local = LocalVfs.info(&Location::local(std::env::temp_dir()));
        let here = Location::local(std::env::temp_dir());
        let parent = |_: &std::path::Path| None;
        // The other panel does not matter.
        assert!(decide("copy-here", &local, &here, None, &parent).is_ok());
        let results = Location::Virtual {
            id: "search:1".into(),
        };
        assert!(decide("copy-here", &local, &results, None, &parent).is_err());
        let read_only = FsInfo::basic(VfsCaps::READ);
        assert!(decide("copy-here", &read_only, &here, None, &parent).is_err());
    }

    /// Links need symbolic or hard link support where they are created: the other
    /// panel's folder when it is local, else the active panel's; new files need
    /// a writable folder.
    #[test]
    fn links_and_new_files_follow_the_file_system() {
        let local = LocalVfs.info(&Location::local(std::env::temp_dir()));
        let here = Location::local(std::env::temp_dir());
        let parent = |_: &std::path::Path| None;
        // A remote-like file system: writable, but without links.
        let remote = FsInfo::basic(VfsCaps::READ | VfsCaps::WRITE | VfsCaps::CREATE_DIR);
        let remote_location = Location::Remote {
            uri: "sftp://host/dir".into(),
        };
        assert!(decide("link", &local, &here, Some((&local, &here)), &parent).is_ok());
        assert!(decide("new-file", &local, &here, None, &parent).is_ok());
        // Local panel, remote other panel: the links go next to the items.
        assert!(
            decide(
                "link",
                &local,
                &here,
                Some((&remote, &remote_location)),
                &parent
            )
            .is_ok()
        );
        // Remote panel without links: refused with the reason of the file system.
        let denied = decide(
            "link",
            &remote,
            &remote_location,
            Some((&remote, &remote_location)),
            &parent,
        )
        .unwrap_err();
        assert!(
            denied.reason.contains("symbolic links"),
            "{}",
            denied.reason
        );
        // Files can be created on it, not on a read-only mount.
        assert!(decide("new-file", &remote, &remote_location, None, &parent).is_ok());
        let read_only = FsInfo {
            read_only: Some(ReadOnlyReason::Mount),
            ..FsInfo::basic(VfsCaps::READ)
        };
        assert!(decide("new-file", &read_only, &here, None, &parent).is_err());
        assert!(decide("new-disk-image", &local, &here, None, &parent).is_ok());
        assert!(decide("new-disk-image", &read_only, &here, None, &parent).is_err());
        // Never into an archive in the other panel.
        let zip = archive("archive/zip", "ZIP archive");
        assert!(
            decide(
                "link",
                &local,
                &here,
                Some((&zip, &location("a.zip"))),
                &parent
            )
            .is_err()
        );
    }

    /// "Compare folders" marks entries of two real folders: search results
    /// and usage views (virtual listings) are refused with a reason.
    #[test]
    fn compare_directories_needs_two_real_folders() {
        let local = LocalVfs.info(&Location::local(std::env::temp_dir()));
        let here = Location::local(std::env::temp_dir());
        let virtual_view = Location::Virtual {
            id: "search:1".into(),
        };
        let parent = |_: &std::path::Path| None;
        assert!(
            decide(
                "compare-dirs",
                &local,
                &here,
                Some((&local, &here)),
                &parent
            )
            .is_ok()
        );
        assert!(decide("compare-dirs", &local, &here, None, &parent).is_ok());
        // An archive can be compared with: it only has to be read.
        let zip = archive("archive/zip", "ZIP archive");
        let in_zip = location("a.zip");
        assert!(
            decide(
                "compare-dirs",
                &zip,
                &in_zip,
                Some((&local, &here)),
                &parent
            )
            .is_ok()
        );
        for (source_location, other) in [
            (&virtual_view, Some((&local, &here))),
            (&here, Some((&local, &virtual_view))),
        ] {
            let denied =
                decide("compare-dirs", &local, source_location, other, &parent).unwrap_err();
            assert!(
                denied.reason.contains("cannot be compared"),
                "{}",
                denied.reason
            );
        }
    }

    #[test]
    fn squashfs_images_are_never_changed() {
        let local = LocalVfs.info(&Location::local(std::env::temp_dir()));
        let parent = |_: &std::path::Path| Some(local.clone());
        for file in ["a.squashfs", "Tool.AppImage"] {
            let image = archive("archive/squashfs", "SquashFS image");
            assert_eq!(
                decide("delete", &image, &location(file), None, &parent)
                    .unwrap_err()
                    .reason,
                "SquashFS is a read-only file system: its files cannot be changed",
                "{file}"
            );
        }
    }

    #[test]
    fn archive_reasons_name_the_operation() {
        let local = LocalVfs.info(&Location::local(std::env::temp_dir()));
        let info = archive("archive/zip", "ZIP archive");
        let here = location("a.zip");
        let parent = |_: &std::path::Path| Some(local.clone());
        let reason = |action: &str| {
            decide(action, &info, &here, None, &parent)
                .unwrap_err()
                .reason
        };
        assert_eq!(reason("mkdir"), "Folders cannot be created inside archives");
        assert_eq!(reason("rename"), "Items cannot be renamed inside archives");
        assert_eq!(reason("move"), "Items cannot be moved out of archives");
        let seven_zip = archive("archive/7z", "7z archive");
        assert_eq!(
            decide("delete", &seven_zip, &location("a.7z"), None, &parent)
                .unwrap_err()
                .reason,
            "Items can be deleted only inside ZIP and TAR archives"
        );
        let rar = archive("archive/rar", "RAR archive");
        assert_eq!(
            decide("delete", &rar, &location("a.rar"), None, &parent)
                .unwrap_err()
                .reason,
            "RAR archives are read-only"
        );
        for (kind, label, file) in [
            ("archive/iso", "ISO disc image", "a.iso"),
            ("archive/cue", "CUE disc image", "a.cue"),
            ("archive/bin", "Raw CD image", "a.bin"),
        ] {
            for action in ["delete", "context-trash"] {
                let image = archive(kind, label);
                let decision = decide(action, &image, &location(file), None, &parent);
                assert_eq!(
                    decision.unwrap_err().reason,
                    "Disc images are read-only",
                    "{kind} {action}"
                );
            }
        }
        let disc = archive("archive/iso", "ISO disc image");
        let local_location = Location::local(std::env::temp_dir());
        assert_eq!(
            decide(
                "copy",
                &local,
                &local_location,
                Some((&disc, &location("a.iso"))),
                &parent
            )
            .unwrap_err()
            .reason,
            "Disc images are read-only"
        );
        let floppy = archive("archive/fat", "FAT disk image");
        for action in ["delete", "context-trash"] {
            assert_eq!(
                decide(action, &floppy, &location("a.img"), None, &parent)
                    .unwrap_err()
                    .reason,
                "Disk images are read-only",
                "{action}"
            );
        }
        for (kind, label, file) in [
            ("archive/vhd", "VHD disk image", "a.vhd"),
            ("archive/vdi", "VDI disk image", "a.vdi"),
            ("archive/qcow2", "QCOW2 disk image", "a.qcow2"),
            ("archive/disk", "Raw disk image", "a.img"),
            ("archive/vhdx", "VHDX disk image", "a.vhdx"),
            ("archive/vmdk", "VMDK disk image", "a.vmdk"),
        ] {
            let image = archive(kind, label);
            for action in ["delete", "context-trash", "rename", "mkdir"] {
                let decision = decide(action, &image, &location(file), None, &parent);
                assert!(decision.is_err(), "{kind} {action}");
            }
            assert_eq!(
                decide("delete", &image, &location(file), None, &parent)
                    .unwrap_err()
                    .reason,
                "Disk images are read-only",
                "{kind}"
            );
        }
        assert_eq!(
            decide(
                "copy",
                &local,
                &local_location,
                Some((&floppy, &location("a.img"))),
                &parent
            )
            .unwrap_err()
            .reason,
            "Disk images are read-only"
        );
    }

    #[test]
    fn deleting_from_a_zip_on_a_read_only_mount_names_the_mount() {
        let mut mount = LocalVfs.info(&Location::local(std::env::temp_dir()));
        mount.read_only = Some(ReadOnlyReason::Mount);
        mount.label = "Local file system (ext4)".into();
        let info = archive("archive/zip", "ZIP archive");
        let parent = |_: &std::path::Path| Some(mount.clone());
        assert_eq!(
            decide("delete", &info, &location("a.zip"), None, &parent)
                .unwrap_err()
                .reason,
            "This folder is on a read-only mount (ext4)"
        );
    }

    /// Inside the archive of a plugin, what the manifest allows is allowed, the
    /// rest refused with a reason; nothing is moved in or out.
    #[test]
    fn archives_of_plugins_allow_what_the_plugin_can() {
        let local_folder = Location::local(std::env::temp_dir());
        let local = LocalVfs.info(&local_folder);
        let zip = archive("archive/zip", "ZIP archive");
        let info = |caps: VfsCaps, read_only| FsInfo {
            read_only,
            caps: VfsCaps::READ | caps,
            ..archive("archive/plugin/test/box", "Box archive")
        };
        let add = VfsCaps::WRITE | VfsCaps::CREATE_DIR;
        let all = add | VfsCaps::REMOVE | VfsCaps::RENAME | VfsCaps::MOVE;
        let inside = location("a.box");
        let adding = [
            "mkdir",
            "new-file",
            "clipboard-paste",
            "context-paste-folder",
        ];
        let deleting = ["delete", "delete-key", "delete-permanent", "context-delete"];
        let renaming = ["rename", "multi-rename", "context-rename"];
        let parent = |_: &std::path::Path| None;
        for (caps, read_only, can_add, can_delete, can_rename) in [
            (all, None, true, true, true),
            (add, None, true, false, false),
            (VfsCaps::REMOVE, None, false, true, false),
            (VfsCaps::RENAME | VfsCaps::MOVE, None, false, false, true),
            (
                VfsCaps::empty(),
                Some(ReadOnlyReason::Format),
                false,
                false,
                false,
            ),
            (
                VfsCaps::empty(),
                Some(ReadOnlyReason::Image("Only this reason")),
                false,
                false,
                false,
            ),
        ] {
            let info = info(caps, read_only);
            let decided = |action: &str| decide(action, &info, &inside, None, &parent);
            for (actions, expected) in [
                (&adding[..], can_add),
                (&deleting[..], can_delete),
                (&renaming[..], can_rename),
            ] {
                for action in actions {
                    let result = decided(action);
                    assert_eq!(result.is_ok(), expected, "{action} with {caps:?}");
                    let Err(denial) = result else { continue };
                    assert_eq!(
                        matches!(denial.code, DenialCode::ReadOnly(_)),
                        read_only.is_some()
                    );
                    if matches!(read_only, Some(ReadOnlyReason::Image(_))) {
                        assert!(denial.reason.contains("Only this reason"), "{denial:?}");
                    } else {
                        assert!(denial.reason.contains("ox archives"), "{denial:?}");
                    }
                }
            }
            for action in ["move", "clipboard-cut", "link"] {
                assert!(decided(action).is_err(), "{action}");
            }
            for action in ["clipboard-copy", "view", "unpack", "test-archive"] {
                assert!(decided(action).is_ok(), "{action}");
            }
            let target = Some((&info, &inside));
            let copy = decide("copy", &local, &local_folder, target, &parent);
            assert_eq!(copy.is_ok(), can_add);
            let mv = decide("move", &local, &local_folder, target, &parent);
            assert_eq!(
                mv.unwrap_err().reason,
                "Items cannot be moved into archives"
            );
            let other = decide("copy", &zip, &location("a.zip"), target, &parent);
            assert!(other.is_err());
        }
        // The folder of the archive file must take the new one.
        let mut mount = local.clone();
        mount.read_only = Some(ReadOnlyReason::Mount);
        let parent = |_: &std::path::Path| Some(mount.clone());
        for action in ["delete", "clipboard-paste"] {
            let denial = decide(action, &info(all, None), &inside, None, &parent).unwrap_err();
            assert!(denial.reason.contains("read-only mount"), "{denial:?}");
        }
    }
}
