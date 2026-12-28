//! Virtual hard disk images (VHD, VDI, raw disks with a partition table, and
//! every other [`super::vdisk::Container`]), read by the reader in
//! [`super::vdisk`] with its file-system drivers ([`FsDriver`]), and changed
//! in place where the container and the file system allow it
//! ([`DiskImageWriter`]).
use std::any::Any;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use crate::VfsError;
use crate::archive::names::NameMatch;
use crate::i18n::{Fill, gettext};
use crate::location::{ArchivePath, Location};
use crate::n_;
use crate::property::PropertyDescriptor;
use crate::vfs::FreeSpace;
use crate::vfs::info::{FsKind, FsTraits};
use crate::vfs::{CancelToken, ReadSeek};

use super::fat::Region;
use super::vdisk::crypt::{EncryptedVolume, LockedImage, UnlockError, key_id};
use super::vdisk::{
    self, ContainerKind, Disk, DiskError, DiskImage, DiskWriter, FileRef, FileSystem, FsDriver,
    Group, ImageFacts, InternalSnapshot, Layer, SNAPSHOT_WRITE_MESSAGE, ScanLimits, SharedDisk,
    Siblings, Volume, VolumeDiagnosis, VolumeEntry, VolumeEntryKind, VolumeFs, VolumeWriter,
    WriteSupport, image_facts,
};
use super::writable::{ArchiveWriter, FileWrite, WriteFailure, WriterContext, slash_path};
use super::{
    ArchiveFormat, ArchiveInput, IndexBuilder, LinkRoot, Member, OpenContext, Owner,
    PartitionMember, Probe, Suffixes, keys, property_descriptors, volume_name_representable,
};

/// Why the partition list of a disk image (its root) cannot be changed.
pub const PARTITIONS_WRITE_MESSAGE: &str =
    // Translators: shown for the list of partitions of a disk image.
    n_!(
        "Partitions cannot be created, renamed or deleted here; open a partition to change the files in it"
    );
/// Why the files of a partition whose file system lcmd cannot write are
/// read-only.
pub const FILE_SYSTEM_WRITE_MESSAGE: &str =
    // Translators: the file system of a partition of a disk image (ext4,
    // exFAT, Btrfs…).
    n_!("This file system cannot be changed yet");
/// Why the list of logical volumes of a volume group is read-only.
pub const GROUP_WRITE_MESSAGE: &str =
    // Translators: shown for the folder of an LVM physical volume, which
    // lists the logical volumes of its volume group.
    n_!(
        "Logical volumes cannot be created, renamed or deleted here; open a logical volume to see the files in it"
    );
/// Why the files of a logical volume that cannot be written through its map
/// are read-only (a segment type other than linear or striped, encryption
/// below or above it; the writer names the reason:
/// [`vdisk::volume_manager::write_refusal`]).
pub const LOGICAL_WRITE_MESSAGE: &str =
    // Translators: shown for the files of an LVM logical volume in a disk
    // image.
    n_!("Files on this logical volume cannot be changed yet");

/// Virtual hard disk images of one container kind: `archive/vhd` (fixed and
/// dynamic VHD), `archive/vdi` (normal and fixed VDI), `archive/disk` (a raw
/// disk with an MBR or GPT) or another registered container, recognised by
/// content whatever the name ([`super::vdisk::probe`]).
///
/// The files of a partition (or of a disk without a partition table) can be
/// changed when the container's disk can be written ([`WriteSupport`]: raw
/// disks, VHD, VDI, VHDX, sparse VMDK and QCOW2 images) and its file
/// system's driver writes ([`FsDriver::writable`]: FAT); otherwise they are
/// read-only with the reason ([`ArchiveFormat::write_refusal_at`]). The
/// partition list itself is read-only, and so is the list of logical volumes
/// of a volume group. The files of a linear or striped logical volume are
/// written through its map ([`vdisk::volume_manager::MappedDevice`]).
///
/// A disk with a partition table lists one folder per partition
/// ("Partition 1 – FAT32 – 512 MiB", or the GPT name), with the
/// `archive.partition_*` and `archive.file_system` properties. Opening the
/// disk reads only the partition table and the first bytes of each partition;
/// a partition whose file system a driver browses is a deferred folder
/// ([`IndexBuilder::add_deferred`]): its file system is opened and scanned
/// when it (or something inside it) is first listed or looked up, and kept
/// with the archive index. Other partitions, and damaged file systems, fail to
/// list with the reason. A disk without a partition table shows its file
/// system at the root (scanned when the disk is opened).
///
/// Members are stored, not compressed: the size limits are those of
/// [`IndexBuilder::add_stored`], per partition. [`Member::offset`] and
/// [`Member::aux`] hold the driver's [`FileRef`]; the partition is the
/// deferred folder the member is in.
///
/// The internal snapshots of an image (QCOW2) are listed in a folder
/// `Snapshots` at the root, one deferred folder per snapshot holding its
/// partitions (all scanned when it is entered), read-only
/// ([`SNAPSHOT_WRITE_MESSAGE`]); see [`add_snapshots`].
///
/// A differencing image's parent chain is resolved when it is opened
/// ([`vdisk::parent::resolve`]; locked parents ask for the password as the
/// image does), and the chain is listed with the image's facts. Only the top
/// image of a chain is written: before the first change, an image that
/// another one names as its parent is refused ([`vdisk::parent::child_of`]).
#[derive(Clone, Copy)]
pub struct DiskFormat {
    container: ContainerKind,
    drivers: &'static [&'static dyn FsDriver],
    /// The containers parent images are probed as.
    parents: &'static [ContainerKind],
}

impl std::fmt::Debug for DiskFormat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DiskFormat")
            .field("container", &self.container)
            .field("drivers", &self.drivers.len())
            .field("parents", &self.parents)
            .finish()
    }
}

impl DiskFormat {
    /// The `container` images, with the file systems of [`vdisk::FILE_SYSTEMS`].
    pub fn new(container: ContainerKind) -> Self {
        Self::with_file_systems(container, vdisk::FILE_SYSTEMS)
    }

    /// The `container` images, browsing the file systems of `drivers`.
    pub fn with_file_systems(
        container: ContainerKind,
        drivers: &'static [&'static dyn FsDriver],
    ) -> Self {
        Self {
            container,
            drivers,
            parents: vdisk::CONTAINERS,
        }
    }

    /// These images, probing parent images (and the children of an image
    /// about to be written) as `parents`.
    #[cfg(test)]
    pub(crate) fn with_parents(mut self, parents: &'static [ContainerKind]) -> Self {
        self.parents = parents;
        self
    }
}

/// A volume of an opened disk, as indexing it needs it.
#[derive(Clone)]
struct VolumeState {
    /// Its folder in the archive (a logical volume's below its group's).
    folder: String,
    region: Region,
    driver: Option<&'static dyn FsDriver>,
    /// The volume as the disk was opened (its layers, for a logical volume),
    /// also for the diagnosis of a failure.
    volume: Volume,
    /// The encryption of a volume that is unlocked when entered.
    encryption: Option<&'static dyn EncryptedVolume>,
    /// The file systems found once it was unlocked, by folder relative to
    /// the volume's (empty: the volume itself; the logical volumes of a
    /// group inside it).
    unlocked: Unlocked,
}

/// A file system found in an unlocked encrypted volume.
#[derive(Clone, Copy)]
struct UnlockedFs {
    driver: &'static dyn FsDriver,
    /// Why its files cannot be changed (a message id), or `None`.
    refusal: Option<&'static str>,
}

impl UnlockedFs {
    /// The file system `driver` on `layers` (those of its logical volume
    /// `logical`, if it is one) inside an unlocked encrypted volume.
    fn new(
        driver: &'static dyn FsDriver,
        layers: &[Layer],
        logical: Option<&vdisk::LogicalFacts>,
    ) -> Self {
        // A volume that unlocks for reading only (a suspended `BitLocker`
        // volume, or one whose conversion is not complete) says why.
        let encrypted = layers.iter().find_map(|layer| match layer {
            Layer::Decrypted(_, decryption) => decryption.cipher.write_refusal(),
            _ => None,
        });
        let refusal = if let Some(reason) = encrypted {
            Some(reason)
        } else if let Some(facts) = logical
            && vdisk::volume_manager::write_refusal(layers, facts).is_some()
        {
            Some(LOGICAL_WRITE_MESSAGE)
        } else if driver.writable() {
            None
        } else {
            Some(driver.read_only_message())
        };
        Self { driver, refusal }
    }
}

/// The file systems of an unlocked volume, by folder.
type Unlocked = Arc<Mutex<Vec<(PathBuf, UnlockedFs)>>>;

/// Why the files of an encrypted volume whose format cannot be written are
/// read-only (every format of [`vdisk::crypt::ENCRYPTIONS`] writes now).
pub const ENCRYPTED_WRITE_MESSAGE: &str =
    // Translators: shown for the files of an encrypted volume (such as
    // BitLocker) in a disk image.
    n_!("Files in this encrypted volume cannot be changed yet");
/// Why the files of an encrypted volume that is still locked are read-only
/// (shown before its password was given).
pub const LOCKED_WRITE_MESSAGE: &str =
    // Translators: shown for an encrypted volume (LUKS, BitLocker) of a disk image
    // before its password was given.
    n_!("Unlock this encrypted volume to change its files");

impl VolumeState {
    fn new(folder: String, volume: &Volume) -> Self {
        Self {
            folder,
            region: volume.region,
            driver: volume.driver(),
            volume: volume.clone(),
            encryption: volume.encryption(),
            unlocked: Arc::default(),
        }
    }

