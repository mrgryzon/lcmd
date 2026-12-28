//! Why a volume of a disk image (or the whole image) cannot be browsed, as
//! data instead of one sentence: [`VolumeDiagnosis`] says which file system
//! it is (or, for an unknown one, what was probed and the first bytes), which
//! signature matched where, the fields of its superblock or boot sector
//! ([`Fact`]), and what exactly blocks the display ([`Category`] with the
//! [`Item`]s: feature flags with their raw values, a profile, a revision), next
//! to the reader's own error text. The panel shows it as a page with a "Copy
//! details" report ([`VolumeDiagnosis::report`]) that is meant for bug
//! reports and for implementing what is missing; the quick view lists it.
//!
//! File system readers report refusals in this form ([`Refusal`], carried by
//! [`DiskError::Refused`]); every other error is classified from its kind
//! ([`classify`]). Everything here reads only the bytes the identifiers read
//! already (the first [`IDENTIFY_BYTES`]), plus a few small ranges at known
//! offsets for signatures that lie further in (the ISO 9660 descriptor at 32
//! KiB, `ReiserFS` and Btrfs at 64 KiB, ZFS uberblocks at 128 KiB); nothing
//! of an unsupported format is parsed beyond its signature and a few header
//! fields.
use std::io::{self, Read, Seek};

pub use lcmd_vfs::diagnosis::{
    Category, Evidence, Fact, ImageFacts, Item, ParentProblem, PartitionFacts, Probed, Scheme,
    Scope, SplitProblem, VolumeDiagnosis, hex,
};

use crate::i18n::gettext;
use crate::n_;

use super::filesystem::{FsDriver, IDENTIFY_BYTES, Recognised, VolumeProbe};
use super::partition::PartitionType;
use super::{DiskError, FILE_SYSTEMS, FileSystem, Volume, container::ContainerKind};

/// The facts of the `kind` image `reader` of `len` bytes (header fields
/// only; a damaged header gives few).
pub fn image_facts<R: Read + Seek + ?Sized>(
    kind: ContainerKind,
    reader: &mut R,
    len: u64,
) -> ImageFacts {
    let info = super::describe::container_info(kind, reader, len);
    let mut facts = Vec::new();
    if let Some(version) = info.version {
        facts.push(Fact::new(n_!("Version"), version));
    }
    if let Some(variant) = info.variant {
        facts.push(Fact::new(n_!("Type"), variant));
    }
    if let Some(block) = info.block_bytes.filter(|block| *block > 0) {
        facts.push(Fact::new(n_!("Block size"), format!("{block} bytes")));
    }
    if let Some(compression) = info.compression {
        facts.push(Fact::new(n_!("Compression"), compression));
    }
    if !info.notes.is_empty() {
        facts.push(Fact::new(n_!("Flags"), info.notes.join(", ")));
    }
    if let Some(parent) = info.parent {
        facts.push(Fact::new(n_!("Parent image"), parent));
    }
    facts.push(Fact::new(n_!("Size of the file"), format!("{len} bytes")));
    ImageFacts {
        format: kind.container().label(),
        kind: kind.kind(),
        facts,
        virtual_size: None,
    }
}

/// A refusal of a file system reader, with what it knows: carried by
/// [`DiskError::Refused`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub category: Category,
    /// The reader's own text (translated).
    pub message: String,
    /// What blocks reading, with raw values.
    pub items: Vec<Item>,
    /// Fields the reader read on the way.
    pub facts: Vec<Fact>,
}

impl Refusal {
    /// A volume that uses features the reader does not support.
    pub fn features(message: String, items: Vec<Item>) -> Self {
        Self {
            category: Category::Features,
            message,
            items,
            facts: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_facts(mut self, facts: Vec<Fact>) -> Self {
        self.facts = facts;
        self
    }
}

impl From<Refusal> for DiskError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(Box::new(refusal))
    }
}

/// A magic number of a file system, probed at a fixed offset of the volume.
#[derive(Clone, Copy, Debug)]
struct Signature {
    name: &'static str,
    offset: u64,
    magic: &'static [u8],
    /// What a match is recognised as (none: the file system has a driver or
    /// is looked at on its own).
    recognised: Option<Recognised>,
}

