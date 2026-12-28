//! Writing into a VMDK image whose descriptor names extent files next to it
//! (monolithicFlat, twoGbMaxExtentFlat, twoGbMaxExtentSparse, vmfs; a delta
//! image too): [`ExtentsMap`], the [`WritableMap`] of the descriptor, and
//! [`ExtentFiles`], which opens the extent files for it.
//!
//! - **Which images.** Only descriptors whose extents are all `RW` and flat
//!   (`FLAT`, `VMFS`) or uncompressed hosted sparse (`SPARSE`) files; the
//!   files must be regular files (not links or special files), distinct
//!   (no hard link to another one or to the descriptor), flat extents in one
//!   file must not overlap and a sparse extent file holds nothing else
//!   ([`ExtentFiles::new`], when the image is opened). Every other one is
//!   read-only with its reason (`vmdk.rs`).
//! - **Files.** Each extent file is opened for writing as split raw images
//!   open their parts (`split.rs`): by its plain name in the descriptor's
//!   folder, not following a link and without blocking, and it must still be
//!   the regular file found when the image was opened (identity); a flat one
//!   also of the same size, and written only within it; a sparse one at least
//!   as large (it grows by its own appends).
//! - **Order of writes.** Before the first change, the descriptor's `CID`
//!   gets a new random value in place (eight hex digits; nothing else of the
//!   descriptor changes, so its size stays) and is synced, as qemu does on
//!   the first write: a delta image of this one then notices that its parent
//!   changed. An interruption after that leaves the disk as it was with a new
//!   `CID`. Then: flat extents are written in place, into the file that holds
//!   the range (a write that crosses into the next extent is split there).
//!   A sparse extent is written as a monolithicSparse image is
//!   (`vmdk_write.rs`: grains in place, new grains and grain tables appended
//!   to its file, their table entries written and synced after the grains
//!   are, through `append.rs`), each extent with its own writer created when
//!   first written. Before a write lands in another extent than the one with
//!   uncommitted grains (or in place, in a flat extent), those grains are
//!   committed, so writes reach the files in the order they were made.
//! - Writes into a delta image allocate grains that first get the parent
//!   disk's bytes at their logical offset (the extent's start added).
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::i18n::gettext;
use crate::vfs::ReadSeek;

use super::append::AppendMap;
use super::container::Siblings;
use super::device::{
    Backing, BlockMap, Disk, Extent, FileAccess, ImageFile, ImageFiles, OneWrite, ParentBytes,
    WritableMap, WriteFiles,
};
use super::split::{Bounded, open_regular};
use super::vmdk::{
    EXTENT_LINK_WRITE_MESSAGE, MAX_DESCRIPTOR_BYTES, Part, Storage, VmdkMap, is_descriptor, layout,
    parse_descriptor,
};
use super::vmdk_write::{VmdkWriter, cid_in, damaged, write_cid, writer as extent_writer};
use super::{DiskError, invalid, read_at};
use crate::file_id::FileId;

/// Why an extent file cannot be used after the image was opened.
fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        // Translators: VMDK is a disk image format; extent files hold the
        // data of a disk described by a separate .vmdk text file.
        gettext("a VMDK extent file changed after the image was opened"),
    )
}

/// One extent file, as found when the image was opened.
#[derive(Clone, Debug)]
struct ExtentFile {
    name: String,
    id: FileId,
    len: u64,
    /// A sparse extent: it grows (grains are appended to it).
    grows: bool,
}

/// The extent files of a writable VMDK descriptor (image file `n` is
/// `names[n - 1]`), checked as the module documentation says.
#[derive(Debug)]
pub(super) struct ExtentFiles {
    siblings: Siblings,
    names: Arc<[String]>,
    files: Arc<[ExtentFile]>,
}

