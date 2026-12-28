//! NTFS volumes of disk images, read with lcmd's own reader ([`super::ntfs`]:
//! boot sector, file records of the master file table, attributes, attribute
//! lists, data runs).
//!
//! The scan reads the master file table in order and builds the tree from the
//! parent references of the file names, as fast NTFS scanners do (one
//! sequential pass over the metadata, in 64 KiB windows); folder indexes
//! (`$I30`) and `$UpCase` are not read. The table is mapped from its own data
//! runs, also when they continue in extension records of a fragmented table
//! ([`MftMap`]). File data is read through the data runs collected once when
//! the file is opened, and what lies past the initialized size reads as zeros.
//! Files compressed by NTFS (LZNT1) are read one compression unit at a time
//! ([`CompressedStream`]); files compressed by Windows (WOF: a reparse point
//! with the provider `FILE`, the data in the `WofCompressedData` stream, which
//! is not listed as a stream of theirs) one chunk at a time ([`WofStream`]:
//! XPRESS4K, XPRESS8K, XPRESS16K, LZX); files deduplicated by Windows Server
//! one chunk at a time from the chunk store of the volume ([`DedupStream`]),
//! whose containers are found once, by the first scan or in one pass over the
//! master file table ([`StoreIndex`]), and read through their own data runs.
//! A damaged file record is left out of the listing, with what only it links.
//!
//! Bare volume images (a partition dump) are claimed by their boot sector
//! ([`FsDriver::bare_volume`]).
//!
//! What is listed: files, folders, hard links (every name of a file), symbolic
//! links, junctions and WSL and NFS symbolic links (as links with their
//! target), WSL and NFS special files and `AF_UNIX` sockets (as special
//! files), with the size of the unnamed data stream, the creation,
//! modification, access and file record change times and the Windows
//! attributes of `$STANDARD_INFORMATION`. Other reparse points (app execution
//! aliases with their program, cloud files and whether their data is on the
//! disk, WOF, WIM-backed, deduplicated and projected files, unknown tags by
//! number) are named in the properties ([`VolumeEntry::reparse`]). Named data
//! streams (alternate data streams such as `Zone.Identifier`) are not listed
//! as entries: [`VolumeFs::extended`] names them with their sizes and
//! [`VolumeFs::open_stream`] reads them (resident, non-resident, sparse or
//! compressed), for the properties and for Unpack. Left out: the system files
//! at the root (`$MFT`, `$LogFile`, …, records 0 to 15), DOS 8.3 names (only
//! Win32 and POSIX names are listed), and records whose parent folder is gone.
//! Sparse files read their holes as zeros, compressed (LZNT1 and WOF) files
//! decompressed, deduplicated files from their chunk store, files encrypted
//! with EFS decrypted one 512-byte block at a time ([`EncryptedLayout`])
//! with the key their `$EFS` stream holds for a certificate the user gave
//! ([`VolumeFs::with_certificates`]; without one their reads fail with
//! [`CertificateNeeded`], which names who they are encrypted for);
//! WIM-backed and online-only cloud files, WOF files of an unknown algorithm
//! and deduplicated files whose reparse point has an unknown layout, are
//! listed but their reads fail and say why. A damaged or missing chunk store
//! fails the deduplicated files that need it, not the listing.
//!
//! A volume that was not unmounted cleanly (a crash or a power cut, a
//! hibernated Windows or its fast startup) has changes in its log
//! (`$LogFile`) that may not be on the disk yet: the committed ones are
//! replayed in memory when the volume is opened ([`replay_log`]) into an
//! [`Overlay`] that every read goes through ([`Patched`]); nothing is written
//! to the image. A log that cannot be replayed is ignored, and the volume
//! reads as it is on the disk. [`FsDriver::notes`] says which.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::archive::archive_traits;
use crate::error::CertificateNeeded;
use crate::i18n::{Fill, gettext};
use crate::n_;
use crate::property::keys as standard_keys;
use crate::vfs::info::{CaseSensitivity, FsTraits, HiddenModel, NameRules, PermissionModel};
use crate::vfs::{CancelToken, ReadSeek};

use super::crypt::efs::{Certificates, EFS_BLOCK, Fek, unsupported_algorithm};
use super::diagnosis::Fact;
use super::filesystem::{
    Extended, FileRef, FsDriver, MAX_STREAMS, ScanLimits, ScanSummary, VolumeEntry,
    VolumeEntryKind, VolumeFs, VolumeProbe,
};
use super::ntfs::{
    ATTRIBUTE_LIST, Attribute, BAD_CONTAINER, BOOT_SECTOR_LEN, CompressedStream, DATA,
    DedupContainer, DedupKind, DedupPointer, DedupStore, DedupStream, EFS_DAMAGED, EFS_NAME,
    EfsKey, Extent, FILE_NAME, FileRecord, Geometry, LOGGED_UTILITY_STREAM, LogState,
    MAX_ATTRIBUTE_LIST, MAX_EFS, MAX_EXTENSION_RECORDS, MAX_UNIT, MISSING_CONTAINER, MISSING_STORE,
    MftMap, Overlay, Patched, REPARSE_POINT, Reparse, STANDARD_INFORMATION, VOLUME_INFORMATION,
    VOLUME_NAME, Volume, WOF_STREAM, WofAlgorithm, WofStream, append_extents, check_boot_sector,
    cloud_note, decode_runs, list_entries, mft_offset, parse_efs, replay_log, unwrap_efs, utf16,
    zero_past,
};
use super::{DiskError, invalid, le16, le32, le64};

/// Largest reparse point read (`MAXIMUM_REPARSE_DATA_BUFFER_SIZE`).
const MAX_REPARSE: u64 = 16 * 1024;
/// Largest volume label read (128 characters).
const MAX_VOLUME_NAME: u64 = 256;
/// The first record of an ordinary file: 0 to 15 are the system files
/// (`$MFT`, `$MFTMirr`, `$LogFile`, `$Volume`, `$AttrDef`, the root, `$Bitmap`,
/// `$Boot`, `$BadClus`, `$Secure`, `$UpCase`, `$Extend` and reserved ones).
const FIRST_USER_RECORD: u64 = 16;
/// The record of the root folder and of `$Volume`.
const ROOT_RECORD: u64 = 5;
const VOLUME_RECORD: u64 = 3;
/// Most bytes one read of a file asks for.
const MAX_CHUNK: usize = 1 << 20;
/// Records between two looks at the cancel token.
const CANCEL_EVERY: u64 = 256;

/// `FILE_ATTRIBUTE_DIRECTORY`, which `$STANDARD_INFORMATION` does not store.
const ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// The Windows attributes of `$STANDARD_INFORMATION` that are listed:
/// read-only, hidden, system, archive, device, normal, temporary, sparse,
/// reparse point, compressed, offline, not indexed, encrypted.
const LISTED_ATTRIBUTES: u32 = 0x7FE7;
/// The attributes that say the data of a cloud file is not (all) on the
/// disk: offline, recall on open, recall on data access.
const ATTRIBUTES_ONLINE_ONLY: u32 = 0x0000_1000 | 0x0004_0000 | 0x0040_0000;
/// Flags of a `$DATA` attribute: compressed (the format), compressed with
/// LZNT1, EFS encrypted.
const DATA_COMPRESSED: u16 = 0x00FF;
const DATA_LZNT1: u16 = 0x0001;
const DATA_ENCRYPTED: u16 = 0x4000;
/// 100 ns intervals between 1601-01-01 and 1970-01-01.
const NT_EPOCH: u64 = 116_444_736_000_000_000;
/// Namespaces of file names: POSIX, Win32, DOS, Win32 and DOS.
const NAMESPACE_DOS: u8 = 2;
const NAMESPACES: u8 = 4;

/// The NTFS driver.
pub(super) struct NtfsDriver;

