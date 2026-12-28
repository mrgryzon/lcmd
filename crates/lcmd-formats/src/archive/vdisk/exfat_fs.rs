//! exFAT volumes of disk images (partitions, and bare exFAT volume images
//! without a partition table), browsed with the reader of
//! [`super::super::exfat`] and changed with its writer ([`ExFatWriter`]),
//! both through adapters (the reader and the writer themselves know nothing
//! of disks).
use std::borrow::Cow;
use std::io::{self, Read};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use crate::archive::exfat::write::{EntryTimes, ExFatWriteError, ExFatWriter, FileOptions};
use crate::archive::writable::{FileWrite, WriteFailure};
use crate::property::keys as standard_keys;
use crate::vfs::FreeSpace;
use crate::vfs::info::{
    CaseSensitivity, DirectoryModel, FsTraits, HiddenModel, NameLength, NameRules, PathStyle,
    PermissionModel,
};
use crate::vfs::{CancelToken, ReadSeek};

use super::DiskError;
use super::diagnosis::Fact;
use super::filesystem::{
    FileRef, FsDriver, ScanLimits, ScanSummary, VolumeDevice, VolumeEntry, VolumeEntryKind,
    VolumeFs, VolumeProbe, VolumeWriter,
};
use crate::archive::exfat::{
    self, DataRef, ExFatEntry, ExFatError, ExFatVolume, Limits, Region, Upcase,
};
use crate::archive::names::NameMatch;
use crate::n_;

impl From<ExFatError> for DiskError {
    fn from(error: ExFatError) -> Self {
        match error {
            ExFatError::Io(error) => Self::Io(error),
            ExFatError::Invalid(reason) => Self::Invalid(Cow::Borrowed(reason)),
            ExFatError::Cancelled => Self::Cancelled,
        }
    }
}

/// The exFAT driver.
pub(super) struct ExFatDriver;

/// The bit of [`FileRef::offset`] that marks `NoFatChain` data (the first
/// cluster is in the low 32 bits); [`FileRef::aux`] is the valid data length.
const CONTIGUOUS: u64 = 1 << 32;

fn file_ref(data: DataRef) -> FileRef {
    FileRef {
        offset: u64::from(data.first_cluster) | if data.contiguous { CONTIGUOUS } else { 0 },
        aux: data.valid,
    }
}

fn data_ref(file: FileRef) -> Option<DataRef> {
    if file.offset & !(CONTIGUOUS | u64::from(u32::MAX)) != 0 {
        return None;
    }
    Some(DataRef {
        first_cluster: u32::try_from(file.offset & u64::from(u32::MAX)).ok()?,
        contiguous: file.offset & CONTIGUOUS != 0,
        valid: file.aux,
    })
}

/// Characters exFAT names may not hold (besides U+0000–U+001F).
const FORBIDDEN_CHARS: &str = "\"*/:<>?\\|";

/// The traits of exFAT volumes: names matched without case and stored as
/// given, 255 UTF-16 units without `" * / : < > ? \ |` or control characters
/// (which the writer enforces), hidden by attribute, the Windows attributes,
/// 10 ms modification times, no practical size limit (no 4 GiB limit as on
/// FAT).
pub fn exfat_traits() -> FsTraits {
    FsTraits {
        case: CaseSensitivity::InsensitivePreserving,
        path_style: PathStyle::Posix,
        names: NameRules {
            max_length: Some(NameLength::Utf16Units(255)),
            forbidden_chars: Cow::Borrowed(FORBIDDEN_CHARS),
            forbid_control_chars: true,
            reserved_names: Cow::Borrowed(&[]),
            forbid_trailing_dot_or_space: false,
        },
        directories: DirectoryModel::Real,
        hidden: HiddenModel::Attribute,
        permissions: PermissionModel::WindowsAttributes,
        mtime_resolution: Duration::from_millis(10),
        max_file_size: None,
    }
}

impl FsDriver for ExFatDriver {
    fn id(&self) -> &'static str {
        "exfat"
    }

    /// exFAT by the name in the boot sector, or in the backup boot sector when
    /// the main one is damaged (the open then says how).
    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        if exfat::has_signature(probe.head()) {
            return Ok(Some("exFAT"));
        }
        let mut sector = [0; 512];
        for shift in 9..=12 {
            if probe.read_at(exfat::BOOT_REGION_SECTORS << shift, &mut sector)?
                && exfat::has_signature(&sector)
                && sector[108] == shift
            {
                return Ok(Some("exFAT"));
            }
        }
        Ok(None)
    }

    fn bare_volume(&self, head: &[u8], len: u64) -> bool {
        exfat::probe(head, len)
    }

    fn check(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<(), DiskError> {
        ExFatVolume::open(volume, Region::whole(len))?;
        Ok(())
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        let boot = probe.head();
        if boot.len() < 120 {
            return Ok(Vec::new());
        }
        let revision = u16::from_le_bytes([boot[104], boot[105]]);
        let volume_sectors = u64::from_le_bytes([
            boot[72], boot[73], boot[74], boot[75], boot[76], boot[77], boot[78], boot[79],
        ]);
        Ok(vec![
            Fact::new(
                n_!("Revision"),
                format!("{}.{:02}", revision >> 8, revision & 0xFF),
            ),
            Fact::new(
                n_!("Sector size"),
                format!("{} bytes", 1_u64 << boot[108].min(31)),
            ),
            Fact::new(
                n_!("Sectors per cluster"),
                (1_u64 << boot[109].min(31)).to_string(),
            ),
            Fact::new(n_!("Total sectors"), volume_sectors.to_string()),
            Fact::new(n_!("FATs"), boot[110].to_string()),
            Fact::new(
                n_!("Volume flags"),
                format!("0x{:04X}", u16::from_le_bytes([boot[106], boot[107]])),
            ),
        ])
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        let volume = ExFatVolume::open(volume, Region::whole(len))?;
        Ok(Arc::new(ExFatFs {
            volume,
            upcase: OnceLock::new(),
        }))
    }

    fn traits(&self) -> FsTraits {
        exfat_traits()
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
        let exfat = ExFatVolume::open(&mut volume, Region::whole(len))
            .map_err(|error| write_failure(error.into()))?;
        let writer =
            ExFatWriter::new(volume, exfat, scan_limits(limits), cancel).map_err(write_failure)?;
        Ok(Box::new(ExFatVolumeWriter { writer }))
    }
}