impl ExtentFiles {
    /// The files `names` next to the descriptor of `siblings`, used by the
    /// extents `parts` (as `vmdk::layout` made them); the reason the image
    /// is read-only when they cannot be written as the module documentation
    /// says.
    pub(super) fn new(
        siblings: &Siblings,
        names: &Arc<[String]>,
        parts: &[Part],
    ) -> Result<Self, &'static str> {
        let refuse = EXTENT_LINK_WRITE_MESSAGE;
        let own = siblings
            .image_name()
            .and_then(|name| FileId::of_path(&siblings.dir().join(name)).ok())
            .ok_or(refuse)?;
        // Per file: the flat ranges in it and how many sparse extents use it.
        let mut flat: Vec<Vec<(u64, u64)>> = vec![Vec::new(); names.len()];
        let mut sparse = vec![0_usize; names.len()];
        for part in parts {
            let (file, range) = match &part.storage {
                Storage::Zero => continue,
                Storage::Flat { file, offset } => {
                    let end = offset.checked_add(part.len).ok_or(refuse)?;
                    (*file, Some((*offset, end)))
                }
                Storage::Sparse(extent) => (extent.file, None),
                Storage::SeSparse(_) => return Err(refuse),
            };
            let index = usize::try_from(file)
                .ok()
                .and_then(|file| file.checked_sub(1))
                .filter(|index| *index < names.len())
                .ok_or(refuse)?;
            match range {
                Some(range) => flat[index].push(range),
                None => sparse[index] += 1,
            }
        }
        let mut seen = vec![own];
        let mut files = Vec::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            let path = siblings.dir().join(name);
            let metadata = fs::symlink_metadata(&path).map_err(|_| refuse)?;
            if !metadata.file_type().is_file() {
                return Err(refuse);
            }
            let id = FileId::of(&path, &metadata).map_err(|_| refuse)?;
            if seen.contains(&id) {
                return Err(refuse);
            }
            seen.push(id);
            let ranges = &mut flat[index];
            ranges.sort_unstable();
            let overlap = ranges.windows(2).any(|pair| pair[0].1 > pair[1].0);
            if overlap || sparse[index] > 1 || (sparse[index] == 1 && !ranges.is_empty()) {
                return Err(refuse);
            }
            files.push(ExtentFile {
                name: name.clone(),
                id,
                len: metadata.len(),
                grows: sparse[index] == 1,
            });
        }
        Ok(Self {
            siblings: siblings.clone(),
            names: names.clone(),
            files: files.into(),
        })
    }

    fn file(&self, file: u32) -> io::Result<&ExtentFile> {
        usize::try_from(file)
            .ok()
            .and_then(|file| file.checked_sub(1))
            .and_then(|index| self.files.get(index))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad disk image file number"))
    }

    fn path(&self, file: &ExtentFile) -> PathBuf {
        self.siblings.dir().join(&file.name)
    }
}

impl ImageFiles for ExtentFiles {
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>> {
        // Read as every VMDK extent is (`vmdk.rs`).
        let extent = self.file(file)?;
        Ok(Box::new(self.siblings.open(&extent.name)?))
    }

    fn open_writable(&self, file: u32) -> io::Result<Box<dyn ImageFile>> {
        let extent = self.file(file)?;
        let opened = open_regular(&self.path(extent), &extent.id, true, changed)?;
        let len = opened.metadata()?.len();
        if extent.grows {
            if len < extent.len {
                return Err(changed());
            }
            Ok(Box::new(opened))
        } else {
            if len != extent.len {
                return Err(changed());
            }
            Ok(Box::new(Bounded::new(opened, len)))
        }
    }

    fn check_writable(&self) -> io::Result<()> {
        for file in 1..=self.files.len() {
            let file = u32::try_from(file).map_err(|_| changed())?;
            drop(self.open_writable(file)?);
        }
        Ok(())
    }

    fn names(&self) -> Option<&[String]> {
        Some(&self.names)
    }
}

/// Opens the writable map of the VMDK descriptor `image` (`len` bytes; its
/// `disk` opened for reading before, with [`ExtentFiles`]): the descriptor
/// and its extents are read again and must still make the same disk.
pub(super) fn open(
    image: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let image_changed = || invalid(crate::n_!("the VMDK image changed"));
    if len > MAX_DESCRIPTOR_BYTES {
        return Err(invalid(crate::n_!("the VMDK descriptor is too large")));
    }
    // At most MAX_DESCRIPTOR_BYTES (checked above).
    let mut text = vec![0; usize::try_from(len).unwrap_or(0)];
    read_at(image, len, 0, &mut text)?;
    if !is_descriptor(&text) {
        return Err(image_changed());
    }
    let descriptor = parse_descriptor(&text)?;
    let files = disk.files().ok_or_else(image_changed)?;
    let parent = descriptor.parent_cid.is_some();
    if parent != disk.parent_link().is_some() {
        return Err(image_changed());
    }
    let layout = layout(&descriptor, parent, &mut |file, _| {
        let mut reader = files.open(file)?;
        let len = reader.seek(SeekFrom::End(0))?;
        Ok((reader, len))
    })?;
    let size = layout.parts.last().map_or(0, |part| part.start + part.len);
    if layout.esx
        || layout.compressed
        || layout.limited
        || size != disk.size
        || files.names() != Some(layout.names.as_slice())
    {
        return Err(image_changed());
    }
    let writers = layout.parts.iter().map(|_| None).collect();
    Ok(Arc::new(ExtentsMap {
        base: VmdkMap::new(layout.parts),
        state: Mutex::new(State {
            writers,
            pending: BTreeSet::new(),
            cid_at: cid_in(&text),
            begun: false,
            failed: false,
        }),
    }))
}

