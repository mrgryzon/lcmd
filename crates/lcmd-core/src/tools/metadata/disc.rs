//! Disc and disk images (ISO 9660, UDF, CUE/BIN, floppy and virtual disk
//! images): what the image is, its volume or tracks, its partitions and the
//! first entries of its root. The archive layer does the reading
//! ([`crate::vfs::archive::summary`]: headers and tables only, the readers
//! of the archive formats); this module turns its summary into groups.
use std::io::{self, Seek, SeekFrom};

use crate::i18n::{Fill, gettext, ngettext};
use crate::n_;
use crate::vfs::archive::iso::{IsoSummary, IsoTime, NameSource, RootEntry};
use crate::vfs::archive::summary::{
    DiscSummary, DiskSummary, ImageSummary, SummaryInput, TrackSummary, VolumeSummary, summarize,
};
use crate::vfs::archive::vdisk::{Scheme, VolumeDiagnosis, hex};

use super::{
    Budget, Extras, Metadata, MetadataDateTime, MetadataGroup, MetadataKind, MetadataValue,
};

/// The bytes an image may read: headers and tables, and the block table of
/// a large dynamic disk (at most 64 MiB of it).
const IMAGE_READ_BYTES: u64 = 80 * 1024 * 1024;
/// How many entries of the root folder are listed.
const MAX_CONTENTS: usize = 20;

/// Extensions of files that are tried as images before anything else (their
/// content can look like other formats: a hybrid ISO starts with boot code).
pub(super) fn named_like_image(extension: &str) -> bool {
    matches!(
        extension,
        "iso"
            | "img"
            | "bin"
            | "cue"
            | "vhd"
            | "vhdx"
            | "vmdk"
            | "vdi"
            | "qcow2"
            | "raw"
            | "ima"
            | "flp"
            | "dsk"
            | "vfd"
            | "squashfs"
            | "sqfs"
    )
}

/// Describes the image in `source`, if it is one.
pub(super) fn extract(
    source: &mut Budget<'_>,
    name_hint: &str,
    extras: &Extras<'_>,
) -> io::Result<Option<Metadata>> {
    source.allow(IMAGE_READ_BYTES);
    let size = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let input = SummaryInput {
        name: name_hint,
        path: extras.path,
        cancel: extras.cancel,
        max_contents: MAX_CONTENTS,
    };
    Ok(summarize(source, size, &input)?.map(|summary| metadata(&summary, size)))
}

fn metadata(summary: &ImageSummary, stored: u64) -> Metadata {
    match summary {
        ImageSummary::Disc(disc) => {
            let mut groups = Vec::new();
            groups.push(disc_group(disc));
            groups.push(tracks_group(&disc.tracks));
            if let Some(iso) = &disc.iso {
                groups.push(contents_group(&iso.root, iso.root_total));
            }
            Metadata {
                kind: MetadataKind::DiscImage,
                groups: groups
                    .into_iter()
                    .filter(|group| !group.fields.is_empty())
                    .collect(),
            }
        }
        ImageSummary::Disk(disk) => Metadata {
            kind: MetadataKind::DiskImage,
            groups: [
                disk_group(disk, stored),
                chain_group(disk, stored),
                partitions_group(disk),
                diagnosis_group(disk),
                contents_group(&disk.contents, disk.contents_total),
            ]
            .into_iter()
            .filter(|group| !group.fields.is_empty())
            .collect(),
        },
    }
}

fn date(time: IsoTime) -> MetadataValue {
    MetadataValue::DateTime(MetadataDateTime {
        year: time.year,
        month: time.month,
        day: time.day,
        hour: time.hour,
        minute: time.minute,
        second: time.second,
        offset: Some(time.offset),
    })
}

fn disc_group(disc: &DiscSummary) -> MetadataGroup {
    let mut group = MetadataGroup::new(n_!("Disc image"));
    group.push_text("disc.format", n_!("Format"), &gettext(&disc.format));
    match disc.udf {
        Some("NSR02") => group.push_text(
            "disc.udf",
            n_!("UDF standard"),
            &gettext("NSR02 (ECMA-167, 2nd edition)"),
        ),
        Some("NSR03") => group.push_text(
            "disc.udf",
            n_!("UDF standard"),
            &gettext("NSR03 (ECMA-167, 3rd edition)"),
        ),
        _ => {}
    }
    if let Some(iso) = &disc.iso {
        iso_fields(&mut group, iso);
    }
    if let Some(title) = &disc.title {
        group.push_text("disc.title", n_!("Title"), title);
    }
    if let Some(performer) = &disc.performer {
        group.push_text("disc.performer", n_!("Performer"), performer);
    }
    if let Some(reason) = &disc.failure {
        group.push_text("disc.failure", n_!("Cannot be opened"), reason);
    }
    group
}

