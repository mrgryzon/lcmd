//! The look of the trash panel: the columns of its listing.
//!
//! The trash is the location `trash:///` ([`lcmd_core::trash`]). Its panel shows
//! name, size, the folder each item was deleted from and when, whatever view mode the
//! tab has; the tab's own mode comes back when the panel leaves the trash.

use lcmd_core::{ColumnConfig, ViewModeConfig};

/// The id the panel's column configuration is remembered under while it shows the
/// trash; it is not a configured view mode.
pub(crate) const MODE_ID: &str = "trash";

/// The columns of the trash panel: name, size, the original folder and the
/// deletion date.
pub(crate) fn mode() -> ViewModeConfig {
    // Without widths: the columns adapt to the panel, and Original location
    // shares the free width with Name.
    let column = |id: &str| ColumnConfig {
        id: id.to_owned(),
        width: 0,
        ..ColumnConfig::default()
    };
    ViewModeConfig {
        id: MODE_ID.to_owned(),
        name: String::new(),
        kind: "columns".to_owned(),
        columns: vec![
            column("name"),
            column("size"),
            column("origin"),
            column("deleted"),
        ],
        ..ViewModeConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trash_view_lists_name_size_origin_and_deletion_date() {
        let ids: Vec<_> = mode().columns.iter().map(|c| c.id.clone()).collect();
        assert_eq!(ids, ["name", "size", "origin", "deleted"]);
        assert!(mode().columns.iter().all(|column| column.visible));
    }
}
