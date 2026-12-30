//! A refused operation: the code and the reason the operation policy
//! (`lcmd_core::policy`) gives, carried by [`VfsError::Denied`](crate::VfsError::Denied).

use std::borrow::Cow;

use crate::i18n::{Fill, gettext, pgettext};
use crate::info::{FsInfo, FsKind, NameProblem, ReadOnlyReason};
use crate::vfs::VfsCaps;
use crate::{n_, nc_};

/// Why an operation is refused, as a stable code for the UI and tests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DenialCode {
    /// No backend handles the location (unknown URI scheme, vanished virtual folder).
    Unsupported,
    /// The location cannot be modified at all.
    ReadOnly(ReadOnlyReason),
    /// The file system lacks a capability the operation needs.
    MissingCapability(VfsCaps),
    /// The operation needs native paths (or, for `Open`, URIs) the location lacks.
    NotLocal,
    /// The operation needs source and target on one file system (hard links).
    CrossFileSystem,
    /// A name the target file system cannot store.
    InvalidName(NameProblem),
    /// Names that the file system takes for one, or no free name.
    NameClash,
    /// A file larger than the target file system can store.
    TooLarge { size: u64, max: u64 },
    /// The file system allows it, but the user lacks the privilege (changing the
    /// owner without root or `CAP_CHOWN`; see [`crate::perms::accounts`]).
    NotPermitted,
    /// Undo was asked for with an empty history.
    NothingToUndo,
    /// The location is opened with administrator rights ([`VfsCaps::ELEVATED`]) and
    /// the operation would run a program as the user (the external editor, archive
    /// tools) or use the user's trash.
    Elevated,
}

/// A refused operation: a code and a sentence-style, user-facing reason that names
/// the file system and the cause ("ZIP archives are read-only").
#[derive(Clone, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("{reason}")]
pub struct Denial {
    pub code: DenialCode,
    pub reason: String,
}

impl Denial {
    pub fn new(code: DenialCode, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }
}

/// The denial for `reason` on the file system `info` describes.
pub fn read_only(reason: ReadOnlyReason, info: &FsInfo) -> Denial {
    let text = match reason {
        ReadOnlyReason::Format | ReadOnlyReason::Backend => {
            // Translators: {subject} names file systems in the plural, e.g. "ZIP archives".
            gettext("{subject} are read-only").fill(&[("subject", &plural(info))])
        }
        ReadOnlyReason::Mount => {
            // Translators: {name} is a file system type such as "ext4" or "FAT".
            gettext("This folder is on a read-only mount ({name})")
                .fill(&[("name", &short_name(info))])
        }
        ReadOnlyReason::Permission => gettext("You do not have permission to change this folder"),
        ReadOnlyReason::Nested => gettext("Disk images inside archives cannot be modified"),
        ReadOnlyReason::NeedsCheck => {
            gettext("The file system needs checking; run fsck.fat on the image")
        }
        ReadOnlyReason::Image(reason) => gettext(reason),
    };
    Denial::new(DenialCode::ReadOnly(reason), text)
}

/// The label split into its head and a trailing parenthetical: ("Windows share",
/// " (SMB)").
fn split_label(label: &str) -> (&str, &str) {
    match label.rfind(" (") {
        Some(index) if label.ends_with(')') => label.split_at(index),
        _ => (label, ""),
    }
}

/// A file-system type from a label like "Local file system (vfat)", displayed:
/// "FAT".
fn type_name(label: &str) -> Option<Cow<'_, str>> {
    let (head, paren) = split_label(label);
    if !head.ends_with("file system") || paren.is_empty() {
        return None;
    }
    let fs_type = &paren[2..paren.len() - 1];
    Some(Cow::Borrowed(match fs_type {
        "vfat" | "fat" | "msdos" => "FAT",
        "exfat" => "exFAT",
        "ntfs" | "ntfs3" => "NTFS",
        "iso9660" => "ISO 9660",
        "udf" => "UDF",
        "squashfs" => "SquashFS",
        "erofs" => "EROFS",
        "cifs" | "smb3" | "smbfs" => "SMB",
        "btrfs" => "Btrfs",
        other => return Some(Cow::Owned(other.to_owned())),
    }))
}

