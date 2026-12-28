//! The volume-manager plug-in point and the layer stack of volumes.
//!
//! # Layers
//!
//! A partition, or a bare image, holds an encrypted volume (LUKS,
//! `BitLocker`), a member of a volume group (an LVM2 physical volume) or a
//! file system. The decrypted payload of an encrypted volume and a logical
//! volume of a group hold any of those again. The bytes of a volume are a
//! stack of at most [`MAX_LAYERS`] [`Layer`]s over the logical disk: a
//! region, the decrypted bytes of an encrypted region ([`DecryptingReader`]),
//! a logical volume ([`MappedReader`] over its [`RegionMap`]) or a composed
//! logical volume (RAID, mirror, thin, snapshot, or one whose members lie in
//! sibling image files: [`ComposedReader`] over its tree). Every layer
//! is a `Read + Seek` whose offset 0 is its first byte, like the partitions'
//! [`VolumeReader`], so file system drivers and encryption formats see their
//! volume the same way wherever it lies ([`layered`]).
//!
//! # Volume managers
//!
//! A [`VolumeManager`] (registered in [`super::VOLUME_MANAGERS`]; LVM2 in
//! [`super::lvm`]) recognises a member of a volume group from the first bytes
//! of a volume ([`VolumeManager::identify`], cheap: it runs for every
//! partition) and reads its metadata ([`VolumeManager::open`]) into a
//! [`GroupMember`]: its id and the group as its metadata describes it
//! ([`GroupLayout`]: members, logical volumes, segments). [`assemble`] puts
//! the members found in one layer together, with those found in sibling
//! image files of the same folder ([`assemble_with`]). Each visible logical
//! volume becomes a [`RegionMap`] over that layer when it is linear or
//! striped on members that are there, otherwise a [`Composed`] tree
//! ([`super::lvm::compose`]); a volume that needs a missing member is
//! refused naming it (a RAID or mirror volume reads without the legs its
//! redundancy covers), and segments of types the reader does not support
//! are refused, naming the type. Hidden logical volumes (pool data and
//! metadata, RAID images and metadata, mirror logs) are never listed; an
//! old-style snapshot is listed under the name of its (hidden) copy-on-write
//! store, as `lvs` shows it.
//!
//! Metadata is hostile input: the manager bounds what it reads and parses,
//! and [`assemble`] checks every extent against the member it lies on with
//! checked arithmetic before a map is made; a map's reads never leave the
//! members' data areas.
//!
//! # Writing
//!
//! The files of a logical volume whose segments are all of a type the
//! manager writes ([`VolumeManager::writes`]: LVM2's `striped`, linear
//! included) and that lies directly on the disk's partitions, or in the
//! decrypted payload of an unlocked LUKS volume there, are changed through a
//! [`MappedDevice`] (a LUKS volume in such a logical volume through an
//! encrypting device over it: [`write_device`]): each write is
//! split at piece and stripe boundaries exactly as [`RegionMap::locate`]
//! reads, and every target range must lie inside one of the map's
//! [`RegionMap::bounds`] (the members' data areas, without the ranges the
//! manager keeps for itself: labels and metadata areas) before anything is
//! written. Nothing of the manager's own data is ever written. Composed
//! volumes are never written: a write to a RAID leg would leave its parity
//! or mirrors stale.
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, PoisonError};

use crate::archive::fat::Region;
use crate::i18n::{Fill, gettext, ngettext};
use crate::vfs::ReadSeek;

use super::container::Siblings;
use super::crypt::{DecryptingReader, Decryption};
use super::device::SharedDisk;
use super::diagnosis::{Category, Fact, Item, Refusal};
use super::filesystem::{FsDriver, Recognised, VolumeDevice, VolumeProbe, VolumeReader};
use super::lvm::SegmentKind;
use super::lvm::compose::{Builder, Composed, ComposedReader, Device, Fail};
use super::{DiskError, FileSystem, Volume, identify_with, size_text};

/// Most layers of a volume: partition, encryption, logical volume,
/// encryption.
pub const MAX_LAYERS: usize = 4;
/// Most logical volumes of a group listed.
pub const MAX_LOGICAL_VOLUMES: usize = 1024;
/// Most segments of one logical volume.
pub const MAX_SEGMENTS: usize = 4096;
/// Most stripes of one segment.
pub const MAX_STRIPES: usize = 64;
/// Most members of one group.
pub const MAX_MEMBERS: usize = 256;

/// Refused: a volume nested too deep.
pub const TOO_DEEP: &str = crate::n_!("too many volume layers inside one another");

/// A volume manager: a kind of volume group whose members lie in volumes.
pub trait VolumeManager: Send + Sync {
    /// Stable id (`lvm2`).
    fn id(&self) -> &'static str;
    /// The display name (`LVM2`, not translated).
    fn name(&self) -> &'static str;
    /// The format among the recognised file systems (its facts for a
    /// diagnosis).
    fn recognised(&self) -> Recognised;
    /// Whether the volume is a member of a group of this kind. Reads
    /// [`VolumeProbe::head`] only.
    fn identify(&self, probe: &mut VolumeProbe<'_>) -> bool;
    /// Reads and checks the member's label and its newest valid metadata.
    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<GroupMember, DiskError>;
    /// Whether the files of logical volumes made of segments of type `kind`
    /// can be changed through their [`RegionMap`] (writes go to exactly the
    /// bytes reads come from: no mirror, parity or copy-on-write to keep).
    fn writes(&self, kind: &str) -> bool;
}

/// One member of a volume group found in a volume.
#[derive(Clone, Debug)]
pub struct GroupMember {
    pub manager: &'static dyn VolumeManager,
    /// The member's id (an LVM PV UUID, without dashes).
    pub id: String,
    /// The group as the member's metadata describes it; `None` for a member
    /// that keeps no metadata (another member of the group must describe
    /// it).
    pub layout: Option<Arc<GroupLayout>>,
    /// What its headers say, for diagnoses.
    pub facts: Vec<Fact>,
    /// The ranges of the member (bytes from its start) that the manager
    /// keeps for itself (labels, metadata areas): never written.
    pub reserved: Vec<Region>,
}

impl fmt::Debug for dyn VolumeManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

/// A volume group as its metadata describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupLayout {
    /// The group's id (an LVM VG UUID, without dashes).
    pub id: String,
    pub name: String,
    /// The metadata's sequence number (the highest is the newest).
    pub generation: u64,
    /// Bytes of an extent.
    pub extent_bytes: u64,
    pub members: Vec<MemberLayout>,
    pub volumes: Vec<LogicalLayout>,
}