const fn sig(
    name: &'static str,
    offset: u64,
    magic: &'static [u8],
    recognised: Option<Recognised>,
) -> Signature {
    Signature {
        name,
        offset,
        magic,
        recognised,
    }
}

/// The signatures probed, in the order they are recognised.
const SIGNATURES: &[Signature] = &[
    sig("NTFS", 3, b"NTFS    ", None),
    sig("exFAT", 3, b"EXFAT   ", None),
    sig("BitLocker", 3, b"-FVE-FS-", Some(Recognised::BitLocker)),
    sig("ReFS", 3, b"ReFS\0\0\0\0", Some(Recognised::ReFs)),
    sig("LUKS", 0, b"LUKS\xBA\xBE", None),
    sig("XFS", 0, b"XFSB", None),
    sig("SquashFS", 0, b"hsqs", None),
    sig("LVM2", 512, b"LABELONE", Some(Recognised::Lvm2)),
    sig("ext2/3/4", 1080, &[0x53, 0xEF], None),
    sig("HFS+", 1024, b"H+", None),
    sig("HFSX", 1024, b"HX", None),
    sig("HFS", 1024, b"BD", Some(Recognised::Hfs)),
    sig(
        "F2FS",
        1024,
        &[0x10, 0x20, 0xF5, 0xF2],
        Some(Recognised::F2fs),
    ),
    sig("APFS", 32, b"NXSB", Some(Recognised::Apfs)),
    sig("swap", 4086, b"SWAPSPACE2", None),
    sig("swap (version 1)", 4086, b"SWAP-SPACE", None),
    sig(
        "Linux RAID member",
        4096,
        &[0xFC, 0x4E, 0x2B, 0xA9],
        Some(Recognised::RaidMember),
    ),
    sig("JFS", 0x8000, b"JFS1", Some(Recognised::Jfs)),
    sig("ISO 9660", 0x8001, b"CD001", Some(Recognised::Iso9660)),
    sig(
        "ReiserFS",
        0x1_0034,
        b"ReIsEr2Fs",
        Some(Recognised::ReiserFs),
    ),
    sig(
        "ReiserFS 3.5",
        0x1_0034,
        b"ReIsErFs",
        Some(Recognised::ReiserFs),
    ),
    sig(
        "ReiserFS journal",
        0x1_0034,
        b"ReIsEr3Fs",
        Some(Recognised::ReiserFs),
    ),
    sig("Btrfs", 0x1_0040, b"_BHRfS_M", None),
    sig(
        "UFS1",
        9564,
        &[0x54, 0x19, 0x01, 0x00],
        Some(Recognised::Ufs),
    ),
    sig(
        "UFS2",
        66908,
        &[0x19, 0x01, 0x54, 0x19],
        Some(Recognised::Ufs),
    ),
];
/// Where the uberblocks of a ZFS label start, and the magic of each (either
/// byte order).
const ZFS_UBERBLOCKS: u64 = 0x2_0000;
const ZFS_MAGIC: u64 = 0x00ba_b10c;
/// How many bytes of the first uberblocks are looked at.
const ZFS_BYTES: usize = 4096;
/// The first bytes of an unknown volume shown.
const FIRST_BYTES: usize = 32;

/// The bytes at `offset` of the volume when they are the magic of `signature`.
fn matches(probe: &mut VolumeProbe<'_>, signature: &Signature) -> io::Result<bool> {
    let len = signature.magic.len();
    let Ok(start) = usize::try_from(signature.offset) else {
        return Ok(false);
    };
    if let Some(bytes) = probe.head().get(start..start + len) {
        return Ok(bytes == signature.magic);
    }
    let mut bytes = vec![0; len];
    Ok(probe.read_at(signature.offset, &mut bytes)? && bytes == signature.magic)
}

/// The slot of the first ZFS uberblock in `bytes` (the 4 KiB at
/// [`ZFS_UBERBLOCKS`]) and whether it is big-endian, if one is there: slots are
/// 1 KiB at least.
fn zfs_uberblock(bytes: &[u8]) -> Option<(usize, bool)> {
    (0..bytes.len() / 1024).find_map(|slot| {
        let at = slot * 1024;
        let magic = u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
        let swapped = u64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
        if magic == ZFS_MAGIC {
            Some((slot, false))
        } else if swapped == ZFS_MAGIC {
            Some((slot, true))
        } else {
            None
        }
    })
}

