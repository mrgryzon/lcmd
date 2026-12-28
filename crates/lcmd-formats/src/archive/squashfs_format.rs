//! `SquashFS` images as archives: `.squashfs` files, Snap packages and the
//! images inside `AppImage` programs, read by the parser in [`super::squashfs`].
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use crate::VfsError;
use crate::i18n::gettext;
use crate::n_;
use crate::property::PropertyDescriptor;
use crate::vfs::ReadSeek;
use crate::vfs::info::{FsKind, FsTraits};

use super::fat::{self, Region};
use super::squashfs::{SUPERBLOCK_LEN, SquashFs, io_error, is_squashfs};
use super::vdisk::{
    DiskError, Extended, FileRef, ScanLimits, VolumeFs, VolumeReader, squashfs_properties,
    squashfs_traits,
};
use super::{
    ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes, iso,
    property_descriptors, sfx, vdisk_format,
};

/// `SquashFS` images (`archive/squashfs`), recognised by their magic whatever
/// the name, by the `.squashfs` and `.sqfs` names when nothing else matches
/// (so that a damaged one says why it cannot be read), and inside a program: an
/// `AppImage` of type 2 is an ELF program with the image after it
/// ([`sfx::Payload::SquashFs`]). Read-only by design.
///
/// `.snap` and `.sfs` files are browsed when they hold an image
/// ([`super::is_archive_file`]): other files use those names, too.
///
/// Permissions and owners are reported as `unix.mode`, `unix.uid` and
/// `unix.gid`, symbolic links are listed as links (never followed), device
/// nodes, FIFOs and sockets as special files (never read or made). The size
/// limits are those of [`IndexBuilder::add_volume_entry`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SquashFsFormat;

/// The opened image, kept with the index.
struct State {
    region: Region,
    fs: SquashFs,
}

/// Where the `SquashFS` image lies in `reader` (`size` bytes): all of it, or what
/// follows the program of an `AppImage`.
///
/// # Errors
///
/// Reading failed ([`DiskError::Io`]), or an `AppImage` holds something else
/// (the reason says what).
fn squashfs_region<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
) -> Result<Region, DiskError> {
    let whole = Region::whole(size);
    match sfx::scan(reader, size)? {
        Some(sfx::Payload::SquashFs { offset }) => Ok(Region {
            offset,
            len: size.saturating_sub(offset),
        }),
        Some(sfx::Payload::AppImage(payload)) => {
            Err(DiskError::Unsupported(Cow::Borrowed(payload.message())))
        }
        _ => Ok(whole),
    }
}

/// Opens the `SquashFS` image in `reader` (see [`squashfs_region`]).
///
/// # Errors
///
/// As [`squashfs_region`], or the image is damaged or of a variant that is not
/// read.
pub fn open_squashfs<R: Read + Seek>(
    reader: &mut R,
    size: u64,
) -> Result<(Region, SquashFs), DiskError> {
    let region = squashfs_region(reader, size)?;
    let mut volume = VolumeReader::new(reader, region);
    let fs = SquashFs::open(&mut volume, region.len)?;
    Ok((region, fs))
}

/// Whether the image `reader` starts with is `SquashFS` (of any version).
pub(super) fn probe_reader<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> bool {
    let mut head = [0; SUPERBLOCK_LEN];
    len >= head.len() as u64
        && reader.seek(SeekFrom::Start(0)).is_ok()
        && reader.read_exact(&mut head).is_ok()
        && is_squashfs(&head)
}

/// [`probe_reader`] of the local file `path`; `false` when it cannot be read.
pub(super) fn probe_file(path: &Path) -> bool {
    File::open(path).is_ok_and(|mut file| {
        file.metadata()
            .is_ok_and(|metadata| metadata.is_file() && probe_reader(&mut file, metadata.len()))
    })
}

/// Whether Unpack and Test read the local file `path` as this format, decided
/// as when browsing: an image by its magic, or an `AppImage` of type 2 (one
/// without a `SquashFS` image fails, saying so).
#[must_use]
pub fn is_squashfs_file(path: &Path) -> bool {
    if probe_file(path) {
        return true;
    }
    matches!(
        sfx::scan_file(path),
        Some(sfx::Payload::SquashFs { .. } | sfx::Payload::AppImage(_))
    ) && iso::probe_file(path).is_none()
}

/// Whether `path` has the name of an image, for files nothing else recognises.
#[must_use]
pub fn has_squashfs_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| SquashFsFormat.matches_name(&name.to_string_lossy()))
}

fn failure(builder: &IndexBuilder<'_>, error: DiskError) -> VfsError {
    match error {
        DiskError::Io(error) => builder.read_error(error),
        DiskError::Cancelled => VfsError::Cancelled,
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => {
            builder.invalid(&gettext(&reason))
        }
        DiskError::Refused(refusal) => builder.invalid(&refusal.message),
    }
}

/// The image `context` was indexed with and a reader of its bytes.
fn opened<'a>(
    input: ArchiveInput<'_>,
    context: &'a OpenContext<'_>,
) -> io::Result<(&'a State, Box<dyn ReadSeek + Send>)> {
    let reader = input
        .into_reader()
        .ok_or_else(|| io::Error::other("SquashFS images are read through a reader"))?;
    let state = context
        .state
        .and_then(|state| state.downcast_ref::<State>())
        .ok_or_else(|| io::Error::other("the SquashFS index is missing its image"))?;
    Ok((state, Box::new(VolumeReader::new(reader, state.region))))
}

fn file_ref(member: &Member) -> FileRef {
    FileRef {
        offset: member.offset,
        aux: member.aux,
    }
}

impl ArchiveFormat for SquashFsFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/squashfs")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("SquashFS image"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".squashfs", ".sqfs"])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        if is_squashfs(probe.head) {
            return true;
        }
        // An AppImage of type 1 is a program and an ISO 9660 image at once.
        let in_program = probe.disc.is_none()
            && matches!(
                probe.sfx,
                Some(sfx::Payload::SquashFs { .. } | sfx::Payload::AppImage(_))
            );
        in_program || self.matches_name(probe.name)
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let mut reader = input.into_reader().ok_or_else(|| {
            builder.invalid(crate::n_!("SquashFS images are read through a reader"))
        })?;
        let size = builder.archive_size();
        let (region, fs) =
            open_squashfs(&mut reader, size).map_err(|error| failure(builder, error))?;
        let max_entries = builder.config().max_entries;
        let limits = ScanLimits {
            max_entries,
            max_depth: fat::MAX_DEPTH,
        };
        let mut entries = Vec::new();
        fs.scan(
            &mut VolumeReader::new(&mut reader, region),
            limits,
            builder.cancel(),
            &mut |entry| {
                builder.count_scanned();
                entries.push(entry);
                Ok(())
            },
        )
        .map_err(|error| failure(builder, error))?;
        vdisk_format::add_entries(builder, "", entries)?;
        builder.set_state(Arc::new(State { region, fs }));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let (state, volume) = opened(input, context)?;
        state.fs.open_file(volume, file_ref(member), member.size)
    }

    fn member_extended(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Extended> {
        let (state, mut volume) = opened(input, context)?;
        state
            .fs
            .extended(&mut *volume, file_ref(member))
            .map_err(io_error)
    }

    fn traits(&self) -> FsTraits {
        squashfs_traits()
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(squashfs_properties())
    }
}