/// A member of a group as the metadata describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberLayout {
    /// The member's id, without dashes (as [`GroupMember::id`]).
    pub id: String,
    /// The id as the metadata shows it (with dashes).
    pub display_id: String,
    /// The member's name in the metadata (`pv0`).
    pub name: String,
    /// Where its extents start, in bytes from the start of the member.
    pub data_start: u64,
    /// How many extents it has.
    pub extents: u64,
}

/// A logical volume as the metadata describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalLayout {
    pub name: String,
    pub id: String,
    /// Listed (LVM's `VISIBLE` status flag).
    pub visible: bool,
    /// Its size in extents.
    pub extents: u64,
    /// Its segments, or why they cannot be mapped (an unsupported segment
    /// type: [`unsupported_type`]).
    pub segments: Result<Vec<SegmentLayout>, Refusal>,
    /// The segment types, for display (`striped`, `thin-pool`).
    pub types: Vec<String>,
}

/// A segment of a logical volume: `extent_count` extents from
/// `start_extent`, striped over `stripes` (one stripe: linear) in chunks of
/// `stripe_bytes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentLayout {
    pub start_extent: u64,
    pub extent_count: u64,
    /// Bytes of a stripe chunk (unused with one stripe).
    pub stripe_bytes: u64,
    /// Each stripe: the member (index in [`GroupLayout::members`]) and its
    /// first extent there.
    pub stripes: Vec<(usize, u64)>,
    /// What the segment is: striped (the fields above), or made of other
    /// logical volumes (RAID, mirror, thin, snapshot).
    pub kind: SegmentKind,
}

/// The refusal of a logical volume with a segment of type `kind` that is not
/// read.
pub fn unsupported_type(manager: &str, kind: &str) -> Refusal {
    Refusal::features(
        // Translators: {manager} is a volume manager such as LVM2, {type} a
        // segment type such as raid1 or thin-pool (not translated).
        gettext("{manager} logical volumes of type {type} are not supported yet")
            .fill(&[("manager", &manager), ("type", &kind)]),
        vec![Item::new("segment type", kind)],
    )
}

/// One piece of a [`RegionMap`]: `len` bytes from `start`, striped over
/// `stripes` (where each stripe's area starts in the layer below) in chunks
/// of `stripe_bytes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub start: u64,
    pub len: u64,
    pub stripe_bytes: u64,
    pub stripes: Vec<u64>,
}

/// Where the bytes of a logical volume lie in the layer below: pieces in
/// order, without gaps, from 0 to `size`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionMap {
    pub size: u64,
    pub pieces: Vec<Piece>,
    /// The ranges of the layer below that writes through the map may touch:
    /// the members' data areas, each without the ranges its manager keeps
    /// (a member whose data area overlaps one has none).
    pub bounds: Vec<Region>,
}

/// Whether `inner` lies inside `outer`.
fn contains(outer: Region, inner: Region) -> bool {
    inner.offset >= outer.offset
        && inner
            .offset
            .checked_add(inner.len)
            .zip(outer.offset.checked_add(outer.len))
            .is_some_and(|(end, outer_end)| end <= outer_end)
}

/// Whether `a` and `b` share a byte.
fn overlaps(a: Region, b: Region) -> bool {
    let end = |region: Region| region.offset.saturating_add(region.len);
    a.len > 0 && b.len > 0 && a.offset < end(b) && b.offset < end(a)
}

impl RegionMap {
    /// Whether every byte of every piece lies inside one of
    /// [`RegionMap::bounds`]: the logical volume can be written.
    pub fn writable(&self) -> bool {
        self.pieces.iter().all(|piece| {
            let count = piece.stripes.len() as u64;
            count > 0
                && piece.stripes.iter().all(|&start| {
                    let area = Region {
                        offset: start,
                        len: piece.len / count,
                    };
                    self.bounds.iter().any(|bound| contains(*bound, area))
                })
        })
    }

    /// The ranges of the layer below that the `len` bytes from `offset` lie
    /// in, in order (split at piece and stripe boundaries as
    /// [`RegionMap::locate`] splits reads), or `None` when any of them lies
    /// past the end of the volume or outside [`RegionMap::bounds`].
    pub fn targets(&self, offset: u64, len: u64) -> Option<Vec<Region>> {
        let end = offset.checked_add(len).filter(|end| *end <= self.size)?;
        let mut targets = Vec::new();
        let mut at = offset;
        while at < end {
            let (target, run) = self.locate(at)?;
            let target = Region {
                offset: target,
                len: run.min(end - at),
            };
            if target.len == 0 || !self.bounds.iter().any(|bound| contains(*bound, target)) {
                return None;
            }
            targets.push(target);
            at += target.len;
        }
        Some(targets)
    }