/// The writable map of a VMDK descriptor and its extent files (see the
/// module documentation).
#[derive(Debug)]
pub(super) struct ExtentsMap {
    /// The disk as the writer found it: its extents, and how the parts not
    /// written yet read.
    base: VmdkMap,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    /// The writer of each part that is a sparse extent written to.
    writers: Vec<Option<AppendMap<VmdkWriter>>>,
    /// Parts with grains appended since their last commit.
    pending: BTreeSet<usize>,
    /// Where the hex digits of the descriptor's `CID=` are.
    cid_at: Option<u64>,
    /// The `CID` was changed.
    begun: bool,
    /// A write failed: nothing more is written.
    failed: bool,
}

/// [`FileAccess`] to image file `file` as file 0 (a sparse extent's writer
/// knows only its own file).
struct Remapped<'a> {
    files: &'a mut dyn FileAccess,
    file: u32,
}

impl FileAccess for Remapped<'_> {
    fn file(&mut self, file: u32) -> io::Result<&mut dyn ReadSeek> {
        if file == 0 {
            self.files.file(self.file)
        } else {
            Err(damaged(crate::n_!(
                "a writable disk image refers to another file"
            )))
        }
    }
}

/// The parent bytes of an extent starting at logical byte `start`.
struct Shifted<'a> {
    parent: &'a mut dyn ParentBytes,
    start: u64,
}

impl ParentBytes for Shifted<'_> {
    fn present(&self) -> bool {
        self.parent.present()
    }

    fn read_parent(&mut self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let offset = self
            .start
            .checked_add(offset)
            .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
        self.parent.read_parent(offset, buffer)
    }
}

/// `extent` of a sparse extent's writer (in its file 0), as an extent of the
/// disk in image file `file`, at most `left` bytes long.
fn remap(mut extent: Extent, file: u32, left: u64) -> Extent {
    if let Backing::Image { offset, .. } = extent.backing {
        extent.backing = Backing::Image { file, offset };
    }
    extent.len = extent.len.min(left);
    extent
}

fn failed() -> io::Error {
    io::Error::other(gettext("an earlier write to the disk image failed"))
}

impl ExtentsMap {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The part holding logical byte `offset`, and its number.
    fn part(&self, offset: u64) -> io::Result<(usize, &Part)> {
        let index = self
            .base
            .parts
            .partition_point(|part| part.start + part.len <= offset);
        self.base
            .parts
            .get(index)
            .filter(|part| part.start <= offset)
            .map(|part| (index, part))
            .ok_or_else(|| damaged(crate::n_!("no VMDK extent holds this part of the disk")))
    }

    /// Commits the grains appended to every part but `except`.
    fn commit_pending(
        &self,
        state: &mut State,
        files: &mut dyn WriteFiles,
        except: Option<usize>,
    ) -> io::Result<()> {
        let pending: Vec<usize> = state
            .pending
            .iter()
            .copied()
            .filter(|index| Some(*index) != except)
            .collect();
        for index in pending {
            let (Some(Storage::Sparse(extent)), Some(Some(writer))) = (
                self.base.parts.get(index).map(|part| &part.storage),
                state.writers.get(index),
            ) else {
                return Err(damaged(crate::n_!("bad disk image block")));
            };
            writer.commit(files.file(extent.file)?)?;
            state.pending.remove(&index);
        }
        Ok(())
    }

