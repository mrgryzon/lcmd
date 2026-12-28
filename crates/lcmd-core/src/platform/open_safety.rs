//! What may be opened from an archive without a question.
//!
//! The bytes and names of an archive are untrusted. The rule is a short list
//! of types that are safe to hand to their application, never a list of
//! dangerous ones: a file opens at once only when the extension of its name
//! and its content agree on one of them, and every doubt asks.
//!
//! Programs, scripts and shortcuts are recognised too, so that they are asked
//! about even when the user switched the question off.

use std::ffi::OsStr;
use std::io::{self, Read};

use super::launch::is_native_binary;

/// A type that is safe to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeType {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Tiff,
    Avif,
    Heif,
    Pdf,
    Text,
    Mp3,
    Flac,
    Ogg,
    Wav,
    Mp4,
    Matroska,
    Avi,
}

/// The extensions, in lower case, of the safe types.
const SAFE: &[(&str, SafeType)] = &[
    ("png", SafeType::Png),
    ("jpg", SafeType::Jpeg),
    ("jpeg", SafeType::Jpeg),
    ("gif", SafeType::Gif),
    ("webp", SafeType::Webp),
    ("bmp", SafeType::Bmp),
    ("tif", SafeType::Tiff),
    ("tiff", SafeType::Tiff),
    ("avif", SafeType::Avif),
    ("heic", SafeType::Heif),
    ("heif", SafeType::Heif),
    ("pdf", SafeType::Pdf),
    ("txt", SafeType::Text),
    ("log", SafeType::Text),
    ("md", SafeType::Text),
    ("markdown", SafeType::Text),
    ("csv", SafeType::Text),
    ("tsv", SafeType::Text),
    ("ini", SafeType::Text),
    ("mp3", SafeType::Mp3),
    ("flac", SafeType::Flac),
    ("ogg", SafeType::Ogg),
    ("oga", SafeType::Ogg),
    ("ogv", SafeType::Ogg),
    ("opus", SafeType::Ogg),
    ("wav", SafeType::Wav),
    ("mp4", SafeType::Mp4),
    ("m4a", SafeType::Mp4),
    ("m4v", SafeType::Mp4),
    ("mov", SafeType::Mp4),
    ("mkv", SafeType::Matroska),
    ("webm", SafeType::Matroska),
    ("avi", SafeType::Avi),
];

/// Extensions of programs, scripts, installers and shortcuts on Linux and
/// Windows: what a system or an interpreter may run when it is opened.
const PROGRAMS: &[&str] = &[
    "ade",
    "adp",
    "ahk",
    "apk",
    "app",
    "appimage",
    "appinstaller",
    "application",
    "appref-ms",
    "appx",
    "appxbundle",
    "au3",
    "awk",
    "bas",
    "bash",
    "bat",
    "bin",
    "chm",
    "class",
    "cmd",
    "com",
    "command",
    "cpl",
    "csh",
    "deb",
    "desktop",
    "diagcab",
    "dll",
    "drv",
    "elf",
    "exe",
    "fish",
    "flatpak",
    "flatpakref",
    "flatpakrepo",
    "gadget",
    "hlp",
    "hta",
    "inf",
    "jar",
    "jnlp",
    "js",
    "jse",
    "ksh",
    "library-ms",
    "lnk",
    "lua",
    "msc",
    "msh",
    "msi",
    "msix",
    "msixbundle",
    "msp",
    "mst",
    "nse",
    "ocx",
    "php",
    "pif",
    "pl",
    "pm",
    "ps1",
    "ps1xml",
    "psc1",
    "psd1",
    "psm1",
    "py",
    "pyc",
    "pyw",
    "pyz",
    "rb",
    "reg",
    "rpm",
    "run",
    "scf",
    "scr",
    "sct",
    "search-ms",
    "service",
    "settingcontent-ms",
    "sh",
    "snap",
    "so",
    "sys",
    "tcl",
    "theme",
    "themepack",
    "url",
    "vb",
    "vbe",
    "vbs",
    "website",
    "ws",
    "wsc",
    "wsf",
    "wsh",
    "xbap",
    "xpi",
    "zsh",
];

/// What the name of a file says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameClass {
    /// May open at once, if the content agrees.
    Safe(SafeType),
    /// A program, script or shortcut, or a name made to pass for something
    /// else: asked about every time.
    Program,
    Other,
}

