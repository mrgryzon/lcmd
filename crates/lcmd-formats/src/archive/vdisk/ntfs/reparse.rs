//! Reparse points: what the `$REPARSE_POINT` attribute of a file makes of it.
//!
//! The value is a `REPARSE_DATA_BUFFER` ([MS-FSCC] 2.1.2): a tag, the length
//! of the data and, for tags of other vendors than Microsoft, a GUID, then
//! the data. Symbolic links and junctions ([MS-FSCC] 2.1.2.4, 2.1.2.5), WSL
//! symbolic links and NFS symbolic links are links; WSL and NFS special files
//! and `AF_UNIX` sockets are special files; app execution aliases, cloud files,
//! files compressed by Windows (WOF), files backed by a WIM image,
//! deduplicated and projected files are named in the properties; any other tag
//! is named by its number. A buffer whose lengths do not fit is never read past
//! its end: it is a reparse point of its tag whose data cannot be read.
use crate::archive::{DeviceNumber, SpecialFile};
use crate::i18n::{Fill, gettext};

use super::super::{le16, le32, le64};
use super::utf16;
use super::wof::WofAlgorithm;

/// Reparse tags ([MS-FSCC] 2.1.2.1).
const TAG_MOUNT_POINT: u32 = 0xA000_0003;
const TAG_SYMLINK: u32 = 0xA000_000C;
const TAG_WIM: u32 = 0x8000_0008;
const TAG_DEDUP: u32 = 0x8000_0013;
const TAG_NFS: u32 = 0x8000_0014;
const TAG_WOF: u32 = 0x8000_0017;
const TAG_APPEXECLINK: u32 = 0x8000_001B;
const TAG_PROJFS: u32 = 0x9000_001C;
const TAG_LX_SYMLINK: u32 = 0xA000_001D;
const TAG_AF_UNIX: u32 = 0x8000_0023;
const TAG_LX_FIFO: u32 = 0x8000_0024;
const TAG_LX_CHR: u32 = 0x8000_0025;
const TAG_LX_BLK: u32 = 0x8000_0026;
/// Cloud files: `0x9000_001A` with a subtype in bits 12 to 15.
const TAG_CLOUD: u32 = 0x9000_001A;
const CLOUD_MASK: u32 = 0x0000_F000;
/// Tags of Microsoft have the top bit set; others carry a GUID.
const MICROSOFT: u32 = 0x8000_0000;
/// Symbolic link flag: the target is relative.
const SYMLINK_RELATIVE: u32 = 1;
/// WOF providers.
const WOF_WIM: u32 = 1;
const WOF_FILE: u32 = 2;
/// NFS reparse point types (`NFS_SPECFILE_*`).
const NFS_LNK: u64 = 0x014B_4E4C;
const NFS_CHR: u64 = 0x0052_4843;
const NFS_BLK: u64 = 0x004B_4C42;
const NFS_FIFO: u64 = 0x4F46_4946;
const NFS_SOCK: u64 = 0x4B43_4F53;
/// Most bytes of a link target kept (Windows paths hold at most 32767
/// characters; the buffer is at most 16 KiB anyway).
const MAX_TARGET: usize = 16 * 1024;

/// What a reparse point makes of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reparse {
    /// A symbolic link, junction, WSL or NFS symbolic link, with its target:
    /// relative targets with `/` between their names, absolute Windows
    /// targets (`C:\Users`, `\\server\share`) as Windows writes them.
    Link(String),
    /// A WSL or NFS special file or an `AF_UNIX` socket.
    Special(SpecialFile),
    /// An app execution alias (`AppExecLink`), with the program it starts.
    AppExecLink(Option<String>),
    /// A cloud file (`OneDrive` and other sync providers).
    Cloud,
    /// A file compressed by Windows (WOF, `compact /exe`), with its algorithm
    /// when it is known.
    Wof(Option<WofAlgorithm>),
    /// A file whose data lies in a WIM image (`WIMBoot`).
    Wim,
    /// A file of a deduplicated volume (data in its chunk store).
    Dedup,
    /// A placeholder of the Windows Projected File System.
    Projected,
    /// Any other tag, or a buffer whose data cannot be read.
    Other(u32),
}

