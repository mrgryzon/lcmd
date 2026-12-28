//! What a volume or disk image reader knows about why it cannot be browsed: the
//! data a [`VolumeDiagnosis`] carries (the readers that fill it are in
//! `lcmd-formats`), carried by [`VfsError::InvalidArchive`](crate::VfsError::InvalidArchive).

use crate::i18n::{Fill, gettext};

/// The kind of partition table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Mbr,
    Gpt,
}

/// What blocks the display of a volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// No known file system signature: the evidence lists what was probed.
    Unrecognised,
    /// A file system that is recognised but that lcmd cannot read at all.
    NotSupported,
    /// A file system lcmd reads, but this volume uses features it does not
    /// (the [`Item`]s name them).
    Features,
    /// Its structures are inconsistent.
    Damaged,
    /// The data is encrypted.
    Encrypted,
    /// Reading failed: it may work later.
    Io,
    /// It has no files (swap).
    NoFiles,
    /// The parent image of a differencing image cannot be used (see
    /// `parent.rs`): the [`Item`]s list the stored references and the paths
    /// tried.
    ParentImage(ParentProblem),
    /// Parts of it are elsewhere: a volume group whose physical volumes are
    /// not all in the image (the [`Item`]s name the missing ones).
    Incomplete,
    /// The parts of a split raw image (`name.001`, `name.002`, …) cannot be
    /// joined (see `split.rs`): the [`Item`]s name the part.
    SplitImage(SplitProblem),
}

/// What is wrong with the parts of a split raw image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitProblem {
    /// A part between the first and the last is missing.
    Missing,
    /// A part other than the last does not have the first part's size, or
    /// the last is empty or larger.
    Size,
    /// More parts than `split::MAX_PARTS`.
    TooMany,
    /// A part is a symbolic link, a folder, a special file or the same file
    /// as another part.
    NotFile,
    /// The file opened is a later part: the first part is next to it.
    NotFirst,
}

/// What is wrong with the parent chain of a differencing image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParentProblem {
    /// No candidate path holds a usable parent image.
    Missing,
    /// The parent image found does not have the identity the child names.
    Changed,
    /// The chain reaches an image twice.
    Loop,
    /// The chain is longer than `parent::MAX_CHAIN`.
    TooLong,
    /// A parent image was found but cannot be read.
    Unreadable,
    /// The image is the parent of another one: writing it would break the
    /// child.
    HasChildren,
}

/// One thing that blocks reading: a feature flag, a profile, a revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The name as the format's specification spells it (never translated).
    pub name: String,
    /// The raw value (`0x8000`, `2.00`).
    pub value: Option<String>,
}

impl Item {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: Some(value.into()),
        }
    }

    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: None,
        }
    }
}

/// A field of the superblock or boot sector, or of the image header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    /// The label (English, marked for translation).
    pub label: &'static str,
    pub value: String,
}

impl Fact {
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
        }
    }
}

/// A signature found in a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub name: &'static str,
    /// Where it lies, in bytes from the start of the volume.
    pub offset: u64,
    /// The bytes that matched.
    pub bytes: Vec<u8>,
}

/// A signature that was looked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probed {
    pub name: &'static str,
    pub offset: u64,
}

/// Where a partition lies and what the table says about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartitionFacts {
    pub table: Scheme,
    pub number: u32,
    /// The type byte (`0x83`) or GUID.
    pub type_id: String,
    /// The well-known name of the type (English, marked for translation).
    pub type_name: Option<&'static str>,
    pub name: Option<String>,
    /// The GPT attribute flags.
    pub attributes: Option<u64>,
    pub start: u64,
    pub size: u64,
    pub beyond_end: bool,
}

/// What the container says about the image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFacts {
    /// The format (English, marked for translation: "QCOW2 disk image").
    pub format: &'static str,
    /// The archive kind (`archive/qcow2`).
    pub kind: &'static str,
    /// The header fields (version, variant, block size, flags …).
    pub facts: Vec<Fact>,
    /// The size of the disk as the guest sees it, when it could be opened.
    pub virtual_size: Option<u64>,
}

/// Whether a diagnosis is about the whole image or a volume in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Image,
    Volume,
}

