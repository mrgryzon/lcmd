//! Btrfs file systems on several devices: finding the devices, and reading
//! them.
//!
//! A device is a volume whose superblock names the file system (`fsid`), its
//! own id and UUID (`dev_item.devid`, `dev_item.uuid`), the number of devices
//! and the transaction of the last commit (`generation`). When a disk is
//! opened ([`assemble`]), the Btrfs volumes of its partitions (or the whole
//! disk) whose file system spans more than one device are grouped by `fsid`.
//! Each file system is listed once, under the volume of its lowest device id
//! among them: that volume gets the [`Devices`] found, and the other
//! partitions say "Part of Btrfs `label`, see `folder`" (they are not
//! browsed). Devices whose last commit is older than the newest are left out
//! (they were away while the file system changed). Two partitions with the
//! same device id refuse the file system, naming both.
//!
//! Devices that are not in the image are looked for in the other files of
//! its folder ([`find_devices`], only for local images): plain names in the
//! image's folder (at most [`MAX_FOLDER_SCAN`] names, sorted), regular files
//! only (the type read without following links: no symbolic link, folder,
//! FIFO, socket or device), opened without blocking and without following a
//! link, checked again after opening (the same file, still regular), and
//! never a file reached before (the image itself, or a hard link of one
//! already looked at). At most [`MAX_PROBED`] files are read as disk images
//! (their container must open, and they must not need a password or a
//! parent); their Btrfs volumes are devices when `fsid` and `generation`
//! match and the device id is still missing. The same device id in two files
//! refuses the file system, naming both. At most [`MAX_DEVICES`] devices are
//! kept. The files found stay open while the disk is open.
//!
//! The file system is read through a [`DeviceReader`]: the devices in the
//! image are regions of the bytes below the volume's region (its disk), read
//! through the reader given to the file system; those in other files are
//! opened (once per reader) from the open file. Reading from a device that
//! was not found fails with [`MissingDevice`]: a reader then takes the next
//! copy of the bytes (or rebuilds them from parity, `raid56.rs`), and a file
//! whose bytes lie only on missing devices fails with a message naming them.
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::file_id::FileId;
use crate::i18n::{Fill, gettext};
use crate::vfs::{CancelToken, ReadSeek};

use super::super::container::{ContainerKind, MAX_FOLDER_SCAN, Siblings};
use super::super::diagnosis::{Category, Item, Refusal};
use super::super::filesystem::VolumeReader;
use super::super::parent::PinnedFile;
use super::super::{
    DEEP_AT, DEEP_BYTES, Disk, DiskError, DiskImage, FILE_SYSTEMS, HEAD_BYTES, TAIL_BYTES, Volume,
    probe_with,
};
use super::format::{SUPERBLOCK_OFFSETS, SUPERBLOCK_SIZE, Superblock};
use super::superblock;
use crate::archive::fat::Region;

/// Devices of one file system kept at most.
pub const MAX_DEVICES: usize = 64;
/// Files of a folder read as disk images at most, looking for devices.
pub const MAX_PROBED: usize = 256;
/// The smallest volume that can hold a Btrfs superblock.
const MIN_DEVICE: u64 = SUPERBLOCK_OFFSETS[0] + SUPERBLOCK_SIZE as u64;

/// The error of a read from devices that were not found (one, or for a
/// rebuild from parity, those of its row that were not found).
#[derive(Debug)]
pub struct MissingDevice {
    /// Sorted, each once, at least one.
    pub devids: Vec<u64>,
}

impl fmt::Display for MissingDevice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            &crate::i18n::ngettext(
                // Translators: {devids} is a list of device numbers (disks or
                // partitions) of a Btrfs file system, such as "2" or "2, 3".
                "device {devids} of this Btrfs file system is missing",
                "devices {devids} of this Btrfs file system are missing",
                self.devids.len() as u64,
            )
            .fill(&[("devids", &devid_list(&self.devids))]),
        )
    }
}

impl std::error::Error for MissingDevice {}

/// Device ids for messages: "2" or "2, 3".
pub fn devid_list(devids: &[u64]) -> String {
    devids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The error of a read from the devices `devids` (at least one), which were
/// not found.
pub fn missing_devices(mut devids: Vec<u64>) -> io::Error {
    devids.sort_unstable();
    devids.dedup();
    io::Error::new(io::ErrorKind::NotFound, MissingDevice { devids })
}

fn missing(devid: u64) -> io::Error {
    missing_devices(vec![devid])
}

/// The devices whose absence failed `error`, if that is why it failed.
pub fn missing_devids(error: &io::Error) -> Option<&[u64]> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<MissingDevice>())
        .map(|missing| missing.devids.as_slice())
}