/// What the content of a file says, next to its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// It is what the name says.
    Agrees,
    /// Anything else.
    Differs,
    /// A program, a script or a shortcut.
    Program,
}

/// Control characters and the marks that turn the reading direction: they
/// hide what a name ends in.
fn disguises(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Characters that are not seen.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}' | '\u{180e}' | '\u{200b}'..='\u{200d}' | '\u{2028}' | '\u{2029}'
            | '\u{2060}'..='\u{2064}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}'
    )
}

/// The part after the last dot, lower case, of a name without the dots and
/// spaces Windows drops from its end.
fn extension(name: &str) -> Option<String> {
    let name = name.trim_end_matches(|c: char| c == '.' || c.is_whitespace() || invisible(c));
    let (_, extension) = name.rsplit_once('.')?;
    Some(extension.trim().to_lowercase())
}

/// `path_ext` is the list of the extensions Windows runs (`%PATHEXT%`,
/// `.COM;.EXE;…`); empty elsewhere.
fn is_program_extension(extension: &str, path_ext: &str) -> bool {
    PROGRAMS.contains(&extension)
        || path_ext.split(';').any(|entry| {
            entry
                .trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(extension)
        })
}

/// Device names of Windows: opening `con.txt` does not open a file.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.ends_with(|c: char| c.is_ascii_digit()))
}

/// Classifies a file by its name; see [`is_program_extension`] for
/// `path_ext`.
#[must_use]
pub fn classify_name(name: &OsStr, path_ext: &str) -> NameClass {
    let exact = name.to_str();
    let name = name.to_string_lossy();
    // Every part of `name:stream` counts.
    if name.chars().any(disguises)
        || name
            .split(':')
            .any(|part| extension(part).is_some_and(|ext| is_program_extension(&ext, path_ext)))
    {
        return NameClass::Program;
    }
    let plain = exact.is_some()
        && !name.chars().any(|c| invisible(c) || matches!(c, ':' | '/' | '\\'))
        && !name.ends_with(|c: char| c == '.' || c.is_whitespace())
        && !is_device_name(&name)
        // `report.exe.txt` is not what it looks like either way round.
        && !name
            .split('.')
            .skip(1)
            .any(|part| is_program_extension(&part.trim().to_lowercase(), path_ext));
    if !plain {
        return NameClass::Other;
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return NameClass::Other;
    };
    if stem.is_empty() {
        return NameClass::Other;
    }
    SAFE.iter()
        .find(|(safe, _)| ext.eq_ignore_ascii_case(safe))
        .map_or(NameClass::Other, |&(_, kind)| NameClass::Safe(kind))
}

/// How many bytes are looked at to tell what a file is.
const HEAD: usize = 64;
/// The longest text file that is read for the check; a longer one is asked
/// about.
const TEXT_LIMIT: u64 = 16 * 1024 * 1024;
const BOM: &[u8] = b"\xef\xbb\xbf";
const DESKTOP_ENTRY: &[u8] = b"[Desktop Entry]";

fn is_program_content(head: &[u8]) -> bool {
    let head = head.strip_prefix(BOM).unwrap_or(head);
    head.starts_with(b"#!")
        || head.starts_with(b"MZ")
        || is_native_binary(head)
        // A Java class.
        || head.starts_with(&[0xca, 0xfe, 0xba, 0xbe])
        // A Windows shortcut.
        || head.starts_with(&[0x4c, 0, 0, 0, 0x01, 0x14, 0x02, 0])
        || head.trim_ascii_start().starts_with(DESKTOP_ENTRY)
}