/// The NTFS version and the volume flags of `$Volume` (file record 3), read
/// with one bounded read at the place the boot sector `boot` says the master
/// file table lies; `None` when anything does not fit.
fn volume_information(
    probe: &mut VolumeProbe<'_>,
    boot: &[u8],
) -> io::Result<Option<(u8, u8, u16)>> {
    let sector = u64::from(le16(boot, 0x0B));
    let per_cluster = boot[0x0D];
    let sectors = if per_cluster > 128 {
        1_u64 << (256 - u32::from(per_cluster)).min(12)
    } else {
        u64::from(per_cluster)
    };
    let cluster = sector * sectors;
    let record_info = boot[0x40].cast_signed();
    let record = if record_info > 0 {
        cluster * u64::from(record_info.unsigned_abs())
    } else {
        1_u64 << u32::from(record_info.unsigned_abs()).min(16)
    };
    if !(1024..=4096).contains(&record) || cluster == 0 {
        return Ok(None);
    }
    let Some(at) = le64(boot, 0x30)
        .checked_mul(cluster)
        .and_then(|mft| mft.checked_add(3 * record))
    else {
        return Ok(None);
    };
    let mut bytes = vec![0; usize::try_from(record).unwrap_or(1024)];
    if !probe.read_at(at, &mut bytes)? || &bytes[..4] != b"FILE" {
        return Ok(None);
    }
    let mut offset = usize::from(le16(&bytes, 0x14));
    for _ in 0..16 {
        let Some(header) = bytes.get(offset..offset + 24) else {
            return Ok(None);
        };
        let kind = le32(header, 0);
        let length = usize::try_from(le32(header, 4)).unwrap_or(0);
        if kind == 0xFFFF_FFFF || length < 24 {
            return Ok(None);
        }
        // $VOLUME_INFORMATION, resident.
        if kind == VOLUME_INFORMATION && header[8] == 0 {
            let value = offset + usize::from(le16(header, 0x14));
            return Ok(bytes
                .get(value..value + 12)
                .map(|info| (info[8], info[9], le16(info, 10))));
        }
        offset += length;
    }
    Ok(None)
}

/// The traits of NTFS volumes: case-insensitive Win32 names, Windows
/// attributes (the hidden one hides), 100 ns times.
pub fn ntfs_traits() -> FsTraits {
    let mut traits = archive_traits(
        PermissionModel::WindowsAttributes,
        Duration::from_nanos(100),
    );
    traits.case = CaseSensitivity::InsensitivePreserving;
    traits.names = NameRules::windows();
    traits.hidden = HiddenModel::Attribute;
    traits
}

impl FsDriver for NtfsDriver {
    fn id(&self) -> &'static str {
        "ntfs"
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        // Damaged boot sectors are named too: opening says what is wrong.
        Ok((probe.head().get(3..11) == Some(b"NTFS    ")).then_some("NTFS"))
    }

    fn bare_volume(&self, head: &[u8], len: u64) -> bool {
        // A jump over the boot parameters, the OEM id and a boot sector that
        // fits the image (a partition dump, or the raw image of a device).
        head.first().is_some_and(|jump| matches!(jump, 0xEB | 0xE9))
            && head
                .get(..BOOT_SECTOR_LEN)
                .is_some_and(|boot| check_boot_sector(boot, len).is_ok())
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        let head = probe.head().to_vec();
        let Some(boot) = head.get(..BOOT_SECTOR_LEN) else {
            return Ok(Vec::new());
        };
        let sector = u64::from(le16(boot, 0x0B));
        let mut facts = vec![
            Fact::new(n_!("Sector size"), format!("{sector} bytes")),
            Fact::new(n_!("Sectors per cluster"), boot[0x0D].to_string()),
            Fact::new(n_!("Total sectors"), le64(boot, 0x28).to_string()),
            Fact::new(n_!("MFT cluster"), le64(boot, 0x30).to_string()),
            Fact::new(
                n_!("File record size field"),
                boot[0x40].cast_signed().to_string(),
            ),
            Fact::new(n_!("Serial number"), format!("{:016X}", le64(boot, 0x48))),
        ];
        if let Some((major, minor, flags)) = volume_information(probe, boot)? {
            facts.insert(0, Fact::new(n_!("Version"), format!("{major}.{minor}")));
            facts.push(Fact::new(n_!("Volume flags"), format!("0x{flags:04X}")));
        }
        Ok(facts)
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        Ok(Arc::new(NtfsFs::open(volume, len)?))
    }

    fn notes(&self, volume: &mut dyn ReadSeek, len: u64) -> Vec<String> {
        NtfsFs::open(volume, len)
            .map(|fs| fs.notes())
            .unwrap_or_default()
    }

    fn traits(&self) -> FsTraits {
        ntfs_traits()
    }

    fn properties(&self) -> &'static [&'static str] {
        &[
            standard_keys::WIN_ATTRIBUTES,
            standard_keys::WIN_READONLY,
            standard_keys::WIN_HIDDEN,
            standard_keys::WIN_SYSTEM,
            standard_keys::WIN_ARCHIVE,
            standard_keys::WIN_COMPRESSED,
            standard_keys::WIN_ENCRYPTED,
            standard_keys::CREATED,
            standard_keys::ACCESSED,
            standard_keys::UNIX_CTIME,
            crate::archive::keys::SPECIAL,
            crate::archive::keys::REPARSE_POINT,
        ]
    }
}

/// An opened NTFS volume (clones share everything).
#[derive(Clone)]
pub struct NtfsFs {
    len: u64,
    geometry: Geometry,
    mft: Arc<MftMap>,
    /// File records of the master file table.
    records: u64,
    /// What the replay of the log changed, and what became of the log.
    overlay: Arc<Overlay>,
    log: LogState,
    /// The chunk stores of the volume (for deduplicated files), found by the
    /// first scan or the first read of a deduplicated file.
    stores: Arc<OnceLock<Arc<StoreIndex>>>,
    /// The certificates that decrypt the keys of EFS encrypted files
    /// (shared with the archive: those the user gives later count too).
    certificates: Option<Arc<Certificates>>,
}

impl fmt::Debug for NtfsFs {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NtfsFs")
            .field("len", &self.len)
            .field("geometry", &self.geometry)
            .field("records", &self.records)
            .field("log", &self.log)
            .finish_non_exhaustive()
    }
}

/// A name of a file: its folder and the name in it.
struct Link {
    parent: u64,
    parent_sequence: u16,
    child: u64,
    name: String,
}

/// A file or folder of the master file table.
struct Node {
    sequence: u16,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    accessed: Option<SystemTime>,
    /// The last change of the file record.
    changed: Option<SystemTime>,
    attributes: u32,
    /// What its reparse point makes of it.
    reparse: Option<Reparse>,
    /// What the properties say of its reparse point.
    note: Option<String>,
}

/// What the scan keeps of one file record.
struct Record {
    node: Node,
    names: Vec<(u64, u16, String)>,
}

/// A time of NTFS (100 ns intervals since 1601), `None` when unset.
fn time(timestamp: u64) -> Option<SystemTime> {
    if timestamp == 0 {
        return None;
    }
    let since = |intervals: u64| {
        Duration::from_secs(intervals / 10_000_000)
            + Duration::from_nanos(intervals % 10_000_000 * 100)
    };
    if timestamp >= NT_EPOCH {
        UNIX_EPOCH.checked_add(since(timestamp - NT_EPOCH))
    } else {
        UNIX_EPOCH.checked_sub(since(NT_EPOCH - timestamp))
    }
}

/// Whether the Windows attributes `attributes` of a cloud file say its data
/// is not (all) on the disk.
fn online_only(attributes: u32) -> bool {
    attributes & ATTRIBUTES_ONLINE_ONLY != 0
}

/// Whether a name of the volume can be a path component.
fn usable_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// What `$STANDARD_INFORMATION` says of a file: the creation, modification,
/// file record change and access times and the Windows attributes.
struct Information {
    created: u64,
    modified: u64,
    changed: u64,
    accessed: u64,
    attributes: u32,
}

