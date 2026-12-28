//! The segment types of LVM2 metadata other than `striped` (lvm2
//! `lib/raid/`, `lib/mirror/`, `lib/thin/`, `lib/snapshot/`, the text
//! export of each segment type), parsed into [`SegmentKind`]s that name the
//! logical volumes they are made of by their index in the group's list.
//!
//! - `mirror`: `mirrors = [ "lv_mimage_0", 0, "lv_mimage_1", 0 ]` (each leg
//!   a logical volume and its first extent), `mirror_log`, `region_size`;
//! - `raid1`, `raid10`, `raid4`, `raid5_*`, `raid6_*`: `device_count`,
//!   `stripe_size`, `data_copies` (raid10) and
//!   `raids = [ "lv_rmeta_0", "lv_rimage_0", … ]` (pairs);
//! - `raid0_meta`: the same with `stripe_count` instead of `device_count`;
//!   plain `raid0`: `stripe_count`, `stripe_size` and
//!   `raid0_lvs = [ "lv_rimage_0", … ]` (only the images);
//! - `thin-pool`: `metadata`, `pool` (the data volume), `chunk_size`;
//! - `thin`: `thin_pool`, `device_id`, optional `external_origin`;
//! - `snapshot`: `origin`, `cow_store`, `chunk_size`;
//! - `zero` and `error`.
//!
//! `cache`, `cache-pool`, `writecache`, `vdo`, `vdo-pool` and `integrity`
//! are refused with their reason ([`refusal`]).
use super::super::diagnosis::{Category, Item, Refusal};
use super::super::volume_manager::unsupported_type;
use super::text::{Section, Value};
use super::{DiskError, SECTOR, count, damaged};
use crate::i18n::{Fill, gettext};

/// Most legs of a mirror or a RAID segment (dm-raid allows 253; lvm2 64).
pub const MAX_LEGS: usize = 64;

/// The layout of the data and parity chunks of a RAID 4, 5 or 6 segment
/// (the algorithms of Linux md, as dm-raid names them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParityLayout {
    LeftAsymmetric,
    RightAsymmetric,
    LeftSymmetric,
    RightSymmetric,
    /// Parity on the first device (`raid4`).
    Parity0,
    /// Parity (and Q) on the last devices (`raid5_n`, `raid6_n_6`).
    ParityN,
    RotatingZeroRestart,
    RotatingNRestart,
    RotatingNContinue,
    LeftAsymmetric6,
    RightAsymmetric6,
    LeftSymmetric6,
    RightSymmetric6,
}

impl ParityLayout {
    /// The algorithm number of Linux md (the `layout` of a dm-raid
    /// superblock).
    pub fn md_number(self) -> u32 {
        match self {
            Self::LeftAsymmetric => 0,
            Self::RightAsymmetric => 1,
            Self::LeftSymmetric => 2,
            Self::RightSymmetric => 3,
            Self::Parity0 => 4,
            Self::ParityN => 5,
            Self::RotatingZeroRestart => 8,
            Self::RotatingNRestart => 9,
            Self::RotatingNContinue => 10,
            Self::LeftAsymmetric6 => 16,
            Self::RightAsymmetric6 => 17,
            Self::LeftSymmetric6 => 18,
            Self::RightSymmetric6 => 19,
        }
    }
}

/// The RAID level of a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaidLevel {
    /// Striping (`raid0`, `raid0_meta`).
    Raid0,
    /// Mirroring.
    Raid1,
    /// Striped mirrors, "near" layout with this many copies.
    Raid10 { copies: u64 },
    /// Striping with one (raid4, raid5) or two (raid6) parity chunks per
    /// row.
    Parity { layout: ParityLayout, parity: usize },
}

impl RaidLevel {
    /// The level number of a dm-raid superblock (raid4 is level 5 there).
    pub fn md_level(self) -> u32 {
        match self {
            Self::Raid0 => 0,
            Self::Raid1 => 1,
            Self::Raid10 { .. } => 10,
            Self::Parity { parity: 1, .. } => 5,
            Self::Parity { .. } => 6,
        }
    }
}

