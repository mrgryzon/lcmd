//! The DOS ("OEM") code pages of old ZIP archives, and the Windows ("ANSI")
//! ones of old text files (file comments).
//!
//! ZIP archives made by DOS and older Windows tools store member names in the
//! OEM code page of the system that made them, and nothing in the archive
//! says which one (the ZIP specification assumes 437). [`CodePage::decode`]
//! turns such a name into text with one of the code pages people met in
//! practice; [`CodePage::for_language`] picks the usual one for an interface
//! language.
//!
//! Every table keeps bytes 0x00–0x7F as ASCII, and maps no byte 0x80–0xFF to
//! ASCII (so never to `/`, `\`, `:`, `.` or NUL): decoding never changes the
//! structure of a path, only the characters inside its components. Bytes a
//! code page leaves undefined make the name undecodable (`None`); the caller
//! keeps the stored bytes then.
//!
//! The Windows pages (1250–1252) are kept apart from the DOS ones
//! ([`CodePage::ALL`] lists only those): they map some bytes to look-alikes of
//! path characters, which no archive name may get. They serve text (the
//! comments of `descript.ion`), where [`CodePage::decode_lossy`] never fails.
//!
//! The tables (`tables.rs`) were generated once from Python's codecs and are
//! checked against glibc iconv (`iconv_reference.txt`) by the tests.
use std::fmt;

mod tables;

/// A DOS code page member names can be decoded with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodePage {
    /// DOS Latin US: the ZIP specification's default.
    Cp437,
    /// DOS Greek.
    Cp737,
    /// DOS Baltic.
    Cp775,
    /// DOS Western European (Latin-1).
    Cp850,
    /// DOS Central European (Latin-2).
    Cp852,
    /// DOS Cyrillic (IBM).
    Cp855,
    /// DOS Turkish.
    Cp857,
    /// DOS Portuguese.
    Cp860,
    /// DOS Icelandic.
    Cp861,
    /// DOS Hebrew.
    Cp862,
    /// DOS Canadian French.
    Cp863,
    /// DOS Nordic.
    Cp865,
    /// DOS Cyrillic (Russian).
    Cp866,
    /// DOS Greek 2.
    Cp869,
    /// Windows Central European (the usual "ANSI" page of Polish, Czech, …).
    Cp1250,
    /// Windows Cyrillic.
    Cp1251,
    /// Windows Western European.
    Cp1252,
}

impl CodePage {
    /// The Windows ("ANSI") code pages.
    pub const ANSI: [Self; 3] = [Self::Cp1250, Self::Cp1251, Self::Cp1252];

    /// Every DOS code page, in the order of their numbers.
    pub const ALL: [Self; 14] = [
        Self::Cp437,
        Self::Cp737,
        Self::Cp775,
        Self::Cp850,
        Self::Cp852,
        Self::Cp855,
        Self::Cp857,
        Self::Cp860,
        Self::Cp861,
        Self::Cp862,
        Self::Cp863,
        Self::Cp865,
        Self::Cp866,
        Self::Cp869,
    ];

    /// The code page's number (437, 852, …), as 7-Zip's `-mcp=` takes it.
    #[must_use]
    pub const fn number(self) -> u16 {
        match self {
            Self::Cp437 => 437,
            Self::Cp737 => 737,
            Self::Cp775 => 775,
            Self::Cp850 => 850,
            Self::Cp852 => 852,
            Self::Cp855 => 855,
            Self::Cp857 => 857,
            Self::Cp860 => 860,
            Self::Cp861 => 861,
            Self::Cp862 => 862,
            Self::Cp863 => 863,
            Self::Cp865 => 865,
            Self::Cp866 => 866,
            Self::Cp869 => 869,
            Self::Cp1250 => 1250,
            Self::Cp1251 => 1251,
            Self::Cp1252 => 1252,
        }
    }

