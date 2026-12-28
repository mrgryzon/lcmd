//! LVM2 physical volumes, read-only: the volume manager of
//! [`super::volume_manager`].
//!
//! Specification: the lvm2 sources (`lib/label/`, `lib/format_text/`:
//! label, PV header, metadata area header and circular buffer, text
//! metadata; `lib/metadata/`: segment types) and `lvm.conf(5)` for the text
//! grammar; nothing of their code is used.
//!
//! - [`label`]: the label in one of the first four sectors, the PV header and
//!   the metadata areas (CRCs checked, the circular buffer read across its
//!   end);
//! - [`text`]: the metadata text parser (bounded);
//! - here: the newest valid metadata copy of a PV (the highest `seqno` among
//!   its metadata areas) as a [`GroupLayout`]: the VG id, name and extent
//!   size, its PVs (id, `pe_start`, `pe_count`) and its LVs (the `VISIBLE`
//!   status flag, segments); [`segment`]: the other segment types (mirror,
//!   raid0 to raid10, thin-pool, thin, snapshot, zero, error; cache, VDO and
//!   integrity volumes are refused, naming the type);
//! - [`compose`]: a volume as a tree of nodes over the PVs (in this image or
//!   in sibling image files, [`sibling`]): RAID and mirror legs (`raid`),
//!   thin pool metadata B-trees (`thin`, after the kernel's
//!   `dm-thin-metadata`) and old-style snapshot stores (`snapshot`, after
//!   `dm-snap-persistent`).
//!
//! The files of `striped` LVs can be changed (through
//! [`super::volume_manager::MappedDevice`]); the label sectors and the
//! metadata areas of every PV are reserved ([`GroupMember::reserved`]), so
//! writes never touch them. Every other type is read-only.
use std::sync::Arc;

use super::diagnosis::{Fact, Refusal};
use super::filesystem::{Recognised, VolumeProbe};
use super::volume_manager::{
    GroupLayout, GroupMember, LogicalLayout, MAX_LOGICAL_VOLUMES, MAX_MEMBERS, MAX_SEGMENTS,
    MAX_STRIPES, MemberLayout, SegmentLayout, VolumeManager,
};
use super::{DiskError, invalid};
use crate::archive::fat::Region;
use crate::vfs::ReadSeek;

pub mod compose;
pub mod label;
mod raid;
pub mod segment;
pub mod sibling;
mod snapshot;
pub mod text;
mod thin;

pub use label::is_lvm;
pub use segment::SegmentKind;

/// Refused: metadata that parses but does not describe a valid group.
pub const DAMAGED_METADATA: &str = crate::n_!("the LVM2 metadata is damaged");
/// Refused: a PV none of whose metadata areas holds a valid copy.
pub const NO_VALID_METADATA: &str =
    crate::n_!("no metadata area of this LVM2 physical volume holds a valid copy");

/// Bytes of a sector in LVM metadata (sizes and offsets count them).
const SECTOR: u64 = 512;

/// The LVM2 volume manager.
pub struct Lvm2;

pub static LVM2: Lvm2 = Lvm2;