    /// Where byte `offset` lies in the layer below and how many bytes follow
    /// it there, or `None` past the end.
    pub fn locate(&self, offset: u64) -> Option<(u64, u64)> {
        let index = self
            .pieces
            .partition_point(|piece| piece.start.saturating_add(piece.len) <= offset);
        let piece = self.pieces.get(index)?;
        let inside = offset.checked_sub(piece.start)?;
        let left = piece.len.checked_sub(inside).filter(|left| *left > 0)?;
        match piece.stripes.as_slice() {
            [single] => Some((single.checked_add(inside)?, left)),
            stripes => {
                let count = stripes.len() as u64;
                let chunk = inside / piece.stripe_bytes.max(1);
                let within = inside % piece.stripe_bytes.max(1);
                let stripe = usize::try_from(chunk % count).ok()?;
                let row = chunk / count;
                let at = stripes
                    .get(stripe)?
                    .checked_add(row.checked_mul(piece.stripe_bytes)?)?
                    .checked_add(within)?;
                Some((at, (piece.stripe_bytes - within).min(left)))
            }
        }
    }
}

/// `Read + Seek` over a logical volume: its [`RegionMap`] over `inner`.
#[derive(Debug)]
pub struct MappedReader<R> {
    inner: R,
    map: Arc<RegionMap>,
    position: u64,
}

impl<R> MappedReader<R> {
    pub fn new(inner: R, map: Arc<RegionMap>) -> Self {
        Self {
            inner,
            map,
            position: 0,
        }
    }

    pub fn len(&self) -> u64 {
        self.map.size
    }

    pub fn is_empty(&self) -> bool {
        self.map.size == 0
    }
}

impl<R: Read + Seek> Read for MappedReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.map.size {
            return Ok(0);
        }
        let (at, run) = self
            .map
            .locate(self.position)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad logical volume map"))?;
        let len = usize::try_from(run.min(self.map.size - self.position))
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        self.inner.seek(SeekFrom::Start(at))?;
        let count = self.inner.read(&mut buffer[..len])?;
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for MappedReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.map.size.checked_add_signed(delta),
        };
        let target =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        self.position = target;
        Ok(target)
    }
}

/// A logical volume (`region` of the bytes its [`RegionMap`] maps) on a
/// device ([`super::PartitionDevice`] over the whole shared
/// [`super::device::DiskWriter`], or the decrypted payload of an encrypted
/// volume holding the group: [`super::crypt::encrypting::EncryptingDevice`]),
/// as a device of its own, like [`super::PartitionDevice`] for a partition:
/// offset 0 is the start of `region`, reads stop at its end, and a write is
/// checked whole before any of it is written: it must end inside `region` and
/// every range of the device it maps to ([`RegionMap::targets`]) must lie
/// inside the map's bounds, so nothing outside the members' data areas is
/// ever written.
#[derive(Debug)]
pub struct MappedDevice {
    inner: Box<dyn VolumeDevice>,
    map: Arc<RegionMap>,
    region: Region,
    position: u64,
}

impl MappedDevice {
    /// The bytes `region` of the logical volume `map` (whose bytes lie on
    /// `disk`); the map must be [`RegionMap::writable`].
    pub fn new(disk: SharedDisk, map: Arc<RegionMap>, region: Region) -> io::Result<Self> {
        let size = disk.lock().unwrap_or_else(PoisonError::into_inner).size();
        let whole = super::PartitionDevice::new(disk, Region::whole(size))?;
        Self::over(Box::new(whole), map, region)
    }

    /// The bytes `region` of the logical volume `map` whose bytes lie on
    /// `inner`; the map must be [`RegionMap::writable`].
    pub fn over(
        inner: Box<dyn VolumeDevice>,
        map: Arc<RegionMap>,
        region: Region,
    ) -> io::Result<Self> {
        if region
            .offset
            .checked_add(region.len)
            .is_none_or(|end| end > map.size)
            || !map.writable()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                gettext(OUTSIDE_MESSAGE),
            ));
        }
        Ok(Self {
            inner,
            map,
            region,
            position: 0,
        })
    }

    /// Commits and syncs the device below.
    pub fn sync(&mut self) -> io::Result<()> {
        self.inner.sync()
    }
}

/// Refused: a write through a logical volume's map that would leave it.
const OUTSIDE_MESSAGE: &str =
    crate::n_!("write outside the logical volume or the data areas of its physical volumes");

impl Read for MappedDevice {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.region.len {
            return Ok(0);
        }
        let offset = self
            .region
            .offset
            .checked_add(self.position)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        let (at, run) = self
            .map
            .locate(offset)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad logical volume map"))?;
        let len = usize::try_from(run.min(self.region.len - self.position))
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        self.inner.seek(SeekFrom::Start(at))?;
        let count = self.inner.read(&mut buffer[..len])?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Write for MappedDevice {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let outside = || io::Error::new(io::ErrorKind::InvalidInput, gettext(OUTSIDE_MESSAGE));
        let len = buffer.len() as u64;
        // Nothing outside the volume or the bounds, not even part of a
        // write: every target is checked before the first is written.
        if self
            .position
            .checked_add(len)
            .is_none_or(|end| end > self.region.len)
        {
            return Err(outside());
        }
        let offset = self.region.offset + self.position;
        let targets = self.map.targets(offset, len).ok_or_else(outside)?;
        let mut done = 0_usize;
        for target in targets {
            let count = usize::try_from(target.len).map_err(|_| outside())?;
            self.inner.seek(SeekFrom::Start(target.offset))?;
            let part = buffer.get(done..done + count).ok_or_else(outside)?;
            self.inner.write_all(part)?;
            done += count;
        }
        self.position += len;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for MappedDevice {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.region.len.checked_add_signed(delta),
        };
        let target =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        self.position = target;
        Ok(target)
    }
}

impl VolumeDevice for MappedDevice {
    fn sync(&mut self) -> io::Result<()> {
        MappedDevice::sync(self)
    }
}