    /// Whether entering it lists something.
    fn browsable(&self) -> bool {
        self.driver.is_some() || self.encryption.is_some()
    }
}

/// A scanned file system: what reading its members needs.
#[derive(Clone)]
struct Scanned {
    /// Where the file system lies: its layers over the disk (the decrypted
    /// payload of an encrypted volume: the key is zeroized when the index is
    /// dropped).
    layers: Vec<Layer>,
    driver: &'static dyn FsDriver,
    fs: Arc<dyn VolumeFs>,
    /// The disk of the internal snapshot the file system is in (`None`: the
    /// current state, [`DiskState::disk`]).
    snapshot: Option<Disk>,
}

/// The key of the deferred folder of the snapshots of an image whose
/// snapshot table cannot be read (listing it fails with the reason).
const SNAPSHOT_TABLE_KEY: u64 = u64::MAX;
/// The keys of the deferred folders of encrypted folders inside file systems
/// (fscrypt): this plus the folder's [`FileRef::offset`] (its inode number,
/// 32 bits). The folder's file system is the one holding its path.
const FOLDER_KEYS: u64 = 1 << 48;
/// The keys of the deferred folders of internal snapshots: this plus the
/// snapshot's number (volume keys are volume numbers, far below).
const SNAPSHOT_KEYS: u64 = 1 << 32;

/// The internal snapshots of a disk image, as folders: a folder `Snapshots`
/// at the root with one read-only folder per snapshot, each deferred and
/// holding that snapshot's partitions (scanned when it is entered).
#[derive(Default)]
struct SnapshotFolders {
    /// The folder holding the snapshots (`Snapshots`, or `Snapshots (2)` …
    /// when the file system at the root has an entry of that name), if the
    /// image has snapshots.
    folder: Option<String>,
    /// Each snapshot's folder and the snapshot, by number.
    list: Vec<(String, InternalSnapshot)>,
    /// Why the snapshot table cannot be read: listing the folder fails so.
    failure: Option<(String, VolumeDiagnosis)>,
    /// The drivers of the file systems of the snapshots entered so far, by
    /// folder.
    drivers: Mutex<Vec<(PathBuf, &'static dyn FsDriver)>>,
}

impl SnapshotFolders {
    /// Whether `inner` is the snapshots' folder or inside it.
    fn holds(&self, inner: &Path) -> bool {
        self.folder
            .as_ref()
            .is_some_and(|folder| inner.starts_with(folder))
    }
}

/// The scanned file systems of a folder (a volume, or the logical volumes of
/// a group inside an encrypted volume), by folder in the archive.
#[derive(Clone, Default)]
struct Scans(Vec<(PathBuf, Scanned)>);

impl Scans {
    /// The file system holding `inner`: the one with the longest folder that
    /// contains it.
    fn find(&self, inner: &Path) -> Option<&Scanned> {
        self.0
            .iter()
            .filter(|(folder, _)| inner.starts_with(folder))
            .max_by_key(|(folder, _)| folder.as_os_str().len())
            .map(|(_, scanned)| scanned)
    }
}

/// The bytes of a file system on `layers` of `disk`, and their size.
fn volume_bytes<'a, R: Read + Seek + Send + 'a>(
    disk: R,
    layers: &[Layer],
) -> (Box<dyn ReadSeek + Send + 'a>, u64) {
    vdisk::layered_send(disk, layers)
}

/// The layers of the bytes of the file system of `volume`.
fn volume_layers(volume: &Volume) -> Vec<Layer> {
    volume.fs_layers()
}

/// What indexing a partition and reading a member need: the disk layout, the
/// volumes by number, and the file system of a disk without a partition table.
#[derive(Clone)]
struct DiskState {
    disk: Disk,
    volumes: Vec<VolumeState>,
    root: Option<Scans>,
    /// What the container says about the image, for diagnoses.
    image: ImageFacts,
    /// The image file, when it is a local file.
    path: Option<PathBuf>,
    /// The containers that images naming this one as their parent are
    /// probed as.
    parents: &'static [ContainerKind],
    /// The image that names this one as its parent, once looked for.
    child: Arc<Mutex<ChildCheck>>,
    /// Its internal snapshots, as folders.
    snapshots: Arc<SnapshotFolders>,
}

/// The error of an image that cannot be opened, with its diagnosis.
fn disk_error(builder: &IndexBuilder<'_>, error: DiskError, image: ImageFacts) -> VfsError {
    match error {
        DiskError::Cancelled => VfsError::Cancelled,
        DiskError::Io(error) => builder.read_error(error),
        error => {
            let diagnosis = vdisk::diagnose_image(image, &error);
            builder.diagnosed(&diagnosis.message.clone(), diagnosis)
        }
    }
}

/// Why a file system cannot be listed (translated).
fn damaged(reason: &str) -> String {
    // Translators: {reason} says what is wrong, in English.
    gettext("the file system of this partition is damaged: {reason}").fill(&[("reason", &reason)])
}

/// The files next to a local image.
fn siblings(location: &Location) -> Option<Siblings> {
    match location {
        Location::Local(path) => Siblings::of(path),
        _ => None,
    }
}

/// Why a file system cannot be read: the reason (translated) and the details.
struct Failure {
    reason: String,
    diagnosis: VolumeDiagnosis,
}

impl Failure {
    fn error(self, builder: &IndexBuilder<'_>) -> VfsError {
        builder.diagnosed(&self.reason, self.diagnosis)
    }
}

/// The opened file system, its entries and its label, or why they cannot be
/// read.
type ScanResult = Result<(Arc<dyn VolumeFs>, Vec<VolumeEntry>, Option<String>), Failure>;

/// Opens and scans the file system of `state` of `disk` with `driver` (its
/// bytes are `layers` over the disk): the file system and its entries, or why
/// it cannot be read (a damaged file system, too many entries).
fn scan<R: Read + Seek + Send>(
    builder: &IndexBuilder<'_>,
    disk: &mut R,
    state: &VolumeState,
    image: &ImageFacts,
    layers: &[Layer],
    driver: &'static dyn FsDriver,
) -> Result<ScanResult, VfsError> {
    let max_entries = builder.config().max_entries;
    let limits = ScanLimits {
        max_entries,
        max_depth: super::fat::MAX_DEPTH,
    };
    let mut entries = Vec::new();
    let result = {
        let (mut volume, len) = volume_bytes(&mut *disk, layers);
        state
            .volume
            .open_fs_on(driver, &mut *volume, len)
            .map(|fs| {
                // Files encrypted with EFS read with the certificates of the
                // session.
                builder
                    .certificates()
                    .and_then(|certificates| fs.with_certificates(certificates))
                    .unwrap_or(fs)
            })
            .and_then(|fs| {
                let summary = fs.scan(&mut *volume, limits, builder.cancel(), &mut |entry| {
                    if entries.len() >= max_entries {
                        return Err(vdisk::invalid(crate::n_!("archive entry limit exceeded")));
                    }
                    builder.count_scanned();
                    entries.push(entry);
                    Ok(())
                })?;
                Ok((fs, summary.label))
            })
    };
    let error = match result {
        Ok((fs, label)) => return Ok(Ok((fs, entries, label))),
        Err(DiskError::Cancelled) => return Err(VfsError::Cancelled),
        Err(DiskError::Io(error)) => return Err(builder.read_error(error)),
        Err(error) => error,
    };
    let reason = match &error {
        DiskError::Invalid(reason) if !reason.starts_with("unsupported ") => {
            damaged(&gettext(reason))
        }
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => gettext(reason),
        DiskError::Refused(refusal) if refusal.category == vdisk::Category::Damaged => {
            damaged(&refusal.message)
        }
        DiskError::Refused(refusal) => refusal.message.clone(),
        DiskError::Io(_) | DiskError::Cancelled => String::new(),
    };
    let mut diagnosis = vdisk::diagnose(&mut *disk, &state.volume, Some(&error));
    diagnosis.image = Some(image.clone());
    Ok(Err(Failure { reason, diagnosis }))
}

/// The error of the volume `state` of `disk` that `error` refuses: with its
/// diagnosis, except for cancelling and read errors.
fn volume_error<R: Read + Seek + ?Sized>(
    builder: &IndexBuilder<'_>,
    disk: &mut R,
    state: &VolumeState,
    image: &ImageFacts,
    error: DiskError,
) -> VfsError {
    match error {
        DiskError::Cancelled => VfsError::Cancelled,
        DiskError::Io(error) => builder.read_error(error),
        error => {
            let mut diagnosis = vdisk::diagnose(disk, &state.volume, Some(&error));
            diagnosis.image = Some(image.clone());
            builder.diagnosed(&diagnosis.message.clone(), diagnosis)
        }
    }
}

/// The member of a volume entry, as the index keeps it (`owner` and
/// `link_target` interned by the caller).
fn volume_member(
    entry: &VolumeEntry,
    owner: Option<Arc<Owner>>,
    link_target: Option<Arc<str>>,
) -> Member {
    let common = Member {
        modified: entry.modified,
        created: entry.created,
        accessed: entry.accessed,
        changed: entry.changed,
        attributes: entry.attributes,
        mode: entry.mode,
        owner,
        ..Member::default()
    };
    match entry.kind {
        VolumeEntryKind::Dir => Member {
            is_dir: true,
            ..common
        },
        VolumeEntryKind::File => Member {
            size: entry.size,
            offset: entry.file.offset,
            aux: entry.file.aux,
            ..common
        },
        VolumeEntryKind::Symlink(_) => Member {
            link_target,
            ..common
        },
        VolumeEntryKind::Special(special) => Member {
            special: Some(special),
            ..common
        },
    }
}

/// Adds the entries of a file system to the index under `folder` (the root
/// for an empty one), whose links are resolved inside it. Also for
/// [`super::SquashFsFormat`].
pub(super) fn add_entries(
    builder: &mut IndexBuilder<'_>,
    folder: &str,
    entries: Vec<VolumeEntry>,
) -> Result<(), VfsError> {
    builder.link_root(Path::new(folder), LinkRoot::Volume);
    add_folder_entries(builder, folder, entries)
}

/// [`add_entries`] for a folder of a file system (an encrypted one): its links
/// are resolved in the volume that holds it.
fn add_folder_entries(
    builder: &mut IndexBuilder<'_>,
    folder: &str,
    entries: Vec<VolumeEntry>,
) -> Result<(), VfsError> {
    for entry in entries {
        // Windows paths cannot hold a `\` or `:` in a name, so entries named
        // so (and everything beneath them) are left out there; elsewhere
        // every name of the file system is listed.
        if !volume_name_representable(&entry.path) {
            continue;
        }
        let path = if folder.is_empty() {
            entry.path.clone()
        } else {
            format!("{folder}/{}", entry.path)
        };
        let owner = builder.owner(Owner {
            uid: entry.uid,
            gid: entry.gid,
            ..Owner::default()
        });
        let link_target = match &entry.kind {
            VolumeEntryKind::Symlink(target) => Some(builder.intern(target)),
            _ => None,
        };
        let mut member = volume_member(&entry, owner, link_target);
        member.reparse = entry.reparse.as_deref().map(|text| builder.intern(text));
        if entry.locked && entry.is_dir() {
            // An encrypted folder: listed when entered, with its password.
            member.encrypted = Some(true);
            let key = FOLDER_KEYS
                .checked_add(entry.file.offset)
                .filter(|_| u32::try_from(entry.file.offset).is_ok())
                .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                    "unknown encrypted folder"
                )))?;
            builder.add_deferred(path.as_bytes(), member, key)?;
            continue;
        }
        builder.add_volume_entry(path.as_bytes(), member)?;
    }
    Ok(())
}