impl VolumeManager for Lvm2 {
    fn id(&self) -> &'static str {
        "lvm2"
    }

    fn name(&self) -> &'static str {
        "LVM2"
    }

    fn recognised(&self) -> Recognised {
        Recognised::Lvm2
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> bool {
        is_lvm(probe.head())
    }

    /// `striped` (linear included): the bytes of the volume are the bytes
    /// its map reads. Mirrors, RAID, thin and snapshot volumes keep copies,
    /// parity or block maps that a write would have to update.
    fn writes(&self, kind: &str) -> bool {
        kind == "striped"
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<GroupMember, DiskError> {
        let header = label::read_header(volume, len)?;
        let mut facts = vec![
            Fact::new(crate::n_!("PV UUID"), dashed(&header.uuid)),
            Fact::new(crate::n_!("Label sector"), header.sector.to_string()),
            Fact::new(
                crate::n_!("Device size"),
                format!("{} bytes", header.device_size),
            ),
            Fact::new(
                crate::n_!("Metadata areas"),
                header.metadata.len().to_string(),
            ),
        ];
        let mut newest: Option<GroupLayout> = None;
        let mut first_error = None;
        for area in &header.metadata {
            let parsed = label::read_area(volume, len, *area, text::MAX_TEXT)
                .and_then(|text| text.map(|text| layout(&text.text)).transpose());
            match parsed {
                Ok(Some(layout)) => {
                    if newest
                        .as_ref()
                        .is_none_or(|known| known.generation < layout.generation)
                    {
                        newest = Some(layout);
                    }
                }
                Ok(None) => {}
                Err(DiskError::Io(error)) => return Err(DiskError::Io(error)),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        let layout = match (newest, first_error) {
            (Some(layout), _) => Some(layout),
            (None, Some(error)) => return Err(error),
            // A PV that keeps no metadata (pvcreate --metadatacopies 0).
            (None, None) if header.metadata.is_empty() => None,
            (None, None) => return Err(invalid(NO_VALID_METADATA)),
        };
        if let Some(layout) = &layout {
            facts.push(Fact::new(crate::n_!("Volume group"), layout.name.clone()));
            facts.push(Fact::new(
                crate::n_!("Metadata sequence number"),
                layout.generation.to_string(),
            ));
        }
        Ok(GroupMember {
            manager: &LVM2,
            reserved: reserved(&header, len),
            id: header.uuid,
            layout: layout.map(Arc::new),
            facts,
        })
    }
}

/// The ranges of a PV of `len` bytes that LVM keeps for itself, which
/// writes into its logical volumes never touch: the label sectors (the
/// label and PV header lie in one of them) and every metadata area (an area
/// whose size is 0 or reaches past the end: to the end of the PV).
fn reserved(header: &label::PvHeader, len: u64) -> Vec<Region> {
    let mut reserved = vec![Region {
        offset: 0,
        len: label::LABEL_SECTORS * label::SECTOR,
    }];
    for area in &header.metadata {
        let end = area
            .offset
            .checked_add(area.size)
            .filter(|end| area.size > 0 && *end <= len)
            .unwrap_or(len);
        reserved.push(Region {
            offset: area.offset,
            len: end.saturating_sub(area.offset).max(1),
        });
    }
    reserved
}

/// An LVM UUID with its dashes (6-4-4-4-4-4-6), as metadata and tools show
/// it.
pub fn dashed(uuid: &str) -> String {
    let mut out = String::with_capacity(38);
    let mut at = 0;
    for (index, length) in [6, 4, 4, 4, 4, 4, 6].into_iter().enumerate() {
        let Some(part) = uuid.get(at..at + length) else {
            return uuid.to_owned();
        };
        if index > 0 {
            out.push('-');
        }
        out.push_str(part);
        at += length;
    }
    out
}

/// A UUID of the metadata without its dashes.
fn plain(uuid: &str) -> String {
    uuid.chars().filter(|c| *c != '-').collect()
}

fn damaged() -> DiskError {
    invalid(DAMAGED_METADATA)
}

/// Whether `name` is a volume group or logical volume name as lvm2 allows
/// it (`A-Z a-z 0-9 + _ . -`, not `.` or `..`, not starting with `-`, at
/// most 127 bytes). The names become folder names, so anything else (a `/`
/// in crafted metadata) is refused.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 127
        && name != "."
        && name != ".."
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+_.-".contains(&byte))
}

/// A non-negative integer setting.
fn count(section: &text::Section, key: &str) -> Result<u64, DiskError> {
    section
        .int(key)
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(damaged)
}

/// The group described by the metadata text `bytes`.
pub fn layout(bytes: &[u8]) -> Result<GroupLayout, DiskError> {
    let top = text::parse(bytes)?;
    // The one top-level section is the volume group.
    let mut sections = top.sections();
    let (name, group) = sections.next().ok_or_else(damaged)?;
    if !valid_name(name) {
        return Err(damaged());
    }
    let id = plain(group.str("id").ok_or_else(damaged)?);
    let generation = count(group, "seqno")?;
    let extent_sectors = count(group, "extent_size")?;
    let extent_bytes = extent_sectors
        .checked_mul(SECTOR)
        .filter(|bytes| *bytes > 0)
        .ok_or_else(damaged)?;
    let mut members = Vec::new();
    for (pv_name, pv) in group
        .section("physical_volumes")
        .ok_or_else(damaged)?
        .sections()
    {
        if members.len() >= MAX_MEMBERS {
            return Err(damaged());
        }
        let display_id = pv.str("id").ok_or_else(damaged)?.to_owned();
        let data_start = count(pv, "pe_start")?
            .checked_mul(SECTOR)
            .ok_or_else(damaged)?;
        members.push(MemberLayout {
            id: plain(&display_id),
            display_id,
            name: pv_name.to_owned(),
            data_start,
            extents: count(pv, "pe_count")?,
        });
    }
    let mut volumes = Vec::new();
    if let Some(lvs) = group.section("logical_volumes") {
        let sections: Vec<(&str, &text::Section)> = lvs.sections().collect();
        if sections.len() > MAX_LOGICAL_VOLUMES
            || sections.iter().any(|(name, _)| !valid_name(name))
        {
            return Err(damaged());
        }
        let names: Vec<&str> = sections.iter().map(|(name, _)| *name).collect();
        let statuses: Vec<Vec<&str>> = sections
            .iter()
            .map(|(_, lv)| lv.strings("status"))
            .collect();
        for (lv_name, lv) in &sections {
            volumes.push(logical(lv_name, lv, &members, (&names, &statuses))?);
        }
    }
    Ok(GroupLayout {
        id,
        name: name.to_owned(),
        generation,
        extent_bytes,
        members,
        volumes,
    })
}

/// A logical volume of the metadata (the volumes of the group are
/// `names`, with their status flags).
fn logical(
    name: &str,
    lv: &text::Section,
    members: &[MemberLayout],
    (names, statuses): (&[&str], &[Vec<&str>]),
) -> Result<LogicalLayout, DiskError> {
    let visible = lv.strings("status").contains(&"VISIBLE");
    let mut segments = Vec::new();
    let mut types = Vec::new();
    let mut refusal: Option<Refusal> = None;
    let mut seen = 0_usize;
    for (key, segment) in lv.sections() {
        if !key.starts_with("segment") {
            continue;
        }
        if seen >= MAX_SEGMENTS {
            return Err(damaged());
        }
        seen += 1;
        let kind = segment.str("type");
        if let Some(kind) = kind
            && !types.iter().any(|known| known == kind)
        {
            types.push(kind.to_owned());
        }
        let place = count(segment, "start_extent").and_then(|start| {
            count(segment, "extent_count").map(|extent_count| (start, extent_count))
        });
        let parsed = match (kind, &place) {
            (Some(kind), Ok((start, extent_count))) => one_segment(
                kind,
                segment,
                (*start, *extent_count),
                members,
                (names, statuses),
            ),
            _ => Err(damaged()),
        };
        let layout = match parsed {
            Ok(Ok(layout)) => layout,
            // A segment that is refused or cannot be understood makes this
            // volume (and those made of it) unavailable, not the group.
            failed => {
                refusal.get_or_insert_with(|| match failed {
                    Ok(Err(refused)) => refused,
                    _ => segment::damaged_segment(kind),
                });
                let Ok((start_extent, extent_count)) = place else {
                    continue;
                };
                SegmentLayout {
                    start_extent,
                    extent_count,
                    stripe_bytes: 0,
                    stripes: Vec::new(),
                    kind: SegmentKind::Zero,
                }
            }
        };
        segments.push(layout);
    }
    segments.sort_by_key(|segment| segment.start_extent);
    let extents = segments
        .iter()
        .try_fold(0_u64, |total, segment| {
            total.checked_add(segment.extent_count)
        })
        .unwrap_or_else(|| {
            refusal.get_or_insert_with(|| segment::damaged_segment(None));
            0
        });
    Ok(LogicalLayout {
        name: name.to_owned(),
        id: lv.str("id").unwrap_or_default().to_owned(),
        visible,
        extents,
        segments: refusal.map_or(Ok(segments), Err),
        types,
    })
}

/// The segment `segment` of type `kind` at `start_extent` for
/// `extent_count` extents, or why its type is refused.
fn one_segment(
    kind: &str,
    segment: &text::Section,
    (start_extent, extent_count): (u64, u64),
    members: &[MemberLayout],
    (names, statuses): (&[&str], &[Vec<&str>]),
) -> Result<Result<SegmentLayout, Refusal>, DiskError> {
    if kind == "striped" {
        return striped(segment, start_extent, extent_count, members).map(Ok);
    }
    if extent_count == 0 {
        return Err(damaged());
    }
    Ok(
        segment::parse(kind, segment, extent_count, names, statuses)?.map(|kind| SegmentLayout {
            start_extent,
            extent_count,
            stripe_bytes: 0,
            stripes: Vec::new(),
            kind,
        }),
    )
}

/// A segment of type `striped`.
fn striped(
    segment: &text::Section,
    start_extent: u64,
    extent_count: u64,
    members: &[MemberLayout],
) -> Result<SegmentLayout, DiskError> {
    let stripe_count = count(segment, "stripe_count")?;
    let list = segment
        .value("stripes")
        .and_then(text::Value::as_array)
        .ok_or_else(damaged)?;
    if stripe_count == 0
        || stripe_count > MAX_STRIPES as u64
        || list.len() as u64 != stripe_count * 2
        || extent_count == 0
        || !extent_count.is_multiple_of(stripe_count)
    {
        return Err(damaged());
    }
    let stripe_bytes = if stripe_count > 1 {
        count(segment, "stripe_size")?
            .checked_mul(SECTOR)
            .filter(|bytes| bytes.is_power_of_two())
            .ok_or_else(damaged)?
    } else {
        0
    };
    let mut stripes = Vec::with_capacity(list.len() / 2);
    for [pv, first] in list.as_chunks::<2>().0 {
        let pv = pv.as_str().ok_or_else(damaged)?;
        let first = first
            .as_int()
            .and_then(|value| u64::try_from(value).ok())
            .ok_or_else(damaged)?;
        let member = members
            .iter()
            .position(|member| member.name == pv)
            .ok_or_else(damaged)?;
        stripes.push((member, first));
    }
    Ok(SegmentLayout {
        start_extent,
        extent_count,
        stripe_bytes,
        stripes,
        kind: SegmentKind::Striped,
    })
}

#[cfg(test)]
mod composed_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod write_tests;