fn iso_fields(group: &mut MetadataGroup, iso: &IsoSummary) {
    let mut features = vec![gettext("ISO 9660")];
    if iso.names == NameSource::RockRidge {
        features.push(gettext("Rock Ridge"));
    }
    if iso.joliet {
        features.push(gettext("Joliet"));
    }
    if iso.bootable {
        features.push(gettext("El Torito (bootable)"));
    }
    group.push_text("disc.features", n_!("File system"), &features.join(", "));
    let text = [
        ("disc.label", n_!("Volume label"), &iso.label),
        ("disc.system", n_!("System identifier"), &iso.system_id),
        ("disc.volume_set", n_!("Volume set"), &iso.volume_set_id),
        ("disc.publisher", n_!("Publisher"), &iso.publisher),
        ("disc.preparer", n_!("Data preparer"), &iso.preparer),
        ("disc.application", n_!("Application"), &iso.application),
    ];
    for (key, label, value) in text {
        if let Some(value) = value {
            group.push_text(key, label, value);
        }
    }
    if iso.volume_bytes > 0 {
        group.push(
            "disc.size",
            n_!("File system size"),
            MetadataValue::Size(iso.volume_bytes),
        );
    }
    if let Some(time) = iso.created {
        group.push("disc.created", n_!("Created"), date(time));
    }
    if let Some(time) = iso.modified {
        group.push("disc.modified", n_!("Modified"), date(time));
    }
}

/// A track length as `m:ss.hh` (minutes may pass 59), the same for every track.
fn track_length(length: std::time::Duration) -> String {
    let seconds = length.as_secs();
    format!(
        "{}:{:02}.{:02}",
        seconds / 60,
        seconds % 60,
        length.subsec_millis() / 10
    )
}

fn tracks_group(tracks: &[TrackSummary]) -> MetadataGroup {
    let mut group = MetadataGroup::new(n_!("Tracks"));
    for track in tracks {
        let mode = if track.audio {
            gettext("Audio")
        } else {
            track.mode.to_owned()
        };
        let mut parts = vec![mode];
        if let Some(length) = track.length {
            parts.push(track_length(length));
        }
        let name = match (&track.performer, &track.title) {
            (Some(performer), Some(title)) => Some(format!("{performer} – {title}")),
            (Some(text), None) | (None, Some(text)) => Some(text.clone()),
            (None, None) => None,
        };
        parts.extend(name);
        parts.extend(track.file.clone());
        group.push_row(
            format!("track.{}", track.number),
            // Translators: {number} is the number of a track of a CD.
            gettext("Track {number}").fill(&[("number", &track.number)]),
            MetadataValue::Text(super::clean_text(&parts.join(" – "))),
        );
    }
    group
}

fn disk_group(disk: &DiskSummary, stored: u64) -> MetadataGroup {
    let mut group = MetadataGroup::new(n_!("Disk image"));
    group.push_text("disk.format", n_!("Format"), &gettext(&disk.format));
    let info = &disk.container;
    if let Some(version) = &info.version {
        group.push_text("disk.version", n_!("Version"), version);
    }
    if let Some(variant) = &info.variant {
        group.push_text("disk.variant", n_!("Type"), &gettext(variant));
    }
    if let Some(size) = disk.virtual_size {
        group.push("disk.size", n_!("Virtual size"), MetadataValue::Size(size));
    }
    group.push(
        "disk.stored",
        n_!("Size of the file"),
        MetadataValue::Size(stored),
    );
    if let Some(block) = info.block_bytes.filter(|block| *block > 0) {
        group.push("disk.block", n_!("Block size"), MetadataValue::Size(block));
    }
    if let Some(method) = info.compression {
        group.push_text("disk.compression", n_!("Compression"), &gettext(method));
    }
    if !info.notes.is_empty() {
        let notes: Vec<String> = info.notes.iter().map(|note| gettext(note)).collect();
        group.push_text("disk.flags", n_!("Flags"), &notes.join(", "));
    }
    if let Some(parent) = &info.parent {
        group.push_text("disk.parent", n_!("Parent image"), parent);
    }
    match disk.scheme {
        Some(Scheme::Mbr) => group.push_text("disk.table", n_!("Partition table"), "MBR"),
        Some(Scheme::Gpt) => group.push_text("disk.table", n_!("Partition table"), "GPT"),
        None => {}
    }
    if let Some(guid) = &disk.guid {
        group.push_text("disk.guid", n_!("Disk GUID"), guid);
    }
    if let Some(reason) = &disk.failure {
        group.push_text("disk.failure", n_!("Cannot be opened"), reason);
    }
    if let Some(diagnosis) = &disk.diagnosis {
        group.push_row(
            "disk.cause".to_owned(),
            gettext("Cause"),
            MetadataValue::Text(diagnosis.title()),
        );
        diagnosis_rows(&mut group, "disk", diagnosis);
    }
    group
}