/// Which volume holds `inner` (by its number in `state`) and the path inside
/// it: the volume with the longest folder that contains it (a logical volume
/// inside its group's folder), else the whole disk; `None` for the partition
/// list (the root of a disk with partitions) and paths outside every
/// partition.
fn volume_path(state: &DiskState, inner: &Path) -> Option<(usize, String)> {
    // The snapshots are no volume of the disk (nor inside the file system
    // of a disk without partitions).
    if state.snapshots.holds(inner) {
        return None;
    }
    let inside = state
        .volumes
        .iter()
        .enumerate()
        .filter(|(_, volume)| !volume.folder.is_empty() && inner.starts_with(&volume.folder))
        .max_by_key(|(_, volume)| volume.folder.len());
    if let Some((number, volume)) = inside {
        let rest = inner.strip_prefix(&volume.folder).ok()?;
        return Some((number, slash_path(rest)));
    }
    let number = state
        .volumes
        .iter()
        .position(|volume| volume.folder.is_empty())?;
    Some((number, slash_path(inner)))
}

/// Why the files at `inner` of the disk of `state` cannot be changed (a
/// message id), or `None` when they can.
fn write_refusal(state: &DiskState, inner: &Path) -> Option<&'static str> {
    if state.snapshots.holds(inner) {
        return Some(SNAPSHOT_WRITE_MESSAGE);
    }
    if let WriteSupport::ReadOnly(reason) = state.disk.write_support() {
        return Some(reason);
    }
    let Some((number, _)) = volume_path(state, inner) else {
        return Some(PARTITIONS_WRITE_MESSAGE);
    };
    let volume = &state.volumes[number];
    if volume.volume.group.is_some() {
        return Some(GROUP_WRITE_MESSAGE);
    }
    if logical_refusal(&volume.volume).is_some() {
        return Some(LOGICAL_WRITE_MESSAGE);
    }
    if let Some(format) = volume.encryption {
        return encrypted_refusal(volume, format, inner);
    }
    match volume.driver {
        Some(driver) if driver.writable() => None,
        Some(driver) => Some(driver.read_only_message()),
        None => Some(FILE_SYSTEM_WRITE_MESSAGE),
    }
}

/// [`write_refusal`] for `inner` inside the encrypted volume `volume` of
/// `format`: its file systems are known once it was unlocked.
fn encrypted_refusal(
    volume: &VolumeState,
    format: &dyn EncryptedVolume,
    inner: &Path,
) -> Option<&'static str> {
    if !format.writes() {
        return Some(ENCRYPTED_WRITE_MESSAGE);
    }
    let inside = inner.strip_prefix(&volume.folder).ok()?;
    let unlocked = volume
        .unlocked
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match unlocked_fs(&unlocked, &slash_path(inside)) {
        Some(found) => found.refusal,
        // The list of logical volumes of a group inside it.
        None if !unlocked.is_empty() => Some(GROUP_WRITE_MESSAGE),
        None => Some(LOCKED_WRITE_MESSAGE),
    }
}

/// The file system of an unlocked volume holding `inside` (a path relative
/// to the volume's folder): the one with the longest folder containing it.
fn unlocked_fs(unlocked: &[(PathBuf, UnlockedFs)], inside: &str) -> Option<UnlockedFs> {
    unlocked
        .iter()
        .filter(|(folder, _)| Path::new(inside).starts_with(folder))
        .max_by_key(|(folder, _)| folder.as_os_str().len())
        .map(|(_, found)| *found)
}

/// Why the files of `volume` cannot be written through the layers it lies in
/// (translated), or `None` for a partition, a bare volume, or a logical
/// volume written through its map.
fn logical_refusal(volume: &Volume) -> Option<String> {
    match (&volume.logical, volume.layers.as_slice()) {
        (_, []) => None,
        (Some(facts), layers) => vdisk::volume_manager::write_refusal(layers, facts),
        (None, _) => Some(gettext(LOGICAL_WRITE_MESSAGE)),
    }
}

/// The folder of a partition, with its properties.
fn folder_member(
    builder: &mut IndexBuilder<'_>,
    volume: &Volume,
    diagnosis: Option<VolumeDiagnosis>,
) -> Member {
    let partition = volume.partition.as_ref();
    let type_text = volume.type_text();
    let file_system = volume.file_system_text();
    let member = PartitionMember {
        type_text: type_text.map(|text| builder.intern(&text)),
        file_system: builder.intern(&file_system),
        start: partition.map_or(0, |partition| partition.start),
        size: partition.map_or_else(
            || volume.logical.as_ref().map_or(0, |logical| logical.size),
            |partition| partition.len,
        ),
        unreadable: volume.unreadable.as_deref().map(Arc::from),
        diagnosis: diagnosis.map(Arc::new),
    };
    Member {
        partition: Some(Arc::new(member)),
        encrypted: volume.encryption().map(|_| true),
        ..Member::directory()
    }
}

impl DiskFormat {
    /// Unlocks the encrypted image whose locked disk is `disk` (read from
    /// `image`), as [`DiskFormat::unlock`] unlocks a volume: with the key
    /// cached for the image, else with the builder's password. Returns the
    /// unlocked disk.
    fn unlock_image<R: Read + Seek>(
        builder: &mut IndexBuilder<'_>,
        location: &Location,
        image: &mut R,
        disk: &Disk,
        lock: &dyn LockedImage,
        facts: &ImageFacts,
    ) -> Result<Disk, VfsError> {
        // The index needs the password: it is forgotten with it.
        builder.mark_password_used();
        let id = key_id(location, Region::whole(disk.size), &lock.header_digest());
        if let Some(decryption) = builder.keys().and_then(|keys| keys.get(&id)) {
            return Ok(disk.unlocked(decryption));
        }
        let Some(password) = builder.password() else {
            return Err(builder.password_error());
        };
        match lock.unlock(disk, image, password.as_bytes(), builder.cancel()) {
            Ok(decryption) => {
                if let Some(keys) = builder.keys() {
                    keys.insert(id, decryption.clone());
                }
                Ok(disk.unlocked(decryption))
            }
            Err(UnlockError::WrongPassword) => Err(builder.password_error()),
            Err(UnlockError::Disk(error)) => Err(disk_error(builder, error, facts.clone())),
        }
    }