/// The refusal of a read whose copies all lie on the missing devices
/// `devids`.
pub fn missing_refusal(devids: &[u64]) -> DiskError {
    let list = devid_list(devids);
    Refusal {
        category: Category::Incomplete,
        message: crate::i18n::ngettext(
            // Translators: {devids} is a list of device numbers of a Btrfs
            // file system, such as "2" or "2, 3".
            "device {devids} of this Btrfs file system is missing, and folders are stored on it",
            "devices {devids} of this Btrfs file system are missing, and folders are stored on them",
            devids.len() as u64,
        )
        .fill(&[("devids", &list)]),
        items: devids
            .iter()
            .map(|devid| Item::new("missing devid", devid.to_string()))
            .collect(),
        facts: Vec::new(),
    }
    .into()
}

/// A volume of another image file.
pub struct ImageVolume {
    path: PathBuf,
    file: PinnedFile,
    disk: Disk,
    region: Region,
}

impl fmt::Debug for ImageVolume {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ImageVolume")
            .field("path", &self.path)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl ImageVolume {
    fn open(&self) -> Box<dyn ReadSeek + Send> {
        Box::new(VolumeReader::new(
            self.disk.reader(self.file.reader()),
            self.region,
        ))
    }
}

/// Where a device lies.
#[derive(Clone, Debug)]
pub enum Place {
    /// A region of the disk of the volume the file system is opened from (a
    /// partition of the same image, or the whole disk).
    Region(Region),
    /// A volume of another image file in the image's folder.
    Image(Arc<ImageVolume>),
}

/// A device found.
#[derive(Clone, Debug)]
pub struct Device {
    pub devid: u64,
    pub uuid: [u8; 16],
    pub len: u64,
    pub place: Place,
}

impl Device {
    /// Where it is, for messages: the folder of its partition in the image,
    /// or its file.
    fn location(&self, folders: &[(Region, String)]) -> String {
        match &self.place {
            Place::Region(region) => folders
                .iter()
                .find(|(other, _)| other == region)
                .map(|(_, folder)| folder.clone())
                .unwrap_or_default(),
            Place::Image(image) => image.path.display().to_string(),
        }
    }
}

/// The devices of one file system found for a volume: the volume itself
/// (`primary`, the lowest device id in its image) and the others found.
#[derive(Debug)]
pub struct Devices {
    pub fsid: [u8; 16],
    pub label: Option<String>,
    pub generation: u64,
    pub num_devices: u64,
    pub primary: u64,
    /// Sorted by device id, each id once.
    found: Vec<Device>,
}

impl PartialEq for Devices {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Devices {}

impl Devices {
    /// The device `devid`, if it was found.
    pub fn get(&self, devid: u64) -> Option<&Device> {
        self.found
            .binary_search_by_key(&devid, |device| device.devid)
            .ok()
            .map(|at| &self.found[at])
    }

    pub fn devices(&self) -> &[Device] {
        &self.found
    }

    /// Whether fewer devices were found than the file system has.
    fn incomplete(&self) -> bool {
        (self.found.len() as u64) < self.num_devices && self.found.len() < MAX_DEVICES
    }

    /// The region of the volume the file system is opened from.
    pub fn primary_region(&self) -> Option<Region> {
        match self.get(self.primary)?.place {
            Place::Region(region) => Some(region),
            Place::Image(_) => None,
        }
    }
}

/// How the devices of a file system are reached from the reader given to it.
#[derive(Clone, Debug)]
pub enum Layout {
    /// The reader is the device `devid` (`len` bytes); others are missing.
    Single { devid: u64, len: u64 },
    /// The reader is the disk below the devices' regions ([`Devices`]).
    Several(Arc<Devices>),
}

impl Layout {
    /// The size of the device `devid`, if it was found.
    pub fn size(&self, devid: u64) -> Option<u64> {
        match self {
            Self::Single { devid: own, len } => (*own == devid).then_some(*len),
            Self::Several(devices) => devices.get(devid).map(|device| device.len),
        }
    }
}

/// A layout of the devices `(devid, offset, len)` lying in one disk, for
/// tests.
#[cfg(test)]
pub fn test_layout(devices: Vec<(u64, u64, u64)>) -> Layout {
    let mut found: Vec<Device> = devices
        .into_iter()
        .map(|(devid, offset, len)| Device {
            devid,
            uuid: [0; 16],
            len,
            place: Place::Region(Region { offset, len }),
        })
        .collect();
    found.sort_by_key(|device| device.devid);
    Layout::Several(Arc::new(Devices {
        fsid: [0; 16],
        label: None,
        generation: 1,
        num_devices: found.len() as u64,
        primary: found.first().map_or(0, |device| device.devid),
        found,
    }))
}

/// Reads the devices of a file system ([`Layout`]) from `base`.
pub struct DeviceReader<R> {
    base: R,
    layout: Layout,
    /// The volumes of other image files opened so far, by device id.
    opened: Vec<(u64, Box<dyn ReadSeek + Send>)>,
}

impl<R: Read + Seek> DeviceReader<R> {
    pub fn new(base: R, layout: Layout) -> Self {
        Self {
            base,
            layout,
            opened: Vec::new(),
        }
    }