/// The parent chain of a differencing image, the image itself first: the
/// format, file, size and identity of each.
fn chain_group(disk: &DiskSummary, stored: u64) -> MetadataGroup {
    let mut group = MetadataGroup::new(n_!("Image chain"));
    if disk.chain.is_empty() {
        return group;
    }
    group.push_row(
        "chain.0".to_owned(),
        gettext("This image"),
        MetadataValue::SizedText {
            text: gettext(&disk.format),
            size: stored,
            used: None,
        },
    );
    for (index, entry) in disk.chain.iter().enumerate() {
        let mut parts = vec![entry.path.display().to_string(), gettext(entry.format)];
        parts.extend(entry.identity.as_ref().map(ToString::to_string));
        let number = index + 1;
        group.push_row(
            format!("chain.{number}"),
            // Translators: {number} counts the parent images of a disk
            // image: 1 is its parent, 2 the parent's parent.
            gettext("Parent {number}").fill(&[("number", &number)]),
            MetadataValue::SizedText {
                text: super::clean_text(&parts.join(" – ")),
                size: entry.file_size,
                used: None,
            },
        );
    }
    group
}

/// The partitions that cannot be browsed, each with what blocks it: the cause,
/// the file system's fields and the unsupported features with their values.
fn diagnosis_group(disk: &DiskSummary) -> MetadataGroup {
    let mut group = MetadataGroup::new(n_!("Partitions that cannot be opened"));
    for (index, volume) in disk.volumes.iter().enumerate() {
        let Some(diagnosis) = &volume.diagnosis else {
            continue;
        };
        let (prefix, label) = match volume.number {
            Some(number) => (
                format!("diagnosis.{number}"),
                // Translators: {number} is the number of a partition of a disk.
                gettext("Partition {number}").fill(&[("number", &number)]),
            ),
            None => (format!("diagnosis.{index}"), gettext("Whole disk")),
        };
        group.push_row(
            prefix.clone(),
            label,
            MetadataValue::Text(super::clean_text(&diagnosis.title())),
        );
        diagnosis_rows(&mut group, &prefix, diagnosis);
    }
    group
}

/// The rows of one diagnosis: signatures, fields and blocking items. Names of
/// features and their values are the format's own and stay untranslated.
fn diagnosis_rows(group: &mut MetadataGroup, prefix: &str, diagnosis: &VolumeDiagnosis) {
    for (index, evidence) in diagnosis.evidence.iter().enumerate() {
        group.push_row(
            format!("{prefix}.signature.{index}"),
            gettext("Signature"),
            MetadataValue::Text(format!(
                "{} {} @ {}",
                evidence.name,
                hex(&evidence.bytes),
                evidence.offset
            )),
        );
    }
    if diagnosis.file_system.is_none() && !diagnosis.first_bytes.is_empty() {
        group.push_row(
            format!("{prefix}.first_bytes"),
            gettext("First bytes"),
            MetadataValue::Text(hex(&diagnosis.first_bytes)),
        );
    }
    for (index, fact) in diagnosis.facts.iter().enumerate() {
        group.push_row(
            format!("{prefix}.fact.{index}"),
            gettext(fact.label),
            MetadataValue::Text(super::clean_text(&fact.value)),
        );
    }
    for (index, item) in diagnosis.items.iter().enumerate() {
        group.push_row(
            format!("{prefix}.item.{index}"),
            super::clean_text(&item.name),
            MetadataValue::Text(item.value.clone().unwrap_or_default()),
        );
    }
}

fn partitions_group(disk: &DiskSummary) -> MetadataGroup {
    let mut group = MetadataGroup::new(n_!("Partitions"));
    for (index, volume) in disk.volumes.iter().enumerate() {
        let (key, label) = match volume.number {
            Some(number) => (
                format!("partition.{number}"),
                // Translators: {number} is the number of a partition of a disk.
                gettext("Partition {number}").fill(&[("number", &number)]),
            ),
            None => (format!("partition.{index}"), gettext("Whole disk")),
        };
        group.push_row(key, label, partition_value(volume));
    }
    group
}