    /// Unlocks the encrypted volume `state` of `disk` (a `format` volume):
    /// with the key cached for it, else with the builder's password. Returns
    /// the layers of its decrypted payload. Without a password, or with a
    /// wrong one, fails with the builder's password error.
    fn unlock<R: Read + Seek>(
        builder: &mut IndexBuilder<'_>,
        disk: &mut R,
        state: &VolumeState,
        image: &ImageFacts,
        format: &'static dyn EncryptedVolume,
    ) -> Result<Vec<Layer>, VfsError> {
        let region = state.region;
        if vdisk::volume_manager::depth(&state.volume.layers) >= vdisk::MAX_LAYERS {
            return Err(builder.invalid(&gettext(vdisk::volume_manager::TOO_DEEP)));
        }
        let opened = format.open(&mut state.volume.reader(&mut *disk), region.len);
        let locked = match opened {
            Ok(locked) => locked,
            Err(error) => return Err(volume_error(builder, disk, state, image, error)),
        };
        let inside = locked.payload();
        let payload = Region {
            offset: region.offset + inside.offset,
            len: inside.len,
        };
        let layers = |decryption| {
            let mut layers = state.volume.layers.clone();
            layers.push(Layer::Decrypted(payload, decryption));
            layers
        };
        // The index (or folder) needs the password: it is forgotten with it
        // (also for a volume that opens without one: its members count as
        // encrypted all the same, so nothing of them is cached on disk).
        builder.mark_password_used();
        let needs_password = locked.needs_password();
        let id = key_id(builder.location(), region, &locked.header_digest());
        if let Some(decryption) = builder.keys().and_then(|keys| keys.get(&id)) {
            return Ok(layers(decryption));
        }
        // A volume whose key is stored in the clear opens without asking.
        let password = match builder.password() {
            _ if !needs_password => &[][..],
            Some(password) => password.as_bytes(),
            None => return Err(builder.password_error()),
        };
        let unlocked = locked.unlock(
            &mut state.volume.reader(&mut *disk),
            password,
            builder.cancel(),
        );
        match unlocked {
            Ok(decryption) => {
                if let Some(keys) = builder.keys() {
                    keys.insert(id, decryption.clone());
                }
                Ok(layers(decryption))
            }
            Err(UnlockError::WrongPassword) => Err(builder.password_error()),
            Err(UnlockError::Disk(error)) => Err(volume_error(builder, disk, state, image, error)),
        }
    }

    /// What the unlocked volume whose payload is `layers` holds: a file
    /// system its driver browses, or a volume group (a member of one that is
    /// alone in it, LUKS → LVM), or why it cannot be browsed.
    fn decrypted_contents<R: Read + Seek + Send>(
        &self,
        builder: &IndexBuilder<'_>,
        disk: &mut R,
        layers: &[Layer],
    ) -> Result<Inside, VfsError> {
        let failed = |error: DiskError| match error {
            DiskError::Cancelled => VfsError::Cancelled,
            DiskError::Io(error) => builder.read_error(error),
            error => builder.invalid(&vdisk::diagnosis::classify(&error).message),
        };
        let (mut volume, len) = volume_bytes(&mut *disk, layers);
        let file_system =
            vdisk::identify_with(&mut volume, Region::whole(len), self.drivers).map_err(failed)?;
        match file_system {
            FileSystem::Readable { driver, .. } => Ok(Inside::FileSystem(driver)),
            FileSystem::Encrypted { .. } => Err(builder.invalid(&gettext(
                "encrypted volumes inside encrypted volumes are not supported",
            ))),
            FileSystem::Group { manager, .. } => {
                let member = manager.open(&mut volume, len).map_err(failed)?;
                drop(volume);
                let found = [vdisk::volume_manager::Found {
                    region: Region::whole(len),
                    member: &member,
                }];
                // The member is the whole payload.
                let groups =
                    vdisk::volume_manager::assemble(&mut *disk, layers, &found, self.drivers)
                        .map_err(failed)?;
                match groups.into_iter().next() {
                    Some(Ok(group)) => Ok(Inside::Group(group)),
                    Some(Err(refusal)) => Err(builder.invalid(&refusal.message)),
                    None => Err(builder.invalid(&gettext(
                        "the file system of this partition is not recognized",
                    ))),
                }
            }
            other => Err(builder.invalid(&vdisk::refusal(&other).unwrap_or_else(|| {
                gettext("the file system of this partition is not recognized")
            }))),
        }
    }

    /// Opens and scans the volume `volume` of `disk` (unlocking it first if it
    /// is encrypted), adding its entries under its folder: its label and
    /// what reading its members needs. An unlocked volume that holds a
    /// volume group lists the group's logical volumes, each scanned now.
    fn scan_volume<R: Read + Seek + Send>(
        &self,
        builder: &mut IndexBuilder<'_>,
        disk: &mut R,
        volume: &VolumeState,
        image: &ImageFacts,
    ) -> Result<(Option<String>, Scans), VfsError> {
        let (layers, driver) = match (volume.driver, volume.encryption) {
            (Some(driver), _) => (volume_layers(&volume.volume), driver),
            (None, Some(format)) => {
                let layers = Self::unlock(builder, disk, volume, image, format)?;
                match self.decrypted_contents(builder, disk, &layers)? {
                    Inside::FileSystem(driver) => {
                        if let Ok(mut unlocked) = volume.unlocked.lock() {
                            *unlocked =
                                vec![(PathBuf::new(), UnlockedFs::new(driver, &layers, None))];
                        }
                        (layers, driver)
                    }
                    Inside::Group(group) => {
                        let scans = Self::scan_group(builder, disk, volume, image, &group)?;
                        return Ok((None, scans));
                    }
                }
            }
            (None, None) => {
                return Err(VfsError::ArchiveIndexInvariant(crate::n_!(
                    "disk image volume cannot be read"
                )));
            }
        };
        let (fs, entries, label) = scan(builder, disk, volume, image, &layers, driver)?
            .map_err(|failure| failure.error(builder))?;
        add_entries(builder, &volume.folder, entries)?;
        let scanned = Scanned {
            layers,
            driver,
            fs,
            snapshot: None,
        };
        Ok((label, Scans(vec![(PathBuf::from(&volume.folder), scanned)])))
    }

    /// Lists the logical volumes of `group` (found inside the unlocked volume
    /// `volume`) as folders, each scanned now (a folder needs one password,
    /// so they are not deferred); those that cannot be read fail to list with
    /// the reason.
    fn scan_group<R: Read + Seek + Send>(
        builder: &mut IndexBuilder<'_>,
        disk: &mut R,
        volume: &VolumeState,
        image: &ImageFacts,
        group: &Group,
    ) -> Result<Scans, VfsError> {
        let mut scans = Vec::new();
        let mut drivers = Vec::new();
        for logical in &group.volumes {
            builder.check_cancelled()?;
            let folder = join_folder(&volume.folder, &logical.folder);
            let state = VolumeState::new(folder.clone(), logical);
            let mut refused = logical.unreadable.clone();
            if refused.is_none() && state.driver.is_none() {
                refused = Some(gettext(
                    "encrypted volumes inside encrypted volumes are not supported",
                ));
            }
            let scanned = match (state.driver, refused) {
                (Some(driver), None) => {
                    let layers = volume_layers(logical);
                    match scan(builder, disk, &state, image, &layers, driver)? {
                        Ok(scanned) => Ok((driver, layers, scanned)),
                        Err(failure) => Err((failure.reason, Some(failure.diagnosis))),
                    }
                }
                (_, reason) => Err((reason.unwrap_or_default(), None)),
            };
            match scanned {
                Ok((driver, layers, (fs, entries, _))) => {
                    let member = folder_member(builder, logical, None);
                    builder.add_stored(folder.as_bytes(), member)?;
                    add_entries(builder, &folder, entries)?;
                    drivers.push((
                        PathBuf::from(&logical.folder),
                        UnlockedFs::new(driver, &logical.layers, logical.logical.as_deref()),
                    ));
                    scans.push((
                        PathBuf::from(&folder),
                        Scanned {
                            layers,
                            driver,
                            fs,
                            snapshot: None,
                        },
                    ));
                }
                Err((reason, diagnosis)) => {
                    let mut failed = logical.clone();
                    failed.unreadable = Some(reason);
                    let diagnosis = diagnosis.unwrap_or_else(|| {
                        let mut diagnosis = vdisk::diagnose(&mut *disk, &failed, None);
                        diagnosis.image = Some(image.clone());
                        diagnosis
                    });
                    let member = folder_member(builder, &failed, Some(diagnosis));
                    builder.add_stored(folder.as_bytes(), member)?;
                }
            }
        }
        if let Ok(mut unlocked) = volume.unlocked.lock() {
            *unlocked = drivers;
        }
        Ok(Scans(scans))
    }

    /// Adds the logical volumes of the group in `volume` (a member of a group
    /// on the disk) as folders below `folder` (empty: at the root), deferring
    /// those that can be browsed, and their states to `volumes`.
    fn add_group(
        builder: &mut IndexBuilder<'_>,
        disk: &mut dyn ReadSeek,
        folder: &str,
        group: &Group,
        image: &ImageFacts,
        volumes: &mut Vec<VolumeState>,
    ) -> Result<(), VfsError> {
        for logical in &group.volumes {
            builder.check_cancelled()?;
            let path = join_folder(folder, &logical.folder);
            let state = VolumeState::new(path.clone(), logical);
            let diagnosis = logical.unreadable.as_ref().map(|_| {
                let mut diagnosis = vdisk::diagnose(&mut *disk, logical, None);
                diagnosis.image = Some(image.clone());
                diagnosis
            });
            let member = folder_member(builder, logical, diagnosis);
            if state.browsable() {
                builder.add_deferred(path.as_bytes(), member, volumes.len() as u64)?;
            } else {
                builder.add_stored(path.as_bytes(), member)?;
            }
            volumes.push(state);
        }
        Ok(())
    }
}