/// One leg of a RAID segment: its metadata volume (`_rmeta_N`, holding the
/// dm-raid superblock) and its data volume (`_rimage_N`), by index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RaidLeg {
    pub meta: Option<usize>,
    pub image: usize,
    /// The metadata marks the leg for rebuilding (`REBUILD` status): its
    /// data is not to be read.
    pub rebuild: bool,
}

/// A segment of a type other than `striped`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegmentKind {
    /// Linear or striped over PV extents (the stripes of
    /// [`super::super::volume_manager::SegmentLayout`]).
    Striped,
    /// An old-style mirror: each leg a volume and the extent it starts at.
    Mirror {
        legs: Vec<(usize, u64)>,
        log: Option<usize>,
        region_bytes: u64,
    },
    Raid {
        level: RaidLevel,
        legs: Vec<RaidLeg>,
        /// Bytes of a chunk (unused for raid1).
        stripe_bytes: u64,
    },
    ThinPool {
        metadata: usize,
        data: usize,
        block_bytes: u64,
    },
    Thin {
        pool: usize,
        device_id: u64,
        external_origin: Option<usize>,
    },
    /// An old-style snapshot (the hidden `snapshotN` volume): `origin` as it
    /// was, with the chunks changed since kept in `cow`.
    Snapshot {
        origin: usize,
        cow: usize,
        chunk_bytes: u64,
    },
    /// Reads as zeros.
    Zero,
    /// Every read fails.
    Error,
}

/// The refusal of a segment type that is not read, with its reason.
pub fn refusal(kind: &str) -> Refusal {
    let message = match kind {
        "cache" | "cache-pool" | "writecache" => {
            // Translators: {type} is an LVM2 segment type such as cache or
            // writecache (not translated).
            gettext(
                "LVM2 logical volumes with a cache ({type}) are not supported: their newest data may lie only in the cache",
            )
        }
        "vdo" | "vdo-pool" => {
            // Translators: {type} is an LVM2 segment type such as vdo (not
            // translated); VDO is a product name.
            gettext(
                "LVM2 VDO volumes ({type}) are not supported: VDO stores their data deduplicated and compressed",
            )
        }
        "integrity" => {
            // Translators: {type} is the LVM2 segment type integrity (not
            // translated).
            gettext("LVM2 logical volumes with integrity checksums ({type}) are not supported")
        }
        _ => return unsupported_type("LVM2", kind),
    };
    Refusal::features(
        message.fill(&[("type", &kind)]),
        vec![Item::new("segment type", kind)],
    )
}

/// The refusal of a segment that cannot be read for another reason.
fn damaged_refusal(message: String, kind: &str) -> Refusal {
    Refusal {
        category: Category::Damaged,
        message,
        items: vec![Item::new("segment type", kind)],
        facts: Vec::new(),
    }
}

/// The refusal of a logical volume with a segment that the metadata
/// describes in a way that cannot be read (of type `kind`, when it names
/// one): only that volume, and the volumes made of it, are unavailable.
pub fn damaged_segment(kind: Option<&str>) -> Refusal {
    match kind {
        Some(kind) => damaged_refusal(
            // Translators: {type} is an LVM2 segment type such as raid0 or
            // snapshot (not translated).
            gettext("the LVM2 metadata of this logical volume is damaged: its {type} segment cannot be read")
                .fill(&[("type", &kind)]),
            kind,
        ),
        None => super::super::diagnosis::classify(&damaged()),
    }
}

/// Looks up the logical volume called `name` among `names`.
fn volume(names: &[&str], name: &str) -> Result<usize, DiskError> {
    names
        .iter()
        .position(|known| *known == name)
        .ok_or_else(damaged)
}

/// The string setting `key` as a volume index.
fn named(segment: &Section, key: &str, names: &[&str]) -> Result<usize, DiskError> {
    volume(names, segment.str(key).ok_or_else(damaged)?)
}

/// A size in sectors that must be a non-zero power of two.
fn sectors_pow2(segment: &Section, key: &str) -> Result<u64, DiskError> {
    count(segment, key)?
        .checked_mul(SECTOR)
        .filter(|bytes| bytes.is_power_of_two())
        .ok_or_else(damaged)
}

