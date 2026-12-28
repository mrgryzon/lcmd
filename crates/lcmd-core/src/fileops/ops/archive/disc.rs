//! Unpacking and testing disc images. ISO 9660 images are read with the parser of
//! [`crate::vfs::archive::iso`] and extracted with the same checks as ZIP and TAR
//! (`safe_member`, `ensure_safe_parent`, `symlink_target_safe`, `extracted_mode`
//! through `set_metadata`, `Conflicts::finish_folders` for folders, the size limits);
//! UDF-only images go to 7-Zip like 7z archives. Disc images are never written.
use crate::vfs::archive;
use crate::vfs::archive::member_names::MemberNames;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::jobs::{JobCtx, Plan};
use crate::vfs::archive::iso::{
    self, DiscKind, ExtentReader, IsoEntry, IsoEntryKind, IsoError, Limits, UDF_NEEDS_TOOL_MESSAGE,
};
use crate::{Location, VfsError};

use super::conflicts::Member;
use super::left_out::link_target;
use super::{
    COPY_BUFFER, Conflicts, Decision, Earlier, Limits as UnpackLimits, MAX_ARCHIVE_ENTRIES,
    PendingLink, PlacedLinks, Stored, extract_regular, invalid, io_error, selected_path,
};

/// Refused when something would write into a disc image.
pub(super) const READ_ONLY_MESSAGE: &str = "disc images are read-only";

/// A disc or disk image the archive jobs read with the built-in parsers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImageKind {
    Iso9660,
    Udf,
    /// A FAT volume without a partition table (floppy images).
    Fat,
    /// A virtual hard disk (VHD, VDI, a raw disk with a partition table, any
    /// [`crate::vfs::archive::vdisk::Container`]).
    Disk(crate::vfs::archive::vdisk::ContainerKind),
    /// A `SquashFS` image, also the one after the program of an `AppImage`.
    SquashFs,
    /// A CD image: a CUE sheet with its track files, or raw CD sectors
    /// (unpacked through the archive browser, `browsed.rs`).
    Cd,
}

/// The image kind of the file at `path`: a CUE sheet by its name, else by its
/// magic (`SquashFS`), its volume descriptors, raw CD sectors, its VHD or VDI
/// headers, its FAT boot sector or its partition table (in this order, as when
/// browsing); `None` when it starts with the
/// signature of another archive format (those win, as when browsing) or is not an
/// image.
pub(super) fn disc_kind(path: &Path) -> Option<ImageKind> {
    if path.file_name().is_some_and(|name| {
        name.to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".cue")
    }) {
        return Some(ImageKind::Cd);
    }
    if archive::is_squashfs_file(path) {
        return Some(ImageKind::SquashFs);
    }
    let kind = match iso::probe_file(path) {
        Some(DiscKind::Iso9660) => Some(ImageKind::Iso9660),
        Some(DiscKind::Udf) => Some(ImageKind::Udf),
        None if crate::vfs::archive::cue::probe_raw_file(path) => Some(ImageKind::Cd),
        None => {
            use crate::vfs::archive::vdisk;
            match vdisk::probe_file(path) {
                Some(kind) if !kind.container().after_volume_images() => {
                    Some(ImageKind::Disk(kind))
                }
                raw => {
                    if crate::vfs::archive::fat::probe_file(path).is_some() {
                        Some(ImageKind::Fat)
                    } else {
                        raw.map(ImageKind::Disk)
                    }
                }
            }
        }
    }
    // A damaged image is read as what its name says, to say why it fails.
    .or_else(|| archive::has_squashfs_name(path).then_some(ImageKind::SquashFs))?;
    let mut magic = [0; 6];
    let count = File::open(path).ok()?.read(&mut magic).ok()?;
    let magic = &magic[..count];
    let other = [
        &b"PK\x03\x04"[..],
        b"PK\x05\x06",
        b"PK\x07\x08",
        b"Rar!\x1a\x07",
        b"7z\xbc\xaf'\x1c",
        &[0x1f, 0x8b],
        b"BZh",
        &[0xfd, b'7', b'z', b'X', b'Z', 0],
        &[0x28, 0xb5, 0x2f, 0xfd],
    ];
    (!other.iter().any(|signature| magic.starts_with(signature))).then_some(kind)
}