/// The reader's and writer's bounds for the scan bounds of a disk.
fn scan_limits(limits: ScanLimits) -> Limits {
    Limits {
        // A file takes up to 19 entries.
        max_records: limits.max_entries.saturating_mul(19).saturating_add(64),
        max_depth: limits.max_depth,
    }
}

/// An exFAT writer error as a [`WriteFailure`]: unsafe and unsupported
/// volumes are refused with their reason, the rest is an I/O error of the
/// matching kind.
fn write_failure(error: ExFatWriteError) -> WriteFailure {
    use io::ErrorKind;
    let kind = match error {
        ExFatWriteError::Io(error) | ExFatWriteError::Source(error) => {
            return WriteFailure::Io(error);
        }
        ExFatWriteError::Cancelled => return WriteFailure::Cancelled,
        ExFatWriteError::Unsafe(reason) => return WriteFailure::Refused(reason.message()),
        ExFatWriteError::Invalid(_) => ErrorKind::InvalidData,
        ExFatWriteError::NotFound(_) => ErrorKind::NotFound,
        ExFatWriteError::AlreadyExists(_) => ErrorKind::AlreadyExists,
        ExFatWriteError::NotADirectory(_) => ErrorKind::NotADirectory,
        ExFatWriteError::IsADirectory(_) => ErrorKind::IsADirectory,
        ExFatWriteError::DirectoryNotEmpty(_) => ErrorKind::DirectoryNotEmpty,
        ExFatWriteError::InvalidName { .. }
        | ExFatWriteError::PathTooLong(_)
        | ExFatWriteError::PathTooDeep(_) => ErrorKind::InvalidFilename,
        ExFatWriteError::Root | ExFatWriteError::MoveIntoItself => ErrorKind::InvalidInput,
        ExFatWriteError::DirectoryFull | ExFatWriteError::NoSpace { .. } => ErrorKind::StorageFull,
    };
    WriteFailure::Io(io::Error::new(kind, error.to_string()))
}

/// An [`ExFatWriter`] on a volume of a disk image.
struct ExFatVolumeWriter {
    writer: ExFatWriter<Box<dyn VolumeDevice>>,
}

impl VolumeWriter for ExFatVolumeWriter {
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
            total: self.writer.volume().geometry.heap_bytes(),
        }
    }

    /// Each writer operation writes everything back when it returns: only the
    /// sync is left.
    fn sync(&mut self) -> Result<(), WriteFailure> {
        self.writer.get_mut().sync()?;
        Ok(())
    }
}

/// An opened exFAT volume.
#[derive(Debug)]
struct ExFatFs {
    volume: ExFatVolume,
    /// Its up-case table, read by the scan.
    upcase: OnceLock<Upcase>,
}

fn entry(entry: ExFatEntry) -> VolumeEntry {
    VolumeEntry {
        path: entry.path,
        kind: if entry.is_dir {
            VolumeEntryKind::Dir
        } else {
            VolumeEntryKind::File
        },
        size: entry.size,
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
        file: if entry.is_dir {
            FileRef::default()
        } else {
            file_ref(entry.data)
        },
    }
}

impl VolumeFs for ExFatFs {
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError> {
        let limits = scan_limits(limits);
        let info = self
            .volume
            .scan(volume, limits, cancel, &mut |found| visit(entry(found)))?;
        let _ = self.upcase.set(self.volume.upcase(volume, &info));
        Ok(ScanSummary { label: info.label })
    }

    /// With the volume's up-case table (the standard one before a scan, or
    /// when the volume's cannot be used).
    fn name_match(&self) -> Option<NameMatch> {
        let upcase = self.upcase.get().cloned().unwrap_or_else(Upcase::standard);
        Some(NameMatch::Table(upcase))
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
        let data = data_ref(file)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad disk image member"))?;
        Ok(Box::new(self.volume.file_reader(volume, data, size)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_refs_round_trip() {
        for data in [
            DataRef::default(),
            DataRef {
                first_cluster: u32::MAX,
                contiguous: true,
                valid: u64::MAX,
            },
            DataRef {
                first_cluster: 7,
                contiguous: false,
                valid: 12,
            },
        ] {
            assert_eq!(data_ref(file_ref(data)), Some(data));
        }
        assert_eq!(
            data_ref(FileRef {
                offset: 1 << 40,
                aux: 0
            }),
            None
        );
    }

    #[test]
    fn traits_follow_exfat() {
        let traits = exfat_traits();
        assert!(traits.names.validate("Ünïcödé name.txt").is_ok());
        for bad in [
            "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\\b", "a\u{1}b",
        ] {
            assert!(traits.names.validate(bad).is_err(), "{bad}");
        }
        assert!(traits.names.validate(&"x".repeat(255)).is_ok());
        assert!(traits.names.validate(&"x".repeat(256)).is_err());
        assert_eq!(traits.mtime_resolution, Duration::from_millis(10));
    }
}