    /// Reads `buffer.len()` bytes at `offset` of the device `devid`.
    pub fn read(&mut self, devid: u64, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let outside = || {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "a Btrfs read lies outside its device",
            )
        };
        let end = offset
            .checked_add(buffer.len() as u64)
            .ok_or_else(outside)?;
        let (start, image) = match &self.layout {
            Layout::Single { devid: own, len } => {
                if *own != devid {
                    return Err(missing(devid));
                }
                if end > *len {
                    return Err(outside());
                }
                (offset, None)
            }
            Layout::Several(devices) => {
                let device = devices.get(devid).ok_or_else(|| missing(devid))?;
                if end > device.len {
                    return Err(outside());
                }
                match &device.place {
                    // Inside the region (checked above), which lies inside
                    // the disk.
                    Place::Region(region) => (region.offset + offset, None),
                    Place::Image(image) => (offset, Some(image.clone())),
                }
            }
        };
        let Some(image) = image else {
            self.base.seek(SeekFrom::Start(start))?;
            return self.base.read_exact(buffer);
        };
        let at = if let Some(at) = self.opened.iter().position(|(id, _)| *id == devid) {
            at
        } else {
            self.opened.push((devid, image.open()));
            self.opened.len() - 1
        };
        let reader = &mut self.opened[at].1;
        reader.seek(SeekFrom::Start(start))?;
        reader.read_exact(buffer)
    }
}

/// What a device's superblock says.
struct Member {
    superblock: Superblock,
    len: u64,
}

/// The superblock of the volume `volume` of `disk`, when it is a Btrfs
/// volume (by its driver) lying directly on the disk that can be read.
fn member<R: Read + Seek + ?Sized>(disk: &mut R, volume: &Volume) -> Option<Member> {
    let is_btrfs = volume
        .file_system
        .driver()
        .map(super::super::filesystem::FsDriver::id)
        == Some("btrfs");
    if !is_btrfs
        || !volume.layers.is_empty()
        || volume.group.is_some()
        || volume.region.len < MIN_DEVICE
        || volume
            .partition
            .as_ref()
            .is_some_and(|partition| partition.beyond_end)
    {
        return None;
    }
    let mut reader = volume.reader(&mut *disk);
    let superblock = superblock(&mut reader, volume.region.len).ok()?;
    Some(Member {
        superblock,
        len: volume.region.len,
    })
}

/// The error of a device id found twice (at `first` and `second`).
fn twice(devid: u64, first: &str, second: &str) -> Refusal {
    Refusal {
        category: Category::Damaged,
        // Translators: {devid} is the number of a device of a Btrfs file
        // system; {first} and {second} are partitions of a disk image or
        // image files.
        message: gettext(
            "device {devid} of this Btrfs file system is in two places: {first} and {second}",
        )
        .fill(&[("devid", &devid), ("first", &first), ("second", &second)]),
        items: vec![
            Item::new("devid", devid.to_string()),
            Item::new("device", first),
            Item::new("device", second),
        ],
        facts: Vec::new(),
    }
}

/// Marks `volume` unreadable with `refusal`.
fn refuse(volume: &mut Volume, refusal: Refusal) {
    volume.unreadable = Some(refusal.message.clone());
    volume.refusal = Some(Box::new(refusal));
    volume.devices = None;
}

/// Groups the Btrfs volumes of `volumes` (of `disk`) whose file system spans
/// several devices: the one with the lowest device id gets the [`Devices`]
/// found; the others say where it is listed.
pub fn assemble<R: Read + Seek + ?Sized>(disk: &mut R, volumes: &mut [Volume]) {
    let mut members: Vec<(usize, Member)> = volumes
        .iter()
        .enumerate()
        .filter_map(|(index, volume)| {
            let member = member(disk, volume)?;
            (member.superblock.num_devices > 1).then_some((index, member))
        })
        .collect();
    members
        .sort_by_key(|(index, member)| (member.superblock.fsid, member.superblock.devid, *index));
    let folders: Vec<(Region, String)> = volumes
        .iter()
        .map(|volume| (volume.region, volume.folder.clone()))
        .collect();
    for group in members.chunk_by(|(_, a), (_, b)| a.superblock.fsid == b.superblock.fsid) {
        let newest = group
            .iter()
            .map(|(_, member)| member.superblock.generation)
            .max()
            .unwrap_or(0);
        let current: Vec<&(usize, Member)> = group
            .iter()
            .filter(|(_, member)| member.superblock.generation == newest)
            .take(MAX_DEVICES)
            .collect();
        let Some(head) = current.first() else {
            continue;
        };
        let (primary, first) = (head.0, &head.1);
        let duplicate = current
            .windows(2)
            .find(|pair| pair[0].1.superblock.devid == pair[1].1.superblock.devid);
        if let Some(pair) = duplicate {
            let refusal = twice(
                pair[0].1.superblock.devid,
                &volumes[pair[0].0].folder,
                &volumes[pair[1].0].folder,
            );
            for (index, _) in group {
                refuse(&mut volumes[*index], refusal.clone());
            }
            continue;
        }
        let devices = Devices {
            fsid: first.superblock.fsid,
            label: first.superblock.label.clone(),
            generation: newest,
            num_devices: first.superblock.num_devices,
            primary: first.superblock.devid,
            found: current
                .iter()
                .map(|(index, member)| Device {
                    devid: member.superblock.devid,
                    uuid: member.superblock.dev_uuid,
                    len: member.len,
                    place: Place::Region(volumes[*index].region),
                })
                .collect(),
        };
        let listed = folders[primary].1.clone();
        let label = devices.label.clone();
        volumes[primary].devices = Some(Arc::new(devices));
        for (index, _) in group {
            if *index == primary {
                continue;
            }
            let message = match &label {
                // Translators: shown for a partition of a disk image that
                // holds a device of a Btrfs file system listed under another
                // partition; {label} is the file system's label, {folder}
                // the folder of that partition.
                Some(label) => gettext("Part of Btrfs {label}, see {folder}")
                    .fill(&[("label", label), ("folder", &listed)]),
                // Translators: as above, for a file system without a label.
                None => gettext("Part of a Btrfs file system, see {folder}")
                    .fill(&[("folder", &listed)]),
            };
            refuse(
                &mut volumes[*index],
                Refusal {
                    category: Category::NoFiles,
                    message,
                    items: vec![Item::new("listed under", listed.clone())],
                    facts: Vec::new(),
                },
            );
        }
    }
}

/// Opens `path` for reading without blocking on special files and without
/// following a symbolic link (Linux; elsewhere the checks after opening
/// catch a file that changed).
fn open_nofollow(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW;
        options.custom_flags(flags.bits().cast_signed());
    }
    options.open(path)
}