/// What an unlocked volume holds.
enum Inside {
    FileSystem(&'static dyn FsDriver),
    Group(Arc<Group>),
}

/// The folder `name` inside `folder` (empty: the root).
fn join_folder(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

impl DiskFormat {
    /// `disk` (the image at `path`, `None` inside an archive) with its
    /// parent chain, each locked parent unlocked with a key of `keys` (the
    /// child's: a chain may share one key store) or the builder's password;
    /// the chain is added to `facts`.
    fn resolve_chain(
        &self,
        builder: &mut IndexBuilder<'_>,
        disk: Disk,
        path: Option<&Path>,
        facts: &mut ImageFacts,
        mut keys: vdisk::parent::ChainKeys,
    ) -> Result<Disk, VfsError> {
        if disk.parent_link().is_none() {
            return Ok(disk);
        }
        let mut chain = vdisk::parent::resolve(&disk, path, self.parents, builder.cancel())
            .map_err(|error| disk_error(builder, error, facts.clone()))?;
        for resolved in &mut chain {
            if let Some(unlocked) = keys.unlock(&resolved.disk) {
                resolved.disk = unlocked;
            } else if let Some(lock) = resolved.disk.lock().cloned() {
                let location = Location::Local(resolved.path.clone());
                let mut reader = resolved.file.reader();
                resolved.disk = Self::unlock_image(
                    builder,
                    &location,
                    &mut reader,
                    &resolved.disk,
                    &*lock,
                    facts,
                )?;
                keys.remember(&*lock, &resolved.disk);
            }
        }
        let child = vdisk::ChainEntry {
            format: self.container.container().label(),
            kind: self.container.kind(),
            path: path.map_or_else(
                || PathBuf::from(builder.container_name()),
                Path::to_path_buf,
            ),
            file_size: builder.archive_size(),
            disk_size: disk.size,
            identity: disk.identities().first().cloned(),
        };
        let parents: Vec<vdisk::ChainEntry> =
            chain.iter().map(vdisk::parent::Resolved::entry).collect();
        facts
            .facts
            .extend(vdisk::parent::chain_facts(&child, &parents));
        facts.facts.extend(
            chain
                .iter()
                .flat_map(|resolved| resolved.notes.iter().cloned()),
        );
        Ok(vdisk::parent::assemble(disk, chain))
    }
}

/// Whether an image names the one of a [`DiskState`] as its parent.
#[derive(Clone, Debug, Default)]
enum ChildCheck {
    /// Not looked for yet.
    #[default]
    Unknown,
    /// Looked for: the child found, if any.
    Checked(Option<PathBuf>),
}

/// Refuses writing the image of `state` when another image names it as its
/// parent (looked for once per index).
///
/// `again` looks anew even when the index has the answer (a writer kept open
/// between changes: another program may have made a child since).
fn refuse_parent(state: &DiskState, again: bool, cancel: &CancelToken) -> Result<(), WriteFailure> {
    let Some(path) = &state.path else {
        return Ok(());
    };
    let mut child = state.child.lock().unwrap_or_else(PoisonError::into_inner);
    let found = if let (false, ChildCheck::Checked(found)) = (again, &*child) {
        found.clone()
    } else {
        let found = vdisk::parent::child_of(path, state.parents, cancel).map_err(disk_failure)?;
        *child = ChildCheck::Checked(found.clone());
        found
    };
    match found {
        Some(found) => Err(disk_failure(vdisk::parent::parent_refusal(&found))),
        None => Ok(()),
    }
}

/// Adds the folder of the internal snapshots `listed` (or of why their table
/// cannot be read) to the root: `Snapshots` (translated; with ` (2)` … when
/// the file system at the root of a disk without partitions has an entry of
/// that name) holding one deferred folder per snapshot
/// ([`vdisk::snapshot::folder_names`]), dated when the snapshot was taken;
/// or, when the table cannot be read, a deferred folder that fails to list
/// with the reason. Nothing for an image without snapshots.
fn add_snapshots(
    builder: &mut IndexBuilder<'_>,
    listed: Result<Vec<InternalSnapshot>, (String, VolumeDiagnosis)>,
) -> Result<SnapshotFolders, VfsError> {
    let (list, failure) = match listed {
        Ok(list) if list.is_empty() => return Ok(SnapshotFolders::default()),
        Ok(list) => (list, None),
        Err(failure) => (Vec::new(), Some(failure)),
    };
    // Translators: the folder of a disk image that holds its internal
    // snapshots (earlier states of the disk kept inside the image).
    let base = gettext("Snapshots");
    // One of these is free: the root holds at most `max_entries` entries.
    let candidates = builder.config().max_entries.saturating_add(1);
    let folder = std::iter::once(base.clone())
        .chain((2..=candidates).map(|number| format!("{base} ({number})")))
        .find(|name| !builder.contains(Path::new(name)))
        .unwrap_or(base);
    if failure.is_some() {
        builder.add_deferred(folder.as_bytes(), Member::directory(), SNAPSHOT_TABLE_KEY)?;
    } else {
        builder.add_stored(folder.as_bytes(), Member::directory())?;
    }
    // Links of a file system at the root do not lead into earlier states.
    builder.link_root(Path::new(&folder), LinkRoot::Archive);
    let names = vdisk::snapshot::folder_names(&list);
    let mut folders = Vec::with_capacity(list.len());
    for ((number, name), snapshot) in (0_u64..).zip(names).zip(list) {
        builder.check_cancelled()?;
        let path = join_folder(&folder, &name);
        let member = Member {
            modified: snapshot.date,
            ..Member::directory()
        };
        builder.add_deferred(path.as_bytes(), member, SNAPSHOT_KEYS + number)?;
        folders.push((path, snapshot));
    }
    Ok(SnapshotFolders {
        folder: Some(folder),
        list: folders,
        failure,
        drivers: Mutex::default(),
    })
}

impl DiskFormat {
    /// Indexes the folder of internal snapshot `number` of the disk of
    /// `state` (read from `reader`): the snapshot's disk opened (its L1
    /// table checked), its partitions listed as folders and every file
    /// system in them scanned now (a deferred folder cannot hold deferred
    /// folders); a disk without partitions shows its file system in the
    /// snapshot's folder. Partitions that cannot be read fail to list with
    /// the reason; an encrypted one asks for the password of the folder.
    fn index_snapshot(
        &self,
        builder: &mut IndexBuilder<'_>,
        mut reader: Box<dyn ReadSeek + Send>,
        state: &DiskState,
        number: usize,
    ) -> Result<(), VfsError> {
        let (folder, snapshot) =
            state
                .snapshots
                .list
                .get(number)
                .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                    "unknown disk image snapshot"
                )))?;
        let image_facts = &state.image;
        let disk = state
            .disk
            .snapshot(snapshot, &mut reader)
            .map_err(|error| disk_error(builder, error, image_facts.clone()))?;
        let (image, mut disk) =
            DiskImage::from_disk(&mut reader, self.container, disk, self.drivers)
                .map_err(|error| disk_error(builder, error, image_facts.clone()))?;
        let mut scans = Vec::new();
        for volume in &image.volumes {
            builder.check_cancelled()?;
            let path = join_folder(folder, &volume.folder);
            let volume_state = VolumeState::new(path.clone(), volume);
            if volume.folder.is_empty() {
                // The whole disk: its file system (or the logical volumes
                // of its group) in the snapshot's folder.
                if let Some(reason) = &volume.unreadable {
                    let mut diagnosis = vdisk::diagnose(&mut disk, volume, None);
                    diagnosis.image = Some(image_facts.clone());
                    return Err(builder.diagnosed(reason, diagnosis));
                }
                if let Some(group) = &volume.group {
                    let found =
                        Self::scan_group(builder, &mut disk, &volume_state, image_facts, group)?;
                    scans.extend(found.0);
                } else if volume_state.browsable() {
                    let (_, found) =
                        self.scan_volume(builder, &mut disk, &volume_state, image_facts)?;
                    scans.extend(found.0);
                }
                continue;
            }
            if volume.unreadable.is_some() {
                let mut diagnosis = vdisk::diagnose(&mut disk, volume, None);
                diagnosis.image = Some(image_facts.clone());
                let member = folder_member(builder, volume, Some(diagnosis));
                builder.add_stored(path.as_bytes(), member)?;
                continue;
            }
            if let Some(group) = &volume.group {
                let member = folder_member(builder, volume, None);
                builder.add_stored(path.as_bytes(), member)?;
                let found =
                    Self::scan_group(builder, &mut disk, &volume_state, image_facts, group)?;
                scans.extend(found.0);
            } else if let Some(driver) = volume_state.driver {
                let layers = volume_layers(volume);
                match scan(
                    builder,
                    &mut disk,
                    &volume_state,
                    image_facts,
                    &layers,
                    driver,
                )? {
                    Ok((fs, entries, _)) => {
                        let member = folder_member(builder, volume, None);
                        builder.add_stored(path.as_bytes(), member)?;
                        add_entries(builder, &path, entries)?;
                        let scanned = Scanned {
                            layers,
                            driver,
                            fs,
                            snapshot: None,
                        };
                        scans.push((PathBuf::from(&path), scanned));
                    }
                    Err(failure) => {
                        let mut failed = volume.clone();
                        failed.unreadable = Some(failure.reason);
                        let member = folder_member(builder, &failed, Some(failure.diagnosis));
                        builder.add_stored(path.as_bytes(), member)?;
                    }
                }
            } else {
                let member = folder_member(builder, volume, None);
                builder.add_stored(path.as_bytes(), member)?;
                if volume_state.encryption.is_some() {
                    let (_, found) =
                        self.scan_volume(builder, &mut disk, &volume_state, image_facts)?;
                    scans.extend(found.0);
                }
            }
        }
        for (_, scanned) in &mut scans {
            scanned.snapshot = Some(image.disk.clone());
        }
        if let Ok(mut drivers) = state.snapshots.drivers.lock() {
            drivers.retain(|(found, _)| !found.starts_with(folder));
            drivers.extend(
                scans
                    .iter()
                    .map(|(found, scanned)| (found.clone(), scanned.driver)),
            );
        }
        builder.set_state(Arc::new(Scans(scans)));
        Ok(())
    }
}

