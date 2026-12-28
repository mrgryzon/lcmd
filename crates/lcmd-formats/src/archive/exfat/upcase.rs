//! The up-case table of an exFAT volume: how names are matched without regard
//! to case (by the writer's collision checks and name hashes, and by
//! [`crate::archive::names::NameMatch`] when lcmd looks a name up).
//!
//! The table is stored compressed or not: a unit equal to its own index maps
//! to itself, `0xFFFF` followed by a count stands for that many units mapped
//! to themselves, anything else is the upper-case unit of the next index. A
//! table must map every unit (the Linux driver requires its expansion to reach
//! `0xFFFF`) and match the checksum of its directory entry; a table that does
//! neither is replaced by the standard table ([`Upcase::standard`]), as the
//! Linux driver does.
use std::sync::{Arc, LazyLock};

/// The up-case table Windows and `mkfs.exfat` write (the specification's
/// recommended table, compressed: 2918 units).
pub const STANDARD_TABLE: &[u8] = include_bytes!("upcase.bin");
/// The checksum of [`STANDARD_TABLE`].
pub const STANDARD_TABLE_CHECKSUM: u32 = 0xE619_D30D;
/// The largest up-case table: every unit spelt out.
pub const MAX_TABLE_BYTES: u64 = 2 * 65_536;

/// The up-case table of a volume, expanded: the upper-case unit of every
/// UTF-16 unit.
#[derive(Clone, PartialEq, Eq)]
pub struct Upcase {
    table: Arc<[u16]>,
}

impl std::fmt::Debug for Upcase {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Upcase")
    }
}

static STANDARD: LazyLock<Upcase> = LazyLock::new(|| {
    // The table is complete: the fallback only guards against a broken build.
    let (table, _) = expand(STANDARD_TABLE);
    Upcase {
        table: table.into(),
    }
});

/// The expansion of the stored table `bytes` and whether it maps every unit
/// (as the Linux driver checks: its index reaches `0xFFFF`). Units the table
/// does not reach map to themselves.
fn expand(bytes: &[u8]) -> (Vec<u16>, bool) {
    let mut table: Vec<u16> = (0..=u16::MAX).collect();
    let mut index = 0_usize;
    let mut skip = false;
    for raw in bytes.as_chunks::<2>().0 {
        if index >= table.len() {
            break;
        }
        let unit = u16::from_le_bytes(*raw);
        if skip {
            index = index.saturating_add(usize::from(unit));
            skip = false;
        } else if usize::from(unit) == index {
            index += 1;
        } else if unit == 0xFFFF {
            skip = true;
        } else {
            table[index] = unit;
            index += 1;
        }
    }
    (table, index >= 0xFFFF)
}

/// The checksum of a stored up-case table (its directory entry's
/// `TableChecksum`).
pub fn table_checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0_u32, |checksum, byte| {
        checksum.rotate_right(1).wrapping_add(u32::from(*byte))
    })
}

impl Upcase {
    /// The table stored as `bytes`, as far as it reaches: units it does not
    /// reach map to themselves (for tests and for checking tables; volumes
    /// use [`Upcase::of_volume`]).
    pub fn parse(bytes: &[u8]) -> Self {
        Self {
            table: expand(bytes).0.into(),
        }
    }

    /// The table of a volume: `bytes` when they hold a whole table whose
    /// checksum is `checksum`, else (missing, damaged or incomplete) the
    /// standard table, as the Linux driver falls back to it. Whether `bytes`
    /// were used is the second value.
    pub fn of_volume(bytes: Option<&[u8]>, checksum: u32) -> (Self, bool) {
        if let Some(bytes) = bytes
            && table_checksum(bytes) == checksum
        {
            let (table, complete) = expand(bytes);
            if complete {
                return (
                    Self {
                        table: table.into(),
                    },
                    true,
                );
            }
        }
        (Self::standard(), false)
    }

    /// The standard table ([`STANDARD_TABLE`]).
    pub fn standard() -> Self {
        STANDARD.clone()
    }

    /// The up-case table of ASCII letters only (for tests).
    pub fn ascii() -> Self {
        let table: Vec<u16> = (0..=u16::MAX)
            .map(|unit| {
                if (0x61..=0x7A).contains(&unit) {
                    unit - 0x20
                } else {
                    unit
                }
            })
            .collect();
        Self {
            table: table.into(),
        }
    }

    pub fn upper(&self, unit: u16) -> u16 {
        self.table.get(usize::from(unit)).copied().unwrap_or(unit)
    }

