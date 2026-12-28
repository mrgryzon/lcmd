//! Logical volumes made of other logical volumes (RAID, mirrors, thin and
//! snapshot volumes) and logical volumes whose physical volumes lie in other
//! image files: a tree of [`Node`]s over the group's members, read through a
//! [`ComposedReader`] (layer [`super::super::volume_manager::Layer::Composed`]).
//!
//! The tree is built from the metadata ([`Builder`]) before anything is
//! listed: every logical volume a node reads is built once (shared), a volume
//! that refers to itself, directly or not, is damaged metadata, and trees are
//! at most [`MAX_NESTING`] volumes deep (thin volumes on a pool on RAID legs
//! need four). Every extent is checked against the member it lies on with
//! checked arithmetic, as for linear volumes; the readers of each type
//! (`raid`, `thin`, `snapshot`) check their own
//! on-disk structures. Composed volumes are never written.
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use super::super::diagnosis::{Category, Item, Refusal};
use super::super::volume_manager::{GroupLayout, SegmentLayout};
use super::super::{Disk, VolumeReader};
use super::damaged;
use super::raid::{Mirror, Raid};
use super::segment::SegmentKind;
use super::snapshot::Snapshot;
use super::thin::{Thin, ThinPool};
use crate::archive::fat::Region;
use crate::archive::vdisk::DiskError;
use crate::archive::vdisk::parent::PinnedFile;
use crate::i18n::gettext;
use crate::vfs::ReadSeek;

/// Most logical volumes one volume's tree reaches through, nested.
pub const MAX_NESTING: usize = 8;
/// Most bytes one read of a [`ComposedReader`] asks of its tree.
const MAX_READ: usize = 256 * 1024;

/// A physical volume found in another image file next to the image
/// ([`super::sibling`]): the file (opened once, checked), its disk and where
/// the PV lies on that disk.
pub struct SiblingPv {
    /// The file name, for display.
    pub name: String,
    file: PinnedFile,
    disk: Disk,
    pub region: Region,
}

impl fmt::Debug for SiblingPv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SiblingPv")
            .field("name", &self.name)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl SiblingPv {
    pub fn new(name: String, file: PinnedFile, disk: Disk, region: Region) -> Self {
        Self {
            name,
            file,
            disk,
            region,
        }
    }

    /// The bytes of the PV, from its start.
    pub fn reader(&self) -> Box<dyn ReadSeek + Send> {
        Box::new(VolumeReader::new(
            self.disk.reader(self.file.reader()),
            self.region,
        ))
    }
}

/// Where a member of the group lies: in the layer below the group's volumes
/// (a region of it), or in another image file.
#[derive(Clone, Debug)]
pub enum Device {
    Below(Region),
    Sibling(Arc<SiblingPv>),
}

impl Device {
    /// The size of the member.
    pub fn len(&self) -> u64 {
        match self {
            Self::Below(region) => region.len,
            Self::Sibling(pv) => pv.region.len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What a read of a tree reads from: the layer below, the members' devices
/// and the readers of sibling images (opened on first use).
pub struct Io<'a> {
    below: &'a mut dyn ReadSeek,
    devices: &'a [Option<Device>],
    readers: &'a mut Vec<Option<Box<dyn ReadSeek + Send>>>,
}

fn missing_member() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        gettext("a physical volume of this logical volume is missing"),
    )
}

pub fn bad_map() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "bad logical volume map")
}

impl Io<'_> {
    /// Fills `buffer` from byte `offset` of member `member`.
    pub fn read_member(&mut self, member: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let device = self
            .devices
            .get(member)
            .and_then(Option::as_ref)
            .ok_or_else(missing_member)?;
        let end = offset
            .checked_add(buffer.len() as u64)
            .ok_or_else(bad_map)?;
        if end > device.len() {
            return Err(bad_map());
        }
        match device {
            Device::Below(region) => {
                self.below.seek(SeekFrom::Start(region.offset + offset))?;
                self.below.read_exact(buffer)
            }
            Device::Sibling(pv) => {
                if self.readers.len() < self.devices.len() {
                    self.readers.resize_with(self.devices.len(), || None);
                }
                let reader = self.readers[member].get_or_insert_with(|| pv.reader());
                reader.seek(SeekFrom::Start(offset))?;
                reader.read_exact(buffer)
            }
        }
    }
}

/// One part of a volume with several segments.
#[derive(Debug)]
pub struct Part {
    pub start: u64,
    pub len: u64,
    pub node: Arc<Node>,
}