fn matches_magic(kind: SafeType, head: &[u8]) -> bool {
    let at = |offset: usize, magic: &[u8]| {
        head.get(offset..offset + magic.len())
            .is_some_and(|found| found == magic)
    };
    let brand = |brands: &[&[u8; 4]]| at(4, b"ftyp") && brands.iter().any(|b| at(8, *b));
    match kind {
        SafeType::Png => at(0, b"\x89PNG\r\n\x1a\n"),
        SafeType::Jpeg => at(0, b"\xff\xd8\xff"),
        SafeType::Gif => at(0, b"GIF87a") || at(0, b"GIF89a"),
        SafeType::Webp => at(0, b"RIFF") && at(8, b"WEBP"),
        SafeType::Bmp => at(0, b"BM") && at(6, &[0; 4]),
        SafeType::Tiff => at(0, b"II*\0") || at(0, b"MM\0*"),
        SafeType::Avif => brand(&[b"avif", b"avis"]),
        SafeType::Heif => brand(&[b"heic", b"heix", b"mif1", b"msf1"]),
        SafeType::Pdf => at(0, b"%PDF-"),
        SafeType::Mp3 => at(0, b"ID3") || matches!(head, [0xff, 0xfb | 0xfa | 0xf3 | 0xf2, ..]),
        SafeType::Flac => at(0, b"fLaC"),
        SafeType::Ogg => at(0, b"OggS"),
        SafeType::Wav => at(0, b"RIFF") && at(8, b"WAVE"),
        SafeType::Mp4 => at(4, b"ftyp"),
        SafeType::Matroska => at(0, b"\x1a\x45\xdf\xa3"),
        SafeType::Avi => at(0, b"RIFF") && at(8, b"AVI "),
        SafeType::Text => false,
    }
}

/// Plain text: no NUL anywhere, no `#!` and no desktop entry.
fn is_text(head: &[u8], rest: &mut impl Read) -> io::Result<bool> {
    let mut total = head.len() as u64;
    // What may hold a split `[Desktop Entry]` over two chunks.
    let mut window = head.to_vec();
    let mut chunk = vec![0_u8; 64 * 1024];
    loop {
        if window.contains(&0)
            || window
                .windows(DESKTOP_ENTRY.len())
                .any(|found| found == DESKTOP_ENTRY)
        {
            return Ok(false);
        }
        let read = match rest.read(&mut chunk) {
            Ok(0) => return Ok(true),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        total += read as u64;
        if total > TEXT_LIMIT {
            return Ok(false);
        }
        window.drain(..window.len().saturating_sub(DESKTOP_ENTRY.len() - 1));
        window.extend_from_slice(&chunk[..read]);
    }
}

/// Compares the content in `file` with what its name said.
///
/// # Errors
/// The content cannot be read.
pub fn check_content(class: NameClass, mut file: impl Read) -> io::Result<Content> {
    let mut head = Vec::with_capacity(HEAD);
    file.by_ref().take(HEAD as u64).read_to_end(&mut head)?;
    if is_program_content(&head) {
        return Ok(Content::Program);
    }
    let agrees = match class {
        NameClass::Safe(SafeType::Text) => is_text(&head, &mut file)?,
        NameClass::Safe(kind) => matches_magic(kind, &head),
        NameClass::Program | NameClass::Other => false,
    };
    Ok(if agrees {
        Content::Agrees
    } else {
        Content::Differs
    })
}

/// The question to ask; `may_stop` offers "Do not ask again".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ask {
    pub may_stop: bool,
}

/// Whether to ask before the file is unpacked. `confirm` is the setting "Ask
/// before opening files from archives", `in_archive` false for another source
/// of copies, which never opens at once on its own.
#[must_use]
pub fn ask_before_unpacking(class: NameClass, confirm: bool, in_archive: bool) -> Option<Ask> {
    match class {
        NameClass::Program => Some(Ask { may_stop: false }),
        // Decided by the content.
        NameClass::Safe(_) if in_archive => None,
        NameClass::Safe(_) | NameClass::Other => confirm.then_some(Ask { may_stop: true }),
    }
}

/// What to do with an unpacked copy about which nothing was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unasked {
    /// Open it and say that it is a copy: it is one of the safe types.
    OpenSafe,
    /// Open it: the user switched the question off.
    Open,
    Ask(Ask),
}

/// See [`Unasked`]; the arguments are those of [`ask_before_unpacking`], which
/// must have returned `None`.
#[must_use]
pub fn after_unpacking(
    class: NameClass,
    content: Content,
    confirm: bool,
    in_archive: bool,
) -> Unasked {
    match (class, content) {
        (NameClass::Program, _) | (_, Content::Program) => Unasked::Ask(Ask { may_stop: false }),
        (NameClass::Safe(_), Content::Agrees) if in_archive => Unasked::OpenSafe,
        _ if confirm => Unasked::Ask(Ask { may_stop: true }),
        _ => Unasked::Open,
    }
}

#[cfg(test)]
mod tests;