/// One checked entry of an image: its relative path and what the scan found.
struct Checked {
    member: PathBuf,
    entry: IsoEntry,
}

fn scan_error(path: &Path, error: IsoError) -> VfsError {
    match error {
        IsoError::Cancelled => VfsError::Cancelled,
        IsoError::Io(error) => io_error(path, error),
        IsoError::Invalid(reason) => invalid(path, reason),
    }
}

/// Every entry of the ISO 9660 image at `path`, checked as for extraction: names
/// placed as when browsing ([`MemberNames`]: two entries of one name both
/// kept, the later with a suffix; names that cannot be represented skipped), the entry
/// limit and the [`UnpackLimits`] of the image's size (members are stored, so
/// their total only reaches the ratio limit when their extents overlap; there is
/// no absolute size limit), no entry beneath a link that is made (links that lead
/// outside are left out by the unpack).
fn checked_entries(path: &Path, ctx: &JobCtx) -> Result<Vec<Checked>, VfsError> {
    let mut file = File::open(path).map_err(|error| io_error(path, error))?;
    let size = file
        .metadata()
        .map_err(|error| io_error(path, error))?
        .len();
    let limits = Limits {
        max_records: MAX_ARCHIVE_ENTRIES.saturating_mul(3).saturating_add(16),
        max_depth: iso::MAX_DEPTH,
    };
    let mut entries = Vec::new();
    iso::scan(&mut file, size, limits, &ctx.cancel, &mut |entry| {
        if entries.len() >= MAX_ARCHIVE_ENTRIES {
            return Err(IsoError::Invalid("archive entry limit exceeded"));
        }
        entries.push(entry);
        Ok(())
    })
    .map_err(|error| scan_error(path, error))?;
    let mut names = MemberNames::native();
    let mut total = 0_u64;
    let mut links = HashSet::new();
    let mut checked = Vec::with_capacity(entries.len());
    for entry in entries {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let is_dir = matches!(entry.kind, IsoEntryKind::Dir);
        let Ok(placement) = names.place_tracked(entry.path.as_bytes(), is_dir) else {
            continue;
        };
        let member = placement.path;
        if member.as_os_str().is_empty() {
            continue;
        }
        super::plain_member(&member, path)?;
        total = total
            .checked_add(entry.size)
            .ok_or_else(|| invalid(path, "archive size overflow"))?;
        UnpackLimits::DEFAULT.check(path, total, size)?;
        if let IsoEntryKind::Symlink(target) = &entry.kind {
            // A link that is left out leaves its place to a folder.
            if link_target(&member, target.as_bytes()).is_ok() {
                links.insert(member.clone());
            }
        }
        checked.push(Checked { member, entry });
    }
    if checked.iter().any(|item| {
        item.member
            .ancestors()
            .skip(1)
            .any(|folder| links.contains(folder))
    }) {
        return Err(invalid(
            path,
            "archive contains entries beneath a symbolic link",
        ));
    }
    Ok(checked)
}

/// The files and bytes an unpack of the ISO image at `path` writes.
pub(super) fn plan_iso(
    path: &Path,
    selected: Option<&[PathBuf]>,
    ctx: &JobCtx,
) -> Result<Plan, VfsError> {
    let mut plan = Plan::default();
    for item in checked_entries(path, ctx)? {
        if selected_path(selected, &item.member) && matches!(item.entry.kind, IsoEntryKind::File(_))
        {
            plan.files += 1;
            plan.bytes = plan.bytes.saturating_add(item.entry.size);
        }
    }
    Ok(plan)
}

fn zisofs_error(path: &Path) -> VfsError {
    invalid(
        path,
        "zisofs-compressed files in disc images are not supported",
    )
}

