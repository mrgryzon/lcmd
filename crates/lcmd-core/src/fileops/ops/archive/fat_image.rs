//! Unpacking and testing FAT disk images (floppies, superfloppies), `SquashFS`
//! images (also inside `AppImage` programs) and virtual
//! hard disks (VHD, VDI, raw disks with partitions, every registered
//! container), read with the readers of [`crate::vfs::archive::fat`] and
//! [`crate::vfs::archive::vdisk`] (the file systems through their
//! [`VolumeFs`] drivers) and extracted with the same checks as ZIP and TAR
//! (`safe_member`, `ensure_safe_parent`, `extracted_mode` through
//! `set_metadata`, `Conflicts::finish_folders`, the size limits). Images are never written.
//!
//! A disk with partitions unpacks into one folder per partition, named as when
//! browsing; partitions whose file system cannot be read are skipped when the
//! whole disk is unpacked and refused with the reason when selected. Symbolic
//! links (ext volumes) are created after the files, with targets checked by
//! `symlink_target_safe` like those of ZIP, TAR and ISO images.
//!
//! Unlike those archives, an entry that cannot be extracted safely does not
//! refuse the whole unpack: file systems hold such entries legitimately (a
//! system root has names with `\` or `:`), so everything beneath a link and
//! names the target cannot hold are skipped and reported as skipped, and the
//! rest is extracted. Links that would point out of the target folder are left
//! out and reported as in every archive. Test reports the same entries.
//!
//! Encrypted folders of ext volumes (fscrypt) ask for their passphrase like
//! encrypted partitions do (`unlock`), when they are selected or inside the
//! selection; a skipped one is reported as skipped. The files of encrypted
//! folders without a usable key are skipped and reported too.
//!
//! Besides the data, Unpack restores what the file system keeps and the
//! target can hold: modification and access times (and creation times on
//! Windows), `user.*` extended attributes on Linux (never `security.*`,
//! `system.*` or `trusted.*`) and named streams on Windows (reported as
//! skipped elsewhere). Special files (devices, FIFOs, sockets) are never
//! created: Unpack and Test report them as skipped, as they do the `user.*`
//! attributes a driver left out (past the bound of a file, or a second one of
//! one name), named `file:attribute`.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::CertificateNeeded;
use crate::i18n::Fill;
use crate::jobs::{JobCtx, Plan};
use crate::location::ArchivePath;
use crate::vfs::archive::fat::{self, ATTR_READ_ONLY, FatError, FatVolume, Region};
use crate::vfs::archive::safe_volume_path;
use crate::vfs::archive::vdisk::{
    DiskError, DiskImage, Extended, FatFs, Layer, ScanLimits, Siblings, Volume, VolumeEntry,
    VolumeEntryKind, VolumeFs,
};
use crate::vfs::{NameRules, ReadSeek};
use crate::{Location, VfsError};

mod unlock;

use super::disc::{ImageKind, place_links};
use super::left_out::{LinksLeftOut, link_target};
use super::{
    COPY_BUFFER, Conflicts, Earlier, Limits as UnpackLimits, MAX_ARCHIVE_ENTRIES, PendingLink,
    PlacedLinks, Restored, Stored, Times, extract_regular_at, invalid, io_error, selected_path,
};

/// Refused when something would write into a disk image.
pub(super) const READ_ONLY_MESSAGE: &str = "disk images are read-only";

/// One checked entry of an image: its relative path, the volume it is on and what
/// the scan found.
struct Checked {
    member: PathBuf,
    volume: usize,
    entry: VolumeEntry,
}

/// A file system of an image: its folder (empty for a volume at the root),
/// where it lies and the opened file system.
struct Opened {
    folder: String,
    /// The layers of its bytes over the disk (or the image file): its region,
    /// the decrypted payload of an unlocked encrypted volume, a logical
    /// volume's map.
    layers: Vec<Layer>,
    fs: Arc<dyn VolumeFs>,
    /// An unlocked encrypted folder of another file system of the image,
    /// whose scan already listed the folder itself.
    inner: bool,
}

/// The bytes of the file system `opened`, read from `reader` through its
/// layers.
fn volume_bytes<'a>(
    reader: &'a mut Box<dyn ReadSeek + Send>,
    opened: &Opened,
) -> Box<dyn ReadSeek + Send + 'a> {
    crate::vfs::archive::vdisk::layered_send(reader, &opened.layers).0
}

/// The layers of the bytes of the file system of `volume`.
fn volume_layers(volume: &Volume) -> Vec<Layer> {
    volume.fs_layers()
}

/// The folder `name` inside `folder` (empty: the root).
fn join_folder(folder: &str, name: &str) -> String {
    match (folder.is_empty(), name.is_empty()) {
        (true, _) => name.to_owned(),
        (false, true) => folder.to_owned(),
        (false, false) => format!("{folder}/{name}"),
    }
}

/// The volumes of `volumes` with the logical volumes of the volume groups
/// in them in place of the groups' members (folders below theirs).
fn with_logical_volumes(volumes: Vec<Volume>) -> Vec<Volume> {
    let mut all = Vec::with_capacity(volumes.len());
    for volume in volumes {
        match &volume.group {
            Some(group) => all.extend(group.volumes.iter().map(|logical| Volume {
                folder: join_folder(&volume.folder, &logical.folder),
                ..logical.clone()
            })),
            None => all.push(volume),
        }
    }
    all
}

/// An opened image: the bytes its volumes are in (the file, or the disk of a
/// virtual disk image), its readable file systems and the folders of
/// partitions that cannot be read, with the reason.
struct Image {
    reader: Box<dyn ReadSeek + Send>,
    volumes: Vec<Opened>,
    unreadable: Vec<(PathBuf, String)>,
    /// The folders of encrypted partitions the user chose to skip.
    declined: Vec<PathBuf>,
    /// The user skipped the whole (encrypted) image.
    declined_all: bool,
    /// The image file's size, which bounds what its members may unpack to
    /// ([`UnpackLimits`]).
    size: u64,
}

/// Exactly `left` bytes of a file of a file system: a stream that ends early is
/// an error.
struct Exact<R> {
    inner: R,
    left: u64,
}

impl<R> Exact<R> {
    fn new(inner: R, size: u64) -> Self {
        Self { inner, left: size }
    }
}

impl<R: Read> Read for Exact<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() || self.left == 0 {
            return Ok(0);
        }
        let len = usize::try_from(self.left).map_or(buffer.len(), |left| left.min(buffer.len()));
        let count = self.inner.read(&mut buffer[..len])?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated disk image file",
            ));
        }
        self.left -= count as u64;
        Ok(count)
    }
}

/// A file of a disk image whose read errors name it: the error that ends the
/// job then says which file is damaged (a compressed file whose data does not
/// decompress, …), not only which image.
struct Named<'a, R> {
    inner: R,
    member: &'a Path,
}

impl<R: Read> Read for Named<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.inner
            .read(buffer)
            .map_err(|error| member_error(self.member, &error))
    }
}

/// `error` of reading the file `member` of a disk image, naming the file.
fn member_error(member: &Path, error: &std::io::Error) -> std::io::Error {
    let message =
        // Translators: an error reading a file of a disk image; {member} is
        // its path in the image, {reason} what went wrong.
        crate::i18n::gettext("{member}: {reason}").fill(&[
            ("member", &member.display()),
            ("reason", error),
        ]);
    std::io::Error::new(error.kind(), message)
}

fn scan_error(path: &Path, error: FatError) -> VfsError {
    match error {
        FatError::Cancelled => VfsError::Cancelled,
        FatError::Io(error) => io_error(path, error),
        FatError::Invalid(reason) => invalid(path, reason),
    }
}

fn disk_error(path: &Path, error: DiskError) -> VfsError {
    match error {
        DiskError::Cancelled => VfsError::Cancelled,
        DiskError::Io(error) => io_error(path, error),
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => {
            invalid(path, crate::i18n::gettext(&reason))
        }
        DiskError::Refused(refusal) => invalid(path, refusal.message),
    }
}