/// The bytes of a logical volume (or of one of its segments).
#[derive(Debug)]
pub enum Node {
    /// Segments one after another (sorted, without gaps).
    Parts(Vec<Part>),
    /// A linear or striped segment: each stripe a member and the byte where
    /// its area starts there, in chunks of `stripe_bytes`.
    Stripes {
        stripe_bytes: u64,
        stripes: Vec<(usize, u64)>,
    },
    /// The bytes of `node` from `offset` (a mirror leg from its first
    /// extent).
    Slice {
        node: Arc<Node>,
        offset: u64,
    },
    Mirror(Mirror),
    Raid(Raid),
    Thin(Thin),
    Snapshot(Snapshot),
    Zero,
    Error,
}

impl Node {
    /// Fills `buffer` with the bytes from `offset` (the caller keeps reads
    /// inside the node).
    pub fn read(&self, io: &mut Io<'_>, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        match self {
            Self::Parts(parts) => {
                let mut done = 0;
                while done < buffer.len() {
                    let at = offset.checked_add(done as u64).ok_or_else(bad_map)?;
                    let index = parts.partition_point(|part| part.start + part.len <= at);
                    let part = parts.get(index).ok_or_else(bad_map)?;
                    let inside = at.checked_sub(part.start).ok_or_else(bad_map)?;
                    let run = usize::try_from(part.len - inside)
                        .unwrap_or(usize::MAX)
                        .min(buffer.len() - done);
                    part.node.read(io, inside, &mut buffer[done..done + run])?;
                    done += run;
                }
                Ok(())
            }
            Self::Stripes {
                stripe_bytes,
                stripes,
            } => read_stripes(io, *stripe_bytes, stripes, offset, buffer),
            Self::Slice { node, offset: base } => {
                node.read(io, base.checked_add(offset).ok_or_else(bad_map)?, buffer)
            }
            Self::Mirror(mirror) => mirror.read(io, offset, buffer),
            Self::Raid(raid) => raid.read(io, offset, buffer),
            Self::Thin(thin) => thin.read(io, offset, buffer),
            Self::Snapshot(snapshot) => snapshot.read(io, offset, buffer),
            Self::Zero => {
                buffer.fill(0);
                Ok(())
            }
            Self::Error => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                gettext("this part of the logical volume is of type error: it cannot be read"),
            )),
        }
    }
}

/// Reads a striped (or linear, one stripe) segment.
fn read_stripes(
    io: &mut Io<'_>,
    stripe_bytes: u64,
    stripes: &[(usize, u64)],
    offset: u64,
    buffer: &mut [u8],
) -> io::Result<()> {
    if let [(member, base)] = stripes {
        return io.read_member(
            *member,
            base.checked_add(offset).ok_or_else(bad_map)?,
            buffer,
        );
    }
    let count = stripes.len() as u64;
    if count == 0 || stripe_bytes == 0 {
        return Err(bad_map());
    }
    let mut done = 0;
    while done < buffer.len() {
        let at = offset.checked_add(done as u64).ok_or_else(bad_map)?;
        let chunk = at / stripe_bytes;
        let within = at % stripe_bytes;
        let (member, base) = stripes[usize::try_from(chunk % count).map_err(|_| bad_map())?];
        let inside = (chunk / count)
            .checked_mul(stripe_bytes)
            .and_then(|row| row.checked_add(within))
            .and_then(|inside| inside.checked_add(base))
            .ok_or_else(bad_map)?;
        let run = usize::try_from(stripe_bytes - within)
            .unwrap_or(usize::MAX)
            .min(buffer.len() - done);
        io.read_member(member, inside, &mut buffer[done..done + run])?;
        done += run;
    }
    Ok(())
}

/// A logical volume as a tree, with the members it reads.
pub struct Composed {
    pub size: u64,
    root: Arc<Node>,
    devices: Arc<[Option<Device>]>,
    /// The members the volume reads (sorted).
    members: Vec<usize>,
}

impl fmt::Debug for Composed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Composed")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Composed {
    /// The sibling images the volume reads, by name.
    pub fn sibling_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .members
            .iter()
            .filter_map(
                |member| match self.devices.get(*member).and_then(Option::as_ref) {
                    Some(Device::Sibling(pv)) => Some(pv.name.clone()),
                    _ => None,
                },
            )
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

/// `Read + Seek` over a [`Composed`] volume, over `inner` (the layer the
/// group's members lie in).
pub struct ComposedReader<R> {
    inner: R,
    composed: Arc<Composed>,
    readers: Vec<Option<Box<dyn ReadSeek + Send>>>,
    position: u64,
}