/// The `$STANDARD_INFORMATION` of the base record `file`: `None` when it has
/// none (an extension record, or a record never used).
fn information(file: &FileRecord) -> Result<Option<Information>, DiskError> {
    let Some(attribute) = file.find(STANDARD_INFORMATION) else {
        return Ok(None);
    };
    // Resident (checked by `FileRecord::parse`); NTFS 1.2 wrote 48 bytes.
    let value = attribute
        .resident_value()
        .unwrap_or(Err("an NTFS attribute is invalid"))
        .map_err(invalid)?;
    if value.len() < 48 {
        return Err(invalid(crate::n_!(
            "the standard information of an NTFS file is invalid"
        )));
    }
    Ok(Some(Information {
        created: le64(value, 0),
        modified: le64(value, 8),
        changed: le64(value, 16),
        accessed: le64(value, 24),
        attributes: le32(value, 0x20),
    }))
}

/// A `$FILE_NAME`: the folder (record and sequence number), the namespace and
/// the name.
struct FileName {
    parent: u64,
    parent_sequence: u16,
    namespace: u8,
    name: String,
}

/// The `$FILE_NAME` value of `attribute`.
fn file_name(attribute: &Attribute<'_>) -> Result<FileName, DiskError> {
    const INVALID: &str = "an NTFS file name is invalid";
    // Resident (checked by `FileRecord::parse`).
    let value = attribute
        .resident_value()
        .unwrap_or(Err(INVALID))
        .map_err(invalid)?;
    // The header (66 bytes) and the name, of at least one character.
    if value.len() < 68 {
        return Err(invalid(INVALID));
    }
    let length = usize::from(value[0x40]) * 2;
    let namespace = value[0x41];
    let name = value.get(0x42..0x42 + length).ok_or(invalid(INVALID))?;
    if namespace >= NAMESPACES {
        return Err(invalid(INVALID));
    }
    let parent = le64(value, 0);
    Ok(FileName {
        parent: parent & 0xFFFF_FFFF_FFFF,
        // The top 16 bits.
        parent_sequence: u16::try_from(parent >> 48).unwrap_or(0),
        namespace,
        name: utf16(name),
    })
}

impl NtfsFs {
    /// Opens the NTFS volume `volume` of `len` bytes: its boot sector, the
    /// map of its master file table and its root folder.
    fn open(volume: &mut dyn ReadSeek, len: u64) -> Result<Self, DiskError> {
        let mut boot = [0_u8; BOOT_SECTOR_LEN];
        super::read_at(volume, len, 0, &mut boot)?;
        let geometry = check_boot_sector(&boot, len)?;
        // Checked by `check_boot_sector`: inside the volume.
        let mft_at = mft_offset(&boot, geometry.cluster_size).ok_or(invalid(crate::n_!(
            "the NTFS master file table lies outside the volume"
        )))?;
        // The log, replayed over the volume as it is on the disk.
        let (overlay, log) = {
            let mut reader = Volume::new(&mut *volume, len, geometry);
            let mft = MftMap::read(&mut reader, mft_at)?;
            replay_log(&mut reader, &mft)?
        };
        let overlay = Arc::new(overlay);
        let mut patched = Patched::new(volume, overlay.clone());
        let mut reader = Volume::new(&mut patched, len, geometry);
        let mft = MftMap::read(&mut reader, mft_at)?;
        let records = mft.records(geometry);
        let root = mft.record(&mut reader, ROOT_RECORD)?;
        if !root.is_directory() {
            return Err(invalid(crate::n_!("the NTFS root folder is missing")));
        }
        Ok(NtfsFs {
            len,
            geometry,
            mft: Arc::new(mft),
            records,
            overlay,
            log,
            stores: Arc::default(),
            certificates: None,
        })
    }

    /// What a preview says about the volume (translated): whether its log
    /// was replayed or ignored.
    pub fn notes(&self) -> Vec<String> {
        match &self.log {
            LogState::Clean => Vec::new(),
            LogState::Replayed { .. } => vec![gettext(
                "Not cleanly unmounted: the committed changes in the NTFS log are shown",
            )],
            LogState::Ignored(reason) => vec![
                // Translators: {reason} says why the log could not be replayed.
                gettext(
                    "Not cleanly unmounted: the NTFS log could not be replayed ({reason}); the volume is shown as it is on the disk, so the latest changes may be missing",
                )
                .fill(&[("reason", reason)]),
            ],
        }
    }

    /// What became of the log of the volume.
    #[cfg(test)]
    pub(crate) fn log_state(&self) -> &LogState {
        &self.log
    }

    /// The changes the replay of the log made.
    #[cfg(test)]
    pub(crate) fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    /// The in-use base file record `number`, or `None` for free records and
    /// extension records (which hold attributes of another record and no
    /// `$STANDARD_INFORMATION`).
    fn record(&self, volume: &mut Volume<'_>, number: u64) -> Result<Option<Record>, DiskError> {
        let file = self.mft.record(volume, number)?;
        if !file.in_use() {
            return Ok(None);
        }
        let Some(info) = information(&file)? else {
            return Ok(None);
        };
        let is_dir = file.is_directory();
        let mut attributes = info.attributes & LISTED_ATTRIBUTES;
        if is_dir {
            attributes |= ATTRIBUTE_DIRECTORY;
        }
        let mut record = Record {
            node: Node {
                sequence: file.sequence(),
                is_dir,
                size: 0,
                modified: time(info.modified),
                created: time(info.created),
                accessed: time(info.accessed),
                changed: time(info.changed),
                attributes,
                reparse: None,
                note: None,
            },
            names: Vec::new(),
        };
        let parts = self.parts(volume, file, number)?;
        let (mut data, mut reparse) = (false, false);
        for part in &parts.parts {
            match part.kind {
                FILE_NAME => {
                    let name = file_name(&parts.attribute(part)?)?;
                    if name.namespace == NAMESPACE_DOS {
                        continue;
                    }
                    record
                        .names
                        .push((name.parent, name.parent_sequence, name.name));
                }
                DATA if !data && !part.named && part.lowest_vcn == 0 => {
                    data = true;
                    record.node.size = parts.attribute(part)?.value_length();
                }
                REPARSE_POINT if !reparse => {
                    reparse = true;
                    let attribute = parts.attribute(part)?;
                    if let Some(value) = volume.value(&attribute, MAX_REPARSE)? {
                        record.node.reparse = Reparse::parse(&value);
                    }
                }
                _ => {}
            }
        }
        let node = &mut record.node;
        node.note = match &node.reparse {
            Some(Reparse::Cloud) => Some(cloud_note(online_only(info.attributes), is_dir)),
            Some(reparse) => reparse.note(),
            None => None,
        };
        if matches!(node.reparse, Some(Reparse::Link(_)))
            || (!is_dir && matches!(node.reparse, Some(Reparse::Special(_))))
        {
            node.size = 0;
        }
        Ok(Some(record))
    }

    /// Reads every in-use record of the master file table: the files and
    /// folders, and the names that link them.
    fn read_table(
        &self,
        volume: &mut Volume<'_>,
        limits: ScanLimits,
        cancel: &CancelToken,
    ) -> Result<(HashMap<u64, Node>, Vec<Link>), DiskError> {
        let max_records = (limits.max_entries as u64)
            .saturating_mul(4)
            .saturating_add(64);
        if self.records > max_records {
            return Err(invalid(crate::n_!("archive entry limit exceeded")));
        }
        let max_links = limits.max_entries.saturating_mul(2).saturating_add(16);
        let mut nodes = HashMap::new();
        let mut links = Vec::new();
        for number in 0..self.records {
            if number.is_multiple_of(CANCEL_EVERY) && cancel.is_cancelled() {
                return Err(DiskError::Cancelled);
            }
            if number < FIRST_USER_RECORD && number != ROOT_RECORD {
                continue;
            }
            let record = match self.record(volume, number) {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                // A damaged record (or a never used one that holds no record
                // at all) is left out, with what only it links.
                Err(DiskError::Invalid(_)) if number != ROOT_RECORD => continue,
                Err(error) => return Err(error),
            };
            for (parent, parent_sequence, name) in record.names {
                if links.len() >= max_links {
                    return Err(invalid(crate::n_!("archive entry limit exceeded")));
                }
                links.push(Link {
                    parent,
                    parent_sequence,
                    child: number,
                    name,
                });
            }
            nodes.insert(number, record.node);
        }
        Ok((nodes, links))
    }