impl FsInfo {
    /// Whether this is a FAT or exFAT file system (a mounted volume or a FAT
    /// disk image), whose dates start on 1980-01-01 local time: see
    /// [`fat_floor`](crate::info::fat_floor).
    pub fn has_fat_dates(&self) -> bool {
        self.kind.as_str() == "archive/fat"
            || matches!(type_name(&self.label).as_deref(), Some("FAT" | "exFAT"))
    }
}

/// The file system named in the singular, for "a read-only mount (ext4)".
pub fn short_name(info: &FsInfo) -> Cow<'_, str> {
    type_name(&info.label).unwrap_or_else(|| Cow::Owned(gettext(&info.label)))
}

fn is_acronym(word: &str) -> bool {
    word.chars().filter(char::is_ascii_uppercase).count() >= 2
}

/// Plural names of the known file-system labels (a label, or its head before a
/// trailing parenthetical): the form at the start of a sentence and, where it
/// differs, the form inside a sentence.
const PLURALS: &[(&str, &str, Option<&str>)] = &[
    ("ZIP archive", n_!("ZIP archives"), None),
    ("RAR archive", n_!("RAR archives"), None),
    ("7-Zip archive", n_!("7-Zip archives"), None),
    ("TAR archive", n_!("TAR archives"), None),
    ("ISO disc image", n_!("ISO disc images"), None),
    ("UDF disc image", n_!("UDF disc images"), None),
    ("FAT disk image", n_!("FAT disk images"), None),
    ("VHD disk image", n_!("VHD disk images"), None),
    ("VDI disk image", n_!("VDI disk images"), None),
    ("QCOW2 disk image", n_!("QCOW2 disk images"), None),
    ("VHDX disk image", n_!("VHDX disk images"), None),
    ("VMDK disk image", n_!("VMDK disk images"), None),
    ("S3 bucket", n_!("S3 buckets"), None),
    ("Azure Blob container", n_!("Azure Blob containers"), None),
    (
        "Azure Data Lake file system",
        n_!("Azure Data Lake file systems"),
        None,
    ),
    ("Azure Files share", n_!("Azure Files shares"), None),
    ("S3 account", n_!("S3 accounts"), None),
    ("Azure storage account", n_!("Azure storage accounts"), None),
    (
        "Raw disk image",
        n_!("Raw disk images"),
        Some(nc_!("in a sentence", "raw disk images")),
    ),
    (
        "Gzip-compressed TAR archive",
        n_!("Gzip-compressed TAR archives"),
        Some(nc_!("in a sentence", "gzip-compressed TAR archives")),
    ),
    (
        "Bzip2-compressed TAR archive",
        n_!("Bzip2-compressed TAR archives"),
        Some(nc_!("in a sentence", "bzip2-compressed TAR archives")),
    ),
    (
        "XZ-compressed TAR archive",
        n_!("XZ-compressed TAR archives"),
        None,
    ),
    (
        "Zstandard-compressed TAR archive",
        n_!("Zstandard-compressed TAR archives"),
        Some(nc_!("in a sentence", "zstandard-compressed TAR archives")),
    ),
    (
        "Uncompressed file",
        n_!("Uncompressed files"),
        Some(nc_!("in a sentence", "uncompressed files")),
    ),
    (
        "Gzip-compressed file",
        n_!("Gzip-compressed files"),
        Some(nc_!("in a sentence", "gzip-compressed files")),
    ),
    (
        "Bzip2-compressed file",
        n_!("Bzip2-compressed files"),
        Some(nc_!("in a sentence", "bzip2-compressed files")),
    ),
    ("XZ-compressed file", n_!("XZ-compressed files"), None),
    (
        "Zstandard-compressed file",
        n_!("Zstandard-compressed files"),
        Some(nc_!("in a sentence", "zstandard-compressed files")),
    ),
    (
        "Archive",
        n_!("Archives"),
        Some(nc_!("in a sentence", "archives")),
    ),
    (
        "File system",
        n_!("File systems"),
        Some(nc_!("in a sentence", "file systems")),
    ),
    (
        "Local file system",
        n_!("Local file systems"),
        Some(nc_!("in a sentence", "local file systems")),
    ),
    (
        "Branch view",
        n_!("Branch views"),
        Some(nc_!("in a sentence", "branch views")),
    ),
    (
        "Virtual folder",
        n_!("Virtual folders"),
        Some(nc_!("in a sentence", "virtual folders")),
    ),
    (
        "Web server",
        n_!("Web servers"),
        Some(nc_!("in a sentence", "web servers")),
    ),
    ("Windows share", n_!("Windows shares"), None),
    ("Apple share", n_!("Apple shares"), None),
    (
        "Remote location",
        n_!("Remote locations"),
        Some(nc_!("in a sentence", "remote locations")),
    ),
    ("FTP (secure)", n_!("FTP (secure) locations"), None),
    ("WebDAV (secure)", n_!("WebDAV (secure) locations"), None),
];