/// Why a volume, or the whole image, cannot be browsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeDiagnosis {
    pub scope: Scope,
    pub image: Option<ImageFacts>,
    /// The partition (`None` for the whole image, for a disk without a
    /// partition table and for a logical volume).
    pub partition: Option<PartitionFacts>,
    /// For a logical volume: which one, in words (English, for the report:
    /// "logical volume root of LVM2 volume group vg0").
    pub layer: Option<String>,
    /// The detected file system (English, `swap` marked for translation);
    /// `None` when unknown.
    pub file_system: Option<&'static str>,
    /// The id of the driver that reads it, if one does.
    pub driver: Option<&'static str>,
    /// The signatures found, with their offsets.
    pub evidence: Vec<Evidence>,
    /// For an unknown volume: the signatures that were looked for.
    pub probed: Vec<Probed>,
    /// For an unknown volume: its first bytes.
    pub first_bytes: Vec<u8>,
    /// For an unknown volume: every byte of the first 4 KiB is zero.
    pub blank: bool,
    /// Version, revision and other fields of its superblock or boot sector.
    pub facts: Vec<Fact>,
    pub category: Category,
    /// What blocks reading, with raw values.
    pub items: Vec<Item>,
    /// The reader's own text (translated).
    pub message: String,
}

/// The first bytes as hex: `53 EF 00`.
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

impl VolumeDiagnosis {
    /// The name of the file system for display (translated), or "unknown".
    pub fn file_system_text(&self) -> String {
        self.file_system.map_or_else(|| gettext("Unknown"), gettext)
    }

    /// Whether trying again can give another result (an I/O error).
    pub fn retry_helps(&self) -> bool {
        self.category == Category::Io
    }

    /// A title naming the cause (translated): "ext4 features not supported",
    /// "F2FS is not supported yet", "Damaged NTFS volume".
    pub fn title(&self) -> String {
        let file_system = self.file_system_text();
        let fill = |text: String| text.fill(&[("file_system", &file_system)]);
        match (self.scope, self.category) {
            (Scope::Image, Category::Features | Category::NotSupported) => {
                gettext("Disk image features not supported")
            }
            (Scope::Image, Category::Damaged | Category::Unrecognised) => {
                gettext("Damaged disk image")
            }
            (Scope::Image, Category::Encrypted) => gettext("Encrypted disk image"),
            (_, Category::ParentImage(problem)) => match problem {
                ParentProblem::Missing => gettext("Parent image missing"),
                ParentProblem::Changed => gettext("Parent image changed after the snapshot"),
                ParentProblem::Loop => gettext("Parent images form a loop"),
                ParentProblem::TooLong => gettext("Too many parent images"),
                ParentProblem::Unreadable => gettext("Parent image cannot be read"),
                ParentProblem::HasChildren => gettext("This image is the parent of another one"),
            },
            (_, Category::SplitImage(problem)) => match problem {
                SplitProblem::Missing => gettext("Part of the split disk image missing"),
                SplitProblem::Size => gettext("Parts of the split disk image differ in size"),
                SplitProblem::TooMany => gettext("Too many parts in the split disk image"),
                SplitProblem::NotFile => {
                    gettext("Part of the split disk image is not a regular file")
                }
                SplitProblem::NotFirst => gettext("Not the first part of a split disk image"),
            },
            (_, Category::Io) => gettext("Read error"),
            (_, Category::NoFiles) => gettext("This partition holds no files"),
            (Scope::Volume, Category::Incomplete) if self.driver.is_some() => {
                // Translators: {file_system} is a file system that spans
                // several devices, such as Btrfs.
                fill(gettext("Incomplete {file_system} file system"))
            }
            (_, Category::Incomplete) => {
                // Translators: {file_system} is a volume manager such as LVM2.
                fill(gettext("Incomplete {file_system} volume group"))
            }
            (Scope::Volume, Category::Unrecognised) => gettext("Unknown file system"),
            (Scope::Volume, Category::NotSupported) => {
                // Translators: {file_system} is a file system name such as F2FS.
                fill(gettext("{file_system} is not supported yet"))
            }
            (Scope::Volume, Category::Features) => {
                // Translators: {file_system} is a file system name such as ext4.
                fill(gettext("{file_system} features not supported"))
            }
            (Scope::Volume, Category::Damaged) => {
                // Translators: {file_system} is a file system name such as NTFS.
                fill(gettext("Damaged {file_system} volume"))
            }
            (Scope::Volume, Category::Encrypted) => {
                // Translators: {file_system} is a name such as LUKS or ext4.
                fill(gettext("{file_system} encryption is not supported"))
            }
        }
    }

    /// The category in words (translated).
    pub fn category_text(&self) -> String {
        match self.category {
            Category::Unrecognised => gettext("File system not recognized"),
            Category::NotSupported => gettext("File system not supported"),
            Category::Features => gettext("Unsupported features"),
            Category::Damaged => gettext("Damaged"),
            Category::Encrypted => gettext("Encrypted"),
            Category::Io => gettext("Read error"),
            Category::NoFiles => gettext("Holds no files"),
            Category::ParentImage(_) => gettext("Parent image"),
            Category::Incomplete => gettext("Parts missing"),
            Category::SplitImage(_) => gettext("Split disk image"),
        }
    }

