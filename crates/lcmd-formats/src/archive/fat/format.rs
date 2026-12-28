//! Formatting of empty floppy disk images: a FAT12 volume with the standard DOS
//! geometry of the five common diskette sizes, as `mkfs.fat` and Windows
//! FORMAT lay them out. The volume is not bootable.

use crate::i18n::{Fill, gettext};

/// The longest volume label, in characters (all ASCII).
pub const MAX_LABEL_CHARS: usize = 11;

const SECTOR: usize = 512;
/// Characters a label cannot contain (as for `mkfs.fat` and Windows FORMAT).
const FORBIDDEN_IN_LABEL: &str = "\"*+,./:;<=>?[\\]|";

/// Where the message of the boot code starts, and the code that prints it and
/// halts (it is loaded at 0x7C00).
const CODE_AT: usize = 0x3E;
const MESSAGE_AT: usize = 0x57;
const BOOT_CODE: [u8; MESSAGE_AT - CODE_AT] = [
    0x31, 0xC0, // xor ax, ax
    0x8E, 0xD8, // mov ds, ax
    0xBE, 0x57, 0x7C, // mov si, 0x7C00 + MESSAGE_AT
    0xFC, // cld
    0xAC, // next: lodsb
    0x84, 0xC0, // test al, al
    0x74, 0x09, // jz halt
    0xB4, 0x0E, // mov ah, 0x0E
    0xBB, 0x07, 0x00, // mov bx, 0x0007
    0xCD, 0x10, // int 0x10
    0xEB, 0xF2, // jmp next
    0xF4, // halt: hlt
    0xEB, 0xFD, // jmp halt
];
const MESSAGE: &[u8] = b"This disk is not bootable.\r\n\0";

/// The size of a floppy disk image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloppySize {
    Kb360,
    Kb720,
    Kb1200,
    Kb1440,
    Kb2880,
}

/// The BIOS parameter block values that differ between the sizes.
struct Geometry {
    sectors: u16,
    per_cluster: u8,
    root_entries: u16,
    media: u8,
    fat_sectors: u16,
    per_track: u16,
}

impl FloppySize {
    /// All sizes, smallest first.
    pub const ALL: [Self; 5] = [
        Self::Kb360,
        Self::Kb720,
        Self::Kb1200,
        Self::Kb1440,
        Self::Kb2880,
    ];

    fn geometry(self) -> Geometry {
        let (sectors, per_cluster, root_entries, media, fat_sectors, per_track) = match self {
            Self::Kb360 => (720, 2, 112, 0xFD, 2, 9),
            Self::Kb720 => (1440, 2, 112, 0xF9, 3, 9),
            Self::Kb1200 => (2400, 1, 224, 0xF9, 7, 15),
            Self::Kb1440 => (2880, 1, 224, 0xF0, 9, 18),
            Self::Kb2880 => (5760, 2, 240, 0xF0, 9, 36),
        };
        Geometry {
            sectors,
            per_cluster,
            root_entries,
            media,
            fat_sectors,
            per_track,
        }
    }

    /// The size of the image in bytes.
    #[must_use]
    pub fn bytes(self) -> usize {
        usize::from(self.geometry().sectors) * SECTOR
    }
}

/// Why a text cannot be a volume label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelError {
    TooLong,
    LeadingSpace,
    Character(char),
    NotAscii,
}

impl std::fmt::Display for LabelError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::TooLong => gettext("A label can have at most 11 characters"),
            Self::LeadingSpace => gettext("A label cannot start with a space"),
            // Translators: {character} is one punctuation character.
            Self::Character(character) => {
                gettext("A label cannot contain “{character}”").fill(&[("character", character)])
            }
            Self::NotAscii => gettext(
                "A label can contain only the letters A to Z, digits, spaces and punctuation",
            ),
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for LabelError {}

/// The label as it is stored (upper case, without trailing spaces; empty for no
/// label).
///
/// # Errors
///
/// Why `label` cannot be a FAT volume label. Only ASCII is accepted.
pub fn volume_label(label: &str) -> Result<String, LabelError> {
    let label = label.trim_end_matches(' ');
    if label.starts_with(' ') {
        return Err(LabelError::LeadingSpace);
    }
    for character in label.chars() {
        if !(' '..='~').contains(&character) {
            return Err(LabelError::NotAscii);
        }
        if FORBIDDEN_IN_LABEL.contains(character) {
            return Err(LabelError::Character(character));
        }
    }
    if label.len() > MAX_LABEL_CHARS {
        return Err(LabelError::TooLong);
    }
    Ok(label.to_ascii_uppercase())
}

/// The bytes of an empty floppy image of `size` with the given volume label
/// (empty for none) and volume serial number.
///
/// # Errors
///
/// As [`volume_label`].
pub fn format_floppy(size: FloppySize, label: &str, serial: u32) -> Result<Vec<u8>, LabelError> {
    let label = volume_label(label)?;
    let geometry = size.geometry();
    let mut image = vec![0; size.bytes()];
    let stored = |text: &str| {
        let mut field = [b' '; MAX_LABEL_CHARS];
        field[..text.len()].copy_from_slice(text.as_bytes());
        field
    };

    let boot = &mut image[..SECTOR];
    boot[..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    boot[3..11].copy_from_slice(b"lcmd    ");
    boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    boot[13] = geometry.per_cluster;
    boot[14..16].copy_from_slice(&1u16.to_le_bytes()); // reserved sectors
    boot[16] = 2; // FATs
    boot[17..19].copy_from_slice(&geometry.root_entries.to_le_bytes());
    boot[19..21].copy_from_slice(&geometry.sectors.to_le_bytes());
    boot[21] = geometry.media;
    boot[22..24].copy_from_slice(&geometry.fat_sectors.to_le_bytes());
    boot[24..26].copy_from_slice(&geometry.per_track.to_le_bytes());
    boot[26..28].copy_from_slice(&2u16.to_le_bytes()); // heads
    boot[38] = 0x29; // extended boot signature
    boot[39..43].copy_from_slice(&serial.to_le_bytes());
    boot[43..54].copy_from_slice(&stored(if label.is_empty() { "NO NAME" } else { &label }));
    boot[54..62].copy_from_slice(b"FAT12   ");
    boot[CODE_AT..MESSAGE_AT].copy_from_slice(&BOOT_CODE);
    boot[MESSAGE_AT..MESSAGE_AT + MESSAGE.len()].copy_from_slice(MESSAGE);
    boot[510..512].copy_from_slice(&[0x55, 0xAA]);

    let fat_bytes = usize::from(geometry.fat_sectors) * SECTOR;
    for fat in 0..2 {
        let start = SECTOR + fat * fat_bytes;
        image[start..start + 3].copy_from_slice(&[geometry.media, 0xFF, 0xFF]);
    }
    if !label.is_empty() {
        let root = SECTOR + 2 * fat_bytes;
        image[root..root + MAX_LABEL_CHARS].copy_from_slice(&stored(&label));
        image[root + MAX_LABEL_CHARS] = super::ATTR_VOLUME;
    }
    Ok(image)
}

#[cfg(test)]
#[path = "format_tests.rs"]
mod tests;