    /// The label of the volume (`$VOLUME_NAME` of `$Volume`), if it has one.
    fn label(&self, volume: &mut Volume<'_>) -> Result<Option<String>, DiskError> {
        const INVALID: &str = "the NTFS volume name is invalid";
        let file = self.mft.record(volume, VOLUME_RECORD)?;
        let Some(attribute) = file.find(VOLUME_NAME) else {
            return Ok(None);
        };
        if attribute.value_length() > MAX_VOLUME_NAME {
            return Err(invalid(INVALID));
        }
        let value = attribute
            .resident_value()
            .unwrap_or(Err(INVALID))
            .map_err(invalid)?;
        Ok(Some(utf16(value)))
    }
}

/// The names in each folder (a folder whose record was reused by another
/// file has another sequence number: its names are orphans).
fn tree<'l>(nodes: &HashMap<u64, Node>, links: &'l [Link]) -> HashMap<u64, Vec<&'l Link>> {
    let mut children: HashMap<u64, Vec<&Link>> = HashMap::new();
    for link in links {
        let parent_ok = nodes.get(&link.parent).is_some_and(|parent| {
            parent.is_dir && (link.parent_sequence == 0 || link.parent_sequence == parent.sequence)
        });
        if parent_ok && link.child != link.parent && usable_name(&link.name) {
            children.entry(link.parent).or_default().push(link);
        }
    }
    children
}

/// Most chunk stores of a volume, and containers of a chunk store, that are
/// looked at.
const MAX_STORES: usize = 16;
const MAX_CONTAINERS: usize = 1 << 16;

/// The chunk stores of a volume (`System Volume
/// Information\Dedup\ChunkStore\{GUID}.ddp`), by GUID.
#[derive(Debug, Default)]
struct StoreIndex {
    stores: Vec<([u8; 16], Arc<StoreFiles>)>,
}

/// The containers of a chunk store: their file records, by folder (`Data`,
/// `Stream`), number and generation.
#[derive(Debug, Default)]
struct StoreFiles {
    containers: HashMap<(DedupKind, DedupContainer), u64>,
}

/// The GUID `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` of the name of a chunk
/// store folder (`….ddp`), as stored (mixed-endian).
fn store_guid(name: &str) -> Option<[u8; 16]> {
    let lower = name.to_ascii_lowercase();
    let text = lower.strip_prefix('{')?.strip_suffix("}.ddp")?;
    let groups: Vec<&str> = text.split('-').collect();
    if groups.iter().map(|group| group.len()).collect::<Vec<_>>() != [8, 4, 4, 4, 12]
        || !text
            .bytes()
            .all(|byte| byte == b'-' || byte.is_ascii_hexdigit())
    {
        return None;
    }
    let hex: String = groups.concat();
    let mut bytes = [0_u8; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * index..2 * index + 2)?, 16).ok()?;
    }
    // The first three groups are little-endian.
    bytes[..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    Some(bytes)
}

/// The chunk stores of the volume whose records are `nodes` and whose
/// folders hold `children`.
fn chunk_stores(nodes: &HashMap<u64, Node>, children: &HashMap<u64, Vec<&Link>>) -> StoreIndex {
    let entries = |folder: u64, dirs: bool| {
        children
            .get(&folder)
            .into_iter()
            .flatten()
            .filter(move |link| {
                nodes
                    .get(&link.child)
                    .is_some_and(|node| node.is_dir == dirs)
            })
    };
    let folder = |parent: u64, name: &str| {
        entries(parent, true)
            .find(|link| link.name.eq_ignore_ascii_case(name))
            .map(|link| link.child)
    };
    let mut index = StoreIndex::default();
    let Some(root) = folder(ROOT_RECORD, "System Volume Information")
        .and_then(|found| folder(found, "Dedup"))
        .and_then(|found| folder(found, "ChunkStore"))
    else {
        return index;
    };
    for store in entries(root, true) {
        let Some(guid) = store_guid(&store.name) else {
            continue;
        };
        if index.stores.len() >= MAX_STORES {
            break;
        }
        let mut files = StoreFiles::default();
        for (kind, name) in [(DedupKind::Data, "Data"), (DedupKind::Stream, "Stream")] {
            let Some(found) = folder(store.child, name) else {
                continue;
            };
            for file in entries(found, false) {
                if files.containers.len() >= MAX_CONTAINERS {
                    break;
                }
                if let Some(container) = DedupContainer::from_name(&file.name) {
                    files
                        .containers
                        .entry((kind, container))
                        .or_insert(file.child);
                }
            }
        }
        index.stores.push((guid, Arc::new(files)));
    }
    index
}

impl VolumeFs for NtfsFs {
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError> {
        let mut patched = Patched::new(volume, self.overlay.clone());
        let mut volume = Volume::new(&mut patched, self.len, self.geometry);
        let (nodes, links) = self.read_table(&mut volume, limits, cancel)?;
        if !nodes.get(&ROOT_RECORD).is_some_and(|root| root.is_dir) {
            return Err(invalid(crate::n_!("the NTFS root folder is missing")));
        }
        let children = tree(&nodes, &links);
        let _ = self
            .stores
            .get_or_init(|| Arc::new(chunk_stores(&nodes, &children)));
        let mut folders = VecDeque::from([(ROOT_RECORD, String::new(), 0_usize)]);
        let mut expanded = HashSet::from([ROOT_RECORD]);
        let mut seen = 0_u64;
        while let Some((folder, prefix, depth)) = folders.pop_front() {
            for link in children.get(&folder).into_iter().flatten() {
                seen += 1;
                if seen.is_multiple_of(CANCEL_EVERY) && cancel.is_cancelled() {
                    return Err(DiskError::Cancelled);
                }
                if folder == ROOT_RECORD && link.child < FIRST_USER_RECORD {
                    continue;
                }
                let Some(node) = nodes.get(&link.child) else {
                    continue;
                };
                let path = if prefix.is_empty() {
                    link.name.clone()
                } else {
                    format!("{prefix}/{}", link.name)
                };
                let mut entry = VolumeEntry::directory(path);
                entry.modified = node.modified;
                entry.created = node.created;
                entry.accessed = node.accessed;
                entry.changed = node.changed;
                entry.attributes = Some(node.attributes);
                entry.reparse.clone_from(&node.note);
                if let Some(Reparse::Link(target)) = &node.reparse {
                    entry.kind = VolumeEntryKind::Symlink(target.clone());
                } else if let (Some(Reparse::Special(special)), false) =
                    (&node.reparse, node.is_dir)
                {
                    entry.kind = VolumeEntryKind::Special(*special);
                } else if node.is_dir {
                    // A folder is listed once, under its first name.
                    if !expanded.insert(link.child) {
                        continue;
                    }
                    if depth >= limits.max_depth {
                        return Err(invalid(crate::n_!("folders are nested too deeply")));
                    }
                    folders.push_back((link.child, entry.path.clone(), depth + 1));
                } else {
                    entry.kind = VolumeEntryKind::File;
                    entry.size = node.size;
                    entry.file = FileRef {
                        offset: link.child,
                        aux: 0,
                    };
                }
                visit(entry)?;
            }
        }
        let label = self.label(&mut volume)?;
        Ok(ScanSummary {
            label: label
                .map(|label| label.trim().to_owned())
                .filter(|label| !label.is_empty()),
        })
    }

