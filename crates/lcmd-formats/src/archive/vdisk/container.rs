//! The container plug-in point: one [`Container`] per kind of image file (raw,
//! VHD, VDI, …), registered in [`super::CONTAINERS`].
//!
//! Adding a container: a new file in this folder with a unit struct that
//! implements [`Container`] (probe by the first and last bytes, open into a
//! [`Disk`] with a [`super::BlockMap`]), a `mod` line and one entry in
//! [`super::CONTAINERS`] (in probing order). [`crate::archive::DiskFormat`] then
//! browses it as `archive/<kind>`, `is_archive_file` and Unpack recognise it by
//! its suffixes and content, and everything above the disk (partition tables,
//! file systems, lazy indexing) works unchanged.
//!
//! An encrypted image (QCOW2 encryption, VDI) is opened without a password:
//! the container returns its disk locked ([`Disk::locked`] with a
//! [`super::crypt::LockedImage`] made from its key store's header), and
//! whoever reads it unlocks it with a password first ([`Disk::unlocked`]:
//! `DiskFormat` asks for the image's password as for an encrypted archive).
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::n_;
use crate::vfs::ReadSeek;

use super::device::{Disk, ImageFiles};
use super::{DiskError, partition};

/// What a container probe looks at.
#[derive(Clone, Copy, Debug)]
pub struct ContainerProbe<'a> {
    /// The first bytes of the image (up to [`super::HEAD_BYTES`]).
    pub head: &'a [u8],
    /// The last bytes of the image (up to [`super::TAIL_BYTES`]; empty when the
    /// image is shorter, or when it is inside another archive and no
    /// container with [`Container::needs_tail`] claims its name).
    pub tail: &'a [u8],
    /// The [`super::DEEP_BYTES`] bytes at [`super::DEEP_AT`] (empty when the
    /// image is shorter or they were not read).
    pub deep: &'a [u8],
    /// The size of the image file.
    pub len: u64,
}

/// What [`Container::open`] reads.
pub struct ContainerInput<'a> {
    /// The image file (file 0 of the disk).
    pub image: &'a mut dyn ReadSeek,
    /// Its size in bytes.
    pub len: u64,
    /// The folder of a local image, for containers whose data lies in files
    /// next to it (`None` for images inside archives).
    pub siblings: Option<&'a Siblings>,
}

/// One kind of disk image file. Implementations treat the image as hostile:
/// check every offset, length and table against the image with checked
/// arithmetic, never allocate by a declared size without a bound, and return
/// [`DiskError::Invalid`] with a short English reason (mark user-facing ones
/// with `n_!` so they are translated).
pub trait Container: Send + Sync {
    /// The stable archive kind id, `archive/<name>` (`archive/vhd`).
    fn kind(&self) -> &'static str;
    /// User-facing name in sentence case, marked with `n_!` ("VHD disk image").
    fn label(&self) -> &'static str;
    /// Lowercase file name suffixes with their dot that may hold this kind of
    /// image (`.vhd`). Files with these names are read to check their content
    /// ([`super::has_disk_suffix`]); content alone decides.
    fn suffixes(&self) -> &'static [&'static str];
    /// Whether the probe needs the last bytes of the image ([`super::TAIL_BYTES`]):
    /// for an image inside another archive they are read only for names with
    /// one of [`Container::suffixes`], as that decompresses the whole member.
    fn needs_tail(&self) -> bool {
        false
    }
    /// Whether this container is probed after FAT volume images (`FatFormat`):
    /// for raw disks, whose MBR signature a FAT boot sector also has.
    fn after_volume_images(&self) -> bool {
        false
    }
    /// Whether the image is of this kind. Containers are asked in the order of
    /// [`super::CONTAINERS`]; the first that answers `true` opens it.
    fn probe(&self, probe: &ContainerProbe<'_>) -> bool;
    /// The checked disk in the image; locked ([`Disk::locked`]) when its data
    /// is encrypted.
    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError>;
}

/// The kind of image file holding a disk: a registered [`Container`]. Compared
/// by [`Container::kind`].
#[derive(Clone, Copy)]
pub struct ContainerKind(&'static dyn Container);

impl ContainerKind {
    /// A raw disk with a partition table.
    pub const RAW: Self = Self(&RawContainer);
    /// A VHD image (Virtual PC, Hyper-V generation 1).
    pub const VHD: Self = Self(&super::vhd::VhdContainer);
    /// A VDI image (`VirtualBox`).
    pub const VDI: Self = Self(&super::vdi::VdiContainer);
    /// A VHDX image (Hyper-V).
    pub const VHDX: Self = Self(&super::vhdx::VhdxContainer);
    /// A VMDK image (`VMware`): a sparse extent or a descriptor.
    pub const VMDK: Self = Self(&super::vmdk::VmdkContainer);

    pub const fn new(container: &'static dyn Container) -> Self {
        Self(container)
    }

    pub fn container(self) -> &'static dyn Container {
        self.0
    }

    /// The archive kind id ([`Container::kind`]).
    pub fn kind(self) -> &'static str {
        self.0.kind()
    }
}

impl PartialEq for ContainerKind {
    fn eq(&self, other: &Self) -> bool {
        self.0.kind() == other.0.kind()
    }
}

impl Eq for ContainerKind {}

impl fmt::Debug for ContainerKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0.kind())
    }
}

/// Raw disk images: the image is the disk, with an MBR (or the protective MBR
/// of a GPT disk) at its start, or one bare volume of a file system whose
/// driver recognises it ([`super::FsDriver::bare_volume`]: ext2/3/4, exFAT, NTFS;
/// [`super::FsDriver::bare_volume_deep`]: Btrfs). A local image named like
/// the first part of a split image (`name.001`, `name.000`) with later parts
/// next to it is the disk of all its parts ([`super::split`]).
struct RawContainer;