/// Why the files of a logical volume (`facts`) whose bytes are `layers` over
/// the disk cannot be changed (translated), or `None` when they can be
/// written through a [`MappedDevice`]: only a volume whose segments are all
/// of types its manager writes, lying directly on the disk or in the
/// decrypted payload of an encrypted volume there (its layers its map alone,
/// or an encryption layer and its map: [`write_device`]), whose map stays
/// inside its members' data areas.
pub fn write_refusal(layers: &[Layer], facts: &LogicalFacts) -> Option<String> {
    if let Some(kind) = &facts.unwritable {
        return Some(
            // Translators: {manager} is a volume manager such as LVM2, {type}
            // a segment type such as raid1 or thin (not translated).
            gettext("Files on {manager} logical volumes of type {type} cannot be changed yet")
                .fill(&[("manager", &facts.manager), ("type", kind)]),
        );
    }
    match layers {
        [Layer::Logical(map)] | [Layer::Decrypted(..), Layer::Logical(map)] if map.writable() => {
            None
        }
        [Layer::Composed(_)] => Some(gettext(
            "Files on logical volumes whose physical volumes lie in other image files cannot be changed",
        )),
        [Layer::Logical(_)] | [Layer::Decrypted(..), Layer::Logical(_)] => Some(gettext(
            "Files on this logical volume cannot be changed: its extents are not all inside the data areas of its physical volumes",
        )),
        layers
            if layers
                .iter()
                .any(|layer| matches!(layer, Layer::Decrypted(..))) =>
        {
            Some(gettext(
                "Files on logical volumes in encrypted volumes cannot be changed yet",
            ))
        }
        _ => Some(gettext(
            "Files on logical volumes inside other volumes cannot be changed yet",
        )),
    }
}

/// A layer of the bytes of a volume, over the layer below it (the logical
/// disk for the first).
#[derive(Clone, Debug)]
pub enum Layer {
    /// The bytes of a region.
    Region(Region),
    /// The decrypted bytes of an encrypted region.
    Decrypted(Region, Decryption),
    /// A logical volume.
    Logical(Arc<RegionMap>),
    /// A logical volume made of other logical volumes, or with physical
    /// volumes in other image files (read-only).
    Composed(Arc<Composed>),
}

impl PartialEq for Layer {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Region(a), Self::Region(b)) => a == b,
            (Self::Decrypted(a, first), Self::Decrypted(b, second)) => {
                a == b
                    && Arc::as_ptr(&first.cipher).cast::<()>()
                        == Arc::as_ptr(&second.cipher).cast::<()>()
                    && first.sector_size == second.sector_size
                    && first.iv_unit == second.iv_unit
                    && first.iv_offset == second.iv_offset
            }
            (Self::Logical(a), Self::Logical(b)) => a == b,
            (Self::Composed(a), Self::Composed(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Layer {}

macro_rules! stack {
    ($disk:expr, $layers:expr, $bound:ty) => {{
        let mut reader: Box<$bound> = Box::new($disk);
        let mut len = u64::MAX;
        for layer in $layers {
            match layer {
                Layer::Region(region) => {
                    len = region.len;
                    reader = Box::new(VolumeReader::new(reader, *region));
                }
                Layer::Decrypted(region, decryption) => {
                    let decrypted = DecryptingReader::new(reader, *region, decryption.clone());
                    len = decrypted.len();
                    reader = Box::new(decrypted);
                }
                Layer::Logical(map) => {
                    len = map.size;
                    reader = Box::new(MappedReader::new(reader, map.clone()));
                }
                Layer::Composed(composed) => {
                    len = composed.size;
                    reader = Box::new(ComposedReader::new(reader, composed.clone()));
                }
            }
        }
        (reader, len)
    }};
}

/// The bytes of the layers `layers` over `disk`, and their size (`u64::MAX`
/// without layers: the disk's own).
pub fn layered<'a, R: Read + Seek + 'a>(
    disk: R,
    layers: &[Layer],
) -> (Box<dyn ReadSeek + 'a>, u64) {
    stack!(disk, layers, dyn ReadSeek + 'a)
}

/// [`layered`] for a reader that is sent to another thread.
pub fn layered_send<'a, R: Read + Seek + Send + 'a>(
    disk: R,
    layers: &[Layer],
) -> (Box<dyn ReadSeek + Send + 'a>, u64) {
    stack!(disk, layers, dyn ReadSeek + Send + 'a)
}

/// The bytes of the layers `layers` over the shared `disk` as a device that
/// writes through them, as [`layered`] reads them: a region is a
/// [`super::PartitionDevice`] (first) or the part of a logical volume that
/// follows it, a logical volume a [`MappedDevice`], the decrypted payload of
/// an unlocked encrypted volume an
/// [`super::crypt::encrypting::EncryptingDevice`] (it encrypts what is
/// written). Composed volumes, and stacks [`layered`] reads but nothing
/// writes (a region inside a decrypted payload), are refused.
pub fn write_device(disk: &SharedDisk, layers: &[Layer]) -> io::Result<Box<dyn VolumeDevice>> {
    let unsupported = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            gettext("Files on logical volumes inside other volumes cannot be changed yet"),
        )
    };
    let whole = |disk: &SharedDisk| -> io::Result<Box<dyn VolumeDevice>> {
        let size = disk.lock().unwrap_or_else(PoisonError::into_inner).size();
        Ok(Box::new(super::PartitionDevice::new(
            disk.clone(),
            Region::whole(size),
        )?))
    };
    let mut device: Option<Box<dyn VolumeDevice>> = None;
    let mut rest = layers;
    while let Some((layer, after)) = rest.split_first() {
        rest = after;
        let below = |device: Option<Box<dyn VolumeDevice>>| match device {
            Some(device) => Ok(device),
            None => whole(disk),
        };
        device = Some(match layer {
            Layer::Region(region) => match device {
                None => Box::new(super::PartitionDevice::new(disk.clone(), *region)?),
                Some(_) => return Err(unsupported()),
            },
            Layer::Logical(map) => {
                let region = match rest.split_first() {
                    Some((Layer::Region(region), after)) => {
                        rest = after;
                        *region
                    }
                    _ => Region::whole(map.size),
                };
                Box::new(MappedDevice::over(below(device)?, map.clone(), region)?)
            }
            Layer::Decrypted(region, decryption) => {
                Box::new(super::crypt::encrypting::EncryptingDevice::new(
                    below(device)?,
                    *region,
                    decryption.clone(),
                )?)
            }
            Layer::Composed(_) => return Err(unsupported()),
        });
    }
    match device {
        Some(device) => Ok(device),
        None => whole(disk),
    }
}

/// How deep a volume on `layers` lies (1 for a partition or bare image),
/// counting the layers that hold a volume of their own.
pub fn depth(layers: &[Layer]) -> usize {
    1 + layers
        .iter()
        .filter(|layer| !matches!(layer, Layer::Region(_)))
        .count()
}

/// What a logical volume is, for diagnoses and folder names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalFacts {
    /// The volume manager (`LVM2`).
    pub manager: &'static str,
    pub group: String,
    pub name: String,
    pub id: String,
    pub size: u64,
    /// The segment types (`striped`).
    pub types: Vec<String>,
    /// The segments in words (English: "linear", "2 stripes of 16384 bytes").
    pub segments: Vec<String>,
    /// The first segment type whose volumes the manager does not write
    /// ([`VolumeManager::writes`]), if any.
    pub unwritable: Option<String>,
}

impl LogicalFacts {
    /// The facts for a diagnosis.
    pub fn facts(&self) -> Vec<Fact> {
        let mut facts = vec![
            Fact::new(crate::n_!("Volume manager"), self.manager),
            Fact::new(crate::n_!("Volume group"), self.group.clone()),
            Fact::new(crate::n_!("Logical volume"), self.name.clone()),
            Fact::new(crate::n_!("Logical volume UUID"), self.id.clone()),
            Fact::new(crate::n_!("Size"), format!("{} bytes", self.size)),
        ];
        if !self.segments.is_empty() {
            facts.push(Fact::new(crate::n_!("Segments"), self.segments.join("; ")));
        }
        facts
    }

    /// A line for reports (English).
    pub fn describe(&self) -> String {
        format!(
            "logical volume {} of {} volume group {}",
            self.name, self.manager, self.group
        )
    }
}

/// An assembled volume group: its visible logical volumes as volumes
/// (folder names relative to the group's folder).
#[derive(Clone, Debug)]
pub struct Group {
    pub manager: &'static dyn VolumeManager,
    pub id: String,
    pub name: String,
    pub volumes: Vec<Volume>,
}

impl PartialEq for Group {
    fn eq(&self, other: &Self) -> bool {
        self.manager.id() == other.manager.id()
            && self.id == other.id
            && self.name == other.name
            && self.volumes == other.volumes
    }
}

impl Eq for Group {}

/// A member found in a layer: where it lies (in that layer) and what it
/// says.
#[derive(Clone, Debug)]
pub struct Found<'a> {
    pub region: Region,
    pub member: &'a GroupMember,
}