    fn open_file<'a>(
        &self,
        volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        size: u64,
    ) -> io::Result<Box<dyn Read + Send + 'a>> {
        if size == 0 {
            return Ok(Box::new(io::empty()));
        }
        // The size the scan listed bounds the read.
        let (mut reader, _) = self.open_data(volume, file, None)?;
        reader.size = size;
        Ok(Box::new(reader))
    }

    fn extended(&self, volume: &mut dyn ReadSeek, file: FileRef) -> Result<Extended, DiskError> {
        let mut patched = Patched::new(volume, self.overlay.clone());
        let mut volume = Volume::new(&mut patched, self.len, self.geometry);
        let parts = self.file_parts(&mut volume, file)?;
        let mut extended = Extended::default();
        let mut names = HashSet::new();
        // The compressed data of a file compressed by Windows is its data,
        // not a stream of its own (Windows hides it too).
        let wof = matches!(reparse_of(&mut volume, &parts)?, Some(Reparse::Wof(_)));
        // The first part of each named data stream (the attribute list names
        // each part; their names are read from the attributes themselves).
        for part in &parts.parts {
            if part.kind != DATA || !part.named || part.lowest_vcn != 0 {
                continue;
            }
            let attribute = parts.attribute(part)?;
            let Some(name) = attribute.name().map_err(invalid)? else {
                continue;
            };
            let name = utf16(name);
            if wof && name == WOF_STREAM {
                continue;
            }
            // The first stream of each name, up to the bound; the others
            // (a second stream of one name is damage; a name with a path
            // separator cannot be one) are left out and named.
            if extended.streams().len() >= MAX_STREAMS
                || names.contains(&name)
                || extended
                    .add_stream(name.clone(), attribute.value_length())
                    .is_err()
            {
                extended.omit_stream(&name);
                continue;
            }
            names.insert(name);
        }
        Ok(extended)
    }

    fn open_stream<'a>(
        &self,
        volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        name: &str,
    ) -> io::Result<Box<dyn Read + Send + 'a>> {
        let (reader, size) = self.open_data(volume, file, Some(name))?;
        if size == 0 {
            return Ok(Box::new(io::empty()));
        }
        Ok(Box::new(reader))
    }

    fn with_certificates(&self, certificates: &Arc<Certificates>) -> Option<Arc<dyn VolumeFs>> {
        Some(Arc::new(NtfsFs {
            certificates: Some(certificates.clone()),
            ..self.clone()
        }))
    }
}

/// Where the data of a file lies.
#[derive(Debug)]
enum Layout {
    /// In the file record.
    Resident(Vec<u8>),
    /// In data runs, in order.
    Extents(Vec<Extent>),
    /// In data runs, compressed (LZNT1).
    Compressed(CompressedStream),
    /// Compressed by Windows (WOF) into a named stream.
    Wof(Box<WofLayout>),
    /// Deduplicated: in the chunk store of the volume.
    Dedup(Box<DedupLayout>),
    /// Encrypted with EFS: in data runs, 512-byte blocks.
    Encrypted(Box<EncryptedLayout>),
}

/// The data of a file encrypted with EFS: its data runs, which cover whole
/// blocks of [`EFS_BLOCK`] bytes (the last one padded), and its key.
#[derive(Debug)]
struct EncryptedLayout {
    /// The encrypted data runs, with their holes (`Extents`).
    stored: Layout,
    /// The extent of `stored` read last.
    extent: usize,
    /// Where the initialized data ends: past it, the data reads as zeros.
    initialized: u64,
    fek: Arc<Fek>,
    /// The offset of the block in `block`, decrypted (`None`: none yet).
    cached: Option<u64>,
    block: Box<[u8; EFS_BLOCK]>,
}

impl EncryptedLayout {
    /// Reads the bytes at `position` into `buffer` (not empty), up to the
    /// end of their block, and returns how many it read.
    fn read_at(
        &mut self,
        volume: &mut dyn ReadSeek,
        position: u64,
        buffer: &mut [u8],
    ) -> io::Result<usize> {
        let size = EFS_BLOCK as u64;
        let start = position / size * size;
        if self.cached != Some(start) {
            self.cached = None;
            self.load(volume, start)?;
            self.cached = Some(start);
        }
        // Below `EFS_BLOCK`: fits.
        let into = usize::try_from(position - start).map_err(|_| short())?;
        let count = buffer.len().min(EFS_BLOCK - into);
        buffer[..count].copy_from_slice(&self.block[into..into + count]);
        Ok(count)
    }

    /// Reads and decrypts the block at `start` into `block`.
    fn load(&mut self, volume: &mut dyn ReadSeek, start: u64) -> io::Result<()> {
        let end = start + EFS_BLOCK as u64;
        let Layout::Extents(extents) = &self.stored else {
            return Err(short());
        };
        // Blocks past the initialized data, and blocks of holes (sparse
        // files), read as zeros: Windows never encrypted them.
        let first = extents.partition_point(|extent| extent.start + extent.len <= start);
        let hole = extents[first..]
            .iter()
            .take_while(|extent| extent.start < end)
            .all(|extent| extent.at.is_none());
        if start >= self.initialized || hole {
            self.block.fill(0);
            return Ok(());
        }
        fill(
            volume,
            &mut self.stored,
            &mut self.extent,
            start,
            &mut self.block[..],
        )?;
        self.fek.decrypt_block(start, &mut self.block);
        if let Ok(kept) = usize::try_from(self.initialized - start)
            && kept < EFS_BLOCK
        {
            self.block[kept..].fill(0);
        }
        Ok(())
    }
}

/// The data of a deduplicated file: its chunk store, and its stream map.
#[derive(Debug)]
struct DedupLayout {
    store: ChunkStore,
    stream: DedupStream,
}

/// The data of a file compressed by Windows: its `WofCompressedData`
/// stream, and how it decompresses.
#[derive(Debug)]
struct WofLayout {
    /// Where the compressed stream lies (never `Wof` itself).
    stored: Layout,
    /// The extent of `stored` read last.
    extent: usize,
    stream: WofStream,
}

/// A [`Layout`] and the size of its stream.
struct Stream {
    layout: Layout,
    size: u64,
}

fn unsupported(reason: String) -> DiskError {
    DiskError::Unsupported(Cow::Owned(reason))
}

