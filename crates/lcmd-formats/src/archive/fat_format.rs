//! FAT disk images (floppies and superfloppies), read by the reader in
//! [`super::fat`] and changed in place by its writer ([`super::fat::write`]).
use std::any::Any;
use std::borrow::Cow;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::VfsError;
use crate::n_;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::vfs::CancelToken;
use crate::vfs::FreeSpace;
use crate::vfs::info::{
    CaseSensitivity, DirectoryModel, FsKind, FsTraits, HiddenModel, NameRules, PathStyle,
    PermissionModel,
};

use super::fat::write::{EntryTimes, FatWriteError, FatWriter, FileOptions, MAX_FILE_SIZE};
use super::fat::{self, FatEntry, FatError, FatVolume, Limits, Region};
use super::names::NameMatch;
use super::writable::{ArchiveWriter, FileWrite, WriteFailure, WriterContext, slash_path};
use super::{
    ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
    property_descriptors,
};

/// FAT12, FAT16 and FAT32 disk images without a partition table (`archive/fat`):
/// floppy images (`.img`, `.ima`, `.flp`, `.vfd`, `.dsk`) and superfloppies,
/// recognised by their boot sector whatever the name ([`fat::probe`]); DOS 1.x
/// floppies without a parameter block only with a floppy image name. Writable
/// in place ([`super::writable`]) with the FAT writer, which refuses volumes
/// that need checking.
///
/// Names are the VFAT long names, else the 8.3 names; the FAT attributes are
/// reported as the `win.*` properties (hidden files are hidden), modification
/// times are local time. The volume label is kept with the index
/// ([`super::ArchiveVfs::volume_label`]).
///
/// Members are stored, not compressed: the size limits are those of
/// [`IndexBuilder::add_stored`]; [`Member::offset`] holds the first cluster, and
/// the chain is followed and checked while reading.
#[derive(Clone, Copy, Debug, Default)]
pub struct FatFormat;

/// Why a scan stopped: the reader, or the index refusing a member.
enum Failure {
    Fat(FatError),
    Index(VfsError),
}

impl From<FatError> for Failure {
    fn from(error: FatError) -> Self {
        Self::Fat(error)
    }
}

impl ArchiveFormat for FatFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/fat")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("FAT disk image"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        // Detected by content only: `.img` and `.dsk` name many other things.
        Suffixes::Static(&[])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        fat::probe(probe.head, probe.size, fat::has_floppy_suffix(probe.name)).is_some()
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut reader = input
            .into_reader()
            .ok_or_else(|| builder.invalid(crate::n_!("disk images are read through a reader")))?;
        let size = builder.archive_size();
        let floppy_name = fat::has_floppy_suffix(&builder.container_name().to_ascii_lowercase());
        let volume = FatVolume::open(&mut reader, Region::whole(size), floppy_name)
            .map_err(|error| fat_error(builder, error))?;
        let limits = Limits {
            // Long names take up to 20 slots besides the short entry.
            max_records: builder
                .config()
                .max_entries
                .saturating_mul(21)
                .saturating_add(16),
            max_depth: fat::MAX_DEPTH,
        };
        let cancel = builder.cancel().clone();
        // A file system that can be changed in place: its names are kept as
        // stored and two entries of one name refused (a damaged volume), as
        // for file systems in disk images, never renamed (`member_names`), so
        // a change always reaches the entry it names.
        let result = volume.scan(&mut reader, limits, &cancel, &mut |entry| {
            builder
                .add_volume_entry(entry.path.as_bytes(), member_of(&entry))
                .map_err(Failure::Index)
        });
        let info = result.map_err(|failure| match failure {
            Failure::Index(error) => error,
            Failure::Fat(error) => fat_error(builder, error),
        })?;
        if let Some(label) = &info.label {
            builder.set_label(label);
        }
        builder.set_state(Arc::new(volume));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let reader = input
            .into_reader()
            .ok_or_else(|| io::Error::other("disk images are read through a reader"))?;
        let volume = context
            .state
            .and_then(|state| state.downcast_ref::<FatVolume>())
            .ok_or_else(|| io::Error::other("disk image index is missing its volume"))?;
        let first = u32::try_from(member.offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad FAT cluster"))?;
        if member.size == 0 {
            return Ok(Box::new(io::empty()));
        }
        Ok(Box::new(volume.file_reader(reader, first, member.size)))
    }

    /// The FAT file system: names matched without case and stored as given,
    /// Win32 name rules (which the writer enforces), hidden by attribute or dot,
    /// the FAT attributes, two-second modification times, files below 4 GiB.
    fn traits(&self) -> FsTraits {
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

    /// FAT names ignore case ([`crate::archive::fat::same_name`]).
    fn name_match(
        &self,
        _: Option<&(dyn Any + Send + Sync)>,
        _: Option<&(dyn Any + Send + Sync)>,
        _: &Path,
    ) -> Option<NameMatch> {
        Some(NameMatch::Fat)
    }

    fn writable_at(&self, _: Option<&(dyn Any + Send + Sync)>, _: &Path) -> bool {
        true
    }

    fn open_writer(
        &self,
        mut device: fs::File,
        _: &Path,
        context: &WriterContext<'_>,
    ) -> Result<Box<dyn ArchiveWriter>, WriteFailure> {
        let volume = if let Some(volume) = context
            .state
            .and_then(|state| state.downcast_ref::<FatVolume>())
        {
            volume.clone()
        } else {
            let size = device.metadata()?.len();
            FatVolume::open(&mut device, Region::whole(size), true)
                .map_err(|error| write_failure(error.into()))?
        };
        let limits = Limits {
            max_records: context
                .config
                .max_entries
                .saturating_mul(21)
                .saturating_add(16),
            max_depth: fat::MAX_DEPTH,
        };
        let writer =
            FatWriter::new(device, volume, limits, context.cancel).map_err(write_failure)?;
        Ok(Box::new(FatImageWriter { writer }))
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            standard_keys::WIN_ATTRIBUTES,
            standard_keys::WIN_READONLY,
            standard_keys::WIN_HIDDEN,
            standard_keys::WIN_SYSTEM,
            standard_keys::WIN_ARCHIVE,
            standard_keys::CREATED,
            standard_keys::ACCESSED,
        ])
    }
}