    fn allocate_unguarded(
        &self,
        state: &mut State,
        offset: u64,
        files: &mut dyn WriteFiles,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        if !state.begun {
            if let Some(at) = state.cid_at {
                write_cid(files.file(0)?, at)?;
            }
            state.begun = true;
        }
        let (index, part) = self.part(offset)?;
        let within = offset - part.start;
        let left = part.len - within;
        match &part.storage {
            Storage::Flat { file, offset } => {
                // In place: after everything written before.
                self.commit_pending(state, files, None)?;
                let at = offset
                    .checked_add(within)
                    .ok_or_else(|| damaged(crate::n_!("a VMDK extent lies outside its file")))?;
                Ok(Extent {
                    len: left,
                    backing: Backing::Image {
                        file: *file,
                        offset: at,
                    },
                })
            }
            Storage::Sparse(extent) => {
                self.commit_pending(state, files, Some(index))?;
                let slot = state
                    .writers
                    .get_mut(index)
                    .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
                if slot.is_none() {
                    let image = files.file(extent.file)?;
                    let len = image.seek(SeekFrom::End(0))?;
                    let opened =
                        extent_writer(image, len, extent.capacity_bytes, extent.unallocated, false)
                            .map_err(|error| {
                                io::Error::new(io::ErrorKind::InvalidData, error.to_string())
                            })?;
                    *slot = Some(AppendMap::new(opened));
                }
                let writer = slot
                    .as_ref()
                    .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
                let mut shifted = Shifted {
                    parent,
                    start: part.start,
                };
                let allocated = writer.allocate(within, files.file(extent.file)?, &mut shifted)?;
                if writer.pending() {
                    state.pending.insert(index);
                }
                Ok(remap(allocated, extent.file, left))
            }
            Storage::Zero | Storage::SeSparse(_) => Err(damaged(crate::n_!(
                "this part of the VMDK disk cannot be written"
            ))),
        }
    }

    /// Runs `step` on the state unless an earlier step failed; a failure
    /// stops every later one.
    fn guarded<T>(&self, step: impl FnOnce(&mut State) -> io::Result<T>) -> io::Result<T> {
        let mut state = self.state();
        if state.failed {
            return Err(failed());
        }
        let result = step(&mut state);
        if result.is_err() {
            state.failed = true;
        }
        result
    }
}

impl BlockMap for ExtentsMap {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let (index, part) = self.part(offset)?;
        let state = self.state();
        if let (Storage::Sparse(extent), Some(Some(writer))) =
            (&part.storage, state.writers.get(index))
        {
            let within = offset - part.start;
            let mut remapped = Remapped {
                files,
                file: extent.file,
            };
            let found = writer.extent(within, &mut remapped)?;
            return Ok(remap(found, extent.file, part.len - within));
        }
        drop(state);
        self.base.extent(offset, files)
    }
}

impl WritableMap for ExtentsMap {
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        self.allocate_in(offset, &mut OneWrite(image), parent)
    }

    fn commit(&self, image: &mut dyn ImageFile) -> io::Result<()> {
        self.commit_in(&mut OneWrite(image))
    }

    fn allocate_in(
        &self,
        offset: u64,
        files: &mut dyn WriteFiles,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        self.guarded(|state| self.allocate_unguarded(state, offset, files, parent))
    }

    fn commit_in(&self, files: &mut dyn WriteFiles) -> io::Result<()> {
        self.guarded(|state| self.commit_pending(state, files, None))
    }

    fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        let state = self.state();
        let mut parts = Vec::with_capacity(self.base.parts.len());
        for (part, writer) in self.base.parts.iter().zip(&state.writers) {
            let storage = match (&part.storage, writer) {
                (Storage::Sparse(extent), Some(writer)) => {
                    Storage::Sparse(writer.with_format(|format| format.sparse(extent.file)))
                }
                (Storage::Sparse(extent), None) => Storage::Sparse(extent.clone()),
                (Storage::Flat { file, offset }, _) => Storage::Flat {
                    file: *file,
                    offset: *offset,
                },
                (Storage::Zero, _) => Storage::Zero,
                // Never writable (`open` refuses them): readers keep their map.
                (Storage::SeSparse(_), _) => return None,
            };
            parts.push(Part {
                start: part.start,
                len: part.len,
                storage,
            });
        }
        Some(Arc::new(VmdkMap::new(parts)))
    }
}