fn zfs_bytes(probe: &mut VolumeProbe<'_>) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = vec![0; ZFS_BYTES];
    Ok(probe.read_at(ZFS_UBERBLOCKS, &mut bytes)?.then_some(bytes))
}

/// The file systems of the other signatures (those without a driver of their
/// own), for [`Recognised::identify`].
pub(super) fn recognise_more(probe: &mut VolumeProbe<'_>) -> io::Result<Option<Recognised>> {
    for signature in SIGNATURES {
        if let Some(recognised) = signature.recognised
            && matches(probe, signature)?
        {
            return Ok(Some(recognised));
        }
    }
    if let Some(bytes) = zfs_bytes(probe)?
        && zfs_uberblock(&bytes).is_some()
    {
        return Ok(Some(Recognised::Zfs));
    }
    Ok(None)
}

/// Every signature in the volume.
fn evidence(probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Evidence>> {
    let mut found = Vec::new();
    for signature in SIGNATURES {
        if matches(probe, signature)? {
            found.push(Evidence {
                name: signature.name,
                offset: signature.offset,
                bytes: signature.magic.to_vec(),
            });
        }
    }
    if let Some(bytes) = zfs_bytes(probe)?
        && let Some((slot, _)) = zfs_uberblock(&bytes)
    {
        let at = slot * 1024;
        found.push(Evidence {
            name: "ZFS uberblock",
            offset: ZFS_UBERBLOCKS + at as u64,
            bytes: bytes[at..at + 8].to_vec(),
        });
    }
    Ok(found)
}

/// The signatures probed for an unknown volume.
fn probed() -> Vec<Probed> {
    let mut list: Vec<Probed> = SIGNATURES
        .iter()
        .map(|signature| Probed {
            name: signature.name,
            offset: signature.offset,
        })
        .collect();
    list.push(Probed {
        name: "ZFS uberblock",
        offset: ZFS_UBERBLOCKS,
    });
    list
}

/// Refusals of images, by their message: what the image has that is not read.
const IMAGE_FEATURES: &[(&str, &str)] = &[
    (
        super::ESX_EXTENT_MESSAGE,
        "VMDK ESXi snapshot extent (seSparse, vmfsSparse) opened without its descriptor",
    ),
    (
        super::SESPARSE_JOURNAL_MESSAGE,
        "VMDK seSparse journal not replayed",
    ),
    (
        super::DEVICE_MESSAGE,
        "VMDK physical disk or raw device mapping extent",
    ),
    (
        super::SPLIT_IN_ARCHIVE_MESSAGE,
        "VMDK extents in other files (image inside an archive)",
    ),
];

/// How an error of reading a volume or an image is told: its category, the
/// reader's text, the items and facts it carries.
pub fn classify(error: &DiskError) -> Refusal {
    match error {
        DiskError::Refused(refusal) => (**refusal).clone(),
        DiskError::Io(error) => Refusal {
            category: Category::Io,
            message: error.to_string(),
            items: Vec::new(),
            facts: Vec::new(),
        },
        DiskError::Cancelled => Refusal {
            category: Category::Io,
            message: gettext("reading was cancelled"),
            items: Vec::new(),
            facts: Vec::new(),
        },
        DiskError::Unsupported(reason) => Refusal::features(gettext(reason), Vec::new()),
        DiskError::Invalid(reason) => {
            let named = IMAGE_FEATURES.iter().find(|(message, _)| message == reason);
            let unsupported = named.is_some()
                || reason.starts_with("unsupported ")
                || reason.contains("not supported")
                || reason.contains("is needed");
            Refusal {
                category: if unsupported {
                    Category::Features
                } else {
                    Category::Damaged
                },
                message: gettext(reason),
                items: if unsupported {
                    vec![Item::named(named.map_or_else(
                        || reason.to_string(),
                        |(_, item)| (*item).to_owned(),
                    ))]
                } else {
                    Vec::new()
                },
                facts: Vec::new(),
            }
        }
    }
}

fn partition_facts(volume: &Volume) -> Option<PartitionFacts> {
    let partition = volume.partition.as_ref()?;
    Some(PartitionFacts {
        table: match partition.kind {
            PartitionType::Mbr(_) => Scheme::Mbr,
            PartitionType::Gpt(_) => Scheme::Gpt,
        },
        number: partition.number,
        type_id: partition.kind.id(),
        type_name: partition.kind.known_name(),
        name: partition.name.clone(),
        attributes: partition.attributes,
        start: partition.start,
        size: partition.len,
        beyond_end: partition.beyond_end,
    })
}

/// The driver in [`FILE_SYSTEMS`] for a file system that is recognised by
/// signature only (its facts are read by the driver's own code).
fn driver_for(recognised: Recognised) -> Option<&'static dyn FsDriver> {
    let id = match recognised {
        Recognised::Ntfs => "ntfs",
        Recognised::ExFat => "exfat",
        Recognised::Ext2 | Recognised::Ext3 | Recognised::Ext4 => "ext",
        Recognised::Btrfs => "btrfs",
        _ => return None,
    };
    FILE_SYSTEMS
        .iter()
        .copied()
        .find(|driver| driver.id() == id)
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn le64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// A NUL-terminated ASCII text field, `None` when empty or not printable.
fn text(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    let field = &bytes[..end];
    (!field.is_empty() && field.iter().all(|byte| (0x20..0x7F).contains(byte)))
        .then(|| String::from_utf8_lossy(field).trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// The fields of the superblock of a file system recognised by signature,
/// from the bytes the probe holds.
fn recognised_facts(recognised: Recognised, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
    let head = probe.head().to_vec();
    let mut facts = Vec::new();
    match recognised {
        Recognised::F2fs => {
            if let (Some(major), Some(minor)) = (le16(&head, 1028), le16(&head, 1030)) {
                facts.push(Fact::new(n_!("Version"), format!("{major}.{minor}")));
            }
            if let Some(log) = le32(&head, 1024 + 0x10).filter(|log| *log < 32) {
                facts.push(Fact::new(
                    n_!("Block size"),
                    format!("{} bytes", 1_u64 << log),
                ));
            }
        }
        Recognised::Zfs => {
            if let Some(bytes) = zfs_bytes(probe)?
                && let Some((slot, big)) = zfs_uberblock(&bytes)
            {
                let at = slot * 1024;
                let read = |at: usize| {
                    if big {
                        be64(&bytes, at)
                    } else {
                        le64(&bytes, at)
                    }
                };
                if let Some(version) = read(at + 8) {
                    facts.push(Fact::new(n_!("Pool version"), version.to_string()));
                }
                if let Some(txg) = read(at + 16) {
                    facts.push(Fact::new(n_!("Transaction group"), txg.to_string()));
                }
                facts.push(Fact::new(
                    n_!("Byte order"),
                    if big { "big-endian" } else { "little-endian" },
                ));
            }
        }
        Recognised::Luks => facts.extend(luks_facts(&head, probe)?),
        Recognised::Swap => {
            let version = if head.get(4086..4096) == Some(b"SWAPSPACE2") {
                2
            } else {
                1
            };
            facts.push(Fact::new(n_!("Version"), version.to_string()));
        }
        Recognised::HfsPlus => {
            if let Some(version) = be16(&head, 1026) {
                facts.push(Fact::new(n_!("Version"), version.to_string()));
            }
            if let Some(size) = be32(&head, 1024 + 0x28) {
                facts.push(Fact::new(n_!("Block size"), format!("{size} bytes")));
            }
        }
        Recognised::Apfs => {
            if let Some(size) = le32(&head, 36) {
                facts.push(Fact::new(n_!("Block size"), format!("{size} bytes")));
            }
        }
        Recognised::BitLocker => {
            let found = super::crypt::bitlocker::facts(probe)?;
            if found.is_empty()
                && let Some(sector) = le16(&head, 11)
            {
                facts.push(Fact::new(n_!("Sector size"), format!("{sector} bytes")));
            }
            facts.extend(found);
        }
        Recognised::Lvm2 => {
            if let Some(kind) = head.get(536..544).and_then(text) {
                facts.push(Fact::new(n_!("Format"), kind));
            }
        }
        Recognised::Jfs => {
            let mut bytes = [0; 8];
            if probe.read_at(0x8000, &mut bytes)?
                && let Some(version) = le32(&bytes, 4)
            {
                facts.push(Fact::new(n_!("Version"), version.to_string()));
            }
        }
        Recognised::ReiserFs => {
            let mut bytes = [0; 0x30];
            if probe.read_at(0x1_0000, &mut bytes)?
                && let Some(size) = le16(&bytes, 0x2C)
            {
                facts.push(Fact::new(n_!("Block size"), format!("{size} bytes")));
            }
        }
        Recognised::Iso9660 => {
            let mut bytes = [0; 48];
            if probe.read_at(0x8000, &mut bytes)? {
                if let Some(system) = text(&bytes[8..40]) {
                    facts.push(Fact::new(n_!("System identifier"), system));
                }
                if let Some(volume) = text(&bytes[40..48]) {
                    facts.push(Fact::new(n_!("Volume identifier"), volume));
                }
            }
        }
        _ => {}
    }
    Ok(facts)
}

/// The version and cipher of a LUKS header: LUKS1 stores the cipher in the
/// header, LUKS2 in its JSON area (looked for in its first 4 KiB).
fn luks_facts(head: &[u8], probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
    let mut facts = Vec::new();
    let Some(version) = be16(head, 6) else {
        return Ok(facts);
    };
    facts.push(Fact::new(n_!("Version"), version.to_string()));
    if version == 1 {
        if let Some(cipher) = head.get(8..40).and_then(text) {
            facts.push(Fact::new(n_!("Cipher"), cipher));
        }
        if let Some(mode) = head.get(40..72).and_then(text) {
            facts.push(Fact::new(n_!("Cipher mode"), mode));
        }
        if let Some(hash) = head.get(72..104).and_then(text) {
            facts.push(Fact::new(n_!("Hash"), hash));
        }
    } else if version == 2 {
        let mut json = vec![0; 4096];
        if probe.read_at(4096, &mut json)? {
            let json = String::from_utf8_lossy(&json);
            let cipher = json
                .split("\"encryption\":\"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .filter(|cipher| cipher.len() < 64 && cipher.is_ascii());
            if let Some(cipher) = cipher {
                facts.push(Fact::new(n_!("Cipher"), cipher));
            }
        }
    }
    Ok(facts)
}

/// The category of a volume that was refused without an error of a reader,
/// from what it is.
fn category_of(file_system: &FileSystem, beyond_end: bool) -> Category {
    match file_system {
        _ if beyond_end => Category::Damaged,
        FileSystem::Unknown => Category::Unrecognised,
        FileSystem::Recognised(Recognised::Swap) => Category::NoFiles,
        FileSystem::Recognised(Recognised::Luks | Recognised::BitLocker)
        | FileSystem::Encrypted { .. } => Category::Encrypted,
        FileSystem::Recognised(_) | FileSystem::Readable { .. } | FileSystem::Group { .. } => {
            Category::NotSupported
        }
    }
}

/// Diagnoses the volume `volume` of `disk` (the logical disk): why it cannot
/// be browsed (`error` is what its reader said; `None` for a volume that was
/// refused without opening it, whose reason is `volume.unreadable`). Reads the
/// first [`IDENTIFY_BYTES`] of the volume and a few small ranges; reading
/// failures only leave facts out.
pub fn diagnose<R: Read + Seek + ?Sized>(
    disk: &mut R,
    volume: &Volume,
    error: Option<&DiskError>,
) -> VolumeDiagnosis {
    let partition = partition_facts(volume);
    let beyond_end = partition
        .as_ref()
        .is_some_and(|partition| partition.beyond_end);
    let refusal = match (error, &volume.refusal) {
        (Some(error), _) => classify(error),
        (None, Some(refusal)) => (**refusal).clone(),
        (None, None) => Refusal {
            category: category_of(&volume.file_system, beyond_end),
            message: volume.unreadable.clone().unwrap_or_default(),
            items: Vec::new(),
            facts: Vec::new(),
        },
    };
    let mut diagnosis = VolumeDiagnosis {
        scope: Scope::Volume,
        image: None,
        partition,
        layer: volume.logical.as_ref().map(|logical| logical.describe()),
        file_system: volume.file_system.name(),
        driver: volume.file_system.driver().map(FsDriver::id),
        evidence: Vec::new(),
        probed: Vec::new(),
        first_bytes: Vec::new(),
        blank: false,
        facts: Vec::new(),
        category: refusal.category,
        items: refusal.items,
        message: refusal.message,
    };
    if !beyond_end {
        let _ = read_evidence(disk, volume, &mut diagnosis);
    }
    let logical = volume.logical.iter().flat_map(|logical| logical.facts());
    for fact in refusal.facts.into_iter().chain(logical) {
        if !diagnosis
            .facts
            .iter()
            .any(|known| known.label == fact.label)
        {
            diagnosis.facts.push(fact);
        }
    }
    diagnosis
}

/// Fills the evidence and facts of `diagnosis` from the volume's bytes.
fn read_evidence<R: Read + Seek + ?Sized>(
    disk: &mut R,
    volume: &Volume,
    diagnosis: &mut VolumeDiagnosis,
) -> io::Result<()> {
    let region = volume.region;
    let len = usize::try_from(region.len.min(IDENTIFY_BYTES as u64)).unwrap_or(IDENTIFY_BYTES);
    let mut head = vec![0; len];
    let mut reader = volume.reader(&mut *disk);
    reader.read_exact(&mut head)?;
    let mut probe = VolumeProbe::new(&head, region.len, &mut reader);
    diagnosis.evidence = evidence(&mut probe)?;
    let driver = match &volume.file_system {
        FileSystem::Readable { driver, .. } => Some(*driver),
        FileSystem::Recognised(recognised) => driver_for(*recognised),
        FileSystem::Encrypted { .. } | FileSystem::Group { .. } | FileSystem::Unknown => None,
    };
    let recognised = match &volume.file_system {
        FileSystem::Recognised(recognised) => Some(*recognised),
        FileSystem::Encrypted { format, .. } => Some(format.recognised()),
        FileSystem::Group { manager, .. } => Some(manager.recognised()),
        FileSystem::Readable { .. } | FileSystem::Unknown => None,
    };
    if let Some(driver) = driver {
        diagnosis.facts.extend(driver.facts(&mut probe)?);
    } else if let Some(recognised) = recognised {
        diagnosis
            .facts
            .extend(recognised_facts(recognised, &mut probe)?);
    }
    if volume.file_system == FileSystem::Unknown {
        diagnosis.probed = probed();
        diagnosis.first_bytes = head.iter().copied().take(FIRST_BYTES).collect();
        diagnosis.blank = head.iter().all(|byte| *byte == 0);
    }
    Ok(())
}

/// What the header of the encrypted volume `volume` of `disk` says (its
/// format's [`super::crypt::EncryptedVolume::facts`]), without unlocking it;
/// empty for other volumes and when it cannot be read.
pub fn encryption_facts<R: Read + Seek + ?Sized>(disk: &mut R, volume: &Volume) -> Vec<Fact> {
    let FileSystem::Encrypted { format, .. } = volume.file_system else {
        return Vec::new();
    };
    let region = volume.region;
    let len = usize::try_from(region.len.min(IDENTIFY_BYTES as u64)).unwrap_or(IDENTIFY_BYTES);
    let mut head = vec![0; len];
    let mut reader = volume.reader(&mut *disk);
    if reader.read_exact(&mut head).is_err() {
        return Vec::new();
    }
    let mut probe = VolumeProbe::new(&head, region.len, &mut reader);
    format.facts(&mut probe).unwrap_or_default()
}

/// The diagnosis of an image that cannot be opened: what its container says
/// (`image`) and why (`error`).
pub fn diagnose_image(image: ImageFacts, error: &DiskError) -> VolumeDiagnosis {
    let refusal = classify(error);
    VolumeDiagnosis {
        scope: Scope::Image,
        image: Some(image),
        partition: None,
        layer: None,
        file_system: None,
        driver: None,
        evidence: Vec::new(),
        probed: Vec::new(),
        first_bytes: Vec::new(),
        blank: false,
        facts: refusal.facts,
        category: refusal.category,
        items: refusal.items,
        message: refusal.message,
    }
}

#[cfg(test)]
mod tests;