fn partition_value(volume: &VolumeSummary) -> MetadataValue {
    let mut parts: Vec<String> = Vec::new();
    parts.extend(volume.name.clone());
    parts.push(volume.file_system.clone());
    // The encryption of a locked volume: "Windows 7 or later; AES-XTS 128-bit;
    // password, recovery password".
    let encryption: Vec<&str> = volume
        .encryption
        .iter()
        .filter(|fact| fact.label != "Sector size")
        .map(|fact| fact.value.as_str())
        .collect();
    if !encryption.is_empty() {
        parts.push(encryption.join("; "));
    }
    parts.extend(volume.label.as_ref().map(|label| format!("“{label}”")));
    if let Some(reason) = &volume.unreadable {
        parts.push(reason.clone());
    }
    parts.extend(volume.notes.iter().cloned());
    MetadataValue::SizedText {
        text: super::clean_text(&parts.join(" – ")),
        size: volume.size,
        used: volume.used.map(|(used, _)| used),
    }
}

fn contents_group(root: &[RootEntry], total: usize) -> MetadataGroup {
    let mut group = MetadataGroup::new(n_!("Contents"));
    // Folders first, then by name as the panels order them.
    let names = crate::name_order::NameOrder::current();
    let mut root: Vec<&RootEntry> = root.iter().collect();
    root.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| names.compare_names(&a.name, &b.name, true))
    });
    for (index, entry) in root.iter().enumerate() {
        let key = format!("contents.{index}");
        if entry.is_dir {
            group.push_row(
                key,
                gettext("Folder"),
                MetadataValue::Text(super::clean_text(&entry.name)),
            );
        } else {
            group.push_row(
                key,
                gettext("File"),
                MetadataValue::SizedText {
                    text: super::clean_text(&entry.name),
                    size: entry.size,
                    used: None,
                },
            );
        }
    }
    let more = total.saturating_sub(root.len());
    if more > 0 {
        group.push_row(
            "contents.more".to_owned(),
            gettext("More entries"),
            MetadataValue::Text(ngettext(
                "and {n} more",
                "and {n} more",
                u64::try_from(more).unwrap_or(u64::MAX),
            )),
        );
    }
    group
}

#[cfg(test)]
mod chain_tests {
    use std::path::PathBuf;

    use super::*;
    use crate::vfs::archive::vdisk::{ChainEntry, ContainerInfo, Identity};

    /// A differencing image lists itself, then its parents, the nearest first
    /// (format, file, size and identity).
    #[test]
    fn the_chain_lists_the_image_and_its_parents() {
        let parent = |name: &str, size: u64, identity: Option<Identity>| ChainEntry {
            format: "VHD disk image",
            kind: "archive/vhd",
            path: PathBuf::from(name),
            file_size: size,
            disk_size: 1 << 20,
            identity,
        };
        let disk = DiskSummary {
            format: "VHD disk image".into(),
            container: ContainerInfo::default(),
            virtual_size: Some(1 << 20),
            scheme: None,
            guid: None,
            volumes: Vec::new(),
            contents: Vec::new(),
            contents_total: 0,
            failure: None,
            diagnosis: None,
            chain: vec![
                parent("/vm/mid.vhd", 4096, Some(Identity::new("UUID", "1234"))),
                parent("/vm/base.vhd", 8192, None),
            ],
        };
        let metadata = metadata(&ImageSummary::Disk(disk), 2048);
        let text = |key: &str| {
            metadata
                .field(key)
                .unwrap_or_else(|| panic!("no {key}"))
                .value
                .display(|bytes| format!("{bytes} B"))
        };
        assert!(
            text("chain.0").contains("VHD disk image"),
            "{}",
            text("chain.0")
        );
        assert!(text("chain.0").contains("2048 B"), "{}", text("chain.0"));
        assert!(text("chain.1").contains("/vm/mid.vhd – VHD disk image – UUID 1234"));
        assert!(text("chain.1").contains("4096 B"));
        assert!(text("chain.2").contains("/vm/base.vhd"));
        assert!(metadata.field("chain.3").is_none());
        // Images without parents have no chain group.
        let metadata = super::metadata(&metadata_summary(), 2048);
        assert!(metadata.field("chain.0").is_none());
    }

    fn metadata_summary() -> ImageSummary {
        ImageSummary::Disk(DiskSummary {
            format: "Raw disk image".into(),
            container: ContainerInfo::default(),
            virtual_size: None,
            scheme: None,
            guid: None,
            volumes: Vec::new(),
            contents: Vec::new(),
            contents_total: 0,
            failure: None,
            diagnosis: None,
            chain: Vec::new(),
        })
    }
}
