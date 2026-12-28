//! Names and times as Total Commander plugins write them.

use std::borrow::Cow;

/// A name from a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Text {
    Unicode(String),
    /// In a character set nobody told.
    Bytes(Vec<u8>),
}

impl Text {
    /// With a replacement for what is not Unicode.
    pub fn to_lossy(&self) -> Cow<'_, str> {
        match self {
            Self::Unicode(text) => Cow::Borrowed(text),
            Self::Bytes(bytes) => String::from_utf8_lossy(bytes),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Unicode(text) => text.len(),
            Self::Bytes(bytes) => bytes.len(),
        }
    }
}

/// FNV-1a: short, and the same with every version of this program.
pub fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// The characters before the first NUL, or all: a plugin may have filled the whole
/// buffer.
pub fn until_nul<C: Copy + Default + PartialEq>(buffer: &[C]) -> &[C] {
    let end = buffer.iter().position(|c| *c == C::default());
    &buffer[..end.unwrap_or(buffer.len())]
}

/// The date and time packed into 32 bits as DOS does (years since 1980, months and
/// days from 1, two-second steps): `[year, month, day]` and `[hour, minute, second]`,
/// not checked.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn dos_time(packed: u32) -> ([i32; 3], [i32; 3]) {
    // At most 7 bits: the cast loses nothing.
    let field = |shift: u32, bits: u32| (packed >> shift & ((1 << bits) - 1)).cast_signed();
    (
        [1980 + field(25, 7), field(21, 4), field(16, 5)],
        [field(11, 5), field(5, 6), 2 * field(0, 5)],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_without_nul_is_used_whole() {
        assert_eq!(until_nul(b"ab\0c\0"), b"ab");
        assert_eq!(until_nul(b"abc"), b"abc");
        assert_eq!(until_nul::<u16>(&[]).len(), 0);
        assert_eq!(until_nul(&[0u16, 5]).len(), 0);
    }

    #[test]
    fn dos_times_are_taken_apart() {
        let packed = (2026 - 1980) << 25 | 12 << 21 | 24 << 16 | 18 << 11 | 30 << 5 | 0xe;
        assert_eq!(dos_time(packed), ([2026, 12, 24], [18, 30, 28]));
        assert_eq!(dos_time(u32::MAX), ([2107, 15, 31], [31, 63, 62]));
        assert_eq!(dos_time(0), ([1980, 0, 0], [0, 0, 0]));
    }
}