/// Extracts the ISO 9660 image at `path` (or the `selected` members) into `root`.
/// Returns the files and bytes written.
pub(super) fn extract_iso(
    path: &Path,
    root: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<(u64, u64), VfsError> {
    let entries = checked_entries(path, ctx)?;
    if let Some(selected) = selected {
        for selected in selected {
            let selected = super::selected_member(selected, path)?;
            if !entries
                .iter()
                .any(|item| item.member == selected || item.member.starts_with(&selected))
            {
                return Err(invalid(path, "selected archive member was not found"));
            }
        }
    }
    let wanted: Vec<&Checked> = entries
        .iter()
        .filter(|item| selected_path(selected, &item.member))
        .collect();
    ctx.set_progress(crate::JobProgress {
        files_total: wanted
            .iter()
            .filter(|item| !matches!(item.entry.kind, IsoEntryKind::Dir))
            .count() as u64,
        bytes_total: wanted.iter().map(|item| item.entry.size).sum(),
        current: Some(Location::local(path)),
        ..crate::JobProgress::default()
    });
    fs::create_dir_all(root).map_err(|error| io_error(root, error))?;
    let mut image = File::open(path).map_err(|error| io_error(path, error))?;
    let mut links = Vec::new();
    let mut progress = (0_u64, 0_u64);
    for item in wanted {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let Some(destination) = conflicts.place(root, &item.member, path, ctx, skipped)? else {
            continue;
        };
        ctx.note_member_name(item.entry.path.as_bytes(), &item.member);
        if !conflicts.parent(root, &destination)? {
            continue;
        }
        let entry = &item.entry;
        match &entry.kind {
            IsoEntryKind::Dir => {
                let stored = Stored {
                    mode: entry.mode.unwrap_or(0o755),
                    times: entry.modified.into(),
                };
                conflicts.directory(&destination, Some(stored))?;
            }
            IsoEntryKind::File(extents) => {
                if entry.zisofs {
                    return Err(zisofs_error(path));
                }
                extract_regular(
                    ExtentReader::new(&mut image, extents.clone()),
                    entry.size,
                    &destination,
                    root,
                    path,
                    &item.member,
                    entry.mode.unwrap_or(0o644),
                    entry.modified,
                    conflicts,
                    ctx,
                    &mut progress,
                    skipped,
                )?;
            }
            IsoEntryKind::Symlink(target) => match link_target(&item.member, target.as_bytes()) {
                Ok(target) => links.push(PendingLink {
                    member: item.member.clone(),
                    target,
                    modified: entry.modified,
                    earlier: Earlier::default(),
                }),
                Err(reason) => {
                    conflicts.links.add(&item.member, reason);
                }
            },
        }
    }
    create_links(root, path, links, conflicts, ctx, skipped, &mut progress)?;
    conflicts.finish_folders()?;
    Ok((progress.1, progress.0))
}

/// Creates the symbolic `links` of the archive or image at `path` (their targets checked by
/// `symlink_target_safe` already) under `root`, after the files: asks about
/// conflicts like files, never replaces a folder, sets the link times.
pub(super) fn create_links(
    root: &Path,
    path: &Path,
    links: Vec<PendingLink>,
    conflicts: &mut Conflicts,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
    progress: &mut (u64, u64),
) -> Result<(), VfsError> {
    let mut placed = PlacedLinks::default();
    place_links(
        root,
        path,
        links,
        &mut placed,
        conflicts,
        ctx,
        skipped,
        progress,
    )?;
    placed.settle(root, ctx)
}

/// [`create_links`] for some of the links, noted in `placed`, which the caller
/// settles after the last ones.
#[allow(clippy::too_many_arguments)]
pub(super) fn place_links(
    root: &Path,
    path: &Path,
    links: Vec<PendingLink>,
    placed: &mut PlacedLinks,
    conflicts: &mut Conflicts,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
    progress: &mut (u64, u64),
) -> Result<(), VfsError> {
    for link in links {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let Some(target) = conflicts.place(root, &link.member, path, ctx, skipped)? else {
            continue;
        };
        if !conflicts.parent(root, &target)? {
            continue;
        }
        let decision = link.earlier.decide(
            root,
            &target,
            &Member {
                archive: path,
                path: &link.member,
                size: None,
                modified: link.modified,
            },
            conflicts,
            ctx,
            skipped,
        )?;
        let Decision::Write(destination) = decision else {
            continue;
        };
        if !destination.free
            && fs::symlink_metadata(&*destination).is_ok_and(|metadata| metadata.is_dir())
        {
            return Err(invalid(
                &destination,
                "cannot overwrite a folder with a symlink",
            ));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        if !placed.place(
            root,
            &link.target,
            &destination,
            link.modified,
            &mut conflicts.errors,
        )? {
            continue;
        }
        progress.1 += 1;
    }
    Ok(())
}

/// Reads every file of the ISO 9660 image at `path` to its end: the structure is
/// valid, every extent is readable and no file is zisofs-compressed.
pub(super) fn test_iso(path: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    let entries = checked_entries(path, ctx)?;
    let files_total = entries
        .iter()
        .filter(|item| matches!(item.entry.kind, IsoEntryKind::File(_)))
        .count() as u64;
    let bytes_total = entries.iter().map(|item| item.entry.size).sum();
    let mut image = File::open(path).map_err(|error| io_error(path, error))?;
    let mut buffer = vec![0_u8; COPY_BUFFER];
    let (mut files_done, mut bytes_done) = (0_u64, 0_u64);
    for item in &entries {
        let IsoEntryKind::File(extents) = &item.entry.kind else {
            continue;
        };
        if item.entry.zisofs {
            return Err(zisofs_error(path));
        }
        let mut reader = ExtentReader::new(&mut image, extents.clone());
        loop {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            ctx.wait_if_paused();
            let count = reader
                .read(&mut buffer)
                .map_err(|error| io_error(path, error))?;
            if count == 0 {
                break;
            }
            bytes_done = bytes_done.saturating_add(count as u64);
            ctx.set_progress(crate::JobProgress {
                files_done,
                files_total,
                bytes_done,
                bytes_total,
                current: Some(Location::local(path)),
                ..crate::JobProgress::default()
            });
        }
        files_done += 1;
    }
    Ok(())
}

/// Why a UDF-only image cannot be unpacked or tested: 7-Zip is needed.
pub(super) fn require_seven_zip(path: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    if ctx.platform.capabilities().seven_zip {
        Ok(())
    } else {
        Err(invalid(path, UDF_NEEDS_TOOL_MESSAGE))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::cast_possible_truncation)]

    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::jobs::{Operation, Outcome};
    use crate::{
        AddToArchive, BasicPlatform, DeleteFromZip, JobManager, TestArchive, Unpack, VfsRegistry,
    };

    use crate::vfs::archive::iso::test_builder as builder;
    use builder::IsoBuilder;

    fn await_job(operation: impl Operation + 'static) -> Outcome {
        let manager =
            JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        loop {
            if let Ok(crate::JobEvent::State {
                id: event_id,
                state: crate::JobState::Finished(outcome),
            }) = receiver.recv_timeout(Duration::from_secs(30))
                && event_id == id
            {
                return outcome;
            }
        }
    }

    fn failure(outcome: Outcome) -> String {
        match outcome {
            Outcome::Failed(message) => message.to_string(),
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    fn sample() -> IsoBuilder {
        let image = IsoBuilder::new("unpack")
            .file("readme.txt", b"read me")
            .file_with("bin/tool", b"#!/bin/sh\n", 0o4755, 0, 0)
            .file_with("private.txt", b"secret", 0o600, 0, 0)
            .file("docs/deep/guide.md", b"guide")
            .dir("empty")
            .dir_with("locked", 0)
            .dir_with("odd", 0o644)
            .file("odd/file", b"in")
            .mtime("readme.txt", 1_000_000_000);
        // Creating a symbolic link needs a privilege on Windows (Developer Mode
        // or an administrator), which the tests do not have.
        if cfg!(unix) {
            image.symlink("latest", "docs/deep/guide.md")
        } else {
            image
        }
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn iso_images_unpack_with_links_times_and_safe_modes() {
        let root = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..20_000_u32).map(|i| (i % 249) as u8).collect();
        let image = root.path().join("disc.iso");
        fs::write(
            &image,
            sample()
                .max_extent(4096, true)
                .file("big.bin", &data)
                .build()
                .bytes,
        )
        .unwrap();
        let target = root.path().join("out");
        assert_eq!(await_job(Unpack::new(&image, &target)), Outcome::Ok);
        assert_eq!(fs::read(target.join("readme.txt")).unwrap(), b"read me");
        assert_eq!(
            fs::read(target.join("docs/deep/guide.md")).unwrap(),
            b"guide"
        );
        assert_eq!(fs::read(target.join("big.bin")).unwrap(), data);
        assert!(target.join("empty").is_dir());
        if cfg!(unix) {
            assert_eq!(
                fs::read_link(target.join("latest")).unwrap(),
                Path::new("docs/deep/guide.md")
            );
        }
        assert_eq!(
            fs::metadata(target.join("readme.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            UNIX_EPOCH + Duration::from_secs(1_000_000_000)
        );
        #[cfg(unix)]
        {
            let umask = super::super::process_umask();
            // A folder is always open to its owner.
            assert_eq!(mode_of(&target.join("locked")), 0o700);
            assert_eq!(mode_of(&target.join("odd")), 0o700 | (0o644 & !umask));
            assert_eq!(fs::read(target.join("odd/file")).unwrap(), b"in");
            // Rock Ridge permissions, without set-ID bits and with the umask.
            assert_eq!(mode_of(&target.join("bin/tool")), 0o755 & !umask);
            assert_eq!(mode_of(&target.join("private.txt")), 0o600 & !umask);
            assert_eq!(mode_of(&target.join("readme.txt")), 0o644 & !umask);
        }
        // Testing reads everything.
        assert_eq!(await_job(TestArchive::new(&image)), Outcome::Ok);
    }

    #[test]
    fn selected_members_and_images_without_rock_ridge() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("usb.img");
        fs::write(&image, sample().build().bytes).unwrap();
        let target = root.path().join("some");
        assert_eq!(
            await_job(Unpack::new(&image, &target).selected(vec![PathBuf::from("docs")])),
            Outcome::Ok
        );
        assert_eq!(
            fs::read(target.join("docs/deep/guide.md")).unwrap(),
            b"guide"
        );
        assert!(!target.join("readme.txt").exists());
        let missing = root.path().join("missing");
        assert!(
            failure(await_job(
                Unpack::new(&image, &missing).selected(vec![PathBuf::from("nothing")])
            ))
            .contains("selected archive member was not found")
        );
        // Joliet names, default modes.
        let joliet = root.path().join("joliet.iso");
        fs::write(
            &joliet,
            IsoBuilder::new("j")
                .rock_ridge(false)
                .file("Mixed Case Name.txt", b"j")
                .build()
                .bytes,
        )
        .unwrap();
        let target = root.path().join("joliet");
        assert_eq!(await_job(Unpack::new(&joliet, &target)), Outcome::Ok);
        assert_eq!(fs::read(target.join("Mixed Case Name.txt")).unwrap(), b"j");
    }

    #[test]
    fn links_out_of_the_target_folder_are_left_out() {
        let root = tempfile::tempdir().unwrap();
        for (name, link) in [("absolute", "/etc/passwd"), ("climb", "../../outside")] {
            let image = root.path().join(format!("{name}.iso"));
            fs::write(
                &image,
                IsoBuilder::new("links")
                    .file("a.txt", b"a")
                    .symlink(name, link)
                    .build()
                    .bytes,
            )
            .unwrap();
            let target = root.path().join(format!("out-{name}"));
            super::super::left_out_tests::assert_left_out(
                &await_job(Unpack::new(&image, &target)),
                &image,
                &[(name, link)],
            );
            assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"a");
            assert_eq!(await_job(TestArchive::new(&image)), Outcome::Ok);
            assert!(fs::symlink_metadata(target.join(name)).is_err(), "{name}");
        }
    }

    #[test]
    fn malformed_images_fail_unpack_and_test() {
        let root = tempfile::tempdir().unwrap();
        let mut built = sample().build();
        built.set_record_u32("readme.txt", 2, 0x00FF_FFFF);
        let image = root.path().join("bad.iso");
        fs::write(&image, &built.bytes).unwrap();
        assert!(
            failure(await_job(Unpack::new(&image, root.path().join("out"))))
                .contains("lies outside the image")
        );
        assert!(failure(await_job(TestArchive::new(&image))).contains("lies outside the image"));
        // Truncated file data: the test reads every byte.
        let bytes = sample().build().bytes;
        let truncated = root.path().join("truncated.iso");
        fs::write(&truncated, &bytes[..bytes.len() - 2048]).unwrap();
        assert!(matches!(
            await_job(TestArchive::new(&truncated)),
            Outcome::Failed(_)
        ));
    }

    #[test]
    fn disc_images_are_never_written() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("disc.iso");
        let bytes = sample().build().bytes;
        fs::write(&image, &bytes).unwrap();
        let added = root.path().join("added.txt");
        fs::write(&added, b"new").unwrap();
        assert!(
            failure(await_job(AddToArchive::new(
                &image,
                vec![Location::local(&added)],
                PathBuf::new()
            )))
            .contains(READ_ONLY_MESSAGE)
        );
        assert!(
            failure(await_job(DeleteFromZip::new(
                &image,
                vec![PathBuf::from("readme.txt")]
            )))
            .contains(READ_ONLY_MESSAGE)
        );
        assert_eq!(fs::read(&image).unwrap(), bytes);
    }

    /// Copying out of the image (F5) reads files through the archive file system;
    /// links are never recreated that way, only by unpacking: a link to a file
    /// of the image is copied as that file.
    #[test]
    fn copying_out_copies_files_and_links_as_what_they_lead_to() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("disc.iso");
        fs::write(&image, sample().build().bytes).unwrap();
        let inside = |inner: &str| Location::Archive {
            container: Box::new(Location::local(&image)),
            inner: crate::location::ArchivePath(inner.into()),
        };
        let target = root.path().join("copied");
        fs::create_dir_all(&target).unwrap();
        assert_eq!(
            await_job(crate::Copy::new(
                vec![inside("docs")],
                Location::local(&target)
            )),
            Outcome::Ok
        );
        assert_eq!(
            fs::read(target.join("docs/deep/guide.md")).unwrap(),
            b"guide"
        );
        if cfg!(unix) {
            let outcome = await_job(crate::Copy::new(
                vec![inside("latest")],
                Location::local(&target),
            ));
            assert_eq!(outcome, Outcome::Ok);
            let metadata = fs::symlink_metadata(target.join("latest")).unwrap();
            assert!(metadata.is_file(), "a link was recreated");
            assert_eq!(fs::read(target.join("latest")).unwrap(), b"guide");
        }
    }

    #[test]
    fn stub_udf_bridges_are_unpacked_as_udf() {
        let root = tempfile::tempdir().unwrap();
        // A README alone in the ISO 9660 tree, in a much larger image (the
        // space the UDF tree takes on a real disc).
        let mut stub = IsoBuilder::new("stub")
            .udf_bridge(true)
            .file("README.TXT", b"This disc contains a UDF file system.")
            .build()
            .bytes;
        stub.resize(stub.len() + (1 << 20), 0);
        let path = root.path().join("windows.iso");
        fs::write(&path, &stub).unwrap();
        assert_eq!(disc_kind(&path), Some(ImageKind::Udf));
        let complete = IsoBuilder::new("dvd")
            .udf_bridge(true)
            .file("README.TXT", b"read me")
            .file("sources/install.wim", b"wim")
            .build()
            .bytes;
        let path = root.path().join("dvd.iso");
        fs::write(&path, &complete).unwrap();
        assert_eq!(disc_kind(&path), Some(ImageKind::Iso9660));
    }

    #[test]
    fn other_signatures_win_over_a_disc_image() {
        let root = tempfile::tempdir().unwrap();
        let mut bytes = sample().build().bytes;
        let image = root.path().join("disc.iso");
        fs::write(&image, &bytes).unwrap();
        assert_eq!(disc_kind(&image), Some(ImageKind::Iso9660));
        bytes[..4].copy_from_slice(b"PK\x03\x04");
        fs::write(&image, &bytes).unwrap();
        assert_eq!(disc_kind(&image), None);
        let udf = root.path().join("dvd.iso");
        fs::write(&udf, builder::udf_recognition_only()).unwrap();
        assert_eq!(disc_kind(&udf), Some(ImageKind::Udf));
    }
}