/// The error of an encrypted folder that cannot be listed for `error`.
fn folder_error(builder: &IndexBuilder<'_>, error: DiskError) -> VfsError {
    match error {
        DiskError::Cancelled => VfsError::Cancelled,
        DiskError::Io(error) => builder.read_error(error),
        DiskError::Refused(refusal) if refusal.category == vdisk::Category::Damaged => {
            builder.invalid(&damaged(&refusal.message))
        }
        DiskError::Refused(refusal) => builder.invalid(&refusal.message),
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => {
            builder.invalid(&damaged(&gettext(&reason)))
        }
    }
}

impl DiskFormat {
    /// Lists the encrypted folder (fscrypt) of the file system holding the
    /// folder of `builder`, whose reference is `inode`: unlocked with the key
    /// cached for it, else with the folder's password. `state` is the state
    /// of the index holding the folder (a partition's [`Scans`], or the
    /// disk's for a file system at the root).
    fn index_folder(
        input: ArchiveInput<'_>,
        inode: u64,
        state: Option<&(dyn Any + Send + Sync)>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let missing = || {
            VfsError::ArchiveIndexInvariant(crate::n_!("disk image index is missing its layout"))
        };
        let root = builder
            .root_state()
            .or(state)
            .and_then(|state| state.downcast_ref::<DiskState>())
            .ok_or_else(missing)?;
        let folder = builder.prefix().to_path_buf();
        let scanned = state
            .and_then(|state| state.downcast_ref::<Scans>())
            .or(root.root.as_ref())
            .and_then(|scans| scans.find(&folder))
            .ok_or_else(missing)?
            .clone();
        let disk = scanned
            .snapshot
            .clone()
            .unwrap_or_else(|| root.disk.clone());
        let reader = input
            .into_reader()
            .ok_or_else(|| builder.invalid(crate::n_!("disk images are read through a reader")))?;
        let reader = vdisk::readahead::wrap(reader);
        let mut disk_reader = disk.reader(reader);
        let (mut volume, _) = volume_bytes(&mut disk_reader, &scanned.layers);
        let file = FileRef {
            offset: inode,
            aux: 0,
        };
        // Listing it needs the password: it is forgotten with it.
        builder.mark_password_used();
        let lock = scanned
            .fs
            .folder_lock(&mut volume, file)
            .map_err(|error| folder_error(builder, error))?;
        let location = Location::Archive {
            container: Box::new(builder.location().clone()),
            inner: ArchivePath(folder.clone()),
        };
        let id = key_id(&location, Region::whole(0), &lock.header_digest());
        let key = if let Some(key) = builder.folder_keys().and_then(|keys| keys.get(&id)) {
            key
        } else {
            let Some(password) = builder.password() else {
                return Err(builder.password_error());
            };
            match lock.unlock(password.as_bytes(), builder.cancel()) {
                Ok(key) => {
                    if let Some(keys) = builder.folder_keys() {
                        keys.insert(id, key.clone());
                    }
                    key
                }
                Err(UnlockError::WrongPassword) => return Err(builder.password_error()),
                Err(UnlockError::Disk(error)) => return Err(folder_error(builder, error)),
            }
        };
        let view = scanned
            .fs
            .open_folder(&mut volume, file, &key)
            .map_err(|error| folder_error(builder, error))?;
        let max_entries = builder.config().max_entries;
        let limits = ScanLimits {
            max_entries,
            max_depth: super::fat::MAX_DEPTH,
        };
        let mut entries = Vec::new();
        view.scan(&mut volume, limits, builder.cancel(), &mut |entry| {
            if entries.len() >= max_entries {
                return Err(vdisk::invalid(crate::n_!("archive entry limit exceeded")));
            }
            builder.count_scanned();
            entries.push(entry);
            Ok(())
        })
        .map_err(|error| folder_error(builder, error))?;
        drop(volume);
        add_folder_entries(builder, &slash_path(&folder), entries)?;
        builder.set_state(Arc::new(Scans(vec![(
            folder,
            Scanned {
                layers: scanned.layers,
                driver: scanned.driver,
                fs: view,
                snapshot: Some(disk),
            },
        )])));
        Ok(())
    }
}