/// The level of a RAID segment type, or `None` when it is not one.
fn raid_level(kind: &str) -> Option<RaidLevel> {
    use ParityLayout as L;
    let parity = |layout, parity| Some(RaidLevel::Parity { layout, parity });
    match kind {
        "raid0" | "raid0_meta" => Some(RaidLevel::Raid0),
        "raid1" => Some(RaidLevel::Raid1),
        "raid10" | "raid10_near" => Some(RaidLevel::Raid10 { copies: 2 }),
        "raid4" => parity(L::Parity0, 1),
        "raid5_n" => parity(L::ParityN, 1),
        "raid5" | "raid5_ls" => parity(L::LeftSymmetric, 1),
        "raid5_rs" => parity(L::RightSymmetric, 1),
        "raid5_la" => parity(L::LeftAsymmetric, 1),
        "raid5_ra" => parity(L::RightAsymmetric, 1),
        "raid6" | "raid6_zr" => parity(L::RotatingZeroRestart, 2),
        "raid6_nr" => parity(L::RotatingNRestart, 2),
        "raid6_nc" => parity(L::RotatingNContinue, 2),
        "raid6_n_6" => parity(L::ParityN, 2),
        "raid6_ls_6" => parity(L::LeftSymmetric6, 2),
        "raid6_rs_6" => parity(L::RightSymmetric6, 2),
        "raid6_la_6" => parity(L::LeftAsymmetric6, 2),
        "raid6_ra_6" => parity(L::RightAsymmetric6, 2),
        _ => None,
    }
}

/// The segment `segment` of type `kind` (not `striped`), whose volumes are
/// named among `names` (`statuses[i]`: the status flags of volume `i`), or
/// why it is refused.
pub fn parse(
    kind: &str,
    segment: &Section,
    extent_count: u64,
    names: &[&str],
    statuses: &[Vec<&str>],
) -> Result<Result<SegmentKind, Refusal>, DiskError> {
    if let Some(level) = raid_level(kind) {
        return raid(kind, level, segment, extent_count, names, statuses);
    }
    Ok(Ok(match kind {
        "mirror" => {
            let list = segment
                .value("mirrors")
                .and_then(Value::as_array)
                .ok_or_else(damaged)?;
            let count_legs = count(segment, "mirror_count")?;
            if list.len() % 2 != 0
                || list.len() / 2 > MAX_LEGS
                || list.len() as u64 != count_legs.saturating_mul(2)
                || count_legs == 0
            {
                return Err(damaged());
            }
            let mut legs = Vec::with_capacity(list.len() / 2);
            for [name, first] in list.as_chunks::<2>().0 {
                let name = name.as_str().ok_or_else(damaged)?;
                let first = first
                    .as_int()
                    .and_then(|value| u64::try_from(value).ok())
                    .ok_or_else(damaged)?;
                legs.push((volume(names, name)?, first));
            }
            let log = match segment.str("mirror_log") {
                Some(name) => Some(volume(names, name)?),
                None => None,
            };
            let region_bytes = match segment.value("region_size") {
                Some(_) => sectors_pow2(segment, "region_size")?,
                None => 512 * 1024,
            };
            SegmentKind::Mirror {
                legs,
                log,
                region_bytes,
            }
        }
        "thin-pool" => SegmentKind::ThinPool {
            metadata: named(segment, "metadata", names)?,
            data: named(segment, "pool", names)?,
            block_bytes: count(segment, "chunk_size")?
                .checked_mul(SECTOR)
                .filter(|bytes| *bytes > 0 && bytes.is_multiple_of(64 * 1024))
                .ok_or_else(damaged)?,
        },
        "thin" => SegmentKind::Thin {
            pool: named(segment, "thin_pool", names)?,
            device_id: count(segment, "device_id")?,
            external_origin: match segment.str("external_origin") {
                Some(name) => Some(volume(names, name)?),
                None => None,
            },
        },
        "snapshot" => SegmentKind::Snapshot {
            origin: named(segment, "origin", names)?,
            cow: named(segment, "cow_store", names)?,
            chunk_bytes: sectors_pow2(segment, "chunk_size")?,
        },
        "zero" => SegmentKind::Zero,
        "error" => SegmentKind::Error,
        other => return Ok(Err(refusal(other))),
    }))
}