    /// `units` in upper case.
    pub fn upper_all(&self, units: &[u16]) -> Vec<u16> {
        units.iter().map(|&unit| self.upper(unit)).collect()
    }

    /// Whether `left` and `right` name the same entry on the volume: equal
    /// once each UTF-16 unit is upper-cased with the table. The one name
    /// comparison of exFAT, for the writer and for looking names up.
    pub fn same_name(&self, left: &str, right: &str) -> bool {
        let mut left = left.encode_utf16();
        let mut right = right.encode_utf16();
        loop {
            match (left.next(), right.next()) {
                (None, None) => return true,
                (Some(a), Some(b)) if a == b || self.upper(a) == self.upper(b) => {}
                _ => return false,
            }
        }
    }

    /// The name hash of a Stream Extension entry.
    pub fn name_hash(&self, units: &[u16]) -> u16 {
        let mut hash = 0_u16;
        for &unit in units {
            for byte in self.upper(unit).to_le_bytes() {
                hash = hash.rotate_right(1).wrapping_add(u16::from(byte));
            }
        }
        hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standard_table_is_whole_and_checksummed() {
        assert_eq!(STANDARD_TABLE.len(), 5836);
        assert_eq!(table_checksum(STANDARD_TABLE), STANDARD_TABLE_CHECKSUM);
        assert!(expand(STANDARD_TABLE).1);
        let (table, used) = Upcase::of_volume(Some(STANDARD_TABLE), STANDARD_TABLE_CHECKSUM);
        assert!(used);
        assert_eq!(table, Upcase::standard());
        // ASCII, Latin-1, Greek, Cyrillic; ÿ and ß as Windows maps them.
        for (lower, upper) in [
            ('a', 'A'),
            ('z', 'Z'),
            ('é', 'É'),
            ('ω', 'Ω'),
            ('ж', 'Ж'),
            ('ÿ', 'Ÿ'),
            ('ß', 'ß'),
            ('1', '1'),
        ] {
            let lower = u16::try_from(u32::from(lower)).unwrap();
            let upper = u16::try_from(u32::from(upper)).unwrap();
            assert_eq!(table.upper(lower), upper, "{lower:#x}");
        }
        assert!(table.same_name("Große Datei.txt", "GROßE DATEI.TXT"));
        assert!(!table.same_name("a.txt", "a.txt "));
    }

    #[test]
    fn full_tables_are_used_as_they_are() {
        // Every unit spelt out, with one unusual mapping.
        let mut units: Vec<u16> = (0..=u16::MAX)
            .map(|unit| Upcase::standard().upper(unit))
            .collect();
        units[usize::from(b'q')] = u16::from(b'X');
        let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
        let (table, used) = Upcase::of_volume(Some(&bytes), table_checksum(&bytes));
        assert!(used);
        assert_eq!(table.upper(u16::from(b'q')), u16::from(b'X'));
        assert_eq!(table.upper(0xE9), 0xC9);
    }

    #[test]
    fn short_damaged_and_missing_tables_fall_back_to_the_standard_one() {
        // 128 units (ASCII only), as lcmd's test builder used to write: the
        // Linux driver refuses it ("failed to load upcase table").
        let short: Vec<u8> = (0..128_u16)
            .map(|unit| {
                if (0x61..=0x7A).contains(&unit) {
                    unit - 0x20
                } else {
                    unit
                }
            })
            .flat_map(u16::to_le_bytes)
            .collect();
        let standard = Upcase::standard();
        assert_eq!(
            Upcase::of_volume(Some(&short), table_checksum(&short)),
            (standard.clone(), false)
        );
        // The standard table with a wrong checksum.
        assert_eq!(
            Upcase::of_volume(Some(STANDARD_TABLE), STANDARD_TABLE_CHECKSUM ^ 1),
            (standard.clone(), false)
        );
        assert_eq!(Upcase::of_volume(None, 0), (standard.clone(), false));
        assert!(standard.same_name("é.TXT", "É.txt"));
    }

    #[test]
    fn garbage_never_panics() {
        for bytes in [
            vec![0xFF; 1001],
            vec![0x12; 4000],
            vec![0xFF, 0xFF, 0xFF, 0xFF],
            vec![0xFF, 0xFF],
            vec![0x01],
        ] {
            let _ = Upcase::parse(&bytes);
            let _ = Upcase::of_volume(Some(&bytes), table_checksum(&bytes));
        }
    }

    proptest::proptest! {
        #[test]
        fn any_table_expands_without_panicking(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..512)) {
            let (table, _) = Upcase::of_volume(Some(&bytes), table_checksum(&bytes));
            let _ = table.same_name("abc", "ABC");
        }
    }
}