impl Reparse {
    /// Parses the reparse point `data` (the value of `$REPARSE_POINT`);
    /// `None` when it is shorter than its header.
    pub(crate) fn parse(data: &[u8]) -> Option<Self> {
        let header = data.get(..8)?;
        let tag = le32(header, 0);
        let length = usize::from(le16(header, 4));
        let start = if tag & MICROSOFT != 0 { 8 } else { 24 };
        let Some(body) = data.get(start..start + length) else {
            return Some(Self::Other(tag));
        };
        let parsed = match tag {
            TAG_SYMLINK => body
                .get(8..12)
                .and_then(|flags| link(body, 12, Some(le32(flags, 0)))),
            TAG_MOUNT_POINT => link(body, 8, None),
            TAG_LX_SYMLINK => lx_link(body),
            TAG_NFS => nfs(body),
            TAG_AF_UNIX => Some(Self::Special(SpecialFile::Socket)),
            TAG_LX_FIFO => Some(Self::Special(SpecialFile::Fifo)),
            TAG_LX_CHR => Some(Self::Special(SpecialFile::CharDevice(None))),
            TAG_LX_BLK => Some(Self::Special(SpecialFile::BlockDevice(None))),
            TAG_APPEXECLINK => Some(Self::AppExecLink(app_target(body))),
            TAG_WOF => wof(body),
            TAG_WIM => Some(Self::Wim),
            TAG_DEDUP => Some(Self::Dedup),
            TAG_PROJFS => Some(Self::Projected),
            tag if tag & !CLOUD_MASK == TAG_CLOUD => Some(Self::Cloud),
            _ => None,
        };
        Some(parsed.unwrap_or(Self::Other(tag)))
    }

    /// What the properties say of it (translated): `None` for links and
    /// special files, which are listed as such, and for cloud files, whose
    /// text depends on where their data is ([`cloud_note`]).
    pub(crate) fn note(&self) -> Option<String> {
        match self {
            Self::Link(_) | Self::Special(_) | Self::Cloud => None,
            // Translators: a reparse point of a file of an NTFS volume;
            // {target} is the program the alias starts.
            Self::AppExecLink(Some(target)) => {
                Some(gettext("App execution alias of {target}").fill(&[("target", target)]))
            }
            Self::AppExecLink(None) => Some(gettext("App execution alias")),
            Self::Wof(Some(algorithm)) => Some(
                // Translators: a reparse point of a file of an NTFS volume;
                // {algorithm} is a compression method such as XPRESS4K or LZX.
                gettext("Compressed by Windows (WOF, {algorithm})")
                    .fill(&[("algorithm", &algorithm.name())]),
            ),
            // Translators: a reparse point of a file of an NTFS volume.
            Self::Wof(None) => Some(gettext("Compressed by Windows (WOF)")),
            // Translators: a reparse point of a file of an NTFS volume.
            Self::Wim => Some(gettext("Data in a WIM image (WIMBoot)")),
            // Translators: a reparse point of a file of an NTFS volume.
            Self::Dedup => Some(gettext(
                "Deduplicated: data in the chunk store of the volume",
            )),
            // Translators: a reparse point of a file of an NTFS volume
            // (Windows Projected File System).
            Self::Projected => Some(gettext("Projected file (ProjFS placeholder)")),
            Self::Other(tag) => Some(
                // Translators: a reparse point of a file of an NTFS volume
                // that lcmd does not know; {tag} is its number, e.g. 0x80000006.
                gettext("Reparse point with tag {tag}").fill(&[("tag", &format!("0x{tag:08X}"))]),
            ),
        }
    }
}

/// What the properties say of a cloud file or folder (translated): for a
/// file, whether its data is on the disk.
pub(crate) fn cloud_note(online_only: bool, folder: bool) -> String {
    if folder {
        // Translators: a folder synchronised by a cloud service (OneDrive …)
        // on an NTFS volume.
        gettext("Cloud folder")
    } else if online_only {
        // Translators: a cloud file (OneDrive …) of an NTFS volume whose data
        // was never downloaded to the disk.
        gettext("Cloud file, online-only: data not on this disk")
    } else {
        // Translators: a cloud file (OneDrive …) of an NTFS volume whose data
        // is on the disk.
        gettext("Cloud file, data on this disk")
    }
}