impl Container for RawContainer {
    fn kind(&self) -> &'static str {
        "archive/disk"
    }

    fn label(&self) -> &'static str {
        n_!("Raw disk image")
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".img", ".raw", ".luks"]
    }

    fn after_volume_images(&self) -> bool {
        true
    }

    fn probe(&self, probe: &ContainerProbe<'_>) -> bool {
        partition::is_mbr(probe.head, probe.len)
            || super::is_bare_volume(probe.head, probe.deep, probe.len, super::FILE_SYSTEMS)
    }

    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
        if let Some(siblings) = input.siblings
            && let Some(disk) = super::split::open(siblings, input.len)?
        {
            return Ok(disk);
        }
        Ok(Disk::raw(input.len))
    }
}

/// The folder of a local disk image, for containers that read files next to it
/// (VMDK extents, the later parts of a split raw image). Only plain file names
/// in that folder can be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Siblings {
    dir: PathBuf,
    /// The file name of the image itself (`None` for the folder above).
    image: Option<String>,
}

impl Siblings {
    /// The files next to the local image `image`.
    pub fn of(image: &Path) -> Option<Self> {
        let dir = image.parent()?;
        Some(Self {
            dir: if dir.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                dir.to_path_buf()
            },
            image: image
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned),
        })
    }

    /// The folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file name of the image these are the siblings of, when it is
    /// valid UTF-8.
    pub fn image_name(&self) -> Option<&str> {
        self.image.as_deref()
    }

    /// Whether `name` (read from the image: hostile) is a plain file name: not
    /// empty, `.` or `..`, without separators, drive letters or NUL.
    pub fn is_plain_name(name: &str) -> bool {
        !name.is_empty()
            && name != "."
            && name != ".."
            && name.len() <= 255
            && !name.contains(['/', '\\', ':', '\0'])
    }

    /// The files of the folder above (the parent folder of the image's
    /// folder), for files kept one level up (a `VirtualBox` machine file);
    /// `None` at the root.
    pub fn parent(&self) -> Option<Self> {
        if self.dir == Path::new(".") {
            return Some(Self {
                dir: PathBuf::from(".."),
                image: None,
            });
        }
        let parent = self.dir.parent()?;
        Some(Self {
            dir: if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            },
            image: None,
        })
    }

    /// The names of the files in the folder whose names end with `suffix`
    /// (ASCII letter case ignored), sorted; at most `max` of them, looking at
    /// no more than [`MAX_FOLDER_SCAN`] names.
    pub fn names_ending_with(&self, suffix: &str, max: usize) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)?.take(MAX_FOLDER_SCAN) {
            let Ok(entry) = entry else { continue };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let matches = name.len() > suffix.len()
                && name
                    .get(name.len() - suffix.len()..)
                    .is_some_and(|end| end.eq_ignore_ascii_case(suffix));
            if matches && Self::is_plain_name(&name) {
                names.push(name);
            }
        }
        names.sort();
        names.truncate(max);
        Ok(names)
    }

    /// The bytes of the regular file `name` next to the image, or `None` when
    /// it is not a regular file or is larger than `max` bytes.
    pub fn read_small(&self, name: &str, max: u64) -> io::Result<Option<Vec<u8>>> {
        if !Self::is_plain_name(name) {
            return Ok(None);
        }
        // Not opened unless it is a regular file (opening a FIFO blocks).
        let metadata = fs::metadata(self.dir.join(name))?;
        if !metadata.is_file() || metadata.len() > max {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        self.open(name)?.take(max + 1).read_to_end(&mut bytes)?;
        Ok((bytes.len() as u64 <= max).then_some(bytes))
    }

    /// Opens the file `name` next to the image (read-only).
    pub fn open(&self, name: &str) -> io::Result<File> {
        if !Self::is_plain_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::gettext("the disk image refers to a file outside its folder"),
            ));
        }
        File::open(self.dir.join(name))
    }

    /// Opens the file `name` next to the image like [`Self::open`]; when there is
    /// none, the one file whose name differs only in letter case (image files
    /// written on Windows name their files in any case). Returns the name of the
    /// file opened. Looks at no more than [`MAX_FOLDER_SCAN`] names.
    pub fn open_ignoring_case(&self, name: &str) -> io::Result<(String, File)> {
        match self.open(name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let wanted = name.to_lowercase();
                let mut found = None;
                for entry in fs::read_dir(&self.dir)?.take(MAX_FOLDER_SCAN) {
                    let Ok(entry) = entry else { continue };
                    let Some(other) = entry.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    if other.to_lowercase() == wanted && Self::is_plain_name(&other) {
                        if found.is_some() {
                            // Ambiguous: refuse rather than guess.
                            return Err(error);
                        }
                        found = Some(other);
                    }
                }
                let other = found.ok_or(error)?;
                let file = self.open(&other)?;
                Ok((other, file))
            }
            result => result.map(|file| (name.to_owned(), file)),
        }
    }
}

/// The most names [`Siblings::open_ignoring_case`] reads from the folder.
pub const MAX_FOLDER_SCAN: usize = 100_000;

/// [`ImageFiles`] that are files next to a local image: file `n` is
/// `names[n - 1]`.
#[derive(Clone, Debug)]
pub struct SiblingFiles {
    pub siblings: Siblings,
    pub names: Arc<[String]>,
}

impl ImageFiles for SiblingFiles {
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>> {
        let name = usize::try_from(file)
            .ok()
            .and_then(|file| file.checked_sub(1))
            .and_then(|index| self.names.get(index))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "bad disk image file number")
            })?;
        Ok(Box::new(self.siblings.open(name)?))
    }
}
