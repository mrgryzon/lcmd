//! A short description of an ISO 9660 image for previews: what the volume
//! descriptors say about it and the first entries of its root folder. Reads the
//! volume descriptors and the root directory only, never the whole tree.
use std::io::{Read, Seek};

use crate::vfs::CancelToken;

use super::{
    DESCRIPTOR_START, Image, IsoEntry, IsoError, Limits, MAX_DESCRIPTORS, NameSource, SECTOR,
    SECTOR_BYTES, STANDARD_ID, TYPE_PRIMARY, TYPE_SUPPLEMENTARY, TYPE_TERMINATOR, clean_label,
    is_joliet, read_volume, scan, u16_le, u32_le,
};

/// The most directory records looked at for the root folder.
const MAX_ROOT_RECORDS: usize = 20_000;

/// A date and time of a volume descriptor, as written (with its UTC offset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsoTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Minutes east of UTC.
    pub offset: i16,
}

/// One entry of the root folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// What an ISO 9660 image says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsoSummary {
    /// The volume label (Joliet's when there is one).
    pub label: Option<String>,
    pub system_id: Option<String>,
    pub volume_set_id: Option<String>,
    pub publisher: Option<String>,
    pub preparer: Option<String>,
    pub application: Option<String>,
    pub created: Option<IsoTime>,
    pub modified: Option<IsoTime>,
    /// The size of the file system (volume space size times block size).
    pub volume_bytes: u64,
    pub names: NameSource,
    pub joliet: bool,
    /// An El Torito boot record is present.
    pub bootable: bool,
    /// The first entries of the root folder (at most the number asked for).
    pub root: Vec<RootEntry>,
    /// How many entries the root folder has (at least this many when the
    /// listing hit a limit).
    pub root_total: usize,
}

fn ascii_field(bytes: &[u8]) -> Option<String> {
    clean_label(&bytes.iter().map(|&b| char::from(b)).collect::<String>())
}

fn time_field(bytes: &[u8]) -> Option<IsoTime> {
    if bytes.len() < 17 || !bytes[..16].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = |from: usize, to: usize| {
        bytes[from..to]
            .iter()
            .fold(0_u16, |value, digit| value * 10 + u16::from(digit - b'0'))
    };
    let small = |from: usize, to: usize| u8::try_from(number(from, to)).ok();
    let year = number(0, 4);
    let month = small(4, 6)?;
    let day = small(6, 8)?;
    if year == 0 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(IsoTime {
        year,
        month,
        day,
        hour: small(8, 10)?.min(23),
        minute: small(10, 12)?.min(59),
        second: small(12, 14)?.min(59),
        offset: i16::from(i8::from_le_bytes([bytes[16]])) * 15,
    })
}

/// Why the root listing stopped.
enum Stop {
    Iso(IsoError),
    /// The first entry below the root: the root is complete.
    Done,
}

impl From<IsoError> for Stop {
    fn from(error: IsoError) -> Self {
        Self::Iso(error)
    }
}

/// Describes the ISO 9660 image in `reader` (`size` bytes): its volume
/// descriptors and up to `max_root` entries of its root folder. Fails when
/// the volume descriptors cannot be read; a damaged root folder only leaves
/// the listing short.
pub fn summarize<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
    cancel: &CancelToken,
    max_root: usize,
) -> Result<IsoSummary, IsoError> {
    let mut image = Image {
        reader: &mut *reader,
        size,
        cancel,
        directory_budget: size,
        continuation_budget: size,
        path_budget: 64 * 1024 * 1024,
        records: 0,
        max_records: MAX_ROOT_RECORDS,
    };
    let (_, volume) = read_volume(&mut image)?;
    let mut primary = None;
    let mut joliet = false;
    let mut bootable = false;
    let mut descriptor = vec![0; SECTOR_BYTES];
    for index in 0..MAX_DESCRIPTORS as u64 {
        image.check_cancelled()?;
        let offset = (DESCRIPTOR_START + index) * SECTOR;
        if !image.contains(offset, SECTOR) {
            break;
        }
        image.read_at(offset, &mut descriptor)?;
        if &descriptor[1..6] != STANDARD_ID {
            if !matches!(&descriptor[1..6], b"BEA01" | b"NSR02" | b"NSR03" | b"TEA01") {
                break;
            }
            continue;
        }
        match descriptor[0] {
            0 if descriptor[7..30] == *b"EL TORITO SPECIFICATION" => bootable = true,
            TYPE_PRIMARY if primary.is_none() => primary = Some(descriptor.clone()),
            TYPE_SUPPLEMENTARY if is_joliet(&descriptor) => joliet = true,
            TYPE_TERMINATOR => break,
            _ => {}
        }
    }
    let primary = primary.ok_or(IsoError::Invalid(crate::n_!("not an ISO 9660 disc image")))?;
    let text = |from: usize, to: usize| ascii_field(&primary[from..to]);
    let blocks = u64::from(u32_le(&primary, 80));
    let block = u64::from(u16_le(&primary, 128));
    let mut summary = IsoSummary {
        label: volume.label,
        system_id: text(8, 40),
        volume_set_id: text(190, 318),
        publisher: text(318, 446),
        preparer: text(446, 574),
        application: text(574, 702),
        created: time_field(&primary[813..830]),
        modified: time_field(&primary[830..847]),
        volume_bytes: blocks.saturating_mul(block),
        names: volume.names,
        joliet,
        bootable,
        root: Vec::new(),
        root_total: 0,
    };
    // The root folder is read whole before the first entry below it shows up.
    let mut root = Vec::new();
    let limits = Limits {
        max_records: MAX_ROOT_RECORDS,
        ..Limits::default()
    };
    let result = scan(reader, size, limits, cancel, &mut |entry: IsoEntry| {
        if entry.path.contains('/') {
            return Err(Stop::Done);
        }
        root.push(RootEntry {
            is_dir: matches!(entry.kind, super::IsoEntryKind::Dir),
            name: entry.path,
            size: entry.size,
        });
        Ok(())
    });
    if let Err(Stop::Iso(IsoError::Cancelled)) = result {
        return Err(IsoError::Cancelled);
    }
    root.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    summary.root_total = root.len();
    root.truncate(max_root);
    summary.root = root;
    Ok(summary)
}
