//! The page that replaces the error page when a partition of a disk image (or
//! the whole image) cannot be browsed: a title naming the cause, the reader's
//! own message, and the facts in groups of selectable rows (the image, the
//! partition, the file system with the signatures found and the fields of
//! its superblock, and what blocks reading with the raw values), a "Copy
//! details" button for a plain-text report, and "Retry" only for errors that
//! can change. The content is built from a core `VolumeDiagnosis`; the
//! rows are described as data first (`groups`) so they can be tested.
use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::vfs::archive::vdisk::{Scheme, VolumeDiagnosis, hex};
use libadwaita as adw;

use crate::i18n::{Fill, gettext};
use crate::properties::{group, info_row};
use crate::viewer::metadata_view::exact_and_formatted;

/// One row of the page: a stable name (for tests and assistive technology), a
/// title and a value.
pub(crate) struct Row {
    pub name: String,
    pub title: String,
    pub value: String,
}

/// A titled group of rows.
pub(crate) struct Group {
    pub title: String,
    pub rows: Vec<Row>,
}

fn row(name: impl Into<String>, title: impl Into<String>, value: impl Into<String>) -> Row {
    Row {
        name: name.into(),
        title: title.into(),
        value: value.into(),
    }
}

/// A widget name part from a label: lowercase letters and digits, dashes.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

fn image_group(diagnosis: &VolumeDiagnosis) -> Option<Group> {
    let image = diagnosis.image.as_ref()?;
    let mut rows = vec![
        row("format", gettext("Format"), gettext(image.format)),
        row("kind", gettext("Kind"), image.kind),
    ];
    for fact in &image.facts {
        rows.push(row(
            format!("fact-{}", slug(fact.label)),
            gettext(fact.label),
            fact.value.clone(),
        ));
    }
    if let Some(size) = image.virtual_size {
        rows.push(row(
            "virtual-size",
            gettext("Virtual size"),
            exact_and_formatted(size),
        ));
    }
    Some(Group {
        title: gettext("Disk image"),
        rows,
    })
}

fn partition_group(diagnosis: &VolumeDiagnosis) -> Option<Group> {
    let partition = diagnosis.partition.as_ref()?;
    let table = match partition.table {
        Scheme::Mbr => "MBR",
        Scheme::Gpt => "GPT",
    };
    let mut rows = vec![row(
        "number",
        gettext("Partition"),
        format!("{} ({table})", partition.number),
    )];
    let kind = match partition.type_name {
        Some(name) => format!("{} ({})", gettext(name), partition.type_id),
        None => partition.type_id.clone(),
    };
    rows.push(row("type", gettext("Type"), kind));
    if let Some(name) = &partition.name {
        rows.push(row("name", gettext("Name"), name.clone()));
    }
    if let Some(attributes) = partition.attributes {
        rows.push(row(
            "attributes",
            gettext("Attributes"),
            format!("0x{attributes:016X}"),
        ));
    }
    rows.push(row(
        "start",
        gettext("Start"),
        format!("{} bytes", partition.start),
    ));
    rows.push(row(
        "size",
        gettext("Size"),
        exact_and_formatted(partition.size),
    ));
    if partition.beyond_end {
        rows.push(row(
            "beyond-end",
            gettext("Extent"),
            gettext("extends past the end of the disk image"),
        ));
    }
    Some(Group {
        title: gettext("Partition"),
        rows,
    })
}

fn file_system_group(diagnosis: &VolumeDiagnosis) -> Group {
    let mut rows = Vec::new();
    if let Some(layer) = &diagnosis.layer {
        // The logical volume of a volume group the file system is on.
        rows.push(row("volume", gettext("Volume"), layer.clone()));
    }
    rows.push(row(
        "name",
        gettext("File system"),
        diagnosis.file_system_text(),
    ));
    if let Some(driver) = diagnosis.driver {
        rows.push(row("driver", gettext("Reader"), driver));
    }
    for (index, evidence) in diagnosis.evidence.iter().enumerate() {
        rows.push(row(
            format!("signature-{index}"),
            gettext("Signature"),
            // Translators: {name} is a file system, {bytes} hexadecimal bytes
            // such as "53 EF", {offset} a byte offset in the volume.
            gettext("{name}: {bytes} at byte {offset}").fill(&[
                ("name", &evidence.name),
                ("bytes", &hex(&evidence.bytes)),
                ("offset", &evidence.offset),
            ]),
        ));
    }
    if diagnosis.file_system.is_none() {
        if diagnosis.blank {
            rows.push(row(
                "blank",
                gettext("Contents"),
                gettext("the first 4 KiB are all zero"),
            ));
        }
        if !diagnosis.first_bytes.is_empty() {
            rows.push(row(
                "first-bytes",
                gettext("First bytes"),
                hex(&diagnosis.first_bytes),
            ));
        }
        let probed: Vec<String> = diagnosis
            .probed
            .iter()
            .map(|probed| format!("{} @ {}", probed.name, probed.offset))
            .collect();
        if !probed.is_empty() {
            rows.push(row(
                "probed",
                gettext("Signatures looked for"),
                probed.join(", "),
            ));
        }
    }
    for fact in &diagnosis.facts {
        rows.push(row(
            format!("fact-{}", slug(fact.label)),
            gettext(fact.label),
            fact.value.clone(),
        ));
    }
    Group {
        title: gettext("Volume"),
        rows,
    }
}

fn blocking_group(diagnosis: &VolumeDiagnosis) -> Option<Group> {
    if diagnosis.items.is_empty() {
        return None;
    }
    // Names and values are the format's own: never translated.
    let rows = diagnosis
        .items
        .iter()
        .map(|item| {
            row(
                format!("item-{}", slug(&item.name)),
                item.name.clone(),
                item.value.clone().unwrap_or_default(),
            )
        })
        .collect();
    Some(Group {
        title: diagnosis.category_text(),
        rows,
    })
}

/// The groups of the page, in order: what blocks reading, the volume, the
/// partition and the image.
pub(crate) fn groups(diagnosis: &VolumeDiagnosis) -> Vec<Group> {
    let mut groups = Vec::new();
    groups.extend(blocking_group(diagnosis));
    if diagnosis.scope == lcmd_core::vfs::archive::vdisk::Scope::Volume {
        groups.push(file_system_group(diagnosis));
    }
    groups.extend(partition_group(diagnosis));
    groups.extend(image_group(diagnosis));
    groups
}

/// Shows `diagnosis` in the page widgets: the status page, the box the groups
/// go in and the retry button.
pub(crate) fn fill(
    page: &adw::StatusPage,
    boxed: &gtk::Box,
    retry: &gtk::Button,
    diagnosis: &VolumeDiagnosis,
) {
    page.set_title(&diagnosis.title());
    // The description is markup, the message may quote a name.
    page.set_description(Some(&gtk::glib::markup_escape_text(&diagnosis.message)));
    while let Some(child) = boxed.first_child() {
        boxed.remove(&child);
    }
    for found in groups(diagnosis) {
        let group = group(&found.title, None);
        for found in found.rows {
            let row = info_row(&found.title, &found.value);
            row.set_widget_name(&format!("diagnosis-{}", found.name));
            group.add(&row);
        }
        boxed.append(&group);
    }
    retry.set_visible(diagnosis.retry_helps());
}