/// The regular file at `path` (not a link), opened and checked to be the
/// same file after opening: the file, its size and identity; `None` when it
/// is not one.
fn open_regular(path: &Path) -> Option<(File, u64, FileId)> {
    let before = fs::symlink_metadata(path).ok()?;
    if !before.file_type().is_file() {
        return None;
    }
    let id = FileId::of(path, &before).ok()?;
    let file = open_nofollow(path).ok()?;
    let after = file.metadata().ok()?;
    if !after.is_file() || after.len() != before.len() {
        return None;
    }
    if FileId::of_file(&file).ok()? != id {
        return None;
    }
    Some((file, after.len(), id))
}

/// The container `file` (`len` bytes) is, by its first and last bytes and
/// those at [`DEEP_AT`].
fn probe(file: &PinnedFile, len: u64) -> Option<ContainerKind> {
    let mut reader = file.reader();
    let mut read = |at: u64, count: usize| -> Option<Vec<u8>> {
        let count = usize::try_from(len.checked_sub(at)?)
            .unwrap_or(count)
            .min(count);
        let mut bytes = vec![0; count];
        reader.seek(SeekFrom::Start(at)).ok()?;
        reader.read_exact(&mut bytes).ok()?;
        Some(bytes)
    };
    let head = read(0, HEAD_BYTES)?;
    let tail = read(len.saturating_sub(TAIL_BYTES as u64), TAIL_BYTES)?;
    let deep = if len >= DEEP_AT + DEEP_BYTES as u64 {
        read(DEEP_AT, DEEP_BYTES)?
    } else {
        Vec::new()
    };
    probe_with(&head, &tail, &deep, len)
}