/// A target as it can be listed: not empty, without NUL, not too long.
fn usable(target: String) -> Option<String> {
    (!target.is_empty() && !target.contains('\0') && target.len() <= MAX_TARGET).then_some(target)
}

/// The target of a symbolic link (`flags` given) or junction whose data is
/// `body` and whose names start at `names`: the print name, else the
/// substitute name without its `\??\` prefix (`\??\UNC\` stands for `\\`).
/// Relative targets get `/` between their names.
fn link(body: &[u8], names: usize, flags: Option<u32>) -> Option<Reparse> {
    let field = |at: usize| {
        body.get(at..at + 2)
            .map(|bytes| usize::from(le16(bytes, 0)))
    };
    let name = |offset: usize, length: usize| {
        let start = names.checked_add(offset)?;
        body.get(start..start.checked_add(length)?).map(utf16)
    };
    let printed = name(field(4)?, field(6)?)?;
    let target = if printed.is_empty() {
        let substitute = name(field(0)?, field(2)?)?;
        if let Some(share) = substitute.strip_prefix("\\??\\UNC\\") {
            format!("\\\\{share}")
        } else {
            substitute
                .strip_prefix("\\??\\")
                .map_or_else(|| substitute.clone(), str::to_owned)
        }
    } else {
        printed
    };
    let relative = flags.is_some_and(|flags| flags & SYMLINK_RELATIVE != 0);
    usable(if relative {
        target.replace('\\', "/")
    } else {
        target
    })
    .map(Reparse::Link)
}

/// A WSL symbolic link: a version (2), then the target in UTF-8 as Linux
/// stores it.
fn lx_link(body: &[u8]) -> Option<Reparse> {
    let target = body.get(4..)?;
    usable(String::from_utf8_lossy(target).into_owned()).map(Reparse::Link)
}

/// An NFS reparse point (written by the NFS server of Windows): a type, then a
/// target (UTF-16) or the numbers of a device.
fn nfs(body: &[u8]) -> Option<Reparse> {
    let kind = le64(body.get(0..8)?, 0);
    let device = || {
        let numbers = body.get(8..16)?;
        Some(DeviceNumber {
            major: le32(numbers, 0),
            minor: le32(numbers, 4),
        })
    };
    match kind {
        NFS_LNK => usable(utf16(&body[8..])).map(Reparse::Link),
        NFS_CHR => Some(Reparse::Special(SpecialFile::CharDevice(Some(device()?)))),
        NFS_BLK => Some(Reparse::Special(SpecialFile::BlockDevice(Some(device()?)))),
        NFS_FIFO => Some(Reparse::Special(SpecialFile::Fifo)),
        NFS_SOCK => Some(Reparse::Special(SpecialFile::Socket)),
        _ => None,
    }
}

/// The program an app execution alias starts: the third of the NUL-ended
/// UTF-16 strings after the version (package, application, program).
fn app_target(body: &[u8]) -> Option<String> {
    let strings = body.get(4..)?;
    let units: Vec<u16> = strings
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    let mut parts = units.split(|unit| *unit == 0);
    let target = parts.nth(2)?;
    let target: String = char::decode_utf16(target.iter().copied())
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    usable(target)
}

/// A WOF reparse point: a version and a provider, then (for files compressed
/// by Windows) a version and the algorithm.
fn wof(body: &[u8]) -> Option<Reparse> {
    let provider = le32(body.get(4..8)?, 0);
    match provider {
        WOF_WIM => Some(Reparse::Wim),
        WOF_FILE => {
            let algorithm = body
                .get(12..16)
                .and_then(|bytes| WofAlgorithm::from_id(le32(bytes, 0)));
            Some(Reparse::Wof(algorithm))
        }
        _ => Some(Reparse::Wof(None)),
    }
}

#[cfg(test)]
#[path = "reparse_tests.rs"]
mod tests;
