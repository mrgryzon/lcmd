pub type ViewModeId = String;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewKind {
    Brief,
    #[default]
    Columns,
    Thumbnails,
    /// Parent, current and preview columns side by side.
    Miller,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewModeDef {
    pub id: ViewModeId,
    pub name: String,
    pub kind: ViewKind,
    pub columns: Vec<ColumnDef>,
}

impl Default for ViewModeDef {
    fn default() -> Self {
        Self {
            id: "full".to_owned(),
            name: "Full".to_owned(),
            kind: ViewKind::Columns,
            columns: vec![ColumnDef::new("name", 0, true)],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnDef {
    pub id: String,
    pub width: u32,
    pub visible: bool,
    /// The least panel width that shows the column; 0 never hides it.
    pub hide_below: u32,
}

impl ColumnDef {
    pub fn new(id: impl Into<String>, width: u32, visible: bool) -> Self {
        Self {
            id: id.into(),
            width,
            visible,
            hide_below: 0,
        }
    }
}

/// The id of the column that a narrow panel never hides.
const NAME_COLUMN: &str = "name";

/// Whether a panel `panel_width` logical pixels wide has room for the column
/// `id` with the threshold `hide_below`. The Name column always has.
#[must_use]
pub fn column_fits(id: &str, hide_below: u32, panel_width: u32) -> bool {
    id == NAME_COLUMN || panel_width >= hide_below
}

/// The ids of the columns a panel `panel_width` wide shows, in their order:
/// those that are switched on and have room.
#[must_use]
pub fn visible_columns(columns: &[ColumnDef], panel_width: u32) -> Vec<&str> {
    columns
        .iter()
        .filter(|column| column.visible && column_fits(&column.id, column.hide_below, panel_width))
        .map(|column| column.id.as_str())
        .collect()
}

/// The width a column takes in a panel, next to the Name column.
#[derive(Clone, Copy, Debug)]
pub struct ColumnRoom<'a> {
    pub id: &'a str,
    pub hide_below: u32,
    /// Its width while the panel has room.
    pub full: u32,
    /// Its width once the panel is too narrow: no wider than its content, and
    /// `full` for a width the user set.
    pub compact: u32,
}

/// How the columns give way to the Name column in a narrow panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnFit {
    /// The columns take their compact widths.
    pub compact: bool,
    /// The ids of the columns without room.
    pub hidden: Vec<String>,
}

/// Columns without a threshold give way in this order; a custom column comes
/// before all of them, the size after them, and last what its listing is about:
/// the original location in the trash, the group number of a duplicate search,
/// sender, subject and date of messages (their names say nothing).
const GIVE_WAY: [&str; 7] = [
    "comment", "owner", "attrs", "git", "modified", "deleted", "ext",
];

fn give_way_rank(id: &str) -> usize {
    match id {
        "size" => GIVE_WAY.len() + 1,
        "origin" | crate::duplicates::GROUP_COLUMN => GIVE_WAY.len() + 2,
        _ if crate::custom_columns::MESSAGE_COLUMNS.contains(&id) => GIVE_WAY.len() + 2,
        _ => GIVE_WAY
            .iter()
            .position(|other| *other == id)
            .map_or(0, |position| position + 1),
    }
}

/// Lets `columns` make room for a Name column of `name` pixels in a panel
/// `panel_width` pixels wide: first they shrink to their compact widths, then
/// they disappear one after another, those with the higher `hide_below` first.
#[must_use]
pub fn narrow_columns(columns: &[ColumnRoom<'_>], name: u32, panel_width: u32) -> ColumnFit {
    let total = |width: fn(&ColumnRoom<'_>) -> u32| {
        columns
            .iter()
            .fold(name, |sum, column| sum.saturating_add(width(column)))
    };
    let mut fit = ColumnFit::default();
    if total(|column| column.full) <= panel_width {
        return fit;
    }
    fit.compact = true;
    let mut taken = total(|column| column.compact);
    // Among equals the rightmost goes first.
    let mut order: Vec<&ColumnRoom<'_>> = columns.iter().rev().collect();
    order.sort_by_key(|column| {
        (
            std::cmp::Reverse(column.hide_below),
            give_way_rank(column.id),
        )
    });
    for column in order {
        if taken <= panel_width {
            break;
        }
        taken = taken.saturating_sub(column.compact);
        fit.hidden.push(column.id.to_owned());
    }
    fit
}

impl From<&crate::ViewModeConfig> for ViewModeDef {
    fn from(config: &crate::ViewModeConfig) -> Self {
        Self {
            id: config.id.clone(),
            name: config.name.clone(),
            kind: match config.kind.as_str() {
                "brief" => ViewKind::Brief,
                "thumbnails" => ViewKind::Thumbnails,
                "miller" => ViewKind::Miller,
                _ => ViewKind::Columns,
            },
            columns: config
                .columns
                .iter()
                .map(|column| ColumnDef {
                    hide_below: column.hide_below,
                    ..ColumnDef::new(&column.id, column.width, column.visible)
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miller_kind_comes_from_config() {
        let config: crate::Config = toml::from_str(
            r#"
                    [[view_modes]]
                    id = "miller"
                    name = "Miller columns"
                    kind = "miller"
                    "#,
        )
        .unwrap();
        assert_eq!(
            ViewModeDef::from(&config.view_modes[0]).kind,
            ViewKind::Miller
        );
    }

    #[test]
    fn a_narrow_panel_shows_only_the_columns_with_room() {
        let column = |id: &str, visible, hide_below| ColumnDef {
            hide_below,
            ..ColumnDef::new(id, 0, visible)
        };
        let columns = [
            column("name", true, 900),
            column("size", true, 0),
            column("modified", true, 500),
            column("owner", true, 700),
            column("git", false, 0),
            column("comment", false, 100),
        ];
        let all = ["name", "size", "modified", "owner"];
        for (width, shown) in [
            // Before the first layout the width is unknown.
            (0, &all[..2]),
            (499, &all[..2]),
            (500, &all[..3]),
            (699, &all[..3]),
            (700, &all[..]),
            (u32::MAX, &all[..]),
        ] {
            assert_eq!(visible_columns(&columns, width), shown, "{width} px");
        }
    }

    #[test]
    fn thresholds_are_read_and_only_written_when_set() {
        let config: crate::Config = toml::from_str(
            r#"
                    [[view_modes]]
                    id = "custom"
                    columns = [{ id = "name" }, { id = "owner", hide_below = 700 }]
                    "#,
        )
        .unwrap();
        let columns = ViewModeDef::from(&config.view_modes[0]).columns;
        assert_eq!(columns[0].hide_below, 0);
        assert_eq!(columns[1].hide_below, 700);
        let written = toml::to_string(&config.view_modes[0]).unwrap();
        assert_eq!(written.matches("hide_below = 700").count(), 1, "{written}");
        assert_eq!(written.matches("hide_below").count(), 1, "{written}");
    }

    #[test]
    fn configured_columns_preserve_order_width_and_visibility() {
        let config: crate::Config = toml::from_str(
            r#"
                    [[view_modes]]
                    id = "custom"
                    name = "Custom"
                    kind = "columns"
                    columns = [
                        { id = "size", width = 145 },
                        { id = "name", width = 240 },
                        { id = "ext", width = 80, visible = false },
                    ]
                    "#,
        )
        .unwrap();
        let mode = ViewModeDef::from(&config.view_modes[0]);
        assert_eq!(mode.id, "custom");
        assert_eq!(mode.kind, ViewKind::Columns);
        assert_eq!(
            mode.columns,
            vec![
                ColumnDef::new("size", 145, true),
                ColumnDef::new("name", 240, true),
                ColumnDef::new("ext", 80, false),
            ]
        );
    }

    fn room(id: &str, hide_below: u32, full: u32, compact: u32) -> ColumnRoom<'_> {
        ColumnRoom {
            id,
            hide_below,
            full,
            compact,
        }
    }

    #[test]
    fn columns_shrink_first_and_then_leave_in_order() {
        let columns = [
            room("size", 0, 80, 70),
            room("modified", 0, 150, 130),
            room("attrs", 0, 60, 50),
            room("custom:a", 0, 90, 90),
        ];
        let fit = |width| narrow_columns(&columns, 100, width);
        assert_eq!(fit(480), ColumnFit::default());
        assert!(fit(479).compact);
        assert_eq!(fit(479).hidden, Vec::<String>::new());
        assert_eq!(fit(440).hidden, Vec::<String>::new());
        assert_eq!(fit(439).hidden, ["custom:a"]);
        assert_eq!(fit(349).hidden, ["custom:a", "attrs"]);
        assert_eq!(fit(299).hidden, ["custom:a", "attrs", "modified"]);
        assert_eq!(fit(0).hidden, ["custom:a", "attrs", "modified", "size"]);
    }

    #[test]
    fn the_trash_keeps_the_original_location_to_the_end() {
        let columns = [
            room("size", 0, 80, 70),
            room("origin", 0, 200, 110),
            room("deleted", 0, 150, 130),
        ];
        assert_eq!(
            narrow_columns(&columns, 100, 410),
            ColumnFit {
                compact: true,
                hidden: Vec::new(),
            }
        );
        assert_eq!(narrow_columns(&columns, 100, 300).hidden, ["deleted"]);
        assert_eq!(
            narrow_columns(&columns, 100, 250).hidden,
            ["deleted", "size"]
        );
    }

    #[test]
    fn the_rightmost_of_equal_columns_leaves_first() {
        let columns = [room("custom:a", 0, 80, 80), room("custom:b", 0, 80, 80)];
        assert_eq!(narrow_columns(&columns, 100, 200).hidden, ["custom:b"]);
    }

    #[test]
    fn a_threshold_decides_which_column_leaves_first() {
        let columns = [room("size", 500, 80, 80), room("attrs", 0, 60, 60)];
        assert_eq!(narrow_columns(&columns, 100, 200).hidden, ["size"]);
    }

    proptest::proptest! {
        #[test]
        fn a_narrower_panel_never_shows_more(width in 0u32..800, less in 0u32..800) {
            let columns = [
                room("ext", 0, 70, 50),
                room("size", 300, 80, 70),
                room("modified", 0, 150, 130),
                room("owner", 700, 90, 90),
            ];
            let wide = narrow_columns(&columns, 110, width);
            let narrow = narrow_columns(&columns, 110, width.saturating_sub(less));
            proptest::prop_assert!(narrow.hidden.starts_with(&wide.hidden));
            proptest::prop_assert!(narrow.compact >= wide.compact);
        }
    }
}