/// The refusal of a logical volume that needs members of its group that are
/// missing.
fn missing_refusal(manager: &str, group: &str, missing: &[&MemberLayout]) -> Refusal {
    Refusal {
        category: Category::Incomplete,
        message: ngettext(
            // Translators: {manager} is a volume manager such as LVM2,
            // {group} the name of its volume group; {count} physical volumes
            // (disks or partitions) are not in this disk image.
            "{count} physical volume of the {manager} volume group {group} is not in this image",
            "{count} physical volumes of the {manager} volume group {group} are not in this image",
            missing.len() as u64,
        )
        .fill(&[
            ("count", &missing.len()),
            ("manager", &manager),
            ("group", &group),
        ]),
        items: missing
            .iter()
            .map(|member| Item::new("missing PV", member.display_id.clone()))
            .collect(),
        facts: Vec::new(),
    }
}

/// The groups of the members `found` in one layer `base` of `disk`: for each
/// member, its assembled group or why it cannot be assembled. The logical
/// volumes' file systems are identified with `drivers`.
pub fn assemble<R: Read + Seek + ?Sized>(
    disk: &mut R,
    base: &[Layer],
    found: &[Found<'_>],
    drivers: &[&'static dyn FsDriver],
) -> Result<Vec<Result<Arc<Group>, Refusal>>, DiskError> {
    assemble_with(disk, base, found, drivers, None)
}

/// [`assemble`] for members of a local image, whose missing members are
/// looked for in the image files of its folder (`siblings`,
/// [`super::lvm::sibling`]). A group whose members are not all found is
/// still assembled: the logical volumes that lie on missing members are
/// refused, naming them (RAID volumes read without the legs they can do
/// without).
pub fn assemble_with<R: Read + Seek + ?Sized>(
    disk: &mut R,
    base: &[Layer],
    found: &[Found<'_>],
    drivers: &[&'static dyn FsDriver],
    siblings: Option<&Siblings>,
) -> Result<Vec<Result<Arc<Group>, Refusal>>, DiskError> {
    let mut results: Vec<Option<Result<Arc<Group>, Refusal>>> = vec![None; found.len()];
    // The newest layout of every group, by id.
    let mut layouts: Vec<(&'static dyn VolumeManager, Arc<GroupLayout>)> = Vec::new();
    for item in found {
        let Some(layout) = &item.member.layout else {
            continue;
        };
        let manager = item.member.manager;
        match layouts.iter_mut().find(|(known_manager, known)| {
            known_manager.id() == manager.id() && known.id == layout.id
        }) {
            Some((_, known)) if known.generation < layout.generation => *known = layout.clone(),
            Some(_) => {}
            None => layouts.push((manager, layout.clone())),
        }
    }
    for (manager, layout) in &layouts {
        let manager = *manager;
        // Each member of the layout, found or not.
        let places: Vec<Option<usize>> = layout
            .members
            .iter()
            .map(|member| found.iter().position(|item| item.member.id == member.id))
            .collect();
        let mut devices: Vec<Option<Device>> = places
            .iter()
            .map(|place| place.map(|index| Device::Below(found[index].region)))
            .collect();
        let wanted: Vec<&str> = layout
            .members
            .iter()
            .zip(&places)
            .filter(|(_, place)| place.is_none())
            .map(|(member, _)| member.id.as_str())
            .collect();
        if let Some(siblings) = siblings
            && !wanted.is_empty()
        {
            for sibling in super::lvm::sibling::find(siblings, manager, &layout.id, &wanted) {
                if let Some(index) = layout
                    .members
                    .iter()
                    .position(|member| member.id == sibling.member.id)
                {
                    devices[index] = Some(Device::Sibling(sibling.device));
                }
            }
        }
        let bounds = data_areas(
            layout,
            &places
                .iter()
                .map(|place| {
                    place
                        .map(|index| (found[index].region, found[index].member.reserved.as_slice()))
                })
                .collect::<Vec<_>>(),
        );
        let group = Ok(Arc::new(build(
            disk,
            base,
            manager,
            layout,
            (devices, &bounds),
            drivers,
        )?));
        for (index, item) in found.iter().enumerate() {
            let listed = places.contains(&Some(index));
            let own = item
                .member
                .layout
                .as_ref()
                .is_some_and(|own| own.id == layout.id);
            if listed || own {
                results[index] = Some(group.clone());
            }
        }
    }
    Ok(results
        .into_iter()
        .zip(found)
        .map(|(result, item)| {
            result.unwrap_or_else(|| {
                Err(Refusal {
                    category: Category::Incomplete,
                    message: gettext(
                        "this physical volume keeps no metadata, and no other volume of the image describes its volume group",
                    ),
                    items: vec![Item::new("PV", item.member.id.clone())],
                    facts: item.member.facts.clone(),
                })
            })
        })
        .collect())
}

/// The data areas of the members of `layout`, each lying at its region with
/// the ranges its manager keeps (`members`, in the order of
/// [`GroupLayout::members`]; `None` for one that is not in this layer), in
/// the layer below: from the member's `data_start` for its extents, clipped
/// to its region; none for a member whose data area overlaps a range its
/// manager keeps (damaged or hostile metadata: writes through it are
/// refused).
fn data_areas(layout: &GroupLayout, members: &[Option<(Region, &[Region])>]) -> Vec<Region> {
    let mut areas = Vec::new();
    for (member, place) in layout.members.iter().zip(members) {
        let Some((region, reserved)) = place else {
            continue;
        };
        let end = member
            .extents
            .checked_mul(layout.extent_bytes)
            .and_then(|len| len.checked_add(member.data_start))
            .map_or(region.len, |end| end.min(region.len));
        let Some(len) = end.checked_sub(member.data_start).filter(|len| *len > 0) else {
            continue;
        };
        let area = Region {
            offset: member.data_start,
            len,
        };
        if reserved.iter().any(|kept| overlaps(*kept, area)) {
            continue;
        }
        if let Some(offset) = region.offset.checked_add(area.offset) {
            areas.push(Region { offset, len });
        }
    }
    areas
}

/// The map of the logical volume `volume` of `layout` whose members lie at
/// `regions` (in the order of [`GroupLayout::members`]), writable inside
/// `bounds` ([`data_areas`]).
fn region_map(
    layout: &GroupLayout,
    volume: &LogicalLayout,
    segments: &[SegmentLayout],
    (regions, bounds): (&[Option<Region>], &[Region]),
) -> Result<RegionMap, DiskError> {
    let damaged = || super::invalid(super::lvm::DAMAGED_METADATA);
    let extent = layout.extent_bytes;
    let mut pieces = Vec::with_capacity(segments.len());
    let mut next = 0_u64;
    for segment in segments {
        if segment.start_extent != next || segment.stripes.is_empty() {
            return Err(damaged());
        }
        let count = segment.stripes.len() as u64;
        let len = segment
            .extent_count
            .checked_mul(extent)
            .ok_or_else(damaged)?;
        let area = len / count;
        if len == 0
            || !len.is_multiple_of(count)
            || (count > 1
                && (segment.stripe_bytes == 0 || !area.is_multiple_of(segment.stripe_bytes)))
        {
            return Err(damaged());
        }
        let mut stripes = Vec::with_capacity(segment.stripes.len());
        for &(member, first) in &segment.stripes {
            let member_layout = layout.members.get(member).ok_or_else(damaged)?;
            let region = regions.get(member).copied().flatten().ok_or_else(damaged)?;
            let area_extents = segment.extent_count / count;
            if first
                .checked_add(area_extents)
                .is_none_or(|end| end > member_layout.extents)
            {
                return Err(damaged());
            }
            let inside = first
                .checked_mul(extent)
                .and_then(|offset| offset.checked_add(member_layout.data_start))
                .ok_or_else(damaged)?;
            if inside.checked_add(area).is_none_or(|end| end > region.len) {
                return Err(damaged());
            }
            stripes.push(region.offset.checked_add(inside).ok_or_else(damaged)?);
        }
        pieces.push(Piece {
            start: next.checked_mul(extent).ok_or_else(damaged)?,
            len,
            stripe_bytes: if count > 1 { segment.stripe_bytes } else { len },
            stripes,
        });
        next = next.checked_add(segment.extent_count).ok_or_else(damaged)?;
    }
    if next != volume.extents {
        return Err(damaged());
    }
    Ok(RegionMap {
        size: next.checked_mul(extent).ok_or_else(damaged)?,
        pieces,
        bounds: bounds.to_vec(),
    })
}

/// A segment in words, for diagnoses (English).
fn describe_segment(segment: &SegmentLayout) -> String {
    let count = segment.extent_count;
    match &segment.kind {
        SegmentKind::Striped => match segment.stripes.len() {
            1 => format!("{count} extents linear"),
            stripes => format!(
                "{count} extents striped over {stripes} PVs in chunks of {} bytes",
                segment.stripe_bytes
            ),
        },
        SegmentKind::Mirror { legs, .. } => {
            format!("{count} extents mirrored on {} legs", legs.len())
        }
        SegmentKind::Raid {
            level,
            legs,
            stripe_bytes,
        } => format!(
            "{count} extents {level:?} on {} legs in chunks of {stripe_bytes} bytes",
            legs.len()
        ),
        SegmentKind::ThinPool { block_bytes, .. } => {
            format!("{count} extents thin pool in blocks of {block_bytes} bytes")
        }
        SegmentKind::Thin { device_id, .. } => {
            format!("{count} extents thin volume (device {device_id})")
        }
        SegmentKind::Snapshot { chunk_bytes, .. } => {
            format!("{count} extents snapshot in chunks of {chunk_bytes} bytes")
        }
        SegmentKind::Zero => format!("{count} extents of zeros"),
        SegmentKind::Error => format!("{count} extents of type error"),
    }
}

/// For each volume, the index of the snapshot volume whose COW store it is
/// (one pass over the segments of the group).
fn snapshots_of(layout: &GroupLayout) -> Vec<Option<usize>> {
    let mut of = vec![None; layout.volumes.len()];
    for (index, volume) in layout.volumes.iter().enumerate() {
        let Ok(segments) = &volume.segments else {
            continue;
        };
        for segment in segments {
            if let SegmentKind::Snapshot { cow, .. } = segment.kind
                && let Some(slot) = of.get_mut(cow)
            {
                slot.get_or_insert(index);
            }
        }
    }
    of
}

/// Whether volume `origin` is the origin of an old-style snapshot (writing
/// it would change what the snapshot shows).
fn is_origin(layout: &GroupLayout, origin: usize) -> bool {
    layout.volumes.iter().any(|volume| {
        volume.segments.as_ref().is_ok_and(|segments| {
            segments.iter().any(|segment| {
                matches!(segment.kind, SegmentKind::Snapshot { origin: of, .. } if of == origin)
            })
        })
    })
}

/// How a visible logical volume is read.
enum Plan {
    /// Through a [`RegionMap`] (striped segments on members of this layer).
    Mapped,
    /// Through a tree: volume `index` (the snapshot's own volume for a COW
    /// store).
    Composed(usize),
    /// A thin pool: listed, holds no files.
    Pool,
}

/// The group `layout` whose members lie at `devices` (in the order of
/// [`GroupLayout::members`]; the layer `base` of `disk` holds those that are
/// [`Device::Below`], and their data areas there are `bounds`): its visible
/// logical volumes, their file systems identified.
fn build<R: Read + Seek + ?Sized>(
    disk: &mut R,
    base: &[Layer],
    manager: &'static dyn VolumeManager,
    layout: &GroupLayout,
    (devices, bounds): (Vec<Option<Device>>, &[Region]),
    drivers: &[&'static dyn FsDriver],
) -> Result<Group, DiskError> {
    let regions: Vec<Option<Region>> = devices
        .iter()
        .map(|device| match device {
            Some(Device::Below(region)) => Some(*region),
            _ => None,
        })
        .collect();
    // An old-style snapshot is a volume `snapshotN` with a snapshot segment
    // (VISIBLE) over its copy-on-write store, a hidden volume that has the
    // name the user gave the snapshot. It is listed as the store, under that
    // name, as `lvs` shows it; the snapshot volume itself is not listed.
    let is_snapshot = |volume: &LogicalLayout| {
        volume.segments.as_ref().is_ok_and(|segments| {
            segments
                .iter()
                .any(|segment| matches!(segment.kind, SegmentKind::Snapshot { .. }))
        })
    };
    let snapshot_of = snapshots_of(layout);
    let visible: Vec<usize> = layout
        .volumes
        .iter()
        .enumerate()
        .filter(|(index, volume)| {
            !is_snapshot(volume)
                && (volume.visible
                    || snapshot_of[*index].is_some_and(|snapshot| layout.volumes[snapshot].visible))
        })
        .map(|(index, _)| index)
        .take(MAX_LOGICAL_VOLUMES)
        .collect();
    let plans: Vec<Plan> = visible
        .iter()
        .map(|&index| {
            let Ok(segments) = &layout.volumes[index].segments else {
                return Plan::Mapped;
            };
            if let Some(snapshot) = snapshot_of[index] {
                return Plan::Composed(snapshot);
            }
            if segments
                .iter()
                .any(|segment| matches!(segment.kind, SegmentKind::ThinPool { .. }))
            {
                return Plan::Pool;
            }
            let mapped = segments.iter().all(|segment| {
                segment.kind == SegmentKind::Striped
                    && segment
                        .stripes
                        .iter()
                        .all(|(member, _)| regions.get(*member).copied().flatten().is_some())
            });
            if mapped {
                Plan::Mapped
            } else {
                Plan::Composed(index)
            }
        })
        .collect();
    // The trees, built first (they read through the layer below).
    let mut trees: Vec<Option<Result<Arc<Composed>, Refusal>>> =
        (0..visible.len()).map(|_| None).collect();
    if plans.iter().any(|plan| matches!(plan, Plan::Composed(_))) {
        let (mut below, _) = layered(&mut *disk, base);
        let mut builder = Builder::new(layout, devices, &mut *below);
        for (slot, plan) in trees.iter_mut().zip(&plans) {
            if let Plan::Composed(index) = plan {
                *slot = Some(
                    builder
                        .composed(*index)
                        .map(Arc::new)
                        .map_err(|fail| match fail {
                            Fail::Missing(members) => {
                                let missing: Vec<&MemberLayout> = members
                                    .iter()
                                    .filter_map(|member| layout.members.get(*member))
                                    .collect();
                                missing_refusal(manager.name(), &layout.name, &missing)
                            }
                            Fail::Refused(refusal) => refusal,
                        }),
                );
            }
        }
    }
    let mut volumes: Vec<Volume> = Vec::new();
    for ((&index, plan), tree) in visible.iter().zip(&plans).zip(trees) {
        let logical = &layout.volumes[index];
        let mut size = logical.extents.saturating_mul(layout.extent_bytes);
        let mut types = logical.types.clone();
        let mut unwritable = types.iter().find(|kind| !manager.writes(kind)).cloned();
        if let Plan::Composed(snapshot) = plan
            && *snapshot != index
        {
            // A COW store shows its snapshot (of the origin's size).
            types = vec!["snapshot".to_owned()];
            unwritable = Some("snapshot".to_owned());
            size = layout.volumes[*snapshot]
                .extents
                .saturating_mul(layout.extent_bytes);
        } else if is_origin(layout, index) {
            unwritable = Some("snapshot-origin".to_owned());
        }
        let mut facts = LogicalFacts {
            manager: manager.name(),
            group: layout.name.clone(),
            name: logical.name.clone(),
            id: logical.id.clone(),
            size,
            types,
            segments: Vec::new(),
            unwritable,
        };
        if let Ok(segments) = &logical.segments {
            facts.segments = segments.iter().map(describe_segment).collect();
        }
        let layer = match (plan, tree, &logical.segments) {
            (_, _, Err(refusal)) => Err(refusal.clone()),
            (Plan::Pool, _, _) => Err(super::lvm::compose::pool_refusal()),
            (Plan::Composed(_), Some(tree), _) => tree.map(|tree| {
                let names = tree.sibling_names();
                if !names.is_empty() {
                    facts.segments.push(format!(
                        "physical volumes in other images: {}",
                        names.join(", ")
                    ));
                }
                Layer::Composed(tree)
            }),
            (Plan::Mapped, _, Ok(segments)) => {
                region_map(layout, logical, segments, (&regions, bounds))
                    .map(|map| Layer::Logical(Arc::new(map)))
                    .map_err(|error| super::diagnosis::classify(&error))
            }
            (Plan::Composed(_), None, Ok(_)) => Err(super::diagnosis::classify(&super::invalid(
                super::lvm::DAMAGED_METADATA,
            ))),
        };
        let mut layers = base.to_vec();
        let (region, file_system, unreadable, refusal) = match layer {
            Ok(_) if depth(base) + 1 > MAX_LAYERS => {
                let refusal = Refusal::features(gettext(TOO_DEEP), Vec::new());
                (
                    Region::whole(0),
                    FileSystem::Unknown,
                    Some(refusal.message.clone()),
                    Some(refusal),
                )
            }
            Ok(layer) => {
                let size = match &layer {
                    Layer::Logical(map) => map.size,
                    Layer::Composed(tree) => tree.size,
                    _ => 0,
                };
                layers.push(layer);
                let region = Region::whole(size);
                let (mut reader, _) = layered(&mut *disk, &layers);
                let file_system = match identify_with(&mut reader, region, drivers) {
                    Ok(file_system) => file_system,
                    // A composed volume that cannot be read (all legs
                    // failing): it says why.
                    Err(DiskError::Io(error))
                        if matches!(layers.last(), Some(Layer::Composed(_))) =>
                    {
                        let refusal = super::diagnosis::classify(&DiskError::Io(error));
                        layers.pop();
                        let message = refusal.message.clone();
                        volumes.push(logical_volume(
                            &volumes,
                            (logical, &facts, size),
                            (
                                Region::whole(0),
                                FileSystem::Recognised(manager.recognised()),
                            ),
                            (layers, Some(message), Some(refusal)),
                        ));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let unreadable = match file_system {
                    FileSystem::Group { .. } => Some(gettext(
                        "volume groups inside logical volumes are not supported",
                    )),
                    _ => super::refusal(&file_system),
                };
                (region, file_system, unreadable, None)
            }
            Err(refusal) => (
                Region::whole(0),
                FileSystem::Recognised(manager.recognised()),
                Some(refusal.message.clone()),
                Some(refusal),
            ),
        };
        volumes.push(logical_volume(
            &volumes,
            (logical, &facts, size),
            (region, file_system),
            (layers, unreadable, refusal),
        ));
    }
    Ok(Group {
        manager,
        id: layout.id.clone(),
        name: layout.name.clone(),
        volumes,
    })
}

/// The volume of the logical volume `logical` (with its facts and size),
/// named uniquely among `earlier`.
fn logical_volume(
    earlier: &[Volume],
    (logical, facts, size): (&LogicalLayout, &LogicalFacts, u64),
    (region, file_system): (Region, FileSystem),
    (layers, unreadable, refusal): (Vec<Layer>, Option<String>, Option<Refusal>),
) -> Volume {
    let kind = match (&refusal, file_system) {
        (Some(_), _) => facts.types.join(", "),
        (None, FileSystem::Encrypted { name, .. }) => {
            // Translators: the file system of a locked logical volume or
            // partition; {format} is an encryption format such as LUKS2.
            gettext("encrypted ({format})").fill(&[("format", &name)])
        }
        (None, other) => other.name().map_or_else(|| gettext("Unknown"), gettext),
    };
    // Translators: the name of a logical volume folder in a disk image,
    // e.g. "root – ext4 – 20 GiB".
    let name = gettext("{name} – {file_system} – {size}").fill(&[
        ("name", &logical.name),
        ("file_system", &kind),
        ("size", &size_text(size)),
    ]);
    let folder = if earlier.iter().any(|volume| volume.folder == name) {
        format!("{name} ({})", earlier.len() + 1)
    } else {
        name
    };
    Volume {
        folder,
        partition: None,
        region,
        file_system,
        unreadable,
        layers,
        group: None,
        refusal: refusal.map(Box::new),
        logical: Some(Arc::new(facts.clone())),
        devices: None,
    }
}