/// What a reader of file data says of an error.
fn io_error(error: DiskError) -> io::Error {
    match error {
        DiskError::Io(error) => error,
        DiskError::Unsupported(reason) => {
            io::Error::new(io::ErrorKind::Unsupported, gettext(&reason))
        }
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

fn online_only_error() -> DiskError {
    unsupported(gettext(
        "The data of this NTFS cloud file is not on this disk (online-only)",
    ))
}

impl NtfsFs {
    /// The data stream `stream` (`None`: the unnamed one) of the file `file`,
    /// to read and seek in, and its size.
    fn open_data<'a>(
        &self,
        volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        stream: Option<&str>,
    ) -> io::Result<(DataReader<'a>, u64)> {
        let mut volume: Box<dyn ReadSeek + Send + 'a> =
            Box::new(Patched::new(volume, self.overlay.clone()));
        let layout = {
            let mut reader = Volume::new(&mut volume, self.len, self.geometry);
            self.layout(&mut reader, file, stream)
        };
        let layout = layout.map_err(io_error)?;
        let size = layout.size;
        Ok((
            DataReader {
                volume,
                layout: layout.layout,
                size,
                position: 0,
                extent: 0,
            },
            size,
        ))
    }

    /// The in-use base record of the file `file` (a reference from a scan),
    /// with its attributes.
    fn file_parts(&self, volume: &mut Volume<'_>, file: FileRef) -> Result<Parts, DiskError> {
        let record = self.mft.record(volume, file.offset)?;
        if file.aux != 0 || !record.in_use() || record.base_record() != 0 {
            return Err(invalid(crate::n_!("bad disk image member")));
        }
        self.parts(volume, record, file.offset)
    }

    /// Where the data stream `stream` (`None`: the unnamed one) of the file
    /// `file` lies and its size, or why it cannot be read.
    fn layout(
        &self,
        volume: &mut Volume<'_>,
        file: FileRef,
        stream: Option<&str>,
    ) -> Result<Stream, DiskError> {
        self.layout_of(volume, file, stream, false)
    }

    /// [`Self::layout`]; for a container of a chunk store (`container`), the
    /// data as it is stored: a container that is itself compressed by
    /// Windows or deduplicated is damage.
    fn layout_of(
        &self,
        volume: &mut Volume<'_>,
        file: FileRef,
        stream: Option<&str>,
        container: bool,
    ) -> Result<Stream, DiskError> {
        let parts = self.file_parts(volume, file)?;
        let info = information(&parts.files[0])?.ok_or(invalid(crate::n_!(
            "the standard information of an NTFS file is missing"
        )))?;
        let mut cloud = false;
        let mut wof = None;
        let mut dedup = None;
        // Reparse points whose data lies elsewhere (named streams hold their
        // own data: a WOF file's compressed data is one).
        if stream.is_none() {
            match reparse_of(volume, &parts)? {
                Some(Reparse::Wof(_) | Reparse::Dedup) if container => {
                    return Err(DiskError::Io(dedup_error(BAD_CONTAINER)));
                }
                Some(Reparse::Wof(Some(algorithm))) => wof = Some(algorithm),
                Some(Reparse::Wof(None)) => {
                    return Err(unsupported(gettext(
                        "NTFS files compressed by Windows (WOF) with an unknown algorithm are not supported",
                    )));
                }
                Some(Reparse::Wim) => {
                    return Err(unsupported(gettext(
                        "NTFS files whose data lies in a WIM image (WIMBoot) are not supported",
                    )));
                }
                Some(Reparse::Dedup) => {
                    dedup = Some(reparse_value(volume, &parts)?.unwrap_or_default());
                }
                Some(Reparse::Cloud) if online_only(info.attributes) => {
                    return Err(online_only_error());
                }
                Some(Reparse::Cloud) => cloud = true,
                _ => {}
            }
        }
        // The parts of the stream, in order (the attribute list names whether
        // a part has a name; which one, the attribute itself says).
        let mut data = Vec::new();
        for part in &parts.parts {
            if part.kind != DATA || part.named != stream.is_some() {
                continue;
            }
            let attribute = parts.attribute(part)?;
            let name = attribute.name().map_err(invalid)?;
            if name.map(utf16).as_deref() == stream {
                // A second named stream of the same name (damage; listed as
                // left out by `extended`): the first one is read.
                if stream.is_some() && !data.is_empty() && attribute.lowest_vcn() == 0 {
                    break;
                }
                data.push((part, attribute));
            }
        }
        let Some(&(_, first)) = data.first() else {
            return Err(match stream {
                None => invalid(crate::n_!("an NTFS file has no data")),
                Some(_) => DiskError::Io(io::ErrorKind::NotFound.into()),
            });
        };
        let size = first.value_length();
        if let Some(algorithm) = wof {
            return self.wof_layout(volume, file, algorithm, size);
        }
        if let Some(reparse) = dedup {
            return self.dedup_layout(volume, &reparse, size);
        }
        let layout = if first.flags() & DATA_ENCRYPTED != 0 {
            self.encrypted_layout(volume, &parts, &data)?
        } else {
            self.stream_layout(volume, &data)?
        };
        // A cloud file whose data is partly not on the disk.
        if cloud
            && let Layout::Extents(extents) = &layout
            && extents.iter().any(|extent| extent.at.is_none())
        {
            return Err(online_only_error());
        }
        Ok(Stream { layout, size })
    }

    /// Where the data of the file `file`, `size` bytes compressed by Windows
    /// with `algorithm`, lies: in its `WofCompressedData` stream.
    fn wof_layout(
        &self,
        volume: &mut Volume<'_>,
        file: FileRef,
        algorithm: WofAlgorithm,
        size: u64,
    ) -> Result<Stream, DiskError> {
        let stored = match self.layout(volume, file, Some(WOF_STREAM)) {
            Ok(stored) => stored,
            Err(DiskError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(invalid(crate::n_!(
                    "the compressed data of an NTFS file compressed by Windows is missing"
                )));
            }
            Err(error) => return Err(error),
        };
        let stream = WofStream::new(algorithm, size, stored.size)?;
        Ok(Stream {
            layout: Layout::Wof(Box::new(WofLayout {
                stored: stored.layout,
                extent: 0,
                stream,
            })),
            size,
        })
    }

    /// Where the data of a deduplicated file `size` bytes long whose reparse
    /// point is `reparse` lies: in the chunk store the reparse point names.
    fn dedup_layout(
        &self,
        volume: &mut Volume<'_>,
        reparse: &[u8],
        size: u64,
    ) -> Result<Stream, DiskError> {
        let pointer = DedupPointer::parse(reparse)?;
        let stores = self.stores(volume)?;
        let files = stores
            .stores
            .iter()
            .find(|(guid, _)| *guid == pointer.store)
            .map(|(_, files)| files.clone())
            .ok_or_else(|| DiskError::Io(dedup_error(MISSING_STORE)))?;
        let mut store = ChunkStore {
            fs: self.clone(),
            files,
            open: Vec::new(),
        };
        let stream = DedupStream::open(
            pointer,
            size,
            &mut StoreReader {
                volume,
                store: &mut store,
            },
        )?;
        Ok(Stream {
            layout: Layout::Dedup(Box::new(DedupLayout { store, stream })),
            size,
        })
    }

    /// The chunk stores of the volume: found by the scan, else now (one pass
    /// over the master file table).
    fn stores(&self, volume: &mut Volume<'_>) -> Result<Arc<StoreIndex>, DiskError> {
        if let Some(stores) = self.stores.get() {
            return Ok(stores.clone());
        }
        let limits = ScanLimits {
            max_entries: usize::try_from(self.records).unwrap_or(usize::MAX),
            max_depth: usize::MAX,
        };
        let (nodes, links) = self.read_table(volume, limits, &CancelToken::default())?;
        let found = Arc::new(chunk_stores(&nodes, &tree(&nodes, &links)));
        Ok(self.stores.get_or_init(|| found).clone())
    }

    /// Where the stream whose attributes are `data` (in order) lies.
    fn stream_layout(
        &self,
        volume: &mut Volume<'_>,
        data: &[(&Part, Attribute<'_>)],
    ) -> Result<Layout, DiskError> {
        let Some(&(_, first)) = data.first() else {
            return Err(invalid(crate::n_!("an NTFS file has no data")));
        };
        let flags = first.flags();
        // NTFS never compresses resident data (it ignores the flag there).
        let compression = flags & DATA_COMPRESSED;
        if compression != 0 && compression != DATA_LZNT1 && !first.is_resident() {
            return Err(unsupported(gettext(
                "NTFS files compressed in an unknown format are not supported",
            )));
        }
        if first.is_resident() {
            if data.len() > 1 {
                return Err(invalid(crate::n_!("an NTFS file has invalid data")));
            }
            return volume
                .value(&first, self.geometry.record_size)?
                .map(Layout::Resident)
                .ok_or(invalid(crate::n_!("an NTFS file has invalid data")));
        }
        let runs = self.runs(data)?;
        // Past the initialized size, the clusters hold what was there before.
        let initialized = first.initialized_size().min(first.value_length());
        if compression == DATA_LZNT1 {
            // Units of 2^n clusters, at most `MAX_UNIT` bytes (clusters are
            // at most 2 MiB: no overflow).
            let shift = u32::from(first.compression_unit());
            let unit = (shift <= 20)
                .then(|| self.geometry.cluster_size << shift)
                .filter(|&unit| unit <= MAX_UNIT)
                .ok_or(invalid(crate::n_!(
                    "the compression unit of an NTFS file is invalid"
                )))?;
            return Ok(Layout::Compressed(CompressedStream::new(
                runs,
                unit,
                initialized,
            )));
        }
        Ok(Layout::Extents(zero_past(runs, initialized)))
    }

    /// The extents of the non-resident stream whose attributes are `data`
    /// (in order): each starts where the one before it ends.
    fn runs(&self, data: &[(&Part, Attribute<'_>)]) -> Result<Vec<Extent>, DiskError> {
        let Geometry { cluster_size, .. } = self.geometry;
        let mut runs = Vec::new();
        for &(part, attribute) in data {
            let start = runs.last().map_or(0, |last: &Extent| last.start + last.len);
            if part.lowest_vcn.checked_mul(cluster_size) != Some(start)
                || attribute.lowest_vcn() != part.lowest_vcn
            {
                return Err(invalid(crate::n_!(
                    "the data runs of an NTFS file do not follow each other"
                )));
            }
            if attribute.is_resident() {
                return Err(invalid(crate::n_!("an NTFS file has invalid data")));
            }
            let decoded = decode_runs(attribute.runs(), cluster_size, self.len).map_err(invalid)?;
            append_extents(&mut runs, &decoded, cluster_size, self.len)?;
        }
        Ok(runs)
    }

    /// Where the EFS encrypted stream whose attributes are `data` (in order)
    /// of the file whose attributes are `parts` lies, with the key that
    /// decrypts it: unwrapped from the file's `$EFS` stream with a
    /// certificate the user gave, else an error that says who the file is
    /// encrypted for ([`CertificateNeeded`]).
    fn encrypted_layout(
        &self,
        volume: &mut Volume<'_>,
        parts: &Parts,
        data: &[(&Part, Attribute<'_>)],
    ) -> Result<Layout, DiskError> {
        let Some(&(_, first)) = data.first() else {
            return Err(invalid(crate::n_!("an NTFS file has no data")));
        };
        let size = first.value_length();
        // An empty stream needs no key.
        if size == 0 {
            return Ok(Layout::Resident(Vec::new()));
        }
        // Windows keeps encrypted data non-resident and never compressed.
        if first.is_resident() || first.flags() & DATA_COMPRESSED != 0 {
            return Err(invalid(crate::n_!("an NTFS file has invalid data")));
        }
        let fek = self.efs_key(volume, parts)?;
        let runs = self.runs(data)?;
        // The data runs cover the last block, padding included.
        let mapped = runs.last().map_or(0, |last| last.start + last.len);
        let needed = size
            .checked_next_multiple_of(EFS_BLOCK as u64)
            .ok_or(invalid(crate::n_!("an NTFS file has invalid data")))?;
        if mapped < needed {
            return Err(invalid(crate::n_!("an NTFS file has invalid data")));
        }
        Ok(Layout::Encrypted(Box::new(EncryptedLayout {
            stored: Layout::Extents(runs),
            extent: 0,
            initialized: first.initialized_size().min(size),
            fek,
            cached: None,
            block: Box::new([0; EFS_BLOCK]),
        })))
    }

    /// The key of the EFS encrypted file whose attributes are `parts`,
    /// unwrapped from its `$EFS` stream.
    fn efs_key(&self, volume: &mut Volume<'_>, parts: &Parts) -> Result<Arc<Fek>, DiskError> {
        let mut stream = None;
        for part in &parts.parts {
            if part.kind != LOGGED_UTILITY_STREAM || !part.named {
                continue;
            }
            let attribute = parts.attribute(part)?;
            if attribute.name().map_err(invalid)?.map(utf16).as_deref() == Some(EFS_NAME) {
                stream = Some(
                    volume
                        .value(&attribute, MAX_EFS)?
                        .ok_or(invalid(EFS_DAMAGED))?,
                );
                break;
            }
        }
        let fields = parse_efs(&stream.ok_or(invalid(EFS_DAMAGED))?).map_err(invalid)?;
        match unwrap_efs(&fields, self.certificates.as_deref()).map_err(invalid)? {
            EfsKey::Key(fek) => Ok(fek),
            EfsKey::Unsupported(id) => Err(unsupported(unsupported_algorithm(id))),
            EfsKey::Missing(users) => Err(DiskError::Io(CertificateNeeded { users }.into_io())),
        }
    }

    /// The attributes of the file whose base record `number` is `file` that
    /// the driver reads (names, data, reparse point), following its attribute
    /// list to its extension records.
    fn parts(
        &self,
        volume: &mut Volume<'_>,
        file: FileRecord,
        number: u64,
    ) -> Result<Parts, DiskError> {
        let mut parts = Vec::new();
        let mut list = None;
        for attribute in file.attributes() {
            if attribute.kind() == ATTRIBUTE_LIST {
                list = Some(
                    volume
                        .value(&attribute, MAX_ATTRIBUTE_LIST)?
                        .ok_or(invalid(crate::n_!("an NTFS attribute list is too large")))?,
                );
                break;
            }
            parts.push(Part {
                file: 0,
                kind: attribute.kind(),
                instance: attribute.instance(),
                lowest_vcn: attribute.lowest_vcn(),
                named: attribute.named().map_err(invalid)?,
            });
        }
        let mut files = vec![file];
        if let Some(list) = list {
            parts.clear();
            let mut records = vec![number];
            for entry in list_entries(&list).map_err(invalid)? {
                if ![FILE_NAME, DATA, REPARSE_POINT, LOGGED_UTILITY_STREAM].contains(&entry.kind) {
                    continue;
                }
                let file = if let Some(index) =
                    records.iter().position(|&record| record == entry.record)
                {
                    index
                } else {
                    if records.len() > MAX_EXTENSION_RECORDS {
                        return Err(invalid(crate::n_!(
                            "an NTFS file has too many extension records"
                        )));
                    }
                    files.push(self.mft.record(volume, entry.record)?);
                    records.push(entry.record);
                    records.len() - 1
                };
                parts.push(Part {
                    file,
                    kind: entry.kind,
                    instance: entry.instance,
                    lowest_vcn: entry.lowest_vcn,
                    named: entry.named,
                });
            }
        }
        Ok(Parts { files, parts })
    }
}

/// The first reparse point of the file whose attributes are `parts` (`None`
/// without one, or when it cannot be read).
fn reparse_of(volume: &mut Volume<'_>, parts: &Parts) -> Result<Option<Reparse>, DiskError> {
    Ok(reparse_value(volume, parts)?
        .as_deref()
        .and_then(Reparse::parse))
}

/// The value of the first reparse point of the file whose attributes are
/// `parts` (`None` without one, or when it is too large).
fn reparse_value(volume: &mut Volume<'_>, parts: &Parts) -> Result<Option<Vec<u8>>, DiskError> {
    let Some(part) = parts.parts.iter().find(|part| part.kind == REPARSE_POINT) else {
        return Ok(None);
    };
    volume.value(&parts.attribute(part)?, MAX_REPARSE)
}

/// An error reading a deduplicated file (translated).
fn dedup_error(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, gettext(reason))
}

/// The chunk store of a deduplicated file: its containers, and those opened
/// last (where their data lies).
#[derive(Debug)]
struct ChunkStore {
    fs: NtfsFs,
    files: Arc<StoreFiles>,
    open: Vec<OpenContainer>,
}

/// A container whose data runs were read.
#[derive(Debug)]
struct OpenContainer {
    key: (DedupKind, DedupContainer),
    layout: Layout,
    size: u64,
    /// The extent read last.
    extent: usize,
}

/// Containers kept open.
const OPEN_CONTAINERS: usize = 3;

impl ChunkStore {
    /// The container `key`, opened unless it is one of the last few.
    fn open(
        &mut self,
        volume: &mut Volume<'_>,
        key: (DedupKind, DedupContainer),
    ) -> io::Result<&mut OpenContainer> {
        if let Some(index) = self.open.iter().position(|open| open.key == key) {
            let open = self.open.remove(index);
            self.open.push(open);
        } else {
            let record = *self
                .files
                .containers
                .get(&key)
                .ok_or_else(|| dedup_error(MISSING_CONTAINER))?;
            let file = FileRef {
                offset: record,
                aux: 0,
            };
            let stream = self
                .fs
                .layout_of(volume, file, None, true)
                .map_err(io_error)?;
            if self.open.len() >= OPEN_CONTAINERS {
                self.open.remove(0);
            }
            self.open.push(OpenContainer {
                key,
                layout: stream.layout,
                size: stream.size,
                extent: 0,
            });
        }
        self.open.last_mut().ok_or_else(short)
    }
}

/// Reads the containers of a chunk store from the volume.
struct StoreReader<'s, 'v> {
    volume: &'s mut Volume<'v>,
    store: &'s mut ChunkStore,
}

impl DedupStore for StoreReader<'_, '_> {
    fn locate(&mut self, kind: DedupKind, container: DedupContainer) -> io::Result<DedupContainer> {
        let containers = &self.store.files.containers;
        if containers.contains_key(&(kind, container)) {
            return Ok(container);
        }
        containers
            .keys()
            .filter(|(found_kind, found)| {
                *found_kind == kind
                    && found.id == container.id
                    && found.generation > container.generation
            })
            .map(|&(_, found)| found)
            .max_by_key(|found| found.generation)
            .ok_or_else(|| dedup_error(MISSING_CONTAINER))
    }

    fn size(&mut self, kind: DedupKind, container: DedupContainer) -> io::Result<u64> {
        Ok(self.store.open(self.volume, (kind, container))?.size)
    }

    fn read(
        &mut self,
        kind: DedupKind,
        container: DedupContainer,
        at: u64,
        out: &mut [u8],
    ) -> io::Result<()> {
        let open = self.store.open(self.volume, (kind, container))?;
        if at
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > open.size)
        {
            return Err(short());
        }
        fill(
            self.volume.inner(),
            &mut open.layout,
            &mut open.extent,
            at,
            out,
        )
    }
}

/// Where one attribute of a file lies: in its base record or (listed in its
/// attribute list) in an extension record.
struct Part {
    /// The index of the record in [`Parts::files`].
    file: usize,
    kind: u32,
    instance: u16,
    lowest_vcn: u64,
    named: bool,
}

/// The records of a file (the base record first) and its attributes.
struct Parts {
    files: Vec<FileRecord>,
    parts: Vec<Part>,
}

impl Parts {
    /// The attribute `part` names.
    fn attribute(&self, part: &Part) -> Result<Attribute<'_>, DiskError> {
        self.files[part.file]
            .attributes()
            .find(|attribute| {
                attribute.instance() == part.instance && attribute.kind() == part.kind
            })
            .ok_or(invalid(crate::n_!(
                "an NTFS attribute list names a missing attribute"
            )))
    }
}

/// A file of an NTFS volume, read through its data runs.
struct DataReader<'a> {
    volume: Box<dyn ReadSeek + Send + 'a>,
    layout: Layout,
    size: u64,
    position: u64,
    /// The extent read last.
    extent: usize,
}

fn short() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::i18n::gettext("an NTFS file has invalid data"),
    )
}

impl Read for DataReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.size.saturating_sub(self.position);
        if buffer.is_empty() || left == 0 {
            return Ok(0);
        }
        let len = usize::try_from(left).map_or(buffer.len(), |left| left.min(buffer.len()));
        let len = len.min(MAX_CHUNK);
        let volume: &mut dyn ReadSeek = &mut *self.volume;
        let count = if let Layout::Wof(wof) = &mut self.layout {
            let WofLayout {
                stored,
                extent,
                stream,
            } = &mut **wof;
            let mut source =
                |at: u64, buffer: &mut [u8]| fill(&mut *volume, stored, extent, at, buffer);
            match stream.read_at(&mut source, self.position, &mut buffer[..len])? {
                0 => return Err(short()),
                count => count,
            }
        } else if let Layout::Dedup(dedup) = &mut self.layout {
            let DedupLayout { store, stream } = &mut **dedup;
            let mut metadata = Volume::new(volume, store.fs.len, store.fs.geometry);
            let mut reader = StoreReader {
                volume: &mut metadata,
                store,
            };
            match stream.read_at(&mut reader, self.position, &mut buffer[..len])? {
                0 => return Err(short()),
                count => count,
            }
        } else {
            read_layout(
                volume,
                &mut self.layout,
                &mut self.extent,
                self.position,
                &mut buffer[..len],
            )?
        };
        self.position += count as u64;
        Ok(count)
    }
}

