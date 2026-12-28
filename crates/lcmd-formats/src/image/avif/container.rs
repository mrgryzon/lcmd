//! The container of AVIF files (ISO/IEC 23008-12): which items make up the
//! main picture, where their data is, and how it is to be shown. Only what a
//! still picture needs is read; unknown boxes are skipped.

use std::borrow::Cow;

use super::super::PictureError;

/// More items or properties than any real file has (a grid of 100 megapixels
/// has a few hundred tiles).
const MAX_ENTRIES: usize = 4096;
/// Tiles of a grid, colour and alpha each.
const MAX_TILES: usize = 1024;
/// How often boxes may name an item, each time a search through the items.
const MAX_MENTIONS: usize = 4 * MAX_ENTRIES;

/// The colour description of a `colr` box of type `nclx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Nclx {
    pub(super) primaries: u16,
    pub(super) transfer: u16,
    pub(super) matrix: u16,
    pub(super) full_range: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Property {
    Size(u32, u32),
    Colour(Nclx),
    /// Quarter turns to the left.
    Rotation(u8),
    /// 0: top and bottom change places, 1: left and right.
    Mirror(u8),
    /// The kind of an auxiliary picture (alpha, depth).
    Auxiliary(Vec<u8>),
    Other,
}

#[derive(Debug, Default)]
struct Item {
    id: u32,
    kind: [u8; 4],
    in_idat: bool,
    unsupported_place: bool,
    /// Offset and length; a length of 0 means up to the end.
    extents: Vec<(u64, u64)>,
    /// Indexes into the properties, in the order they apply.
    properties: Vec<usize>,
}

/// References of one item to others (`dimg`, `auxl`, `prem`).
#[derive(Debug)]
struct Reference {
    kind: [u8; 4],
    from: u32,
    to: Vec<u32>,
}

/// The layout of a picture made of tiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Grid {
    pub(super) rows: u32,
    pub(super) columns: u32,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// The `meta` box of a file.
#[derive(Debug)]
pub(super) struct Container<'a> {
    file: &'a [u8],
    idat: &'a [u8],
    primary: u32,
    items: Vec<Item>,
    mentions: usize,
    properties: Vec<Property>,
    references: Vec<Reference>,
}

/// Reads numbers from the front of a slice; nothing is read past its end.
#[derive(Clone, Copy)]
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], PictureError> {
        let (taken, rest) = self
            .0
            .split_at_checked(count)
            .ok_or(PictureError::Damaged)?;
        self.0 = rest;
        Ok(taken)
    }

    /// A big-endian number of 0 to 8 bytes.
    fn number(&mut self, bytes: usize) -> Result<u64, PictureError> {
        Ok(self
            .take(bytes)?
            .iter()
            .fold(0, |value, byte| (value << 8) | u64::from(*byte)))
    }

    #[allow(clippy::cast_possible_truncation)] // Exactly as many bytes as the type has.
    fn u8(&mut self) -> Result<u8, PictureError> {
        Ok(self.number(1)? as u8)
    }

    #[allow(clippy::cast_possible_truncation)] // Exactly as many bytes as the type has.
    fn u16(&mut self) -> Result<u16, PictureError> {
        Ok(self.number(2)? as u16)
    }

    #[allow(clippy::cast_possible_truncation)] // Exactly as many bytes as the type has.
    fn u32(&mut self) -> Result<u32, PictureError> {
        Ok(self.number(4)? as u32)
    }

    fn fourcc(&mut self) -> Result<[u8; 4], PictureError> {
        Ok(self.u32()?.to_be_bytes())
    }

    /// The version and the flags of a "full" box.
    fn version(&mut self) -> Result<(u8, u32), PictureError> {
        let word = self.u32()?;
        Ok((word.to_be_bytes()[0], word & 0x00FF_FFFF))
    }

    /// An item id: two bytes in old versions of a box, four in new ones.
    fn id(&mut self, wide: bool) -> Result<u32, PictureError> {
        if wide {
            self.u32()
        } else {
            self.u16().map(u32::from)
        }
    }

    /// The next box: its type and its content. `None` at the end.
    fn next_box(&mut self) -> Result<Option<([u8; 4], Cursor<'a>)>, PictureError> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let whole = *self;
        let size = u64::from(self.u32()?);
        let kind = self.fourcc()?;
        let (size, header) = match size {
            0 => (whole.0.len() as u64, 8),
            1 => (self.number(8)?, 16),
            size => (size, 8),
        };
        let size = usize::try_from(size).map_err(|_| PictureError::Damaged)?;
        let content = whole.0.get(header..size).ok_or(PictureError::Damaged)?;
        self.0 = &whole.0[size..];
        Ok(Some((kind, Cursor(content))))
    }
}

impl<'a> Container<'a> {
    pub(super) fn read(file: &'a [u8]) -> Result<Self, PictureError> {
        let mut boxes = Cursor(file);
        while let Some((kind, mut content)) = boxes.next_box()? {
            if &kind == b"meta" {
                content.version()?;
                return Self::read_meta(file, content);
            }
        }
        Err(PictureError::Unsupported(crate::n_!(
            "the file has no still image"
        )))
    }