    /// The category as an English word, for the report.
    fn category_word(&self) -> &'static str {
        match self.category {
            Category::Unrecognised => "file system not recognized",
            Category::NotSupported => "file system not supported",
            Category::Features => "unsupported features",
            Category::Damaged => "damaged",
            Category::Encrypted => "encrypted",
            Category::Io => "read error",
            Category::NoFiles => "holds no files",
            Category::ParentImage(problem) => match problem {
                ParentProblem::Missing => "parent image missing",
                ParentProblem::Changed => "parent image changed after the snapshot",
                ParentProblem::Loop => "parent image loop",
                ParentProblem::TooLong => "parent chain too long",
                ParentProblem::Unreadable => "parent image cannot be read",
                ParentProblem::HasChildren => "image is the parent of another image",
            },
            Category::Incomplete => "parts missing",
            Category::SplitImage(problem) => match problem {
                SplitProblem::Missing => "split image part missing",
                SplitProblem::Size => "split image part of the wrong size",
                SplitProblem::TooMany => "split image has too many parts",
                SplitProblem::NotFile => "split image part is not a regular file",
                SplitProblem::NotFirst => "not the first part of a split image",
            },
        }
    }

    /// A plain-text report in English, for a bug report or for implementing
    /// what is missing.
    pub fn report(&self) -> String {
        use std::fmt::Write as _;
        let mut out = format!("lcmd {}\n", env!("CARGO_PKG_VERSION"));
        if let Some(image) = &self.image {
            let _ = writeln!(out, "Image: {} ({})", image.format, image.kind);
            for fact in &image.facts {
                let _ = writeln!(out, "  {}: {}", fact.label, fact.value);
            }
            if let Some(size) = image.virtual_size {
                let _ = writeln!(out, "  Virtual size: {size} bytes");
            }
        }
        if let Some(partition) = &self.partition {
            let table = match partition.table {
                Scheme::Mbr => "MBR",
                Scheme::Gpt => "GPT",
            };
            let _ = write!(
                out,
                "Partition: {} ({table}), type {}",
                partition.number, partition.type_id
            );
            if let Some(name) = partition.type_name {
                let _ = write!(out, " ({name})");
            }
            out.push('\n');
            if let Some(name) = &partition.name {
                let _ = writeln!(out, "  Name: {name}");
            }
            if let Some(attributes) = partition.attributes {
                let _ = writeln!(out, "  Attributes: 0x{attributes:016X}");
            }
            let _ = writeln!(
                out,
                "  Start: {} bytes, size: {} bytes{}",
                partition.start,
                partition.size,
                if partition.beyond_end {
                    " (extends past the end of the image)"
                } else {
                    ""
                }
            );
        } else if let Some(layer) = &self.layer {
            let _ = writeln!(out, "Volume: {layer}");
        } else if self.scope == Scope::Volume {
            out.push_str("Partition: none (the whole disk is one volume)\n");
        }
        if self.scope == Scope::Volume {
            let _ = write!(
                out,
                "File system: {}",
                self.file_system.unwrap_or("unknown")
            );
            if let Some(driver) = self.driver {
                let _ = write!(out, " (driver {driver})");
            }
            out.push('\n');
            for evidence in &self.evidence {
                let _ = writeln!(
                    out,
                    "  Signature: {} {} at offset {}",
                    evidence.name,
                    hex(&evidence.bytes),
                    evidence.offset
                );
            }
            if self.file_system.is_none() {
                if self.blank {
                    out.push_str("  The first 4 KiB are all zero\n");
                }
                let _ = writeln!(out, "  First bytes: {}", hex(&self.first_bytes));
                let list: Vec<String> = self
                    .probed
                    .iter()
                    .map(|probed| format!("{} at {}", probed.name, probed.offset))
                    .collect();
                let _ = writeln!(out, "  Signatures probed: {}", list.join(", "));
            }
        }
        for fact in &self.facts {
            let _ = writeln!(out, "  {}: {}", fact.label, fact.value);
        }
        let _ = writeln!(out, "Blocked by: {}", self.category_word());
        for item in &self.items {
            match &item.value {
                Some(value) => {
                    let _ = writeln!(out, "  - {}: {value}", item.name);
                }
                None => {
                    let _ = writeln!(out, "  - {}", item.name);
                }
            }
        }
        let _ = writeln!(out, "Reader message: {}", self.message);
        out
    }
}
