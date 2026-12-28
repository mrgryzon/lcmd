//! FAT12/16/32 volumes of disk images, browsed with the reader of
//! [`super::super::fat`] and changed with its writer ([`FatWriter`]), both
//! through adapters (the FAT reader and writer themselves are unchanged).
use std::borrow::Cow;
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::archive::fat::write::{EntryTimes, FatWriter, FileOptions, MAX_FILE_SIZE};
use crate::archive::fat_format::write_failure;
use crate::archive::names::NameMatch;
use crate::archive::writable::{FileWrite, WriteFailure};
use crate::n_;
use crate::property::keys as standard_keys;
use crate::vfs::FreeSpace;
use crate::vfs::info::{CaseSensitivity, DirectoryModel, FsTraits, NameRules, PathStyle};
use crate::vfs::info::{HiddenModel, PermissionModel};
use crate::vfs::{CancelToken, ReadSeek};

use super::DiskError;
use super::diagnosis::Fact;
use super::filesystem::{
    FileRef, FsDriver, ScanLimits, ScanSummary, VolumeDevice, VolumeEntry, VolumeEntryKind,
    VolumeFs, VolumeProbe, VolumeWriter,
};
use crate::archive::fat::{self, FatEntry, FatError, FatType, FatVolume, Limits, Region};

impl From<FatError> for DiskError {
    fn from(error: FatError) -> Self {
        match error {
            FatError::Io(error) => Self::Io(error),
            FatError::Invalid(reason) => Self::Invalid(Cow::Borrowed(reason)),
            FatError::Cancelled => Self::Cancelled,
        }
    }
}

/// The FAT driver.
pub(super) struct FatDriver;

fn type_name(fat_type: FatType) -> &'static str {
    match fat_type {
        FatType::Fat12 => "FAT12",
        FatType::Fat16 => "FAT16",
        FatType::Fat32 => "FAT32",
    }
}

/// The BIOS parameter block fields of the boot sector `boot`, for the
/// diagnosis.
fn boot_sector_facts(boot: &[u8]) -> Vec<Fact> {
    if boot.len() < 64 {
        return Vec::new();
    }
    let word = |at: usize| u16::from_le_bytes([boot[at], boot[at + 1]]);
    let long = |at: usize| u32::from_le_bytes([boot[at], boot[at + 1], boot[at + 2], boot[at + 3]]);
    let total = if word(19) == 0 {
        long(32)
    } else {
        u32::from(word(19))
    };
    let mut facts = Vec::new();
    let oem: String = boot[3..11]
        .iter()
        .map(|&byte| {
            if (0x20..0x7F).contains(&byte) {
                char::from(byte)
            } else {
                '?'
            }
        })
        .collect();
    facts.push(Fact::new(n_!("OEM name"), oem.trim_end().to_owned()));
    facts.push(Fact::new(n_!("Sector size"), format!("{} bytes", word(11))));
    facts.push(Fact::new(n_!("Sectors per cluster"), boot[13].to_string()));
    facts.push(Fact::new(n_!("Reserved sectors"), word(14).to_string()));
    facts.push(Fact::new(n_!("FATs"), boot[16].to_string()));
    facts.push(Fact::new(n_!("Root folder entries"), word(17).to_string()));
    facts.push(Fact::new(n_!("Total sectors"), total.to_string()));
    facts.push(Fact::new(
        n_!("Media descriptor"),
        format!("0x{:02X}", boot[21]),
    ));
    facts
}

/// The traits of FAT volumes (as `FatFormat` has them for floppy images):
/// names matched without case and stored as given, Win32 name rules (which
/// the writer enforces), hidden by attribute or dot, the FAT attributes,
/// two-second modification times, files below 4 GiB.
pub fn fat_traits() -> FsTraits {
    FsTraits {
        case: CaseSensitivity::InsensitivePreserving,
        path_style: PathStyle::Posix,
        names: NameRules::windows(),
        directories: DirectoryModel::Real,
        hidden: HiddenModel::Both,
        permissions: PermissionModel::WindowsAttributes,
        mtime_resolution: Duration::from_secs(2),
        max_file_size: Some(MAX_FILE_SIZE),
    }
}