/// A RAID segment.
fn raid(
    kind: &str,
    mut level: RaidLevel,
    segment: &Section,
    extent_count: u64,
    names: &[&str],
    statuses: &[Vec<&str>],
) -> Result<Result<SegmentKind, Refusal>, DiskError> {
    // lvm2 writes `device_count` for most levels and `stripe_count` for
    // raid0 and raid0_meta; it refuses metadata with both or neither.
    let devices = match (segment.value("device_count"), segment.value("stripe_count")) {
        (Some(_), None) => count(segment, "device_count")?,
        (None, Some(_)) => count(segment, "stripe_count")?,
        _ => return Err(damaged()),
    };
    let devices = usize::try_from(devices).map_err(|_| damaged())?;
    if devices == 0 || devices > MAX_LEGS {
        return Err(damaged());
    }
    // Plain raid0 lists its images alone in `raid0_lvs`; every other level
    // (raid0_meta included) lists metadata and image pairs in `raids`.
    let images_only = kind == "raid0" && segment.value("raid0_lvs").is_some();
    let list = segment
        .value(if images_only { "raid0_lvs" } else { "raids" })
        .and_then(Value::as_array)
        .ok_or_else(damaged)?;
    let pairs = if list.len() == devices * 2 && !images_only {
        true
    } else if list.len() == devices && kind == "raid0" {
        false
    } else {
        return Err(damaged());
    };
    let mut legs = Vec::with_capacity(devices);
    let index_of = |value: &Value| volume(names, value.as_str().ok_or_else(damaged)?);
    if pairs {
        for [meta, image] in list.as_chunks::<2>().0 {
            legs.push((Some(index_of(meta)?), index_of(image)?));
        }
    } else {
        for image in list {
            legs.push((None, index_of(image)?));
        }
    }
    let legs: Vec<RaidLeg> = legs
        .into_iter()
        .map(|(meta, image)| RaidLeg {
            meta,
            image,
            rebuild: [Some(image), meta].into_iter().flatten().any(|index| {
                statuses
                    .get(index)
                    .is_some_and(|status| status.contains(&"REBUILD"))
            }),
        })
        .collect();
    // The data devices and the extents of each leg.
    let (minimum, data) = match &mut level {
        RaidLevel::Raid0 => (1, devices as u64),
        RaidLevel::Raid1 => (2, 1),
        RaidLevel::Raid10 { copies } => {
            if let Some(value) = segment.value("data_copies") {
                *copies = value
                    .as_int()
                    .and_then(|value| u64::try_from(value).ok())
                    .ok_or_else(damaged)?;
            }
            if *copies < 2 || *copies > devices as u64 {
                return Err(damaged());
            }
            (2, 0)
        }
        RaidLevel::Parity { parity, .. } => {
            (*parity + 2, (devices - (*parity).min(devices)) as u64)
        }
    };
    if devices < minimum {
        return Ok(Err(damaged_refusal(
            gettext("this RAID logical volume has fewer legs than its level needs"),
            kind,
        )));
    }
    let leg_extents = match level {
        RaidLevel::Raid10 { copies } => extent_count
            .checked_mul(copies)
            .filter(|total| total.is_multiple_of(devices as u64))
            .map(|total| total / devices as u64),
        _ => extent_count
            .is_multiple_of(data)
            .then(|| extent_count / data),
    };
    if leg_extents.is_none_or(|extents| extents == 0) {
        return Err(damaged());
    }
    let stripe_bytes = if level == RaidLevel::Raid1 {
        0
    } else {
        sectors_pow2(segment, "stripe_size")?
    };
    Ok(Ok(SegmentKind::Raid {
        level,
        legs,
        stripe_bytes,
    }))
}