    fn read_meta(file: &'a [u8], mut boxes: Cursor<'a>) -> Result<Self, PictureError> {
        let mut container = Self {
            file,
            idat: &[],
            primary: 0,
            items: Vec::new(),
            mentions: 0,
            properties: Vec::new(),
            references: Vec::new(),
        };
        let mut primary = None;
        while let Some((kind, mut content)) = boxes.next_box()? {
            match &kind {
                b"pitm" => {
                    let (version, _) = content.version()?;
                    primary = Some(content.id(version > 0)?);
                }
                b"idat" => container.idat = content.0,
                b"iinf" => container.read_infos(content)?,
                b"iloc" => container.read_locations(content)?,
                b"iref" => container.read_references(content)?,
                b"iprp" => container.read_properties(content)?,
                _ => {}
            }
        }
        container.primary = primary.ok_or(PictureError::Damaged)?;
        Ok(container)
    }

    /// The item with this id, made when a box names it for the first time (the
    /// boxes come in any order).
    fn item_mut(&mut self, id: u32) -> Result<&mut Item, PictureError> {
        self.mentions += 1;
        if self.mentions > MAX_MENTIONS {
            return Err(PictureError::Damaged);
        }
        let index = match self.items.iter().position(|item| item.id == id) {
            Some(index) => index,
            None if self.items.len() >= MAX_ENTRIES => return Err(PictureError::Damaged),
            None => {
                self.items.push(Item {
                    id,
                    ..Item::default()
                });
                self.items.len() - 1
            }
        };
        Ok(&mut self.items[index])
    }

    fn item(&self, id: u32) -> Result<&Item, PictureError> {
        self.items
            .iter()
            .find(|item| item.id == id)
            .ok_or(PictureError::Damaged)
    }

    fn read_infos(&mut self, mut content: Cursor<'a>) -> Result<(), PictureError> {
        let (version, _) = content.version()?;
        content.number(if version == 0 { 2 } else { 4 })?;
        while let Some((kind, mut entry)) = content.next_box()? {
            if &kind != b"infe" {
                continue;
            }
            let (version, _) = entry.version()?;
            if version < 2 {
                continue;
            }
            let id = entry.id(version > 2)?;
            entry.u16()?;
            let kind = entry.fourcc()?;
            self.item_mut(id)?.kind = kind;
        }
        Ok(())
    }

    fn read_locations(&mut self, mut content: Cursor<'a>) -> Result<(), PictureError> {
        let (version, _) = content.version()?;
        if version > 2 {
            return Err(PictureError::Damaged);
        }
        let sizes = content.u16()?;
        let size = |shift: u16| usize::from((sizes >> shift) & 0xF);
        let (offset_size, length_size, base_size) = (size(12), size(8), size(4));
        let index_size = if version > 0 { size(0) } else { 0 };
        if [offset_size, length_size, base_size, index_size]
            .iter()
            .any(|size| !matches!(size, 0 | 4 | 8))
        {
            return Err(PictureError::Damaged);
        }
        let count = content.number(if version < 2 { 2 } else { 4 })?;
        for _ in 0..count {
            let id = content.id(version > 1)?;
            let method = if version > 0 { content.u16()? & 0xF } else { 0 };
            let other_file = content.u16()? != 0;
            let base = content.number(base_size)?;
            let extent_count = content.u16()?;
            // Extents that take no bytes would cost nothing to repeat.
            if extent_count > 1 && offset_size + length_size == 0 {
                return Err(PictureError::Damaged);
            }
            let mut extents = Vec::new();
            for _ in 0..extent_count {
                content.number(index_size)?;
                let offset = content.number(offset_size)?;
                let length = content.number(length_size)?;
                let offset = base.checked_add(offset).ok_or(PictureError::Damaged)?;
                extents.push((offset, length));
            }
            let item = self.item_mut(id)?;
            item.in_idat = method == 1;
            item.unsupported_place = method > 1 || other_file;
            item.extents = extents;
        }
        Ok(())
    }

    fn read_references(&mut self, mut content: Cursor<'a>) -> Result<(), PictureError> {
        let (version, _) = content.version()?;
        while let Some((kind, mut entry)) = content.next_box()? {
            let from = entry.id(version > 0)?;
            let count = entry.u16()?;
            let to = (0..count)
                .map(|_| entry.id(version > 0))
                .collect::<Result<Vec<_>, _>>()?;
            if self.references.len() >= MAX_ENTRIES {
                return Err(PictureError::Damaged);
            }
            self.references.push(Reference { kind, from, to });
        }
        Ok(())
    }