impl<R> fmt::Debug for ComposedReader<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ComposedReader")
            .field("composed", &self.composed)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

impl<R> ComposedReader<R> {
    pub fn new(inner: R, composed: Arc<Composed>) -> Self {
        Self {
            inner,
            composed,
            readers: Vec::new(),
            position: 0,
        }
    }

    pub fn len(&self) -> u64 {
        self.composed.size
    }

    pub fn is_empty(&self) -> bool {
        self.composed.size == 0
    }
}

impl<R: Read + Seek> Read for ComposedReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.composed.size {
            return Ok(0);
        }
        let len = usize::try_from(self.composed.size - self.position)
            .unwrap_or(usize::MAX)
            .min(buffer.len())
            .min(MAX_READ);
        let composed = self.composed.clone();
        let mut io = Io {
            below: &mut self.inner,
            devices: &composed.devices,
            readers: &mut self.readers,
        };
        composed
            .root
            .read(&mut io, self.position, &mut buffer[..len])?;
        self.position += len as u64;
        Ok(len)
    }
}

impl<R: Read + Seek> Seek for ComposedReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.composed.size.checked_add_signed(delta),
        };
        self.position =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        Ok(self.position)
    }
}

/// Why a volume's tree cannot be built.
#[derive(Debug)]
pub enum Fail {
    /// It needs these members (indexes), which are missing.
    Missing(Vec<usize>),
    /// Refused (damaged metadata or on-disk structures, an unsupported type).
    Refused(Refusal),
}

impl From<DiskError> for Fail {
    fn from(error: DiskError) -> Self {
        Self::Refused(super::super::diagnosis::classify(&error))
    }
}

impl From<Refusal> for Fail {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// The damaged-metadata refusal.
pub fn damaged_fail() -> Fail {
    Fail::from(damaged())
}

/// Builds the trees of a group's logical volumes (each built once).
pub struct Builder<'a> {
    layout: &'a GroupLayout,
    devices: Arc<[Option<Device>]>,
    below: &'a mut dyn ReadSeek,
    readers: Vec<Option<Box<dyn ReadSeek + Send>>>,
    built: Vec<Option<Arc<Node>>>,
    pools: Vec<Option<Arc<ThinPool>>>,
    visiting: Vec<bool>,
    /// The members each built volume (and pool) reads, sorted.
    used: Vec<Option<Vec<usize>>>,
    pool_used: Vec<Option<Vec<usize>>>,
    /// The members read by each volume being built, innermost last.
    reading: Vec<Vec<usize>>,
}

impl<'a> Builder<'a> {
    /// A builder for `layout`, whose members lie at `devices` (in the order
    /// of [`GroupLayout::members`]; `None`: missing), reading the layer the
    /// members of the layer below lie in from `below`.
    pub fn new(
        layout: &'a GroupLayout,
        devices: Vec<Option<Device>>,
        below: &'a mut dyn ReadSeek,
    ) -> Self {
        let count = layout.volumes.len();
        Self {
            layout,
            devices: devices.into(),
            below,
            readers: Vec::new(),
            built: vec![None; count],
            pools: vec![None; count],
            visiting: vec![false; count],
            used: vec![None; count],
            pool_used: vec![None; count],
            reading: Vec::new(),
        }
    }

    /// Notes that the volume being built reads `members`.
    fn note(&mut self, members: &[usize]) {
        if let Some(top) = self.reading.last_mut() {
            top.extend_from_slice(members);
            top.sort_unstable();
            top.dedup();
        }
    }