/// The volumes of the `kind` image at `path` and the open image.
fn open(
    path: &Path,
    kind: ImageKind,
    selected: Option<&[PathBuf]>,
    ctx: &JobCtx,
) -> Result<Image, VfsError> {
    let selected = selected_members(path, selected)?;
    let mut file = File::open(path).map_err(|error| io_error(path, error))?;
    let size = file
        .metadata()
        .map_err(|error| io_error(path, error))?
        .len();
    if kind == ImageKind::SquashFs {
        let (region, fs) = crate::vfs::archive::open_squashfs(&mut file, size)
            .map_err(|error| disk_error(path, error))?;
        return Ok(Image {
            reader: Box::new(file),
            volumes: vec![Opened {
                folder: String::new(),
                layers: vec![Layer::Region(region)],
                fs: Arc::new(fs),
                inner: false,
            }],
            unreadable: Vec::new(),
            declined: Vec::new(),
            declined_all: false,
            size,
        });
    }
    if let ImageKind::Disk(container) = kind {
        let siblings = Siblings::of(path);
        let disk = crate::vfs::archive::vdisk::open_disk_with(
            &mut file,
            size,
            container,
            siblings.as_ref(),
        )
        .map_err(|error| disk_error(path, error))?;
        let skipped = |file: File| Image {
            reader: Box::new(file),
            volumes: Vec::new(),
            unreadable: Vec::new(),
            declined: Vec::new(),
            declined_all: true,
            size,
        };
        // An encrypted image asks for its password (or is skipped).
        let mut keys = crate::vfs::archive::vdisk::parent::ChainKeys::default();
        let disk = match disk.lock().cloned() {
            Some(lock) => match unlock::unlock_image(path, &mut file, &disk, &*lock, ctx)? {
                unlock::Unlocked::Open(unlocked) => {
                    keys.remember(&*lock, &unlocked);
                    unlocked
                }
                unlock::Unlocked::Skipped => return Ok(skipped(file)),
            },
            None => disk,
        };
        // A differencing image reads through its parents; encrypted ones
        // ask for their passwords too, unless they share the key of an
        // image above them (the snapshots of an encrypted VDI).
        let mut chain = crate::vfs::archive::vdisk::parent::resolve(
            &disk,
            Some(path),
            crate::vfs::archive::vdisk::CONTAINERS,
            &ctx.cancel,
        )
        .map_err(|error| disk_error(path, error))?;
        for parent in &mut chain {
            if let Some(unlocked) = keys.unlock(&parent.disk) {
                parent.disk = unlocked;
            } else if let Some(lock) = parent.disk.lock().cloned() {
                let mut reader = parent.file.reader();
                match unlock::unlock_image(&parent.path, &mut reader, &parent.disk, &*lock, ctx)? {
                    unlock::Unlocked::Open(disk) => {
                        keys.remember(&*lock, &disk);
                        parent.disk = disk;
                    }
                    unlock::Unlocked::Skipped => return Ok(skipped(file)),
                }
            }
        }
        let disk = crate::vfs::archive::vdisk::parent::assemble(disk, chain);
        let (mut disk, mut reader) = DiskImage::from_disk(
            file,
            container,
            disk,
            crate::vfs::archive::vdisk::FILE_SYSTEMS,
        )
        .map_err(|error| disk_error(path, error))?;
        // The devices of Btrfs file systems that span other image files.
        crate::vfs::archive::vdisk::find_btrfs_devices(path, &mut disk.volumes, &ctx.cancel)
            .map_err(|error| disk_error(path, error))?;
        let mut volumes = Vec::new();
        let mut unreadable = Vec::new();
        let mut declined = Vec::new();
        for volume in with_logical_volumes(disk.volumes) {
            if let (None, Some(format)) = (&volume.unreadable, volume.encryption()) {
                // Only the selected partitions ask for their passwords.
                let folder = Path::new(&volume.folder);
                if !volume.folder.is_empty()
                    && !selected_path(selected.as_deref(), folder)
                    && !selected
                        .iter()
                        .flatten()
                        .any(|item| item.starts_with(folder))
                {
                    continue;
                }
                // An encrypted volume asks for its password (or is skipped).
                let reason = match unlock::unlock_volume(path, &mut reader, &volume, format, ctx)? {
                    unlock::Volumes::Open(open, failed) => {
                        for inside in open {
                            volumes.push(Opened {
                                folder: join_folder(&volume.folder, &inside.folder),
                                layers: inside.layers,
                                fs: inside.fs,
                                inner: false,
                            });
                        }
                        for (folder, reason) in failed {
                            unreadable.push((
                                PathBuf::from(join_folder(&volume.folder, &folder)),
                                reason,
                            ));
                        }
                        continue;
                    }
                    unlock::Volumes::Skipped => {
                        if volume.folder.is_empty() {
                            return Ok(Image {
                                reader: Box::new(reader),
                                volumes: Vec::new(),
                                unreadable: Vec::new(),
                                declined: Vec::new(),
                                declined_all: true,
                                size,
                            });
                        }
                        declined.push(PathBuf::from(&volume.folder));
                        continue;
                    }
                    unlock::Volumes::Unreadable(reason) => reason,
                };
                if volume.folder.is_empty() {
                    return Err(invalid(path, reason));
                }
                unreadable.push((PathBuf::from(&volume.folder), reason));
                continue;
            }
            let opened = match volume.open_fs(&mut reader) {
                Ok(opened) => opened.ok_or(None),
                Err(DiskError::Invalid(reason)) => Err(Some(
                    // Translators: {reason} says what is wrong, in English.
                    crate::i18n::gettext("the file system of this partition is damaged: {reason}")
                        .fill(&[("reason", &reason)]),
                )),
                Err(DiskError::Unsupported(reason)) => Err(Some(crate::i18n::gettext(&reason))),
                Err(DiskError::Refused(refusal)) => Err(Some(
                    if refusal.category == crate::vfs::archive::vdisk::Category::Damaged {
                        crate::i18n::gettext(
                            "the file system of this partition is damaged: {reason}",
                        )
                        .fill(&[("reason", &refusal.message)])
                    } else {
                        refusal.message
                    },
                )),
                Err(error) => return Err(disk_error(path, error)),
            };
            let refusal = volume.unreadable.clone();
            match (opened, refusal) {
                (Ok(fs), _) => volumes.push(Opened {
                    layers: volume_layers(&volume),
                    folder: volume.folder,
                    fs,
                    inner: false,
                }),
                (Err(damaged), reason) => {
                    let reason = damaged.or(reason).unwrap_or_default();
                    if volume.folder.is_empty() {
                        return Err(invalid(path, reason));
                    }
                    unreadable.push((PathBuf::from(&volume.folder), reason));
                }
            }
        }
        return Ok(Image {
            reader: Box::new(reader),
            volumes,
            unreadable,
            declined,
            declined_all: false,
            size,
        });
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let volume = FatVolume::open(
        &mut file,
        Region::whole(size),
        fat::has_floppy_suffix(&name),
    )
    .map_err(|error| scan_error(path, error))?;
    Ok(Image {
        reader: Box::new(file),
        volumes: vec![Opened {
            folder: String::new(),
            layers: vec![Layer::Region(Region::whole(size))],
            fs: Arc::new(FatFs::new(volume)),
            inner: false,
        }],
        unreadable: Vec::new(),
        declined: Vec::new(),
        declined_all: false,
        size,
    })
}

/// The entries of an image that can be extracted, and the paths of those that
/// cannot and are skipped (see [`checked_entries`]).
struct Entries {
    image: Image,
    checked: Vec<Checked>,
    skipped: Vec<PathBuf>,
}

/// The relative path an entry of a file system extracts to: its name checked
/// as when browsing ([`safe_volume_path`]: `\` and `:` are name characters
/// there, as on the file system), every component a plain name. `None` when
/// the name cannot be a path here.
fn volume_member(name: &str) -> Option<PathBuf> {
    let path = safe_volume_path(name.as_bytes()).ok()?;
    let plain = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (plain && !path.as_os_str().is_empty()).then_some(path)
}

/// Whether the platform's file systems cannot hold a name of `member`: on
/// Windows, the names Win32 refuses or changes (`<>:"/\|?*`, control
/// characters, device names, a trailing dot or space). Elsewhere the target
/// folder decides when the entry is created ([`name_refused`]).
fn target_refuses(member: &Path) -> bool {
    cfg!(windows) && {
        let rules = NameRules::windows();
        member.components().any(|component| {
            rules
                .validate(&component.as_os_str().to_string_lossy())
                .is_err()
        })
    }
}

/// Whether creating `member` in `root` failed because the target file system
/// refuses its name (`EINVAL` from a FAT or SMB mount, a name too long, a
/// Windows invalid name), not for another reason.
fn name_refused(error: &VfsError, root: &Path, member: &Path) -> bool {
    matches!(error, VfsError::Io { location, source }
    if *location == root.join(member).display().to_string()
        && matches!(
            source.kind(),
            std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidFilename
        ))
}

/// A selected member as a relative path of plain names, split as the panel
/// split it (so a name with `\` or `:` stays one name where it is one).
fn selected_member(path: &Path, selected: &Path) -> Result<PathBuf, VfsError> {
    let mut member = PathBuf::new();
    for component in selected.components() {
        match component {
            Component::Normal(name) => member.push(name),
            Component::CurDir => {}
            _ => return Err(invalid(path, "unsafe archive path")),
        }
    }
    if member.as_os_str().is_empty() {
        return Err(invalid(path, "unsafe absolute or empty archive path"));
    }
    Ok(member)
}

/// The location reported for a skipped member of the image or archive at `path`.
pub(super) fn skipped_location(path: &Path, member: &Path) -> Location {
    Location::Archive {
        container: Box::new(Location::local(path)),
        inner: ArchivePath(member.to_path_buf()),
    }
}

/// Every entry of the image at `path` (partition folders included), checked as for
/// extraction. Fatal: the entry limit and the [`UnpackLimits`] of the image's
/// size (no absolute size limit: members are mostly stored, so only sparse or
/// compressed files and shared extents reach the ratio limit), duplicate paths
/// and a damaged structure, as when browsing. Skipped instead, since a file
/// system can hold them legitimately (a system root has absolute links such as
/// `/etc/localtime`, systemd names with `\x2d`): names that cannot be a path
/// here ([`volume_member`], [`target_refuses`]) and every entry beneath a link.
/// A link [`link_target`] refuses is among the checked ones: it is reported and
/// not made, and what is beneath it goes into a folder in its place.
fn checked_entries(
    path: &Path,
    kind: ImageKind,
    selected: Option<&[PathBuf]>,
    ctx: &JobCtx,
) -> Result<Entries, VfsError> {
    let mut image = open(path, kind, selected, ctx)?;
    // Files encrypted with EFS read with the certificates of the session
    // (and those given when a file asks for one).
    let certificates = ctx.registry.archives().certificates().clone();
    for opened in &mut image.volumes {
        if let Some(fs) = opened.fs.with_certificates(&certificates) {
            opened.fs = fs;
        }
    }
    let size = image.size;
    let limits = ScanLimits {
        max_entries: MAX_ARCHIVE_ENTRIES,
        max_depth: fat::MAX_DEPTH,
    };
    let wanted = selected_members(path, selected)?;
    let mut entries = Vec::new();
    // Encrypted folders the scans found become file systems of their own
    // (pushed to the volumes and scanned in turn) once unlocked.
    let mut index = 0;
    while let Some(opened) = image.volumes.get(index) {
        let folder = &opened.folder;
        let mut locked = Vec::new();
        if !folder.is_empty() && !opened.inner {
            entries.push((index, VolumeEntry::directory(folder.clone())));
        }
        let mut volume = volume_bytes(&mut image.reader, opened);
        opened
            .fs
            .scan(&mut *volume, limits, &ctx.cancel, &mut |mut entry| {
                if entries.len() >= MAX_ARCHIVE_ENTRIES {
                    return Err(DiskError::Invalid("archive entry limit exceeded".into()));
                }
                if !folder.is_empty() {
                    entry.path = format!("{folder}/{}", entry.path);
                }
                if entry.locked {
                    locked.push((entry.path.clone(), entry.file));
                }
                entries.push((index, entry));
                Ok(())
            })
            .map_err(|error| disk_error(path, error))?;
        let mut views = Vec::new();
        for (folder, file) in locked {
            // Only the selected folders ask for their passwords.
            let member = Path::new(&folder);
            if !selected_path(wanted.as_deref(), member)
                && !wanted.iter().flatten().any(|item| item.starts_with(member))
            {
                continue;
            }
            match unlock::unlock_folder(path, &mut *volume, &*opened.fs, &folder, file, ctx)? {
                unlock::Folder::Open(fs) => views.push(Opened {
                    folder,
                    layers: opened.layers.clone(),
                    fs,
                    inner: true,
                }),
                unlock::Folder::Skipped => image.declined.push(PathBuf::from(folder)),
                unlock::Folder::Unreadable(reason) => {
                    image.unreadable.push((PathBuf::from(folder), reason));
                }
            }
        }
        drop(volume);
        if image.volumes.len() + views.len() > MAX_ARCHIVE_ENTRIES {
            return Err(invalid(path, "archive entry limit exceeded"));
        }
        image.volumes.extend(views);
        index += 1;
    }
    let mut names = HashSet::new();
    let mut total = 0_u64;
    let mut links = HashSet::new();
    let mut checked = Vec::with_capacity(entries.len());
    let mut skipped = Vec::new();
    for (volume, entry) in entries {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        total = total
            .checked_add(entry.size)
            .ok_or_else(|| invalid(path, "archive size overflow"))?;
        UnpackLimits::DEFAULT.check(path, total, size)?;
        let Some(member) = volume_member(&entry.path) else {
            skipped.push(PathBuf::from(&entry.path));
            continue;
        };
        if let VolumeEntryKind::Symlink(target) = &entry.kind
            && !target_refuses(&member)
            && link_target(&member, target.as_bytes()).is_err()
        {
            // Left out and reported when it is its turn: its place is free
            // for a folder.
            checked.push(Checked {
                member,
                volume,
                entry,
            });
            continue;
        }
        if !names.insert(member.clone()) {
            return Err(invalid(path, "archive contains duplicate member paths"));
        }
        if target_refuses(&member) {
            skipped.push(member);
            continue;
        }
        if matches!(entry.kind, VolumeEntryKind::Symlink(_)) {
            links.insert(member.clone());
        }
        checked.push(Checked {
            member,
            volume,
            entry,
        });
    }
    let beneath_link = |member: &Path| {
        // A system root has tens of thousands of links: looked up, not
        // compared one by one.
        member
            .ancestors()
            .skip(1)
            .any(|folder| links.contains(folder))
    };
    let (beneath, checked): (Vec<Checked>, Vec<Checked>) = checked
        .into_iter()
        .partition(|item| beneath_link(&item.member));
    skipped.extend(beneath.into_iter().map(|item| item.member));
    skipped.extend(image.declined.iter().cloned());
    Ok(Entries {
        image,
        checked,
        skipped,
    })
}

/// Fails with the reason when a selected member is (in) a partition that cannot
/// be read.
fn refuse_unreadable(
    path: &Path,
    image: &Image,
    selected: Option<&[PathBuf]>,
) -> Result<(), VfsError> {
    for selected in selected.unwrap_or_default() {
        let selected = selected_member(path, selected)?;
        if let Some((_, reason)) = image
            .unreadable
            .iter()
            .find(|(folder, _)| selected.starts_with(folder))
        {
            return Err(invalid(path, reason.clone()));
        }
    }
    Ok(())
}

/// The selected members as relative paths (`None`: everything).
fn selected_members(
    path: &Path,
    selected: Option<&[PathBuf]>,
) -> Result<Option<Vec<PathBuf>>, VfsError> {
    selected
        .map(|selected| {
            selected
                .iter()
                .map(|item| selected_member(path, item))
                .collect()
        })
        .transpose()
}

/// The files and bytes an unpack of the image at `path` writes.
pub(super) fn plan_fat(
    path: &Path,
    kind: ImageKind,
    selected: Option<&[PathBuf]>,
    ctx: &JobCtx,
) -> Result<Plan, VfsError> {
    let selected = selected_members(path, selected)?;
    let mut plan = Plan::default();
    for item in checked_entries(path, kind, selected.as_deref(), ctx)?.checked {
        if selected_path(selected.as_deref(), &item.member)
            && item.entry.kind == VolumeEntryKind::File
        {
            plan.files += 1;
            plan.bytes = plan.bytes.saturating_add(item.entry.size);
        }
    }
    Ok(plan)
}

/// The mode an extracted entry gets: its permission bits on file systems with
/// Unix modes (without the set-ID bits and with the umask, by `set_metadata`;
/// a folder is always open to its owner, by `Conflicts::finish_folders`),
/// else read-only files lose their write bits.
fn mode(entry: &VolumeEntry) -> u32 {
    if let Some(mode) = entry.mode {
        mode & 0o7777
    } else if entry.is_dir() {
        0o755
    } else if entry
        .attributes
        .is_some_and(|attributes| attributes & u32::from(ATTR_READ_ONLY) != 0)
    {
        0o444
    } else {
        0o644
    }
}

/// The times Unpack restores of `entry` (the creation time on Windows only).
fn times(entry: &VolumeEntry) -> Times {
    Times {
        modified: entry.modified,
        accessed: entry.accessed,
        created: entry.created,
    }
}

/// Where the named streams of a file go: the file written for `member` of
/// the image at `path`, its mode and times (set again after the streams are
/// written, which changes them), and the size a stream may have at most.
struct StreamTarget<'a> {
    path: &'a Path,
    member: &'a Path,
    written: &'a Path,
    mode: u32,
    times: Times,
    limit: u64,
}