impl FsDriver for FatDriver {
    fn id(&self) -> &'static str {
        "fat"
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        let head = probe.head();
        let head = &head[..head.len().min(fat::HEAD_BYTES)];
        Ok(fat::probe(head, probe.len(), false).map(|geometry| type_name(geometry.fat_type)))
    }

    fn check(&self, _volume: &mut dyn ReadSeek, _len: u64) -> Result<(), DiskError> {
        // The boot sector was checked to identify it; reading the tables is
        // what a scan does.
        Ok(())
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        Ok(boot_sector_facts(probe.head()))
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        let volume = FatVolume::open(volume, Region::whole(len), false)?;
        Ok(Arc::new(FatFs::new(volume)))
    }

    fn traits(&self) -> FsTraits {
        fat_traits()
    }

    fn properties(&self) -> &'static [&'static str] {
        &[
            standard_keys::WIN_ATTRIBUTES,
            standard_keys::WIN_READONLY,
            standard_keys::WIN_HIDDEN,
            standard_keys::WIN_SYSTEM,
            standard_keys::WIN_ARCHIVE,
            standard_keys::CREATED,
            standard_keys::ACCESSED,
        ]
    }

    fn writable(&self) -> bool {
        true
    }

    fn open_writer(
        &self,
        mut volume: Box<dyn VolumeDevice>,
        len: u64,
        limits: ScanLimits,
        cancel: &CancelToken,
    ) -> Result<Box<dyn VolumeWriter>, WriteFailure> {
        let fat = FatVolume::open(&mut volume, Region::whole(len), false)
            .map_err(|error| write_failure(error.into()))?;
        let limits = Limits {
            // Long names take up to 20 slots besides the short entry.
            max_records: limits.max_entries.saturating_mul(21).saturating_add(16),
            max_depth: limits.max_depth,
        };
        let writer = FatWriter::new(volume, fat, limits, cancel).map_err(write_failure)?;
        Ok(Box::new(FatVolumeWriter { writer }))
    }
}

/// A [`FatWriter`] on a partition of a disk image.
struct FatVolumeWriter {
    writer: FatWriter<Box<dyn VolumeDevice>>,
}

impl VolumeWriter for FatVolumeWriter {
    fn create_dir(&mut self, path: &str, now: SystemTime) -> Result<(), WriteFailure> {
        self.writer.create_dir(path, now).map_err(write_failure)
    }

    fn write_file(
        &mut self,
        path: &str,
        data: &mut dyn Read,
        size: Option<u64>,
        options: FileWrite,
        cancel: &CancelToken,
    ) -> Result<(), WriteFailure> {
        let mut file = FileOptions::new(options.now);
        file.overwrite = options.overwrite;
        self.writer
            .write_file(path, data, size, file, cancel)
            .map(|_| ())
            .map_err(write_failure)
    }

    fn remove_file(&mut self, path: &str) -> Result<(), WriteFailure> {
        self.writer.remove_file(path).map_err(write_failure)
    }

    fn remove_dir(&mut self, path: &str) -> Result<(), WriteFailure> {
        self.writer.remove_dir(path).map_err(write_failure)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), WriteFailure> {
        self.writer.rename(from, to).map_err(write_failure)
    }

    fn set_modified(&mut self, path: &str, modified: SystemTime) -> Result<(), WriteFailure> {
        let times = EntryTimes {
            modified: Some(modified),
            ..EntryTimes::default()
        };
        self.writer.set_times(path, times).map_err(write_failure)
    }

    fn entry(&mut self, path: &str) -> Result<VolumeEntry, WriteFailure> {
        self.writer.entry(path).map(entry).map_err(write_failure)
    }

    fn space(&self) -> FreeSpace {
        FreeSpace {
            available: self.writer.free_bytes(),
            total: self.writer.volume().geometry.data_bytes(),
        }
    }

    /// Each writer operation writes everything back when it returns: only the
    /// sync is left.
    fn sync(&mut self) -> Result<(), WriteFailure> {
        self.writer.get_mut().sync()?;
        Ok(())
    }
}

/// An opened FAT volume. Its region is relative to the reader it is given
/// (the volume itself for partitions, the image file for floppy images).
#[derive(Debug)]
pub struct FatFs {
    volume: FatVolume,
}

impl FatFs {
    pub fn new(volume: FatVolume) -> Self {
        Self { volume }
    }
}

fn entry(entry: FatEntry) -> VolumeEntry {
    VolumeEntry {
        path: entry.path,
        kind: if entry.is_dir {
            VolumeEntryKind::Dir
        } else {
            VolumeEntryKind::File
        },
        size: if entry.is_dir { 0 } else { entry.size },
        modified: entry.modified,
        created: entry.created,
        accessed: entry.accessed,
        changed: None,
        attributes: Some(u32::from(entry.attributes)),
        mode: None,
        uid: None,
        gid: None,
        reparse: None,
        locked: false,
        file: FileRef {
            offset: if entry.is_dir {
                0
            } else {
                u64::from(entry.first_cluster)
            },
            aux: 0,
        },
    }
}

impl VolumeFs for FatFs {
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError> {
        let limits = Limits {
            // Long names take up to 20 slots besides the short entry.
            max_records: limits.max_entries.saturating_mul(21).saturating_add(16),
            max_depth: limits.max_depth,
        };
        let info = self
            .volume
            .scan(volume, limits, cancel, &mut |found| visit(entry(found)))?;
        Ok(ScanSummary { label: info.label })
    }

    fn name_match(&self) -> Option<NameMatch> {
        Some(NameMatch::Fat)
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
        let first = u32::try_from(file.offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad disk image member"))?;
        Ok(Box::new(self.volume.file_reader(volume, first, size)))
    }
}
