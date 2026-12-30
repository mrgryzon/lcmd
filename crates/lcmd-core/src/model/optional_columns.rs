//! Which columns a view lists, and the columns that can be added to one.
//!
//! Every view mode that shows columns lists the [`USUAL_COLUMNS`], shown or
//! not. Every other column (those of [`OPTIONAL_COLUMNS`], and the columns of
//! the user) is listed only while the view shows it: it is added to a view and
//! removed from it. In the configuration a removed column stays with
//! `visible = false`, so that it comes back with its width.

use crate::config::{ColumnConfig, ViewModeConfig};
use crate::custom_columns::MESSAGE_COLUMNS;
use crate::i18n::{gettext, pgettext};
use crate::{n_, nc_};

/// The columns every view lists, in the order of a new view.
pub const USUAL_COLUMNS: [&str; 5] = ["name", "ext", "size", "modified", "attrs"];

/// What the built-in columns that can be added are about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnGroup {
    Files,
    Git,
    Messages,
}

impl ColumnGroup {
    /// The groups, in the order they are offered in.
    pub const ALL: [Self; 3] = [Self::Files, Self::Git, Self::Messages];

    /// The translated heading of the group.
    #[must_use]
    pub fn title(self) -> String {
        match self {
            // Translators: heading above the columns about files: owner, comment.
            Self::Files => pgettext("column group", "Files"),
            // Translators: heading above the columns of the version control system Git.
            Self::Git => pgettext("column group", "Git"),
            Self::Messages => gettext("E-mail messages"),
        }
    }
}

/// A built-in column that a view shows only when the user adds it.
#[derive(Clone, Copy, Debug)]
pub struct OptionalColumn {
    /// The id in a view mode's `columns`.
    pub id: &'static str,
    pub group: ColumnGroup,
    header: &'static str,
    description: &'static str,
}

impl OptionalColumn {
    /// The translated header of the column.
    #[must_use]
    pub fn title(&self) -> String {
        pgettext("column header", self.header)
    }

    /// One translated sentence about what the column shows.
    #[must_use]
    pub fn description(&self) -> String {
        gettext(self.description)
    }
}

/// The built-in columns that can be added to a view. A new one is one more
/// entry here.
pub const OPTIONAL_COLUMNS: &[OptionalColumn] = &[
    OptionalColumn {
        id: crate::owner::COLUMN_ID,
        group: ColumnGroup::Files,
        // Translators: column header for the user who owns a file or folder.
        header: nc_!("column header", "Owner"),
        description: n_!("The user who owns the file or folder."),
    },
    OptionalColumn {
        id: crate::comments::COLUMN_ID,
        group: ColumnGroup::Files,
        // Translators: column header for the comment of a file or folder.
        header: nc_!("column header", "Comment"),
        description: n_!("The comment of the file or folder."),
    },
    OptionalColumn {
        id: crate::git::COLUMN_ID,
        group: ColumnGroup::Git,
        // Translators: column header for the Git status of a file (a version control system).
        header: nc_!("column header", "Git"),
        description: n_!("Whether a file in a Git repository is changed, new or ignored."),
    },
    OptionalColumn {
        id: MESSAGE_COLUMNS[0],
        group: ColumnGroup::Messages,
        // Translators: a column with who sent an e-mail message.
        header: nc_!("column header", "Sender"),
        description: n_!("Who sent the message. The start of each message is read."),
    },
    OptionalColumn {
        id: MESSAGE_COLUMNS[1],
        group: ColumnGroup::Messages,
        // Translators: a column with the subject of an e-mail message.
        header: nc_!("column header", "Subject"),
        description: n_!("What the message is about. The start of each message is read."),
    },
    OptionalColumn {
        id: MESSAGE_COLUMNS[2],
        group: ColumnGroup::Messages,
        // Translators: a column with when an e-mail message was sent.
        header: nc_!("column header", "Message date"),
        description: n_!("When the message was sent. The start of each message is read."),
    },
];

/// Whether every view lists the column `id`.
#[must_use]
pub fn is_usual_column(id: &str) -> bool {
    USUAL_COLUMNS.contains(&id)
}

/// Whether the column is in the list of its view in Preferences.
#[must_use]
pub fn is_listed_column(column: &ColumnConfig) -> bool {
    column.visible || is_usual_column(&column.id)
}