/// The index member of a file or folder of the volume.
fn member_of(entry: &FatEntry) -> Member {
    let attributes = Some(u32::from(entry.attributes));
    if entry.is_dir {
        Member {
            modified: entry.modified,
            created: entry.created,
            accessed: entry.accessed,
            attributes,
            ..Member::directory()
        }
    } else {
        Member {
            modified: entry.modified,
            created: entry.created,
            accessed: entry.accessed,
            offset: u64::from(entry.first_cluster),
            attributes,
            ..Member::file(entry.size)
        }
    }
}

fn fat_error(builder: &IndexBuilder<'_>, error: FatError) -> VfsError {
    match error {
        FatError::Cancelled => VfsError::Cancelled,
        FatError::Io(error) => builder.read_error(error),
        FatError::Invalid(reason) => builder.invalid(reason),
    }
}

/// A [`FatWriter`] on the image file.
struct FatImageWriter {
    writer: FatWriter<fs::File>,
}

impl ArchiveWriter for FatImageWriter {
    fn create_dir(&mut self, path: &Path, now: SystemTime) -> Result<(), WriteFailure> {
        self.writer
            .create_dir(&slash_path(path), now)
            .map_err(write_failure)
    }

    fn write_file(
        &mut self,
        path: &Path,
        data: &mut dyn Read,
        size: Option<u64>,
        options: FileWrite,
        cancel: &CancelToken,
    ) -> Result<(), WriteFailure> {
        let mut file = FileOptions::new(options.now);
        file.overwrite = options.overwrite;
        self.writer
            .write_file(&slash_path(path), data, size, file, cancel)
            .map(|_| ())
            .map_err(write_failure)
    }

    fn remove_file(&mut self, path: &Path) -> Result<(), WriteFailure> {
        self.writer
            .remove_file(&slash_path(path))
            .map_err(write_failure)
    }

    fn remove_dir(&mut self, path: &Path) -> Result<(), WriteFailure> {
        self.writer
            .remove_dir(&slash_path(path))
            .map_err(write_failure)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> Result<(), WriteFailure> {
        self.writer
            .rename(&slash_path(from), &slash_path(to))
            .map_err(write_failure)
    }

    fn space(&self) -> Option<FreeSpace> {
        Some(FreeSpace {
            available: self.writer.free_bytes(),
            total: self.writer.volume().geometry.data_bytes(),
        })
    }

    fn set_modified(&mut self, path: &Path, modified: SystemTime) -> Result<(), WriteFailure> {
        let times = EntryTimes {
            modified: Some(modified),
            ..EntryTimes::default()
        };
        self.writer
            .set_times(&slash_path(path), times)
            .map_err(write_failure)
    }

    fn member(&mut self, path: &Path) -> Result<(PathBuf, Member), WriteFailure> {
        let entry = self
            .writer
            .entry(&slash_path(path))
            .map_err(write_failure)?;
        Ok((PathBuf::from(&entry.path), member_of(&entry)))
    }

    /// Each writer operation writes everything back when it returns: only the
    /// sync is left.
    fn sync(&mut self) -> Result<(), WriteFailure> {
        self.writer.get_ref().sync_data()?;
        Ok(())
    }
}

/// A writer error as a [`WriteFailure`]: the kind of I/O error that says what
/// went wrong, the writer's text as the message.
pub(super) fn write_failure(error: FatWriteError) -> WriteFailure {
    use io::ErrorKind;
    let kind = match error {
        FatWriteError::Io(error) | FatWriteError::Source(error) => return WriteFailure::Io(error),
        FatWriteError::Cancelled => return WriteFailure::Cancelled,
        FatWriteError::Unsafe(reason) => return WriteFailure::NeedsCheck(reason.to_string()),
        FatWriteError::Invalid(_) => ErrorKind::InvalidData,
        FatWriteError::NotFound(_) => ErrorKind::NotFound,
        FatWriteError::AlreadyExists(_) => ErrorKind::AlreadyExists,
        FatWriteError::NotADirectory(_) => ErrorKind::NotADirectory,
        FatWriteError::IsADirectory(_) => ErrorKind::IsADirectory,
        FatWriteError::DirectoryNotEmpty(_) => ErrorKind::DirectoryNotEmpty,
        FatWriteError::InvalidName { .. }
        | FatWriteError::PathTooLong(_)
        | FatWriteError::PathTooDeep(_) => ErrorKind::InvalidFilename,
        FatWriteError::Root | FatWriteError::MoveIntoItself => ErrorKind::InvalidInput,
        FatWriteError::RootDirectoryFull
        | FatWriteError::DirectoryFull
        | FatWriteError::NoSpace { .. } => ErrorKind::StorageFull,
        FatWriteError::FileTooLarge => ErrorKind::FileTooLarge,
    };
    WriteFailure::Io(io::Error::new(kind, error.to_string()))
}