    fn read_properties(&mut self, mut content: Cursor<'a>) -> Result<(), PictureError> {
        while let Some((kind, mut entry)) = content.next_box()? {
            match &kind {
                b"ipco" => {
                    while let Some((kind, property)) = entry.next_box()? {
                        if self.properties.len() >= MAX_ENTRIES {
                            return Err(PictureError::Damaged);
                        }
                        self.properties.push(read_property(kind, property)?);
                    }
                }
                b"ipma" => {
                    let (version, flags) = entry.version()?;
                    let count = entry.u32()?;
                    for _ in 0..count {
                        let id = entry.id(version > 0)?;
                        let links = entry.u8()?;
                        let mut properties = Vec::new();
                        for _ in 0..links {
                            // The top bit says that the property is essential.
                            let index = if flags & 1 == 1 {
                                usize::from(entry.u16()? & 0x7FFF)
                            } else {
                                usize::from(entry.u8()? & 0x7F)
                            };
                            // They count from 1; 0 stands for none.
                            properties.extend(index.checked_sub(1));
                        }
                        self.item_mut(id)?.properties = properties;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn primary(&self) -> u32 {
        self.primary
    }

    /// The item with the alpha of `id`.
    pub(super) fn alpha_of(&self, id: u32) -> Option<u32> {
        self.references
            .iter()
            .filter(|reference| &reference.kind == b"auxl" && reference.to.contains(&id))
            .map(|reference| reference.from)
            .find(|from| {
                self.properties(*from).any(|property| {
                    matches!(property, Property::Auxiliary(kind)
                        if kind == b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
                            || kind == b"urn:mpeg:hevc:2015:auxid:1")
                })
            })
    }

    /// Whether the colours of `id` are stored multiplied by its alpha.
    pub(super) fn is_premultiplied(&self, id: u32) -> bool {
        self.references
            .iter()
            .any(|reference| &reference.kind == b"prem" && reference.from == id)
    }

    pub(super) fn properties(&self, id: u32) -> impl Iterator<Item = &Property> {
        self.item(id)
            .into_iter()
            .flat_map(|item| &item.properties)
            .filter_map(|index| self.properties.get(*index))
    }

    pub(super) fn is_av1(&self, id: u32) -> bool {
        self.item(id).is_ok_and(|item| &item.kind == b"av01")
    }

    /// The layout and the tiles of `id` when it is a grid.
    pub(super) fn grid(&self, id: u32) -> Result<Option<(Grid, &[u32])>, PictureError> {
        if &self.item(id)?.kind != b"grid" {
            return Ok(None);
        }
        let data = self.data(id)?;
        let mut content = Cursor(&data);
        let version = content.u8()?;
        let bytes = if content.u8()? & 1 == 1 { 4 } else { 2 };
        let rows = u32::from(content.u8()?) + 1;
        let columns = u32::from(content.u8()?) + 1;
        let mut side = || {
            content
                .number(bytes)
                .map(|side| u32::try_from(side).unwrap_or(u32::MAX))
        };
        let (width, height) = (side()?, side()?);
        let tiles = self
            .references
            .iter()
            .find(|reference| &reference.kind == b"dimg" && reference.from == id)
            .map(|reference| reference.to.as_slice())
            .ok_or(PictureError::Damaged)?;
        if version != 0
            || width == 0
            || height == 0
            || tiles.len() > MAX_TILES
            || tiles.len() as u64 != u64::from(rows) * u64::from(columns)
        {
            return Err(PictureError::Damaged);
        }
        Ok(Some((
            Grid {
                rows,
                columns,
                width,
                height,
            },
            tiles,
        )))
    }

    /// The data of an item; never more than the file has.
    pub(super) fn data(&self, id: u32) -> Result<Cow<'a, [u8]>, PictureError> {
        let item = self.item(id)?;
        if item.unsupported_place {
            return Err(PictureError::Damaged);
        }
        let place = if item.in_idat { self.idat } else { self.file };
        let part = |&(offset, length): &(u64, u64)| {
            let start = usize::try_from(offset).ok()?;
            let end = match length {
                0 => place.len(),
                length => start.checked_add(usize::try_from(length).ok()?)?,
            };
            place.get(start..end)
        };
        if let [extent] = item.extents.as_slice() {
            return part(extent).map(Cow::Borrowed).ok_or(PictureError::Damaged);
        }
        let mut data = Vec::new();
        for extent in &item.extents {
            let part = part(extent).ok_or(PictureError::Damaged)?;
            if data.len() + part.len() > place.len() {
                return Err(PictureError::Damaged);
            }
            data.extend_from_slice(part);
        }
        Ok(Cow::Owned(data))
    }
}

fn read_property(kind: [u8; 4], mut content: Cursor<'_>) -> Result<Property, PictureError> {
    Ok(match &kind {
        b"ispe" => {
            content.version()?;
            Property::Size(content.u32()?, content.u32()?)
        }
        b"colr" => {
            if &content.fourcc()? != b"nclx" {
                return Ok(Property::Other);
            }
            Property::Colour(Nclx {
                primaries: content.u16()?,
                transfer: content.u16()?,
                matrix: content.u16()?,
                full_range: content.u8()? & 0x80 != 0,
            })
        }
        b"irot" => Property::Rotation(content.u8()? & 3),
        b"imir" => Property::Mirror(content.u8()? & 1),
        b"auxC" => {
            content.version()?;
            let end = content.0.iter().position(|byte| *byte == 0);
            Property::Auxiliary(content.0[..end.unwrap_or(content.0.len())].to_vec())
        }
        _ => Property::Other,
    })
}