impl ArchiveFormat for DiskFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static(self.container.kind())
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.container.container().label())
    }

    fn suffixes(&self) -> Suffixes<'_> {
        // Detected by content only: `.img` names many things, `.vhd` VHDL sources.
        Suffixes::Static(&[])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        let found = super::vdisk::probe_with(probe.head, probe.tail, probe.deep, probe.disk_size);
        found == Some(self.container)
            // A container that is not registered (tests) by its own probe.
            || (found.is_none()
                && !vdisk::CONTAINERS.contains(&self.container)
                && self.container.container().probe(&vdisk::ContainerProbe {
                    head: probe.head,
                    tail: probe.tail,
                    deep: probe.deep,
                    len: probe.disk_size,
                }))
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut reader =
            vdisk::readahead::wrap(input.into_reader().ok_or_else(|| {
                builder.invalid(crate::n_!("disk images are read through a reader"))
            })?);
        let size = builder.archive_size();
        let siblings = siblings(builder.location());
        let mut image_facts = image_facts(self.container, &mut reader, size);
        let disk = vdisk::open_disk_with(&mut reader, size, self.container, siblings.as_ref())
            .map_err(|error| disk_error(builder, error, image_facts.clone()))?;
        let location = builder.location().clone();
        let mut keys = vdisk::parent::ChainKeys::default();
        let disk = match disk.lock().cloned() {
            Some(lock) => {
                let unlocked = Self::unlock_image(
                    builder,
                    &location,
                    &mut reader,
                    &disk,
                    &*lock,
                    &image_facts,
                )?;
                keys.remember(&*lock, &unlocked);
                unlocked
            }
            None => disk,
        };
        let path = match &location {
            Location::Local(path) => Some(path.clone()),
            _ => None,
        };
        let disk = self.resolve_chain(builder, disk, path.as_deref(), &mut image_facts, keys)?;
        let snapshots = match disk.snapshots(&mut reader) {
            Ok(list) => Ok(list),
            Err(DiskError::Cancelled) => return Err(VfsError::Cancelled),
            Err(DiskError::Io(error)) => return Err(builder.read_error(error)),
            Err(error) => {
                let diagnosis = vdisk::diagnose_image(image_facts.clone(), &error);
                Err((diagnosis.message.clone(), diagnosis))
            }
        };
        let (mut image, mut disk) = DiskImage::from_disk_with(
            &mut reader,
            self.container,
            disk,
            self.drivers,
            siblings.as_ref(),
        )
        .map_err(|error| disk_error(builder, error, image_facts.clone()))?;
        // The devices of Btrfs file systems that span other image files.
        if let Some(path) = &path {
            vdisk::find_btrfs_devices(path, &mut image.volumes, builder.cancel())
                .map_err(|error| disk_error(builder, error, image_facts.clone()))?;
        }
        image_facts.virtual_size = Some(image.disk.size);
        let mut volumes = Vec::with_capacity(image.volumes.len());
        let mut root = None;
        for volume in &image.volumes {
            builder.check_cancelled()?;
            let state = VolumeState::new(volume.folder.clone(), volume);
            let browsable = state.browsable();
            if volume.folder.is_empty() {
                // The whole disk, at the root: scanned now (a bare encrypted
                // volume is unlocked with the image's password), or the
                // logical volumes of its group listed.
                if let Some(reason) = &volume.unreadable {
                    let mut diagnosis = vdisk::diagnose(&mut disk, volume, None);
                    diagnosis.image = Some(image_facts.clone());
                    return Err(builder.diagnosed(reason, diagnosis));
                }
                volumes.push(state.clone());
                if let Some(group) = &volume.group {
                    Self::add_group(builder, &mut disk, "", group, &image_facts, &mut volumes)?;
                } else if browsable {
                    let (label, scans) =
                        self.scan_volume(builder, &mut disk, &state, &image_facts)?;
                    if let Some(label) = label {
                        builder.set_label(&label);
                    }
                    root = Some(scans);
                }
                continue;
            }
            let diagnosis = volume.unreadable.as_ref().map(|_| {
                let mut diagnosis = vdisk::diagnose(&mut disk, volume, None);
                diagnosis.image = Some(image_facts.clone());
                diagnosis
            });
            let number = volumes.len() as u64;
            volumes.push(state);
            let member = folder_member(builder, volume, diagnosis);
            if let Some(group) = &volume.group {
                builder.add_stored(volume.folder.as_bytes(), member)?;
                Self::add_group(
                    builder,
                    &mut disk,
                    &volume.folder,
                    group,
                    &image_facts,
                    &mut volumes,
                )?;
            } else if browsable {
                builder.add_deferred(volume.folder.as_bytes(), member, number)?;
            } else {
                builder.add_stored(volume.folder.as_bytes(), member)?;
            }
        }
        let snapshots = add_snapshots(builder, snapshots)?;
        builder.set_state(Arc::new(DiskState {
            disk: disk.disk().clone(),
            volumes,
            root,
            image: image_facts,
            path,
            parents: self.parents,
            child: Arc::default(),
            snapshots: Arc::new(snapshots),
        }));
        Ok(())
    }

    fn index_deferred(
        &self,
        input: ArchiveInput<'_>,
        key: u64,
        state: Option<&(dyn Any + Send + Sync)>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        if key >= FOLDER_KEYS {
            return Self::index_folder(input, key - FOLDER_KEYS, state, builder);
        }
        let state = state
            .and_then(|state| state.downcast_ref::<DiskState>())
            .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                "disk image index is missing its layout"
            )))?;
        if key == SNAPSHOT_TABLE_KEY {
            let (reason, diagnosis) =
                state
                    .snapshots
                    .failure
                    .clone()
                    .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                        "unknown disk image snapshot"
                    )))?;
            return Err(builder.diagnosed(&reason, diagnosis));
        }
        if key >= SNAPSHOT_KEYS {
            let reader = vdisk::readahead::wrap(input.into_reader().ok_or_else(|| {
                builder.invalid(crate::n_!("disk images are read through a reader"))
            })?);
            let number = usize::try_from(key - SNAPSHOT_KEYS).unwrap_or(usize::MAX);
            return self.index_snapshot(builder, reader, state, number);
        }
        let volume = usize::try_from(key)
            .ok()
            .and_then(|number| state.volumes.get(number))
            .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                "unknown disk image volume"
            )))?;
        let reader =
            vdisk::readahead::wrap(input.into_reader().ok_or_else(|| {
                builder.invalid(crate::n_!("disk images are read through a reader"))
            })?);
        let mut disk = state.disk.reader(reader);
        let (_, scans) = self.scan_volume(builder, &mut disk, volume, &state.image)?;
        builder.set_state(Arc::new(scans));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let reader = vdisk::readahead::wrap(
            input
                .into_reader()
                .ok_or_else(|| io::Error::other("disk images are read through a reader"))?,
        );
        let state = context
            .state
            .and_then(|state| state.downcast_ref::<DiskState>())
            .ok_or_else(|| io::Error::other("disk image index is missing its layout"))?;
        let scanned = context
            .subtree_state
            .and_then(|state| state.downcast_ref::<Scans>())
            .or(state.root.as_ref())
            .and_then(|scans| scans.find(context.inner))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad disk image member"))?;
        if member.size == 0 {
            return Ok(Box::new(io::empty()));
        }
        let disk = scanned.snapshot.as_ref().unwrap_or(&state.disk);
        let (volume, _) = volume_bytes(disk.reader(reader), &scanned.layers);
        scanned.fs.open_file(
            volume,
            FileRef {
                offset: member.offset,
                aux: member.aux,
            },
            member.size,
        )
    }

    fn member_extended(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<vdisk::Extended> {
        let reader = vdisk::readahead::wrap(
            input
                .into_reader()
                .ok_or_else(|| io::Error::other("disk images are read through a reader"))?,
        );
        let state = context
            .state
            .and_then(|state| state.downcast_ref::<DiskState>())
            .ok_or_else(|| io::Error::other("disk image index is missing its layout"))?;
        let scanned = context
            .subtree_state
            .and_then(|state| state.downcast_ref::<Scans>())
            .or(state.root.as_ref())
            .and_then(|scans| scans.find(context.inner))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad disk image member"))?;
        let (mut volume, _) = volume_bytes(state.disk.reader(reader), &scanned.layers);
        scanned
            .fs
            .extended(
                &mut volume,
                FileRef {
                    offset: member.offset,
                    aux: member.aux,
                },
            )
            .map_err(|error| match error {
                DiskError::Io(error) => error,
                DiskError::Cancelled => io::Error::new(
                    io::ErrorKind::Interrupted,
                    crate::i18n::gettext("cancelled"),
                ),
                DiskError::Invalid(reason) | DiskError::Unsupported(reason) => {
                    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(&reason))
                }
                DiskError::Refused(refusal) => {
                    io::Error::new(io::ErrorKind::InvalidData, refusal.message)
                }
            })
    }

    fn traits(&self) -> FsTraits {
        // Partition folders, and FAT volumes.
        vdisk::fat_traits()
    }

    fn traits_at(&self, state: Option<&(dyn Any + Send + Sync)>, inner: &Path) -> Option<FsTraits> {
        let state = state?.downcast_ref::<DiskState>()?;
        if state.snapshots.holds(inner) {
            // A file system of a snapshot entered so far.
            let drivers = state.snapshots.drivers.lock().ok()?;
            return drivers
                .iter()
                .filter(|(folder, _)| inner.starts_with(folder))
                .max_by_key(|(folder, _)| folder.as_os_str().len())
                .map(|(_, driver)| driver.traits());
        }
        if let Some(root) = state.root.as_ref().and_then(|root| root.find(inner)) {
            return Some(root.driver.traits());
        }
        let (number, inside) = volume_path(state, inner)?;
        let volume = &state.volumes[number];
        if volume.folder.is_empty() && volume.volume.group.is_some() {
            // The logical volumes of a bare physical volume.
            return None;
        }
        let driver = if let Some(driver) = volume.driver {
            driver
        } else {
            let unlocked = volume.unlocked.lock().ok()?;
            unlocked_fs(&unlocked, &inside)?.driver
        };
        Some(driver.traits())
    }

    /// As the file system holding `inner` matches names
    /// ([`VolumeFs::name_match`]: FAT and exFAT ignore case), once it was
    /// scanned.
    fn name_match(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        subtree_state: Option<&(dyn Any + Send + Sync)>,
        inner: &Path,
    ) -> Option<NameMatch> {
        let root = state
            .and_then(|state| state.downcast_ref::<DiskState>())
            .and_then(|state| state.root.as_ref());
        subtree_state
            .and_then(|state| state.downcast_ref::<Scans>())
            .or(root)?
            .find(inner)?
            .fs
            .name_match()
    }

    fn writable_at(&self, state: Option<&(dyn Any + Send + Sync)>, inner: &Path) -> bool {
        match state {
            // May be writable: the index says.
            None => true,
            // The state of a deferred folder (`Scans`) is not asked: only
            // the disk's is.
            Some(state) => state
                .downcast_ref::<DiskState>()
                .is_some_and(|state| write_refusal(state, inner).is_none()),
        }
    }

    fn write_refusal_at(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        inner: &Path,
    ) -> Option<&'static str> {
        write_refusal(state?.downcast_ref::<DiskState>()?, inner)
    }

    fn open_writer(
        &self,
        device: fs::File,
        inner: &Path,
        context: &WriterContext<'_>,
    ) -> Result<Box<dyn ArchiveWriter>, WriteFailure> {
        let state = context
            .state
            .and_then(|state| state.downcast_ref::<DiskState>())
            .ok_or_else(|| WriteFailure::Io(io::ErrorKind::Unsupported.into()))?;
        let len = device.metadata()?.len();
        if let WriteSupport::Writable(_) = state.disk.write_support() {
            refuse_parent(state, false, context.cancel)?;
        }
        let disk = DiskWriter::open(Box::new(device), len, &state.disk).map_err(disk_failure)?;
        let mut writer = DiskImageWriter {
            disk: Arc::new(Mutex::new(disk)),
            state: state.clone(),
            limits: ScanLimits {
                max_entries: context.config.max_entries,
                max_depth: super::fat::MAX_DEPTH,
            },
            open: HashMap::new(),
            folder: context.folder.cloned(),
            keyed: false,
        };
        // The volume asked for is checked now (a volume that needs checking
        // is refused here); others when they are first changed.
        if let Some((number, _)) = volume_path(state, inner) {
            writer.volume(number, inner, context.cancel)?;
        }
        Ok(Box::new(writer))
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        let mut keys = vec![
            keys::PARTITION_TYPE,
            keys::FILE_SYSTEM,
            keys::PARTITION_START,
            keys::PARTITION_SIZE,
        ];
        for driver in self.drivers {
            for key in driver.properties() {
                if !keys.contains(key) {
                    keys.push(key);
                }
            }
        }
        property_descriptors(&keys)
    }
}

#[cfg(test)]
#[path = "vdisk_format_tests.rs"]
mod tests;

/// A disk error while opening a disk for writing, as a [`WriteFailure`].
fn disk_failure(error: DiskError) -> WriteFailure {
    match error {
        DiskError::Io(error) => WriteFailure::Io(error),
        DiskError::Cancelled => WriteFailure::Cancelled,
        DiskError::Invalid(reason) => {
            WriteFailure::Io(io::Error::new(io::ErrorKind::InvalidData, gettext(&reason)))
        }
        DiskError::Unsupported(reason) => {
            WriteFailure::Io(io::Error::new(io::ErrorKind::Unsupported, gettext(&reason)))
        }
        // The message of a refusal is translated already.
        DiskError::Refused(refusal) => {
            WriteFailure::Io(io::Error::new(io::ErrorKind::Unsupported, refusal.message))
        }
    }
}

fn not_here() -> WriteFailure {
    WriteFailure::Io(io::Error::new(
        io::ErrorKind::InvalidInput,
        gettext(PARTITIONS_WRITE_MESSAGE),
    ))
}

/// Changes to the volumes of a writable disk image: one [`DiskWriter`] over
/// the image (through the container's map), shared by a [`VolumeWriter`] per
/// file system changed so far ([`FsDriver::open_writer`] on a device of its
/// own, [`vdisk::volume_manager::write_device`]: a [`vdisk::PartitionDevice`] for a
/// partition, a [`vdisk::volume_manager::MappedDevice`] for a logical volume,
/// an [`vdisk::crypt::encrypting::EncryptingDevice`] for the payload of an
/// unlocked LUKS or `BitLocker` volume, or a stack of those; so nothing outside the volume
/// is written, and nothing of an encrypted volume in plain). Paths start
/// with the partition folder (none for a disk without a partition table);
/// the partition and logical volume folders themselves cannot be changed.
///
/// The file systems of an encrypted volume are written with the key its
/// folder was unlocked with: the folder's state ([`Scans`], handed over with
/// [`ArchiveWriter::enter_folder`]; a bare volume's is the disk's own
/// [`DiskState::root`]), so the writer never asks for a password nor keeps
/// a key its folder did not have.
struct DiskImageWriter {
    disk: SharedDisk,
    /// The disk as indexed (its volumes, and the map readers use).
    state: DiskState,
    limits: ScanLimits,
    /// The writers of the file systems opened so far, by folder.
    open: HashMap<PathBuf, Box<dyn VolumeWriter>>,
    /// The scanned file systems of the deferred folder (a partition) the
    /// current change is in.
    folder: Option<Arc<dyn Any + Send + Sync>>,
    /// Whether a file system was opened through a decrypting layer (its
    /// writer holds the key).
    keyed: bool,
}