/// Fills `buffer` with the bytes at `at` of the stream `layout`; `extent` is
/// the extent read last.
fn fill(
    volume: &mut dyn ReadSeek,
    layout: &mut Layout,
    extent: &mut usize,
    at: u64,
    buffer: &mut [u8],
) -> io::Result<()> {
    let mut filled = 0;
    while filled < buffer.len() {
        let position = at + filled as u64;
        match read_layout(
            &mut *volume,
            layout,
            extent,
            position,
            &mut buffer[filled..],
        )? {
            0 => return Err(short()),
            count => filled += count,
        }
    }
    Ok(())
}

/// Reads the bytes at `position` of the stream `layout` into `buffer` (not
/// empty), up to the end of their extent, unit or value, and returns how
/// many it read; `extent` is the extent read last. A position past the
/// data is an error.
fn read_layout(
    volume: &mut dyn ReadSeek,
    layout: &mut Layout,
    extent: &mut usize,
    position: u64,
    buffer: &mut [u8],
) -> io::Result<usize> {
    let len = buffer.len();
    Ok(match layout {
        Layout::Resident(data) => {
            let from = usize::try_from(position).map_err(|_| short())?;
            let available = data.get(from..).ok_or_else(short)?;
            let count = len.min(available.len());
            if count == 0 {
                return Err(short());
            }
            buffer[..count].copy_from_slice(&available[..count]);
            count
        }
        Layout::Extents(extents) => {
            let fits =
                |extent: &Extent| extent.start <= position && position - extent.start < extent.len;
            if !extents.get(*extent).is_some_and(fits) {
                *extent = extents.partition_point(|extent| extent.start + extent.len <= position);
            }
            let found = *extents
                .get(*extent)
                .filter(|extent| fits(extent))
                .ok_or_else(short)?;
            let into = position - found.start;
            let count = usize::try_from(found.len - into).map_or(len, |rest| rest.min(len));
            match found.at {
                None => buffer[..count].fill(0),
                Some(at) => {
                    volume.seek(SeekFrom::Start(at + into))?;
                    volume.read_exact(&mut buffer[..count])?;
                }
            }
            count
        }
        Layout::Compressed(stream) => stream.read_at(volume, position, buffer)?,
        Layout::Encrypted(encrypted) => encrypted.read_at(volume, position, buffer)?,
        // A compressed or deduplicated stream is never the data of another
        // one.
        Layout::Wof(_) | Layout::Dedup(_) => return Err(short()),
    })
}

/// Reads may start anywhere: a compressed file decompresses only the unit
/// that holds the position.
impl Seek for DataReader<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.position = position;
        Ok(position)
    }
}

#[cfg(test)]
#[path = "ntfs_fs_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ntfs_meta_tests.rs"]
mod meta_tests;

#[cfg(test)]
#[path = "ntfs_wof_tests.rs"]
mod wof_tests;

#[cfg(test)]
#[path = "ntfs_log_tests.rs"]
mod log_tests;

#[cfg(test)]
#[path = "ntfs_dedup_tests.rs"]
mod dedup_tests;

#[cfg(test)]
#[path = "ntfs_efs_tests.rs"]
mod efs_tests;