/// The location reported for the named stream `stream` of `member` when it
/// is skipped (`file.txt:Zone.Identifier`).
fn stream_location(path: &Path, member: &Path, stream: &str) -> Location {
    let mut name = member.as_os_str().to_os_string();
    name.push(":");
    name.push(stream);
    skipped_location(path, Path::new(&name))
}

/// Reports the named streams the driver left out of `extended` (past the
/// bound of a file, a second stream of one name) as skipped members
/// `member:stream` of the image `path`.
fn report_omitted_streams(
    path: &Path,
    member: &Path,
    extended: &Extended,
    skipped: &mut Vec<Location>,
) {
    skipped.extend(
        extended
            .omitted_streams()
            .iter()
            .map(|stream| stream_location(path, member, stream)),
    );
}

/// Reports the extended attributes the driver left out of `extended` (past
/// the bound of a file, a second one of one name) that Unpack would have set
/// (`user.*` ones, on Linux) as skipped members `member:name` of the image
/// `path`.
fn report_omitted_xattrs(
    path: &Path,
    member: &Path,
    extended: &Extended,
    skipped: &mut Vec<Location>,
) {
    skipped.extend(
        extended
            .omitted_xattrs()
            .iter()
            .filter(|name| cfg!(target_os = "linux") && super::user_xattr(name))
            .map(|name| stream_location(path, member, name)),
    );
}

/// Writes the named streams of `entry` (listed in `extended`) as streams of
/// the written file on Windows; elsewhere, and where the target cannot hold
/// them (a FAT drive) or the name is not one Windows accepts, they are
/// reported as skipped.
#[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))]
fn extract_streams(
    target: &StreamTarget<'_>,
    opened: &Opened,
    reader: &mut Box<dyn ReadSeek + Send>,
    entry: &VolumeEntry,
    extended: &Extended,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<(), VfsError> {
    #[cfg(windows)]
    {
        let rules = NameRules::windows();
        let mut wrote = false;
        for stream in extended.streams() {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            if stream.size > target.limit {
                return Err(super::ratio_exceeded(target.path));
            }
            if rules.validate(&stream.name).is_err() {
                skipped.push(stream_location(target.path, target.member, &stream.name));
                continue;
            }
            let data = opened
                .fs
                .open_stream(volume_bytes(reader, opened), entry.file, &stream.name)
                .map_err(|error| io_error(target.path, error))?;
            // The explicit type keeps the name one stream of the file.
            let mut name = target.written.as_os_str().to_os_string();
            name.push(format!(":{}:$DATA", stream.name));
            let Ok(mut file) = File::create(Path::new(&name)) else {
                skipped.push(stream_location(target.path, target.member, &stream.name));
                continue;
            };
            std::io::copy(&mut Exact::new(data, stream.size), &mut file)
                .and_then(|_| file.sync_all())
                .map_err(|error| io_error(target.path, error))?;
            wrote = true;
        }
        if wrote {
            super::set_metadata_times(target.written, target.mode, target.times)?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (opened, reader, entry, ctx);
        let _ = (target.written, target.mode, target.times, target.limit);
        skipped.extend(
            extended
                .streams()
                .iter()
                .map(|stream| stream_location(target.path, target.member, &stream.name)),
        );
        Ok(())
    }
}

/// Whether `error` of opening a file of a disk image says the driver cannot
/// read that file (an NTFS file compressed with an unknown algorithm, an
/// online-only cloud file, a file encrypted with EFS whose certificate the
/// user did not give, …): such files are skipped and reported, and the rest
/// of the image is unpacked or tested.
fn unsupported_file(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::Unsupported || CertificateNeeded::of_io(error).is_some()
}

/// The Windows attribute of files encrypted with EFS.
const FILE_ATTRIBUTE_ENCRYPTED: u32 = 0x4000;

/// Opens the file `item` of the image `path` to read it; a file encrypted
/// with EFS asks for a certificate while none fits
/// ([`JobCtx::with_efs_certificate`]), and fails with the reason when the
/// user skips such files. Cancelling the question cancels the job.
fn open_member<'a>(
    path: &Path,
    reader: &'a mut Box<dyn ReadSeek + Send>,
    opened: &Opened,
    item: &Checked,
    ctx: &JobCtx,
) -> Result<std::io::Result<Box<dyn Read + Send + 'a>>, VfsError> {
    // Windows marks files encrypted with EFS (`FILE_ATTRIBUTE_ENCRYPTED`);
    // others open once (one that is encrypted all the same fails, skipped).
    if item.entry.attributes.unwrap_or(0) & FILE_ATTRIBUTE_ENCRYPTED == 0 {
        return Ok(opened.fs.open_file(
            volume_bytes(reader, opened),
            item.entry.file,
            item.entry.size,
        ));
    }
    let file = skipped_location(path, &item.member);
    // Tried with a reader of its own until no certificate is missing (the
    // file key, once unwrapped, is kept by the certificates: opening the
    // file again below is cheap).
    let tried = ctx.with_efs_certificate(
        &file,
        || {
            opened
                .fs
                .open_file(
                    volume_bytes(&mut *reader, opened),
                    item.entry.file,
                    item.entry.size,
                )
                .map(drop)
        },
        |error: &std::io::Error| CertificateNeeded::of_io(error).cloned(),
    )?;
    Ok(tried.and_then(|()| {
        opened.fs.open_file(
            volume_bytes(reader, opened),
            item.entry.file,
            item.entry.size,
        )
    }))
}