    /// The code points of bytes 0x80–0xFF; 0 for an undefined byte.
    const fn upper_half(self) -> &'static [u16; 128] {
        match self {
            Self::Cp437 => &tables::CP437,
            Self::Cp737 => &tables::CP737,
            Self::Cp775 => &tables::CP775,
            Self::Cp850 => &tables::CP850,
            Self::Cp852 => &tables::CP852,
            Self::Cp855 => &tables::CP855,
            Self::Cp857 => &tables::CP857,
            Self::Cp860 => &tables::CP860,
            Self::Cp861 => &tables::CP861,
            Self::Cp862 => &tables::CP862,
            Self::Cp863 => &tables::CP863,
            Self::Cp865 => &tables::CP865,
            Self::Cp866 => &tables::CP866,
            Self::Cp869 => &tables::CP869,
            Self::Cp1250 => &tables::CP1250,
            Self::Cp1251 => &tables::CP1251,
            Self::Cp1252 => &tables::CP1252,
        }
    }

    /// The character of `byte`; `None` for a byte the code page leaves
    /// undefined.
    #[must_use]
    pub fn char(self, byte: u8) -> Option<char> {
        if byte.is_ascii() {
            return Some(char::from(byte));
        }
        let code = self.upper_half()[usize::from(byte - 0x80)];
        if code == 0 {
            return None;
        }
        char::from_u32(u32::from(code))
    }

    /// `bytes` as text in this code page; `None` when one of them is
    /// undefined in it. ASCII stays as it is.
    #[must_use]
    pub fn decode(self, bytes: &[u8]) -> Option<String> {
        let mut text = String::with_capacity(bytes.len().saturating_mul(2));
        for &byte in bytes {
            text.push(self.char(byte)?);
        }
        Some(text)
    }

    /// `bytes` as text; a byte this code page leaves undefined becomes
    /// U+FFFD, so this never fails.
    #[must_use]
    pub fn decode_lossy(self, bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|&byte| self.char(byte).unwrap_or('\u{FFFD}'))
            .collect()
    }

    /// The Windows code page the "ANSI" text files of the language `code`
    /// (a locale name, as for [`CodePage::for_language`]) are usually in:
    /// 1250 for Central European languages, 1251 for Cyrillic ones, 1252
    /// otherwise.
    #[must_use]
    pub fn ansi_for_language(code: &str) -> Self {
        let code = code.trim().to_ascii_lowercase();
        let (code, modifier) = code.split_once('@').unwrap_or((&code, ""));
        let code = code.split('.').next().unwrap_or_default();
        let mut parts = code.split(['_', '-']);
        let language = parts.next().unwrap_or_default();
        let latin = modifier == "latin" || parts.any(|part| part == "latn");
        match language {
            "pl" | "cs" | "sk" | "hu" | "hr" | "sl" | "ro" | "bs" => Self::Cp1250,
            "sr" if latin => Self::Cp1250,
            "ru" | "uk" | "be" | "bg" | "sr" | "mk" => Self::Cp1251,
            _ => Self::Cp1252,
        }
    }

    /// The code page DOS used with the language `code` (a locale name such as
    /// `pl`, `pl_PL.UTF-8`, `sr@latin` or `sr-Latn`): 852 for Central
    /// European languages and Serbian in Latin script, 866 for Cyrillic ones,
    /// 737 for Greek, 775 for Baltic ones, 857 for Turkish, 862 for Hebrew, 850
    /// for Western European ones, and 437 (the ZIP specification's default) otherwise.
    #[must_use]
    pub fn for_language(code: &str) -> Self {
        let code = code.trim().to_ascii_lowercase();
        let (code, modifier) = code.split_once('@').unwrap_or((&code, ""));
        let code = code.split('.').next().unwrap_or_default();
        let mut parts = code.split(['_', '-']);
        let language = parts.next().unwrap_or_default();
        let latin = modifier == "latin" || parts.any(|part| part == "latn");
        match language {
            "pl" | "cs" | "sk" | "hu" | "hr" | "sl" | "ro" | "bs" => Self::Cp852,
            "sr" if latin => Self::Cp852,
            "ru" | "uk" | "be" | "bg" | "sr" | "mk" => Self::Cp866,
            "el" => Self::Cp737,
            "lt" | "lv" | "et" => Self::Cp775,
            "tr" => Self::Cp857,
            "he" | "iw" => Self::Cp862,
            "de" | "fr" | "es" | "it" | "pt" | "nl" | "da" | "sv" | "nb" | "nn" | "no" | "fi"
            | "is" | "ca" | "gl" | "eu" | "ga" | "gd" | "cy" | "lb" | "fo" | "af" | "oc" | "rm"
            | "br" | "wa" | "fy" => Self::Cp850,
            _ => Self::Cp437,
        }
    }
}

impl fmt::Display for CodePage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "CP{}", self.number())
    }
}

#[cfg(test)]
mod tests;