    /// The bytes of a volume through the tree being built (to read
    /// superblocks, metadata and exception tables).
    pub fn io(&mut self) -> Io<'_> {
        Io {
            below: &mut *self.below,
            devices: &self.devices,
            readers: &mut self.readers,
        }
    }

    pub fn layout(&self) -> &GroupLayout {
        self.layout
    }

    /// The size of volume `index` in bytes.
    pub fn size(&self, index: usize) -> Result<u64, Fail> {
        let volume = self.layout.volumes.get(index).ok_or_else(damaged_fail)?;
        volume
            .extents
            .checked_mul(self.layout.extent_bytes)
            .ok_or_else(damaged_fail)
    }

    /// The tree of volume `index`, read as a whole volume of its own.
    pub fn composed(&mut self, index: usize) -> Result<Composed, Fail> {
        let root = self.volume(index, 0)?;
        Ok(Composed {
            size: self.size(index)?,
            root,
            devices: self.devices.clone(),
            members: self.used[index].clone().unwrap_or_default(),
        })
    }

    /// The tree of volume `index` at nesting `depth`.
    pub fn volume(&mut self, index: usize, depth: usize) -> Result<Arc<Node>, Fail> {
        if let Some(Some(node)) = self.built.get(index) {
            let node = node.clone();
            let used = self.used[index].clone().unwrap_or_default();
            self.note(&used);
            return Ok(node);
        }
        if depth >= MAX_NESTING {
            return Err(Fail::Refused(Refusal {
                category: Category::Features,
                message: gettext("logical volumes are nested too deep inside one another"),
                items: Vec::new(),
                facts: Vec::new(),
            }));
        }
        let layout = self.layout;
        let volume = layout.volumes.get(index).ok_or_else(damaged_fail)?;
        if self.visiting[index] {
            // A volume made of itself.
            return Err(damaged_fail());
        }
        let segments = match &volume.segments {
            Ok(segments) => segments,
            Err(refusal) => return Err(Fail::Refused(refusal.clone())),
        };
        self.visiting[index] = true;
        self.reading.push(Vec::new());
        let result = self.segments(segments, depth);
        let used = self.reading.pop().unwrap_or_default();
        self.visiting[index] = false;
        let node = result?;
        self.built[index] = Some(node.clone());
        self.note(&used);
        self.used[index] = Some(used);
        Ok(node)
    }

    /// The node of the segments of a volume (one: its own node).
    fn segments(&mut self, segments: &[SegmentLayout], depth: usize) -> Result<Arc<Node>, Fail> {
        let extent = self.layout.extent_bytes;
        let mut parts = Vec::with_capacity(segments.len());
        let mut next = 0_u64;
        let mut missing = Vec::new();
        for segment in segments {
            if segment.start_extent != next || segment.extent_count == 0 {
                return Err(damaged_fail());
            }
            let len = segment
                .extent_count
                .checked_mul(extent)
                .ok_or_else(damaged_fail)?;
            match self.segment(segment, len, depth) {
                Ok(node) => parts.push(Part {
                    start: next.checked_mul(extent).ok_or_else(damaged_fail)?,
                    len,
                    node,
                }),
                Err(Fail::Missing(members)) => missing.extend(members),
                Err(other) => return Err(other),
            }
            next = next
                .checked_add(segment.extent_count)
                .ok_or_else(damaged_fail)?;
        }
        if !missing.is_empty() {
            missing.sort_unstable();
            missing.dedup();
            return Err(Fail::Missing(missing));
        }
        match parts.len() {
            1 => Ok(parts.remove(0).node),
            _ => Ok(Arc::new(Node::Parts(parts))),
        }
    }

    /// The node of one segment of `len` bytes.
    fn segment(
        &mut self,
        segment: &SegmentLayout,
        len: u64,
        depth: usize,
    ) -> Result<Arc<Node>, Fail> {
        match &segment.kind {
            SegmentKind::Striped => {
                let node = self.stripes(segment, len)?;
                let members: Vec<usize> =
                    segment.stripes.iter().map(|(member, _)| *member).collect();
                self.note(&members);
                Ok(Arc::new(node))
            }
            SegmentKind::Zero => Ok(Arc::new(Node::Zero)),
            SegmentKind::Error => Ok(Arc::new(Node::Error)),
            SegmentKind::Mirror {
                legs,
                log,
                region_bytes,
            } => Mirror::build(self, (legs, *log, *region_bytes), len, depth)
                .map(|mirror| Arc::new(Node::Mirror(mirror))),
            SegmentKind::Raid {
                level,
                legs,
                stripe_bytes,
            } => Raid::build(self, (*level, legs, *stripe_bytes), len, depth)
                .map(|raid| Arc::new(Node::Raid(raid))),
            SegmentKind::Thin {
                pool,
                device_id,
                external_origin,
            } => {
                let pool = self.pool(*pool, depth)?;
                let origin = match external_origin {
                    Some(origin) => {
                        if self.size(*origin)? < len {
                            return Err(damaged_fail());
                        }
                        Some(self.volume(*origin, depth + 1)?)
                    }
                    None => None,
                };
                let mut io = self.io();
                Thin::build(&mut io, pool, *device_id, len, origin)
                    .map(|thin| Arc::new(Node::Thin(thin)))
            }
            SegmentKind::Snapshot {
                origin,
                cow,
                chunk_bytes,
            } => {
                let origin_len = self.size(*origin)?;
                if origin_len != len {
                    return Err(damaged_fail());
                }
                let cow_len = self.size(*cow)?;
                let origin_node = self.volume(*origin, depth + 1)?;
                let cow_node = self.volume(*cow, depth + 1)?;
                let mut io = self.io();
                Snapshot::build(
                    &mut io,
                    (origin_node, len),
                    (cow_node, cow_len),
                    *chunk_bytes,
                )
                .map(|snapshot| Arc::new(Node::Snapshot(snapshot)))
            }
            SegmentKind::ThinPool { .. } => Err(Fail::Refused(pool_refusal())),
        }
    }

    /// The thin pool of volume `index` (built once).
    fn pool(&mut self, index: usize, depth: usize) -> Result<Arc<ThinPool>, Fail> {
        if let Some(Some(pool)) = self.pools.get(index) {
            let pool = pool.clone();
            let used = self.pool_used[index].clone().unwrap_or_default();
            self.note(&used);
            return Ok(pool);
        }
        let layout = self.layout;
        let volume = layout.volumes.get(index).ok_or_else(damaged_fail)?;
        let segments = volume
            .segments
            .as_ref()
            .map_err(|refusal| Fail::Refused(refusal.clone()))?;
        let [
            SegmentLayout {
                kind:
                    SegmentKind::ThinPool {
                        metadata,
                        data,
                        block_bytes,
                    },
                ..
            },
        ] = segments.as_slice()
        else {
            return Err(damaged_fail());
        };
        if self.visiting[index] || depth + 1 >= MAX_NESTING {
            return Err(damaged_fail());
        }
        self.visiting[index] = true;
        self.reading.push(Vec::new());
        let nodes = self
            .volume(*metadata, depth + 1)
            .and_then(|meta| Ok((meta, self.volume(*data, depth + 1)?)));
        let used = self.reading.pop().unwrap_or_default();
        self.visiting[index] = false;
        let (meta, data_node) = nodes?;
        let meta_len = self.size(*metadata)?;
        let data_len = self.size(*data)?;
        let mut io = self.io();
        let pool = Arc::new(ThinPool::build(
            &mut io,
            (meta, meta_len),
            (data_node, data_len),
            *block_bytes,
        )?);
        self.pools[index] = Some(pool.clone());
        self.note(&used);
        self.pool_used[index] = Some(used);
        Ok(pool)
    }

    /// A striped (or linear) segment of `len` bytes: every stripe's area
    /// inside its member's extents and its device.
    fn stripes(&self, segment: &SegmentLayout, len: u64) -> Result<Node, Fail> {
        let layout = self.layout;
        let count = segment.stripes.len() as u64;
        if count == 0 || !len.is_multiple_of(count) {
            return Err(damaged_fail());
        }
        let area = len / count;
        if count > 1 && (segment.stripe_bytes == 0 || !area.is_multiple_of(segment.stripe_bytes)) {
            return Err(damaged_fail());
        }
        let area_extents = segment.extent_count / count;
        let mut stripes = Vec::with_capacity(segment.stripes.len());
        let mut missing = Vec::new();
        for &(member, first) in &segment.stripes {
            let member_layout = layout.members.get(member).ok_or_else(damaged_fail)?;
            if first
                .checked_add(area_extents)
                .is_none_or(|end| end > member_layout.extents)
            {
                return Err(damaged_fail());
            }
            let inside = first
                .checked_mul(layout.extent_bytes)
                .and_then(|offset| offset.checked_add(member_layout.data_start))
                .ok_or_else(damaged_fail)?;
            match self.devices.get(member).and_then(Option::as_ref) {
                None => missing.push(member),
                Some(device) => {
                    if inside
                        .checked_add(area)
                        .is_none_or(|end| end > device.len())
                    {
                        return Err(damaged_fail());
                    }
                }
            }
            stripes.push((member, inside));
        }
        if !missing.is_empty() {
            return Err(Fail::Missing(missing));
        }
        Ok(Node::Stripes {
            stripe_bytes: if count > 1 { segment.stripe_bytes } else { len },
            stripes,
        })
    }
}

/// A thin pool read as a volume: it holds thin volumes, not files.
pub fn pool_refusal() -> Refusal {
    Refusal {
        category: Category::NoFiles,
        message: gettext(
            "this logical volume is a thin pool: it holds thin volumes, which are listed beside it",
        ),
        items: vec![Item::new("segment type", "thin-pool")],
        facts: Vec::new(),
    }
}

/// The refusal of a structure that is damaged (`what`: English, marked).
pub fn damaged_structure(what: &'static str) -> Fail {
    Fail::Refused(super::super::diagnosis::classify(&super::super::invalid(
        what,
    )))
}