/// Where a file system lies, for writing it.
struct Target {
    /// Its folder in the archive.
    folder: PathBuf,
    /// Its bytes over the disk.
    layers: Vec<Layer>,
    driver: &'static dyn FsDriver,
}

fn unsupported(message: &str) -> WriteFailure {
    WriteFailure::Io(io::Error::new(io::ErrorKind::Unsupported, gettext(message)))
}

impl DiskImageWriter {
    /// The file system holding `path` (inside volume `number`), checked to be
    /// one that can be written where it lies.
    fn target(&self, number: usize, path: &Path) -> Result<Target, WriteFailure> {
        let volume = self.state.volumes.get(number).ok_or_else(not_here)?;
        // The logical volumes of a group are listed, not changed.
        if volume.volume.group.is_some() {
            return Err(unsupported(GROUP_WRITE_MESSAGE));
        }
        // A logical volume only through its map, straight on the disk.
        if let Some(reason) = logical_refusal(&volume.volume) {
            return Err(WriteFailure::Io(io::Error::new(
                io::ErrorKind::Unsupported,
                reason,
            )));
        }
        let Some(format) = volume.encryption else {
            let driver = volume
                .driver
                .filter(|driver| driver.writable())
                .ok_or_else(|| unsupported(FILE_SYSTEM_WRITE_MESSAGE))?;
            if !matches!(volume.volume.layers.as_slice(), [] | [Layer::Logical(_)]) {
                return Err(unsupported(LOGICAL_WRITE_MESSAGE));
            }
            return Ok(Target {
                folder: PathBuf::from(&volume.folder),
                layers: volume_layers(&volume.volume),
                driver,
            });
        };
        if let Some(reason) = encrypted_refusal(volume, format, path) {
            return Err(unsupported(reason));
        }
        // Unlocked: the file system as its folder was scanned, with its key.
        let scans = if volume.folder.is_empty() {
            self.state.root.as_ref()
        } else {
            self.folder
                .as_deref()
                .and_then(|state| state.downcast_ref::<Scans>())
        };
        let (folder, scanned) = scans
            .and_then(|scans| {
                scans
                    .0
                    .iter()
                    .filter(|(folder, _)| path.starts_with(folder))
                    .max_by_key(|(folder, _)| folder.as_os_str().len())
            })
            .filter(|(folder, _)| folder.starts_with(&volume.folder))
            .ok_or_else(|| unsupported(LOCKED_WRITE_MESSAGE))?;
        if scanned.snapshot.is_some() {
            return Err(unsupported(SNAPSHOT_WRITE_MESSAGE));
        }
        Ok(Target {
            folder: folder.clone(),
            layers: scanned.layers.clone(),
            driver: scanned.driver,
        })
    }

    /// The writer of the file system holding `path` (inside volume `number`),
    /// opened (and checked) the first time, and its folder.
    fn volume(
        &mut self,
        number: usize,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<(&mut Box<dyn VolumeWriter>, PathBuf), WriteFailure> {
        let target = self.target(number, path)?;
        if !self.open.contains_key(&target.folder) {
            let mut device = vdisk::volume_manager::write_device(&self.disk, &target.layers)?;
            let len = device.seek(io::SeekFrom::End(0))?;
            device.seek(io::SeekFrom::Start(0))?;
            let writer = target
                .driver
                .open_writer(device, len, self.limits, cancel)?;
            self.keyed |= target
                .layers
                .iter()
                .any(|layer| matches!(layer, Layer::Decrypted(..)));
            self.open.insert(target.folder.clone(), writer);
        }
        let writer = self.open.get_mut(&target.folder).ok_or_else(not_here)?;
        Ok((writer, target.folder))
    }

    /// The volume writer, the path inside its file system and the file
    /// system's folder of `path` (which must be inside a partition, not a
    /// partition folder itself, unless `folder`).
    fn at(
        &mut self,
        path: &Path,
        folder: bool,
    ) -> Result<(&mut Box<dyn VolumeWriter>, String, PathBuf), WriteFailure> {
        if self.state.snapshots.holds(path) {
            return Err(unsupported(SNAPSHOT_WRITE_MESSAGE));
        }
        let (number, _) = volume_path(&self.state, path).ok_or_else(not_here)?;
        let (writer, root) = self.volume(number, path, &CancelToken::default())?;
        let inside = path.strip_prefix(&root).map_err(|_| not_here())?;
        let inside = slash_path(inside);
        if inside.is_empty() && !folder {
            return Err(not_here());
        }
        Ok((writer, inside, root))
    }

    /// The folder of the file system holding `path`, if it can be written.
    fn file_system_of(&self, path: &Path) -> Option<PathBuf> {
        let (number, _) = volume_path(&self.state, path)?;
        self.target(number, path).ok().map(|target| target.folder)
    }
}

impl ArchiveWriter for DiskImageWriter {
    fn recheck(&mut self, cancel: &CancelToken) -> Result<(), WriteFailure> {
        if let WriteSupport::Writable(_) = self.state.disk.write_support() {
            refuse_parent(&self.state, true, cancel)?;
        }
        Ok(())
    }

    fn enter_folder(&mut self, state: Option<Arc<dyn Any + Send + Sync>>) {
        self.folder = state;
    }

    fn holds_keys(&self) -> bool {
        let decrypted = |scans: &Scans| {
            scans.0.iter().any(|(_, scanned)| {
                scanned
                    .layers
                    .iter()
                    .any(|layer| matches!(layer, Layer::Decrypted(..)))
            })
        };
        self.state.disk.decryption().is_some()
            || self.state.root.as_ref().is_some_and(decrypted)
            || self
                .folder
                .as_deref()
                .and_then(|state| state.downcast_ref::<Scans>())
                .is_some_and(decrypted)
            || self.keyed
    }

    fn create_dir(&mut self, path: &Path, now: SystemTime) -> Result<(), WriteFailure> {
        let (volume, path, _) = self.at(path, false)?;
        volume.create_dir(&path, now)
    }

    fn write_file(
        &mut self,
        path: &Path,
        data: &mut dyn Read,
        size: Option<u64>,
        options: FileWrite,
        cancel: &CancelToken,
    ) -> Result<(), WriteFailure> {
        let (volume, path, _) = self.at(path, false)?;
        volume.write_file(&path, data, size, options, cancel)
    }

    fn remove_file(&mut self, path: &Path) -> Result<(), WriteFailure> {
        let (volume, path, _) = self.at(path, false)?;
        volume.remove_file(&path)
    }

    fn remove_dir(&mut self, path: &Path) -> Result<(), WriteFailure> {
        let (volume, path, _) = self.at(path, false)?;
        volume.remove_dir(&path)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> Result<(), WriteFailure> {
        let source = volume_path(&self.state, from).map(|(number, _)| number);
        let target = volume_path(&self.state, to).map(|(number, _)| number);
        if source != target || self.file_system_of(from) != self.file_system_of(to) {
            // Across partitions or logical volumes: the job copies and
            // deletes.
            return Err(WriteFailure::Io(io::ErrorKind::CrossesDevices.into()));
        }
        let (_, to, _) = self.at(to, false)?;
        let (volume, from, _) = self.at(from, false)?;
        volume.rename(&from, &to)
    }

    fn set_modified(&mut self, path: &Path, modified: SystemTime) -> Result<(), WriteFailure> {
        let (volume, path, _) = self.at(path, false)?;
        volume.set_modified(&path, modified)
    }

    fn member(&mut self, path: &Path) -> Result<(PathBuf, Member), WriteFailure> {
        let (volume, inside, folder) = self.at(path, false)?;
        let entry = volume.entry(&inside)?;
        let owner = (entry.uid.is_some() || entry.gid.is_some()).then(|| {
            Arc::new(Owner {
                uid: entry.uid,
                gid: entry.gid,
                ..Owner::default()
            })
        });
        let link_target = match &entry.kind {
            VolumeEntryKind::Symlink(target) => Some(Arc::from(target.as_str())),
            _ => None,
        };
        let member = volume_member(&entry, owner, link_target);
        let stored = if folder.as_os_str().is_empty() {
            PathBuf::from(&entry.path)
        } else {
            folder.join(&entry.path)
        };
        Ok((stored, member))
    }

    fn space(&self) -> Option<FreeSpace> {
        None
    }

    fn space_at(&mut self, path: &Path) -> Option<FreeSpace> {
        let (volume, _, _) = self.at(path, true).ok()?;
        Some(volume.space())
    }

    fn sync(&mut self) -> Result<(), WriteFailure> {
        for volume in self.open.values_mut() {
            volume.sync()?;
        }
        self.disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sync()?;
        Ok(())
    }

    fn refreshed_state(&mut self) -> Option<Arc<dyn Any + Send + Sync>> {
        let map = self
            .disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot()?;
        self.state.disk = self.state.disk.with_map(map);
        Some(Arc::new(self.state.clone()))
    }
}