/// A device found in another file.
struct Found {
    /// The [`Devices`] it belongs to (by index in the caller's list).
    set: usize,
    device: Device,
}

/// The Btrfs devices in the image file `path` (an open regular file) whose
/// file system is one of `wanted` and that are still missing there.
fn devices_in(path: &Path, file: &PinnedFile, len: u64, wanted: &[Arc<Devices>]) -> Vec<Found> {
    let Some(kind) = probe(file, len) else {
        return Vec::new();
    };
    let siblings = Siblings::of(path);
    let Ok((image, mut disk)) =
        DiskImage::open_with(file.reader(), len, kind, siblings.as_ref(), FILE_SYSTEMS)
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for volume in &image.volumes {
        let Some(member) = member(&mut disk, volume) else {
            continue;
        };
        let superblock = &member.superblock;
        let set = wanted.iter().position(|devices| {
            devices.fsid == superblock.fsid
                && devices.generation == superblock.generation
                && devices.get(superblock.devid).is_none()
        });
        if let Some(set) = set {
            found.push(Found {
                set,
                device: Device {
                    devid: superblock.devid,
                    uuid: superblock.dev_uuid,
                    len: member.len,
                    place: Place::Image(Arc::new(ImageVolume {
                        path: path.to_path_buf(),
                        file: file.clone(),
                        disk: image.disk.clone(),
                        region: volume.region,
                    })),
                },
            });
        }
    }
    found
}

/// Looks for the devices of the Btrfs file systems of `volumes` (of the
/// local image `image`) that are not in the image, in the other files of its
/// folder (see the module comment). A device id found twice refuses its
/// volume.
pub fn find_devices(
    image: &Path,
    volumes: &mut [Volume],
    cancel: &CancelToken,
) -> Result<(), DiskError> {
    let wanted: Vec<(usize, Arc<Devices>)> = volumes
        .iter()
        .enumerate()
        .filter_map(|(index, volume)| {
            let devices = volume.devices.as_ref()?;
            devices.incomplete().then(|| (index, devices.clone()))
        })
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let Some(siblings) = Siblings::of(image) else {
        return Ok(());
    };
    let dir = siblings.dir();
    let mut seen: Vec<FileId> = Vec::new();
    if let Ok(metadata) = fs::metadata(image)
        && let Ok(id) = FileId::of(image, &metadata)
    {
        seen.push(id);
    }
    let own = image.file_name();
    let mut names: Vec<std::ffi::OsString> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .take(MAX_FOLDER_SCAN)
            .filter_map(|entry| Some(entry.ok()?.file_name()))
            .filter(|name| Some(name.as_os_str()) != own)
            .collect(),
        Err(_) => return Ok(()),
    };
    names.sort();
    let sets: Vec<Arc<Devices>> = wanted.iter().map(|(_, devices)| devices.clone()).collect();
    let mut found: Vec<Found> = Vec::new();
    let mut probed = 0;
    for name in names {
        if cancel.is_cancelled() {
            return Err(DiskError::Cancelled);
        }
        if probed >= MAX_PROBED || found.len() >= MAX_DEVICES {
            break;
        }
        let path = dir.join(&name);
        let Some((file, len, id)) = open_regular(&path) else {
            continue;
        };
        if len < MIN_DEVICE || seen.contains(&id) {
            continue;
        }
        seen.push(id);
        probed += 1;
        found.extend(devices_in(&path, &PinnedFile::new(file), len, &sets));
    }
    for (set, (index, devices)) in wanted.into_iter().enumerate() {
        let mut more: Vec<Device> = found
            .iter()
            .filter(|found| found.set == set)
            .map(|found| found.device.clone())
            .collect();
        if more.is_empty() {
            continue;
        }
        more.sort_by_key(|device| device.devid);
        if let Some(pair) = more.windows(2).find(|pair| pair[0].devid == pair[1].devid) {
            let refusal = twice(
                pair[0].devid,
                &pair[0].location(&[]),
                &pair[1].location(&[]),
            );
            refuse(&mut volumes[index], refusal);
            continue;
        }
        let mut all = devices.found.clone();
        all.extend(more);
        all.sort_by_key(|device| device.devid);
        all.truncate(MAX_DEVICES);
        volumes[index].devices = Some(Arc::new(Devices {
            fsid: devices.fsid,
            label: devices.label.clone(),
            generation: devices.generation,
            num_devices: devices.num_devices,
            primary: devices.primary,
            found: all,
        }));
    }
    Ok(())
}