/// Moves the listed column `source` to the place of the listed column
/// `target`. Returns where it then is among the listed columns, or `None` when
/// the view does not list one of the two.
pub fn move_view_column(mode: &mut ViewModeConfig, source: &str, target: &str) -> Option<usize> {
    let columns = &mut mode.columns;
    let find = |columns: &[ColumnConfig], id: &str| {
        columns
            .iter()
            .position(|column| column.id == id && is_listed_column(column))
    };
    let from = find(columns, source)?;
    let to = find(columns, target)?;
    let index = if from == to {
        from
    } else {
        let column = columns.remove(from);
        let index = to.min(columns.len());
        columns.insert(index, column);
        index
    };
    Some(
        columns[..index]
            .iter()
            .filter(|column| is_listed_column(column))
            .count(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom_columns::{set_view_column, view_shows_column};

    fn listed(mode: &ViewModeConfig) -> Vec<&str> {
        mode.columns
            .iter()
            .filter(|column| is_listed_column(column))
            .map(|column| column.id.as_str())
            .collect()
    }

    /// A view as the first betas of lcmd wrote it: the optional columns listed, hidden.
    fn old_view() -> ViewModeConfig {
        toml::from_str(
            r#"
            id = "full"
            name = "Full"
            kind = "columns"
            columns = [
              { id = "name" },
              { id = "git", visible = false },
              { id = "owner", width = 90 },
              { id = "comment", visible = false, width = 200 },
              { id = "size" },
              { id = "custom:kib", visible = false },
              { id = "ext", visible = false },
            ]
            "#,
        )
        .unwrap()
    }

    #[test]
    fn a_new_view_lists_the_usual_columns_alone() {
        let mode = ViewModeConfig::default();
        let ids: Vec<_> = mode.columns.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, USUAL_COLUMNS);
        for column in OPTIONAL_COLUMNS {
            assert!(!is_usual_column(column.id), "{}", column.id);
            assert!(!column.title().is_empty() && !column.description().is_empty());
        }
    }

    #[test]
    fn an_old_view_lists_what_it_shows_and_keeps_the_rest() {
        let mode = old_view();
        assert_eq!(listed(&mode), ["name", "owner", "size", "ext"]);
        // Nothing is dropped from what is written back.
        let text = toml::to_string(&mode).unwrap();
        let again: ViewModeConfig = toml::from_str(&text).unwrap();
        assert_eq!(again, mode);
        assert_eq!(again.columns.len(), 7);
    }

    #[test]
    fn an_added_column_goes_to_the_end_with_its_old_width() {
        let mut mode = old_view();
        set_view_column(&mut mode, "comment", true);
        assert_eq!(listed(&mode), ["name", "owner", "size", "ext", "comment"]);
        assert_eq!(mode.columns.last().unwrap().width, 200);
        assert_eq!(mode.columns.iter().filter(|c| c.id == "comment").count(), 1);
        // One that is shown already stays where it is.
        set_view_column(&mut mode, "owner", true);
        assert_eq!(listed(&mode)[1], "owner");

        set_view_column(&mut mode, "owner", false);
        assert!(!view_shows_column(&mode, "owner"));
        assert_eq!(listed(&mode), ["name", "size", "ext", "comment"]);
        set_view_column(&mut mode, "owner", true);
        let owner = mode.columns.last().unwrap();
        assert_eq!((owner.id.as_str(), owner.width), ("owner", 90));
    }

    #[test]
    fn moving_steps_over_the_columns_that_are_not_listed() {
        let mut mode = old_view();
        // Up from Owner: the hidden Git column is between it and Name.
        assert_eq!(move_view_column(&mut mode, "owner", "name"), Some(0));
        assert_eq!(listed(&mode), ["owner", "name", "size", "ext"]);
        assert_eq!(move_view_column(&mut mode, "owner", "name"), Some(1));
        assert_eq!(listed(&mode), ["name", "owner", "size", "ext"]);
        // Down from Size, past the hidden custom column.
        assert_eq!(move_view_column(&mut mode, "size", "ext"), Some(3));
        assert_eq!(listed(&mode), ["name", "owner", "ext", "size"]);
        assert_eq!(move_view_column(&mut mode, "git", "name"), None);
        assert_eq!(mode.columns.len(), 7);
    }
}