/// The file system named in the plural, at the start of a sentence: "ZIP archives",
/// "Windows shares (SMB)", "FAT file systems", "SFTP locations".
pub fn plural(info: &FsInfo) -> String {
    subject(info, false)
}

/// [`plural`] inside a sentence ("not in zip archives"): the first letter is
/// lowercased unless the language's translation says otherwise.
pub fn plural_mid(info: &FsInfo) -> String {
    subject(info, true)
}

fn subject(info: &FsInfo, in_sentence: bool) -> String {
    if info.kind == FsKind::UNKNOWN {
        return if in_sentence {
            pgettext("in a sentence", "these locations")
        } else {
            gettext("These locations")
        };
    }
    let label = info.label.as_ref();
    if let Some(name) = type_name(label) {
        let (name, pattern) = if in_sentence {
            (
                lower_first(&name),
                pgettext("in a sentence", "{name} file systems"),
            )
        } else {
            (name.into_owned(), gettext("{name} file systems"))
        };
        // Translators: {name} is a file system type such as "FAT" or "ext4".
        return pattern.fill(&[("name", &name)]);
    }
    let (head, paren) = split_label(label);
    let known = PLURALS
        .iter()
        .find(|(key, ..)| *key == label)
        .or_else(|| PLURALS.iter().find(|(key, ..)| *key == head));
    if let Some((key, start, mid)) = known {
        // Only a bare head keeps its trailing parenthetical (" (SMB)").
        let suffix = if *key == label { "" } else { paren };
        let text = match mid {
            Some(mid) if in_sentence => pgettext("in a sentence", mid),
            _ => gettext(start),
        };
        return format!("{text}{suffix}");
    }
    let last = head.rsplit(' ').next().unwrap_or(head);
    if head.is_empty() || is_acronym(last) {
        // Translators: {label} is the name of a network protocol or service, e.g. "SFTP".
        let pattern = if in_sentence {
            pgettext("in a sentence", "{label} locations")
        } else {
            gettext("{label} locations")
        };
        let label = if in_sentence {
            lower_first(label)
        } else {
            label.to_owned()
        };
        pattern.fill(&[("label", &label)])
    } else {
        // Unknown backend label: a plain English plural.
        let ending = if ["s", "x", "ch", "sh"].iter().any(|end| head.ends_with(end)) {
            "es"
        } else {
            "s"
        };
        let text = format!("{head}{ending}{paren}");
        if in_sentence {
            lower_first(&text)
        } else {
            text
        }
    }
}

/// `text` for the middle of a sentence: the first letter lowercased unless the first
/// word is an acronym or a proper name ("ZIP archives", "Windows shares").
fn lower_first(text: &str) -> String {
    let first = text.split([' ', '-']).next().unwrap_or(text);
    if is_acronym(first) || matches!(first, "Windows" | "Apple") {
        return text.to_owned();
    }
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |ch| ch.to_lowercase().chain(chars).collect())
}