/// Extracts the image at `path` (or the `selected` members) into `root`.
/// Returns the files and bytes written.
pub(super) fn extract_fat(
    path: &Path,
    kind: ImageKind,
    root: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<(u64, u64), VfsError> {
    let Entries {
        mut image,
        checked: entries,
        skipped: unsafe_members,
    } = checked_entries(path, kind, selected, ctx)?;
    if image.declined_all {
        skipped.push(Location::local(path));
        return Ok((0, 0));
    }
    refuse_unreadable(path, &image, selected)?;
    let selected = selected_members(path, selected)?;
    let selected = selected.as_deref();
    for selected in selected.unwrap_or_default() {
        let found = |member: &PathBuf| member == selected || member.starts_with(selected);
        if !entries.iter().any(|item| found(&item.member)) && !unsafe_members.iter().any(found) {
            return Err(invalid(path, "selected archive member was not found"));
        }
    }
    skipped.extend(
        unsafe_members
            .iter()
            .filter(|member| selected_path(selected, member))
            .map(|member| skipped_location(path, member)),
    );
    let wanted: Vec<&Checked> = entries
        .iter()
        .filter(|item| selected_path(selected, &item.member))
        .collect();
    ctx.set_progress(crate::JobProgress {
        files_total: wanted.iter().filter(|item| !item.entry.is_dir()).count() as u64,
        bytes_total: wanted.iter().map(|item| item.entry.size).sum(),
        current: Some(Location::local(path)),
        ..crate::JobProgress::default()
    });
    fs::create_dir_all(root).map_err(|error| io_error(root, error))?;
    let mut links = Vec::new();
    // Folders the target refused to create: what is beneath them is skipped.
    let mut refused: Vec<&Path> = Vec::new();
    let mut progress = (0_u64, 0_u64);
    for item in wanted {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        if refused.iter().any(|folder| item.member.starts_with(folder)) {
            skipped.push(skipped_location(path, &item.member));
            continue;
        }
        let entry = &item.entry;
        let link = if let VolumeEntryKind::Symlink(target) = &entry.kind {
            match link_target(&item.member, target.as_bytes()) {
                Ok(target) => Some(target),
                Err(reason) => {
                    conflicts.links.add(&item.member, reason);
                    continue;
                }
            }
        } else {
            None
        };
        let Some(destination) = conflicts.place(root, &item.member, path, ctx, skipped)? else {
            continue;
        };
        if !conflicts.parent(root, &destination)? {
            continue;
        }
        let created = match &entry.kind {
            VolumeEntryKind::Dir => {
                let stored = Stored {
                    mode: mode(entry),
                    times: times(entry),
                };
                let created = conflicts.directory(&destination, Some(stored));
                // `Ok(false)`, failed: so does everything beneath it, each on
                // its own.
                if created.is_err() {
                    refused.push(&item.member);
                }
                created.map(|_| ())
            }
            VolumeEntryKind::Symlink(_) => {
                links.extend(link.map(|target| PendingLink {
                    member: item.member.clone(),
                    target,
                    modified: entry.modified,
                    earlier: Earlier::default(),
                }));
                continue;
            }
            VolumeEntryKind::Special(_) => {
                // Never created: a device node or FIFO from an image is not
                // the user's to make.
                skipped.push(skipped_location(path, &item.member));
                continue;
            }
            VolumeEntryKind::File => {
                let opened = &image.volumes[item.volume];
                let extended = opened
                    .fs
                    .extended(&mut *volume_bytes(&mut image.reader, opened), entry.file)
                    .map_err(|error| disk_error(path, error))?;
                let reader = match open_member(path, &mut image.reader, opened, item, ctx)? {
                    Ok(reader) => Named {
                        inner: Exact::new(reader, entry.size),
                        member: &item.member,
                    },
                    Err(error) if unsupported_file(&error) => {
                        skipped.push(skipped_location(path, &item.member));
                        continue;
                    }
                    Err(error) => return Err(io_error(path, member_error(&item.member, &error))),
                };
                let restored = Restored {
                    times: times(entry),
                    xattrs: extended.xattrs().to_vec(),
                };
                let result = extract_regular_at(
                    reader,
                    entry.size,
                    &destination,
                    root,
                    path,
                    &item.member,
                    mode(entry),
                    restored,
                    conflicts,
                    ctx,
                    &mut progress,
                    skipped,
                );
                if let Ok(Some(_)) = &result {
                    report_omitted_streams(path, &item.member, &extended, skipped);
                    report_omitted_xattrs(path, &item.member, &extended, skipped);
                }
                match result {
                    Ok(Some(written)) if !extended.streams().is_empty() => {
                        let target = StreamTarget {
                            path,
                            member: &item.member,
                            written: &written,
                            mode: mode(entry),
                            times: times(entry),
                            limit: UnpackLimits::DEFAULT.budget(image.size),
                        };
                        let opened = &image.volumes[item.volume];
                        extract_streams(
                            &target,
                            opened,
                            &mut image.reader,
                            entry,
                            &extended,
                            ctx,
                            skipped,
                        )
                    }
                    result => result.map(|_| ()),
                }
            }
        };
        match created {
            Err(error) if name_refused(&error, root, &item.member) => {
                skipped.push(skipped_location(path, &item.member));
            }
            result => result?,
        }
    }
    let mut placed = PlacedLinks::default();
    for link in links {
        let member = link.member.clone();
        let reported = skipped.len();
        match place_links(
            root,
            path,
            vec![link],
            &mut placed,
            conflicts,
            ctx,
            skipped,
            &mut progress,
        ) {
            Err(error) if name_refused(&error, root, &member) => {
                skipped.push(skipped_location(path, &member));
            }
            Ok(()) if skipped.len() > reported => {
                // Not created (the conflict policy, or Windows refusing a link
                // to a user without the privilege): named by its member.
                skipped.truncate(reported);
                skipped.push(skipped_location(path, &member));
            }
            result => result?,
        }
    }
    placed.settle(root, ctx)?;
    conflicts.finish_folders()?;
    Ok((progress.1, progress.0))
}

/// Reads every file of the image at `path` to its end: the structure is valid and
/// every file's cluster chain is intact and inside the image. Partitions whose
/// file system cannot be read are not tested. The entries an unpack would skip
/// are added to `skipped`, the links it would not make to `links`.
pub(super) fn test_fat(
    path: &Path,
    kind: ImageKind,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
    links: &mut LinksLeftOut,
) -> Result<(), VfsError> {
    let Entries {
        mut image,
        checked: entries,
        skipped: unsafe_members,
    } = checked_entries(path, kind, None, ctx)?;
    if image.declined_all {
        skipped.push(Location::local(path));
        return Ok(());
    }
    skipped.extend(
        unsafe_members
            .iter()
            .map(|member| skipped_location(path, member)),
    );
    for item in &entries {
        if let VolumeEntryKind::Symlink(target) = &item.entry.kind
            && let Err(reason) = link_target(&item.member, target.as_bytes())
        {
            links.add(&item.member, reason);
        }
    }
    // Special files hold no data and are never created: skipped, as Unpack
    // reports them.
    skipped.extend(
        entries
            .iter()
            .filter(|item| matches!(item.entry.kind, VolumeEntryKind::Special(_)))
            .map(|item| skipped_location(path, &item.member)),
    );
    let files_total = entries
        .iter()
        .filter(|item| item.entry.kind == VolumeEntryKind::File)
        .count() as u64;
    let bytes_total = entries.iter().map(|item| item.entry.size).sum();
    let mut buffer = vec![0_u8; COPY_BUFFER];
    let (mut files_done, mut bytes_done) = (0_u64, 0_u64);
    for item in entries
        .iter()
        .filter(|item| item.entry.kind == VolumeEntryKind::File)
    {
        let opened = &image.volumes[item.volume];
        let mut reader = match open_member(path, &mut image.reader, opened, item, ctx)? {
            Ok(reader) => Named {
                inner: Exact::new(reader, item.entry.size),
                member: &item.member,
            },
            Err(error) if unsupported_file(&error) => {
                skipped.push(skipped_location(path, &item.member));
                files_done += 1;
                continue;
            }
            Err(error) => return Err(io_error(path, member_error(&item.member, &error))),
        };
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
        drop(reader);
        // Named streams left out (as Unpack reports them).
        let extended = opened
            .fs
            .extended(
                &mut *volume_bytes(&mut image.reader, opened),
                item.entry.file,
            )
            .map_err(|error| disk_error(path, error))?;
        report_omitted_streams(path, &item.member, &extended, skipped);
        report_omitted_xattrs(path, &item.member, &extended, skipped);
        files_done += 1;
    }
    Ok(())
}

/// Whether this process may not create symbolic links, which the tests that
/// unpack links need: only on Windows without administrator rights or
/// developer mode (the run says so; `links_windows_refuses_are_skipped_not_fatal`
/// covers that case).
#[cfg(test)]
fn symlinks_missing(test: &str) -> bool {
    #[cfg(windows)]
    {
        let dir = tempfile::tempdir().unwrap();
        if std::os::windows::fs::symlink_file("target", dir.path().join("link")).is_err() {
            eprintln!("{test}: skipped, this user may not create symbolic links");
            return true;
        }
    }
    let _ = test;
    false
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

    use crate::vfs::archive::fat::test_builder::{self as builder, DEFAULT_MTIME, FatBuilder};
    use crate::vfs::archive::vdisk::test_fixtures as fixtures;

    fn await_job(operation: impl Operation + 'static) -> Outcome {
        let manager =
            JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        loop {
            if let Ok(crate::JobEvent::State {
                id: event_id,
                state: crate::JobState::Finished(outcome),
            }) = receiver.recv_timeout(Duration::from_secs(60))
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

    fn data() -> Vec<u8> {
        (0..9000_u32).map(|i| (i % 253) as u8).collect()
    }

    fn sample() -> FatBuilder {
        FatBuilder::floppy()
            .label("UNPACK")
            .file("README.TXT", b"read me")
            .file("Long name folder/Inner file.txt", b"inner")
            .file("frag.bin", &data())
            .fragmented("frag.bin")
            .file("locked.txt", b"locked")
            .attributes("locked.txt", builder::ATTR_READ_ONLY)
            .dir("EMPTY")
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn file_system_streams_must_hold_their_declared_size() {
        let mut out = Vec::new();
        Exact::new(&b"abcdef"[..], 4).read_to_end(&mut out).unwrap();
        assert_eq!(out, b"abcd");
        let error = Exact::new(&b"ab"[..], 4)
            .read_to_end(&mut Vec::new())
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn floppy_images_unpack_with_times_and_safe_modes() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("disk.img");
        fs::write(&image, sample().build().bytes).unwrap();
        let target = root.path().join("out");
        assert_eq!(await_job(Unpack::new(&image, &target)), Outcome::Ok);
        assert_eq!(fs::read(target.join("README.TXT")).unwrap(), b"read me");
        assert_eq!(
            fs::read(target.join("Long name folder/Inner file.txt")).unwrap(),
            b"inner"
        );
        assert_eq!(fs::read(target.join("frag.bin")).unwrap(), data());
        assert!(target.join("EMPTY").is_dir());
        assert_eq!(
            fs::metadata(target.join("README.TXT"))
                .unwrap()
                .modified()
                .unwrap(),
            UNIX_EPOCH + Duration::from_secs(DEFAULT_MTIME as u64)
        );
        #[cfg(unix)]
        {
            let umask = super::super::process_umask();
            assert_eq!(mode_of(&target.join("README.TXT")), 0o644 & !umask);
            assert_eq!(mode_of(&target.join("locked.txt")), 0o444 & !umask);
        }
        assert_eq!(await_job(TestArchive::new(&image)), Outcome::Ok);
        // Selected members only.
        let some = root.path().join("some");
        assert_eq!(
            await_job(Unpack::new(&image, &some).selected(vec![PathBuf::from("Long name folder")])),
            Outcome::Ok
        );
        assert!(some.join("Long name folder/Inner file.txt").is_file());
        assert!(!some.join("README.TXT").exists());
        assert!(
            failure(await_job(
                Unpack::new(&image, root.path().join("none"))
                    .selected(vec![PathBuf::from("missing")])
            ))
            .contains("selected archive member was not found")
        );
    }

    #[test]
    fn malformed_images_fail_unpack_and_test() {
        let root = tempfile::tempdir().unwrap();
        let mut built = sample().build();
        let first = built.files["frag.bin"];
        let second = built.fat(first);
        built.set_fat(second, first);
        let image = root.path().join("loop.img");
        fs::write(&image, &built.bytes).unwrap();
        let target = root.path().join("out");
        assert!(failure(await_job(Unpack::new(&image, &target))).contains("loop"));
        assert!(!target.join("frag.bin").exists(), "no partial file is left");
        assert!(failure(await_job(TestArchive::new(&image))).contains("loop"));
        // Duplicate names (a long name equal to another entry's).
        let mut built = FatBuilder::floppy()
            .file("Long one.txt", b"1")
            .file("Long two.txt", b"2")
            .build();
        // Both names fit in one slot: rename the second one's long name.
        let slot = built.long_names["Long two.txt"];
        let units: Vec<u16> = "Long one.txt".encode_utf16().collect();
        let offsets = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        for (index, unit) in units.iter().enumerate() {
            let at = slot + offsets[index];
            built.bytes[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        let dup = root.path().join("dup.img");
        fs::write(&dup, &built.bytes).unwrap();
        assert!(
            failure(await_job(Unpack::new(&dup, root.path().join("dup")))).contains("duplicate")
        );
    }

    #[test]
    fn disk_images_are_never_written() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("disk.ima");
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
                vec![PathBuf::from("README.TXT")]
            )))
            .contains(READ_ONLY_MESSAGE)
        );
        assert_eq!(fs::read(&image).unwrap(), bytes);
    }

    /// Copying out of the image (F5) reads files through the archive file system.
    #[test]
    fn copying_out_copies_folders_and_files() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("disk.flp");
        fs::write(&image, sample().build().bytes).unwrap();
        let inside = |inner: &str| Location::Archive {
            container: Box::new(Location::local(&image)),
            inner: crate::location::ArchivePath(inner.into()),
        };
        let target = root.path().join("copied");
        fs::create_dir_all(&target).unwrap();
        assert_eq!(
            await_job(crate::Copy::new(
                vec![inside("Long name folder"), inside("frag.bin")],
                Location::local(&target)
            )),
            Outcome::Ok
        );
        assert_eq!(
            fs::read(target.join("Long name folder/Inner file.txt")).unwrap(),
            b"inner"
        );
        assert_eq!(fs::read(target.join("frag.bin")).unwrap(), data());
    }

    /// A dynamic VHD with an MBR: a FAT floppy partition and an ext4 one.
    fn vhd() -> Vec<u8> {
        use crate::vfs::archive::vdisk::test_builder::{MbrDisk, vhd_dynamic};
        let mut ext4 = vec![0_u8; 64 * 1024];
        ext4[1080..1082].copy_from_slice(&[0x53, 0xEF]);
        ext4[1024 + 0x60] = 0x40;
        let disk = MbrDisk::new()
            .primary(0x01, 2048, &sample().build().bytes)
            .primary(0x83, 8192, &ext4)
            .build();
        vhd_dynamic(&disk.bytes, 64 * 1024).bytes
    }

    const FAT_FOLDER: &str = "Partition 1 – FAT12 – 1.41 MiB";
    const EXT4_FOLDER: &str = "Partition 2 – ext4 – 64 KiB";

    #[test]
    fn virtual_disks_unpack_one_folder_per_readable_partition() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("disk.vhd");
        fs::write(&image, vhd()).unwrap();
        let target = root.path().join("out");
        assert_eq!(await_job(Unpack::new(&image, &target)), Outcome::Ok);
        let partition = target.join(FAT_FOLDER);
        assert_eq!(fs::read(partition.join("README.TXT")).unwrap(), b"read me");
        assert_eq!(fs::read(partition.join("frag.bin")).unwrap(), data());
        assert!(partition.join("EMPTY").is_dir());
        assert!(
            !target.join(EXT4_FOLDER).exists(),
            "unreadable partitions are skipped"
        );
        #[cfg(unix)]
        {
            let umask = super::super::process_umask();
            assert_eq!(mode_of(&partition.join("locked.txt")), 0o444 & !umask);
        }
        assert_eq!(await_job(TestArchive::new(&image)), Outcome::Ok);
        // Selected members only, and refused inside an unreadable partition.
        let some = root.path().join("some");
        assert_eq!(
            await_job(
                Unpack::new(&image, &some)
                    .selected(vec![PathBuf::from(FAT_FOLDER).join("Long name folder")])
            ),
            Outcome::Ok
        );
        assert!(
            some.join(FAT_FOLDER)
                .join("Long name folder/Inner file.txt")
                .is_file()
        );
        assert!(!some.join(FAT_FOLDER).join("README.TXT").exists());
        assert!(
            failure(await_job(
                Unpack::new(&image, root.path().join("none"))
                    .selected(vec![PathBuf::from(EXT4_FOLDER)])
            ))
            .contains(
                "the file system of this partition is damaged: the ext block count is invalid"
            )
        );
        // Writes are refused.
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
    }

    #[test]
    fn malformed_virtual_disks_fail_unpack_and_test() {
        let root = tempfile::tempdir().unwrap();
        let mut bytes = vhd();
        // A differencing disk whose parent is not found (it names none).
        let len = bytes.len();
        for at in [0, len - 512] {
            bytes[at + 60..at + 64].copy_from_slice(&4_u32.to_be_bytes());
            crate::vfs::archive::vdisk::test_builder::fix_vhd_checksum(
                &mut bytes[at..at + 512],
                64,
            );
        }
        let image = root.path().join("child.vhd");
        fs::write(&image, &bytes).unwrap();
        assert!(
            failure(await_job(Unpack::new(&image, root.path().join("out"))))
                .contains("This differencing image does not name its parent image")
        );
        assert!(
            failure(await_job(TestArchive::new(&image)))
                .contains("This differencing image does not name its parent image")
        );
    }

    /// An ext4 volume in a GPT disk as QCOW2, made by mkfs.ext4 -d (see the
    /// fixtures README): files, folders, links, modes and a sparse file.
    /// Windows refuses links to a user without the privilege: they are
    /// reported as skipped members and everything else unpacks. (Without the
    /// privilege only; the other tests of this module need it.)
    #[test]
    #[cfg(windows)]
    fn links_windows_refuses_are_skipped_not_fatal() {
        if !super::symlinks_missing("links_windows_refuses_are_skipped_not_fatal") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("linux.qcow2");
        fs::write(&image, fixtures::vdisk("ext4-gpt.qcow2")).unwrap();
        let target = root.path().join("out");
        let outcome = await_job(Unpack::new(&image, &target));
        let volume = PathBuf::from("linux – ext4 – 2 MiB");
        let skipped = skipped_members(&outcome, &image);
        assert!(skipped.contains(&volume.join("link")), "{skipped:?}");
        assert_eq!(
            fs::read(target.join(&volume).join("readme.txt")).unwrap(),
            b"hello from mkfs.ext4\n"
        );
        assert!(fs::symlink_metadata(target.join(&volume).join("link")).is_err());
    }

    #[test]
    fn ext4_volumes_unpack_with_links_modes_and_times() {
        if super::symlinks_missing("ext4_volumes_unpack_with_links_modes_and_times") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("linux.qcow2");
        fs::write(&image, fixtures::vdisk("ext4-gpt.qcow2")).unwrap();
        let target = root.path().join("out");
        assert_eq!(await_job(Unpack::new(&image, &target)), Outcome::Ok);
        let volume = target.join("linux – ext4 – 2 MiB");
        assert_eq!(
            fs::read(volume.join("readme.txt")).unwrap(),
            b"hello from mkfs.ext4\n"
        );
        assert_eq!(
            fs::read(volume.join("nested/deeper/deepest/file.txt")).unwrap(),
            b"deep\n"
        );
        let sparse = fs::read(volume.join("sparse.bin")).unwrap();
        assert_eq!(sparse.len(), 1 << 20);
        assert!(sparse.starts_with(b"start") && sparse.ends_with(b"end!"));
        assert!(volume.join("empty folder").is_dir());
        assert_eq!(fs::read(volume.join("empty")).unwrap(), b"");
        assert_eq!(
            fs::metadata(volume.join("readme.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            UNIX_EPOCH + Duration::new(1_704_164_646, 123_456_789)
        );
        #[cfg(unix)]
        {
            const LONG: &str =
                "a-file-with-a-rather-long-name-so-that-links-to-it-need-a-block.txt";
            assert_eq!(
                fs::read_link(volume.join("link")).unwrap(),
                Path::new("nested/deeper/deepest/file.txt")
            );
            assert_eq!(
                fs::read_link(volume.join("long-link")).unwrap(),
                Path::new("nested/deeper/deepest").join(LONG)
            );
            assert_eq!(fs::read(volume.join("long-link")).unwrap(), b"long\n");
            let umask = super::super::process_umask();
            assert_eq!(mode_of(&volume.join("script.sh")), 0o755 & !umask);
            assert_eq!(mode_of(&volume.join("private.txt")), 0o600 & !umask);
        }
        assert_eq!(await_job(TestArchive::new(&image)), Outcome::Ok);
        // Selected members of one partition of a disk with several, and a
        // link alone.
        let disk = root.path().join("disk.img");
        fs::write(&disk, fixtures::vdisk("ext-mbr.img")).unwrap();
        let ext4 = PathBuf::from("Partition 3 – ext4 – 3 MiB");
        let some = root.path().join("some");
        assert_eq!(
            await_job(
                Unpack::new(&disk, &some).selected(vec![ext4.join("nested"), ext4.join("link")])
            ),
            Outcome::Ok
        );
        assert!(some.join(&ext4).join("nested/numbers.txt").is_file());
        assert!(!some.join(&ext4).join("readme.txt").exists());
        if cfg!(unix) {
            assert!(fs::symlink_metadata(some.join(&ext4).join("link")).is_ok());
        }
        // The volume with inline data unpacks too: files, folders and the
        // long link kept in their inodes.
        let inline = root.path().join("inline");
        let partition = PathBuf::from("Partition 4 – ext4 – 1 MiB");
        assert_eq!(
            await_job(Unpack::new(&disk, &inline).selected(vec![partition.clone()])),
            Outcome::Ok
        );
        assert_eq!(
            fs::read(
                inline
                    .join(&partition)
                    .join("nested/deeper/deepest/file.txt")
            )
            .unwrap(),
            b"deep\n"
        );
        if cfg!(unix) {
            assert_eq!(
                fs::read(inline.join(&partition).join("long-link")).unwrap(),
                b"long\n"
            );
        }
    }

    /// An NTFS volume in a GPT disk as QCOW2 (mkntfs and libntfs-3g, see the
    /// fixtures README): files, folders, hard links, sparse and fragmented
    /// files, compressed files and links unpack with their times.
    #[test]
    fn ntfs_volumes_unpack() {
        if super::symlinks_missing("ntfs_volumes_unpack") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("windows.qcow2");
        fs::write(&image, fixtures::vdisk("ntfs-gpt.qcow2")).unwrap();
        let target = root.path().join("out");
        let volume = PathBuf::from("windows – NTFS – 2 MiB");
        let outcome = await_job(Unpack::new(&image, &target));
        // The junction to C:\Windows is an absolute link: skipped.
        let expected = vec![volume.join("Junction")];
        assert_eq!(skipped_members(&outcome, &image), expected);
        let volume = target.join(volume);
        assert_eq!(
            fs::read(volume.join("readme.txt")).unwrap(),
            b"hello from ntfs-3g\n"
        );
        assert_eq!(
            fs::read(volume.join("Docs/readme link.txt")).unwrap(),
            b"hello from ntfs-3g\n"
        );
        assert_eq!(
            fs::read(volume.join("Docs/Nested/deep.txt")).unwrap(),
            b"deep\n"
        );
        let sparse = fs::read(volume.join("sparse.bin")).unwrap();
        assert_eq!(sparse.len(), 1 << 20);
        assert!(sparse.ends_with(b"tail"));
        assert_eq!(
            fs::metadata(volume.join("Fragments/a.bin")).unwrap().len(),
            400 * 512
        );
        assert_eq!(fs::read_dir(volume.join("Links")).unwrap().count(), 41);
        assert!(volume.join("System Volume Information").is_dir());
        assert!(!volume.join("$MFT").exists());
        assert_eq!(
            fs::read(volume.join("Packed/packed.txt")).unwrap(),
            b"abcdefgh".repeat(4000)
        );
        assert_eq!(
            fs::metadata(volume.join("readme.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            UNIX_EPOCH + Duration::from_secs(1_704_164_646)
        );
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(volume.join("link to numbers")).unwrap(),
            Path::new("Docs/numbers.txt")
        );
        // Test reads every file (the compressed ones decompressed) and
        // reports the same ones as skipped.
        let outcome = await_job(TestArchive::new(&image));
        assert_eq!(skipped_members(&outcome, &image), expected);
    }

    /// Regression (N1): the metadata volume (`ntfs-meta.img`) unpacks with no
    /// link leaving the target folder: links out of it, UNC, rooted and drive
    /// targets are skipped and reported, the link that stays inside is made;
    /// special files and files whose data is not on the disk are skipped;
    /// named streams are written as streams on Windows and reported as
    /// skipped elsewhere.
    #[test]
    fn ntfs_metadata_unpacks_without_escaping_links() {
        if super::symlinks_missing("ntfs_metadata_unpacks_without_escaping_links") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("meta.img");
        fs::write(&image, fixtures::vdisk("ntfs-meta.img")).unwrap();
        let target = root.path().join("out");
        // Some members; the whole volume below.
        let selected: Vec<PathBuf> = [
            "times.txt",
            "streams.txt",
            "Escape",
            "Cloud",
            "socket",
            "fifo",
            "wsl link",
            "app.exe",
            "hsm.bin",
            "wim.dll",
        ]
        .map(PathBuf::from)
        .into();
        let outcome = await_job(Unpack::new(&image, &target).selected(selected));
        let mut expected: Vec<PathBuf> = [
            "Cloud/online-only.txt",
            "Escape/drive",
            "Escape/rooted",
            "Escape/unc",
            "Escape/up",
            "fifo",
            "socket",
            "wim.dll",
        ]
        .map(PathBuf::from)
        .into();
        if cfg!(not(windows)) {
            for stream in ["Zone.Identifier", "big", "empty", "sparse"] {
                expected.push(PathBuf::from(format!("streams.txt:{stream}")));
            }
        }
        expected.sort();
        assert_eq!(skipped_members(&outcome, &image), expected);
        // Times: modification and access (before anything reads the file;
        // creation on Windows only).
        let times = fs::metadata(target.join("times.txt")).unwrap();
        assert_eq!(
            times.modified().unwrap(),
            UNIX_EPOCH + Duration::from_secs(1_704_164_646)
        );
        assert_eq!(
            times.accessed().unwrap(),
            UNIX_EPOCH + Duration::new(1_738_555_506, 500_000_000)
        );
        for link in ["up", "unc", "drive", "rooted"] {
            assert!(
                fs::symlink_metadata(target.join("Escape").join(link)).is_err(),
                "{link} was created"
            );
        }
        assert!(fs::symlink_metadata(root.path().join("outside")).is_err());
        #[cfg(unix)]
        {
            assert_eq!(
                fs::read_link(target.join("Escape/inside")).unwrap(),
                Path::new("../times.txt")
            );
            assert_eq!(fs::read(target.join("Escape/inside")).unwrap(), b"times\n");
            assert_eq!(
                fs::read_link(target.join("wsl link")).unwrap(),
                Path::new("times.txt")
            );
        }
        assert_eq!(fs::read(target.join("streams.txt")).unwrap(), b"main\n");
        #[cfg(windows)]
        assert!(
            fs::read(target.join("streams.txt:Zone.Identifier"))
                .unwrap()
                .starts_with(b"[ZoneTransfer]")
        );
        assert_eq!(fs::read(target.join("hsm.bin")).unwrap(), b"stored data\n");
        assert_eq!(
            fs::read(target.join("Cloud/local.txt")).unwrap(),
            b"on this disk\n"
        );
        assert!(!target.join("Cloud/online-only.txt").exists());
        assert_eq!(fs::read(target.join("app.exe")).unwrap(), b"");
        // A file with more named streams than a file may carry (300) unpacks
        // with the first 256; the others are reported as skipped, and so is
        // everything else that cannot be unpacked: the job succeeds.
        let omitted: Vec<PathBuf> = (256..300)
            .map(|number| PathBuf::from(format!("many streams.txt:s{number:03}")))
            .collect();
        let all = root.path().join("all");
        let outcome = await_job(Unpack::new(&image, &all));
        let skipped = skipped_members(&outcome, &image);
        for member in &omitted {
            assert!(skipped.contains(member), "{member:?} in {skipped:?}");
        }
        // Elsewhere than on Windows, the first 256 are skipped as well.
        let kept = PathBuf::from("many streams.txt:s000");
        assert_eq!(skipped.contains(&kept), cfg!(not(windows)), "{skipped:?}");
        assert_eq!(fs::read(all.join("many streams.txt")).unwrap(), b"many\n");
        assert_eq!(fs::read(all.join("hsm.bin")).unwrap(), b"stored data\n");
        // A file compressed by Windows (WOF) unpacks decompressed.
        assert!(
            fs::read(all.join("wof.dll"))
                .unwrap()
                .starts_with(b"wof.dll, compressed by Windows\n")
        );
        // Test reads every file of the volume and reports the same kinds of
        // entries as skipped (the streams left out too).
        let outcome = await_job(TestArchive::new(&image));
        let mut tested: Vec<PathBuf> = [
            "Cloud/online-only.txt",
            "Escape/drive",
            "Escape/rooted",
            "Escape/unc",
            "Escape/up",
            "dedup.bin",
            "device",
            "fifo",
            "nfs device",
            "socket",
            "wim.dll",
        ]
        .map(PathBuf::from)
        .into();
        tested.extend(omitted);
        tested.sort();
        assert_eq!(skipped_members(&outcome, &image), tested);
    }

    /// Files deduplicated by Windows Server (`ntfs-dedup.img`) unpack and
    /// test with their data from the chunk store; without their chunk store,
    /// Unpack and Test fail and name the file.
    #[test]
    fn ntfs_dedup_files_unpack_and_test() {
        use sha2::Digest as _;
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("dedup.img");
        let original = fixtures::vdisk("ntfs-dedup.img");
        fs::write(&image, &original).unwrap();
        let target = root.path().join("out");
        let outcome = await_job(Unpack::new(&image, &target));
        assert_eq!(skipped_members(&outcome, &image), Vec::<PathBuf>::new());
        let digests =
            include_str!("../../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-dedup.sha256");
        for line in digests.lines() {
            let (digest, path) = line.split_once("  ").unwrap();
            let data = fs::read(target.join(path)).unwrap();
            let hex: String =
                sha2::Sha256::digest(&data)
                    .iter()
                    .fold(String::new(), |mut hex, byte| {
                        use std::fmt::Write as _;
                        let _ = write!(hex, "{byte:02x}");
                        hex
                    });
            assert_eq!(hex, digest, "{path}");
        }
        let outcome = await_job(TestArchive::new(&image));
        assert_eq!(skipped_members(&outcome, &image), Vec::<PathBuf>::new());
        // The chunk store renamed away.
        let mut damaged = original;
        let name: Vec<u8> = "{12345678-"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        for at in 0..damaged.len() - name.len() {
            if damaged[at..at + name.len()] == name[..] {
                damaged[at + 2] = b'X';
            }
        }
        fs::write(&image, damaged).unwrap();
        for outcome in [
            await_job(Unpack::new(&image, root.path().join("damaged"))),
            await_job(TestArchive::new(&image)),
        ] {
            let Outcome::Failed(message) = outcome else {
                panic!("expected a failure, got {outcome:?}");
            };
            assert!(
                message.contains("the chunk store of a deduplicated NTFS file is missing"),
                "{message}"
            );
            let named = digests
                .lines()
                .filter_map(|line| line.split_once("  "))
                .any(|(_, path)| {
                    let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
                    message.contains(&format!(": {path}: "))
                });
            assert!(named, "{message}");
        }
    }

    /// Files compressed by Windows (WOF: XPRESS4K, XPRESS8K, XPRESS16K and
    /// LZX, `ntfs-wof.img`) unpack and test with their data; their
    /// compressed stream is no stream of theirs.
    #[test]
    fn ntfs_wof_files_unpack_and_test() {
        use sha2::Digest as _;
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("wof.img");
        fs::write(&image, fixtures::vdisk("ntfs-wof.img")).unwrap();
        let target = root.path().join("out");
        let outcome = await_job(Unpack::new(&image, &target));
        // Named streams are skipped elsewhere than on Windows.
        let expected: Vec<PathBuf> = if cfg!(windows) {
            Vec::new()
        } else {
            vec![PathBuf::from("XPRESS4K/streams.txt:Zone.Identifier")]
        };
        assert_eq!(skipped_members(&outcome, &image), expected);
        let digests =
            include_str!("../../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-wof.sha256");
        for line in digests.lines() {
            let (digest, path) = line.split_once("  ").unwrap();
            let data = fs::read(target.join(path)).unwrap();
            let hex: String =
                sha2::Sha256::digest(&data)
                    .iter()
                    .fold(String::new(), |mut hex, byte| {
                        use std::fmt::Write as _;
                        let _ = write!(hex, "{byte:02x}");
                        hex
                    });
            assert_eq!(hex, digest, "{path}");
        }
        assert!(
            fs::read(target.join("LZX/text.txt"))
                .unwrap()
                .starts_with(b"wof 00000 the quick brown fox")
        );
        #[cfg(windows)]
        assert!(
            fs::read(target.join("XPRESS4K/streams.txt:Zone.Identifier"))
                .unwrap()
                .starts_with(b"[ZoneTransfer]")
        );
        // Test reads the streams too: nothing is skipped.
        let outcome = await_job(TestArchive::new(&image));
        assert_eq!(skipped_members(&outcome, &image), Vec::<PathBuf>::new());
        // Files whose compressed streams are renamed away are damaged:
        // Unpack and Test fail and name the first one they meet.
        let mut damaged = fixtures::vdisk("ntfs-wof.img");
        let name: Vec<u8> = "WofCompressedData"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut renamed = 0;
        for at in 0..damaged.len() - name.len() {
            if damaged[at..at + name.len()] == name[..] {
                damaged[at] = b'X';
                renamed += 1;
            }
        }
        assert!(renamed > 0);
        fs::write(&image, damaged).unwrap();
        for outcome in [
            await_job(Unpack::new(&image, root.path().join("damaged"))),
            await_job(TestArchive::new(&image)),
        ] {
            let Outcome::Failed(message) = outcome else {
                panic!("expected a failure, got {outcome:?}");
            };
            assert!(
                message
                    .contains("compressed data of an NTFS file compressed by Windows is missing"),
                "{message}"
            );
            let named =
                include_str!("../../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-wof.sha256")
                    .lines()
                    .filter_map(|line| line.split_once("  "))
                    .any(|(_, path)| {
                        let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
                        message.contains(&format!(": {path}: "))
                    });
            assert!(named, "{message}");
        }
    }

    /// The paths of the skipped members and of the links left out of an outcome
    /// inside the image `image`.
    fn skipped_members(outcome: &Outcome, image: &Path) -> Vec<PathBuf> {
        if matches!(outcome, Outcome::Ok) {
            return Vec::new();
        }
        let Outcome::Partial {
            errors,
            skipped,
            links,
        } = outcome
        else {
            panic!("expected skipped members, got {outcome:?}");
        };
        assert!(errors.is_empty(), "{errors:?}");
        let mut members: Vec<PathBuf> = skipped
            .iter()
            .chain(links.listed().iter().map(|link| &link.location))
            .map(|location| match location {
                Location::Archive { container, inner } => {
                    assert_eq!(**container, Location::local(image));
                    inner.0.clone()
                }
                other => panic!("not a member: {other}"),
            })
            .collect();
        members.sort();
        members
    }

    /// Regression: a link whose target leaves the target folder is skipped
    /// (and reported), not created; the rest of the volume is unpacked.
    #[test]
    fn ext_links_out_of_the_target_folder_are_skipped() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("escape.img");
        fs::write(&image, fixtures::vdisk("ext-escape.img")).unwrap();
        let target = root.path().join("out");
        let volume = PathBuf::from("Partition 1 – ext2 – 1 MiB");
        let outcome = await_job(Unpack::new(&image, &target));
        assert_eq!(skipped_members(&outcome, &image), [volume.join("escape")]);
        assert_eq!(
            super::super::left_out_tests::links_of(&outcome, &image).len(),
            1
        );
        assert_eq!(
            fs::read(target.join(&volume).join("ok.txt")).unwrap(),
            b"ok\n"
        );
        assert!(fs::symlink_metadata(target.join(&volume).join("escape")).is_err());
        assert!(fs::symlink_metadata(root.path().join("outside")).is_err());
        // Testing reports the same link as skipped, not as an error.
        let outcome = await_job(TestArchive::new(&image));
        assert_eq!(skipped_members(&outcome, &image), [volume.join("escape")]);
        // Selected alone, the link is skipped too.
        let outcome = await_job(
            Unpack::new(&image, root.path().join("one")).selected(vec![volume.join("escape")]),
        );
        assert_eq!(skipped_members(&outcome, &image), [volume.join("escape")]);
    }

    /// Regression (D4): the devices, FIFO and socket of an ext volume are
    /// never created, Unpack and Test report them as skipped, and the
    /// access and modification times of files and folders are restored.
    #[test]
    fn special_files_are_skipped_and_times_restored() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("special.qcow2");
        fs::write(&image, fixtures::vdisk("ext-special.qcow2")).unwrap();
        let target = root.path().join("out");
        let specials = ["disk", "null", "pipe", "socket"].map(PathBuf::from);
        let outcome = await_job(Unpack::new(&image, &target));
        assert_eq!(skipped_members(&outcome, &image), specials);
        for special in &specials {
            assert!(
                fs::symlink_metadata(target.join(special)).is_err(),
                "{special:?} was created"
            );
        }
        let accessed = UNIX_EPOCH + Duration::from_secs(1_704_251_046);
        // Before anything is read (reading may change the access time).
        for (path, modified) in [
            (
                "readme.txt",
                UNIX_EPOCH + Duration::new(1_704_164_646, 123_456_789),
            ),
            (
                "folder/inner.txt",
                UNIX_EPOCH + Duration::from_secs(1_704_164_646),
            ),
            ("folder", UNIX_EPOCH + Duration::from_secs(1_704_164_646)),
        ] {
            let metadata = fs::symlink_metadata(target.join(path)).unwrap();
            assert_eq!(metadata.modified().unwrap(), modified, "{path}");
            assert_eq!(metadata.accessed().unwrap(), accessed, "{path}");
        }
        assert_eq!(
            fs::read(target.join("readme.txt")).unwrap(),
            b"hello from mkfs.ext4\n"
        );
        // Selected alone, a special file is skipped too.
        let some = root.path().join("some");
        let outcome = await_job(Unpack::new(&image, &some).selected(vec![PathBuf::from("pipe")]));
        assert_eq!(skipped_members(&outcome, &image), [PathBuf::from("pipe")]);
        assert!(fs::symlink_metadata(some.join("pipe")).is_err());
        // Test passes over them and reports the same entries as skipped.
        let outcome = await_job(TestArchive::new(&image));
        assert_eq!(skipped_members(&outcome, &image), specials);
    }

    /// B3: Unpack of a Btrfs volume restores modification and access times
    /// and the `user.*` extended attributes of files (never their POSIX
    /// ACLs), and reports the FIFO as skipped.
    #[test]
    fn btrfs_volumes_unpack_with_times_and_user_xattrs() {
        use crate::Vfs as _;
        if super::symlinks_missing("btrfs_volumes_unpack_with_times_and_user_xattrs") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("btrfs.img");
        fs::write(&image, fixtures::vdisk("btrfs-bare.img")).unwrap();
        // The access times as listed (mkfs.btrfs keeps those of the source).
        let vfs = crate::vfs::ArchiveVfs::default();
        let mut listed = Vec::new();
        vfs.read_dir(
            &Location::Archive {
                container: Box::new(Location::local(&image)),
                inner: crate::location::ArchivePath(PathBuf::new()),
            },
            &crate::CancelToken::default(),
            &mut |chunk| listed.extend(chunk),
        )
        .unwrap();
        let accessed = |name: &str| {
            listed
                .iter()
                .find(|entry| entry.name == name)
                .and_then(|entry| entry.property(crate::property::keys::ACCESSED))
                .and_then(|value| value.as_time())
                .unwrap()
        };
        let target = root.path().join("out");
        let outcome = await_job(Unpack::new(&image, &target));
        assert_eq!(skipped_members(&outcome, &image), [PathBuf::from("pipe")]);
        assert!(fs::symlink_metadata(target.join("pipe")).is_err());
        let stamp = UNIX_EPOCH + Duration::from_secs(1_704_164_646);
        for name in ["readme.txt", "script.sh", "private.txt"] {
            let metadata = fs::symlink_metadata(target.join(name)).unwrap();
            assert_eq!(metadata.modified().unwrap(), stamp, "{name}");
            assert_eq!(metadata.accessed().unwrap(), accessed(name), "{name}");
        }
        assert_eq!(
            fs::read(target.join("readme.txt")).unwrap(),
            b"hello from mkfs.btrfs\n"
        );
        #[cfg(target_os = "linux")]
        {
            let get = |name: &str, attribute: &str| -> Option<Vec<u8>> {
                let mut value = vec![0_u8; 4096];
                match rustix::fs::getxattr(target.join(name), attribute, &mut value) {
                    Ok(len) => Some(value[..len].to_vec()),
                    Err(rustix::io::Errno::NODATA) => None,
                    Err(error) => panic!("{name} {attribute}: {error}"),
                }
            };
            let mut probe = vec![0_u8; 64];
            if let Err(rustix::io::Errno::NOTSUP) =
                rustix::fs::getxattr(target.join("readme.txt"), "user.comment", &mut probe)
            {
                // A temporary folder without user xattrs: nothing to check.
                return;
            }
            assert_eq!(
                get("readme.txt", "user.comment").as_deref(),
                Some(b"hello from setfattr".as_slice())
            );
            assert_eq!(get("readme.txt", "system.posix_acl_access"), None);
            assert_eq!(
                get("script.sh", "user.binary").as_deref(),
                Some([0x00, 0xFF, 0x01].as_slice())
            );
            assert_eq!(get("script.sh", "user.big"), Some(vec![b'x'; 3000]));
            assert_eq!(get("private.txt", "user.comment"), None);
        }
    }

    /// Regression (D4): Unpack sets only `user.*` extended attributes, never
    /// `security.*`, `system.*` or `trusted.*` ones from an image.
    #[test]
    fn only_user_xattrs_are_set() {
        assert!(super::super::user_xattr("user.comment"));
        for name in [
            "user.",
            "security.selinux",
            "system.posix_acl_access",
            "trusted.overlay.opaque",
            "comment",
            "User.comment",
        ] {
            assert!(!super::super::user_xattr(name), "{name}");
        }
        #[cfg(target_os = "linux")]
        {
            use crate::vfs::archive::vdisk::Xattr;
            let file = tempfile::NamedTempFile::new().unwrap();
            let xattrs = [
                ("user.lcmd.comment", b"kept".to_vec()),
                ("security.lcmd", b"never".to_vec()),
                ("trusted.lcmd", b"never".to_vec()),
                ("system.posix_acl_access", vec![2, 0, 0, 0]),
            ]
            .map(|(name, value)| Xattr {
                name: name.into(),
                value,
            });
            super::super::set_user_xattrs(file.as_file(), &xattrs);
            let mut value = vec![0_u8; 64];
            match rustix::fs::fgetxattr(file.as_file(), "user.lcmd.comment", &mut value) {
                Ok(len) => assert_eq!(&value[..len], b"kept"),
                // A temporary folder without user xattrs: nothing to check.
                Err(rustix::io::Errno::NOTSUP) => return,
                Err(error) => panic!("{error}"),
            }
            let mut names = vec![0_u8; 1024];
            let len = rustix::fs::flistxattr(file.as_file(), &mut names).unwrap();
            let names: Vec<&[u8]> = names[..len]
                .split(|&byte| byte == 0)
                .filter(|name| !name.is_empty())
                .collect();
            assert!(
                names.iter().all(|name| name.starts_with(b"user.")),
                "{names:?}"
            );
        }
    }

    /// Named streams that are not written (everywhere but Windows) are
    /// reported as `file:stream` members.
    #[test]
    fn skipped_streams_are_named_after_their_file() {
        let image = Path::new("/images/windows.img");
        assert_eq!(
            stream_location(image, Path::new("Docs/report.pdf"), "Zone.Identifier"),
            skipped_location(image, Path::new("Docs/report.pdf:Zone.Identifier"))
        );
    }

    /// Regression (B3): the extended attributes a driver left out are
    /// reported as `file:name` members when Unpack would have set them
    /// (`user.*` ones, on Linux), never the others.
    #[test]
    fn omitted_user_xattrs_are_reported_as_skipped() {
        let image = Path::new("/images/linux.img");
        let mut extended = Extended::default();
        for name in ["user.big", "security.selinux", "system.posix_acl_access"] {
            extended.omit_xattr(name);
        }
        let mut skipped = Vec::new();
        report_omitted_xattrs(image, Path::new("a/b.txt"), &extended, &mut skipped);
        let expected: Vec<Location> = if cfg!(target_os = "linux") {
            vec![skipped_location(image, Path::new("a/b.txt:user.big"))]
        } else {
            Vec::new()
        };
        assert_eq!(skipped, expected);
    }

    /// A volume laid out like a system root: names with `\` and `:` are
    /// extracted where the platform can hold them, the absolute link and the
    /// link out of the volume are skipped and reported, everything else is
    /// unpacked; Test passes with the same entries reported as skipped.
    #[test]
    fn system_roots_unpack_with_unsafe_links_skipped() {
        const SWAP: &str = "etc/systemd/system/dev-disk-by\\x2duuid-1234.swap";
        const WANTS: &str = "etc/systemd/system/sys-subsystem-net-devices-wg\\x2d0.device.wants";
        if super::symlinks_missing("system_roots_unpack_with_unsafe_links_skipped") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("root.qcow2");
        fs::write(&image, fixtures::vdisk("ext-root.qcow2")).unwrap();
        let target = root.path().join("out");
        let mut expected = vec![
            PathBuf::from("etc/localtime"),
            PathBuf::from("home/user/escape"),
        ];
        if cfg!(windows) {
            // Windows names cannot hold `\` or `:`.
            expected
                .extend(["a:b.txt", SWAP, WANTS, &format!("{WANTS}/a.service")].map(PathBuf::from));
            expected.sort();
        }
        let outcome = await_job(Unpack::new(&image, &target));
        assert_eq!(skipped_members(&outcome, &image), expected);
        assert_eq!(fs::read(target.join("etc/hostname")).unwrap(), b"lcmd\n");
        assert!(target.join("usr/share/zoneinfo/UTC").is_file());
        assert!(fs::symlink_metadata(target.join("etc/localtime")).is_err());
        assert!(fs::symlink_metadata(target.join("home/user/escape")).is_err());
        #[cfg(unix)]
        {
            assert_eq!(fs::read(target.join("a:b.txt")).unwrap(), b"colon\n");
            assert!(
                fs::read_to_string(target.join(SWAP))
                    .unwrap()
                    .starts_with("[Swap]")
            );
            assert!(target.join(WANTS).join("a.service").is_file());
            assert_eq!(
                fs::read_link(target.join("home/user/hostname")).unwrap(),
                Path::new("../../etc/hostname")
            );
            assert_eq!(
                fs::read(target.join("home/user/hostname")).unwrap(),
                b"lcmd\n"
            );
            // A member with a backslash in its name is selected as one name.
            let one = root.path().join("one");
            assert_eq!(
                await_job(Unpack::new(&image, &one).selected(vec![PathBuf::from(SWAP)])),
                Outcome::Ok
            );
            assert!(one.join(SWAP).is_file());
            assert!(!one.join("etc/hostname").exists());
            // Copying such names out to a local folder works here too.
            let inside = |inner: &str| Location::Archive {
                container: Box::new(Location::local(&image)),
                inner: ArchivePath(inner.into()),
            };
            let copied = root.path().join("copied");
            fs::create_dir_all(&copied).unwrap();
            assert_eq!(
                await_job(crate::Copy::new(
                    vec![inside("a:b.txt"), inside(WANTS), inside(SWAP)],
                    Location::local(&copied)
                )),
                Outcome::Ok
            );
            assert_eq!(fs::read(copied.join("a:b.txt")).unwrap(), b"colon\n");
            assert!(copied.join("dev-disk-by\\x2duuid-1234.swap").is_file());
            assert!(
                copied
                    .join("sys-subsystem-net-devices-wg\\x2d0.device.wants/a.service")
                    .is_file()
            );
        }
        // Only the skipped entries of the selection are reported.
        let outcome = await_job(
            Unpack::new(&image, root.path().join("etc-only")).selected(vec![PathBuf::from("etc")]),
        );
        let mut expected_etc: Vec<PathBuf> = expected
            .iter()
            .filter(|member| member.starts_with("etc"))
            .cloned()
            .collect();
        expected_etc.sort();
        assert_eq!(skipped_members(&outcome, &image), expected_etc);
        let outcome = await_job(TestArchive::new(&image));
        assert_eq!(skipped_members(&outcome, &image), expected);
    }

    /// Only an error about the name of the entry being created (as a FAT
    /// mount gives for `a:b`) skips it; other errors still fail the unpack.
    #[test]
    fn only_refused_names_are_skipped() {
        let root = tempfile::tempdir().unwrap();
        let member = Path::new("a:b.txt");
        let error = VfsError::Io {
            location: root.path().join(member).display().to_string(),
            source: std::io::Error::from(std::io::ErrorKind::InvalidInput),
        };
        assert!(name_refused(&error, root.path(), member));
        assert!(!name_refused(&error, root.path(), Path::new("other")));
        let other = VfsError::Io {
            location: root.path().join(member).display().to_string(),
            source: std::io::Error::from(std::io::ErrorKind::InvalidData),
        };
        assert!(!name_refused(&other, root.path(), member));
    }

    #[test]
    fn volume_members_keep_backslashes_and_colons_as_name_characters() {
        let unix = cfg!(not(windows));
        assert_eq!(
            volume_member("dir/a\\b").is_some_and(|path| path.components().count() == 2),
            unix
        );
        assert_eq!(volume_member("c:d").is_some(), unix);
        for name in ["", "/abs", "a/../b", "..", "a\0b"] {
            assert!(volume_member(name).is_none(), "{name:?}");
        }
        assert_eq!(volume_member("./a//b/."), Some(PathBuf::from("a/b")));
        assert!(selected_member(Path::new("x"), Path::new("/abs")).is_err());
        assert!(selected_member(Path::new("x"), Path::new("a/../b")).is_err());
        assert!(selected_member(Path::new("x"), Path::new("")).is_err());
        #[cfg(unix)]
        assert_eq!(
            selected_member(Path::new("x"), Path::new("a\\b")).unwrap(),
            PathBuf::from("a\\b")
        );
    }

    /// A bare exFAT volume (an SD card dump) unpacks and tests through the
    /// disk image path; a broken chain fails both.
    #[test]
    fn bare_exfat_volumes_unpack_and_test() {
        use crate::vfs::archive::exfat::test_builder::{self as exfat, ExFatBuilder};
        let sample = || {
            ExFatBuilder::new()
                .label("Card")
                .file("DCIM/IMG_0001.JPG", &data())
                .fragmented("DCIM/IMG_0001.JPG")
                .file("Contiguous.bin", &data())
                .no_fat_chain("Contiguous.bin")
                .file("Partial.bin", &data())
                .valid_length("Partial.bin", 100)
                .file("locked.txt", b"locked")
                .attributes("locked.txt", exfat::ATTR_READ_ONLY)
                .dir("Empty")
        };
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("card.img");
        fs::write(&image, sample().build().bytes).unwrap();
        let target = root.path().join("out");
        assert_eq!(await_job(Unpack::new(&image, &target)), Outcome::Ok);
        assert_eq!(fs::read(target.join("DCIM/IMG_0001.JPG")).unwrap(), data());
        assert_eq!(fs::read(target.join("Contiguous.bin")).unwrap(), data());
        let mut partial = data();
        partial[100..].fill(0);
        assert_eq!(fs::read(target.join("Partial.bin")).unwrap(), partial);
        assert!(target.join("Empty").is_dir());
        assert_eq!(
            fs::metadata(target.join("locked.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            UNIX_EPOCH + Duration::from_secs(exfat::DEFAULT_MTIME as u64)
        );
        #[cfg(unix)]
        {
            let umask = super::super::process_umask();
            assert_eq!(mode_of(&target.join("locked.txt")), 0o444 & !umask);
        }
        assert_eq!(await_job(TestArchive::new(&image)), Outcome::Ok);
        let mut built = sample().build();
        let chain = built.chains["DCIM/IMG_0001.JPG"].clone();
        built.set_fat(chain[1], chain[0]);
        let broken = root.path().join("broken.img");
        fs::write(&broken, &built.bytes).unwrap();
        assert!(failure(await_job(TestArchive::new(&broken))).contains("loop"));
        assert!(
            failure(await_job(Unpack::new(&broken, root.path().join("broken")))).contains("loop")
        );
    }
}

#[cfg(test)]
mod unlock_tests;

#[cfg(test)]
mod efs_tests;
