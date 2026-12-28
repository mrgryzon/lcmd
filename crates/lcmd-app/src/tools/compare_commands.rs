//! "Compare by content" and "Compare folders": the window side of the two
//! quick compare commands. What is compared and what gets marked is decided by
//! `lcmd_core::quick_compare`; this file reads the panels, shows the result and
//! opens the compare view.

use std::sync::Arc;
use std::time::Duration;

use lcmd_core::quick_compare::{PairError, compare_listings, pick_pair};
use lcmd_core::{CaseSensitivity, Entry, FsInfo, LoadState, Msg, Side};

use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// Times closer than this are equal while the file systems are not known yet
/// (FAT and ZIP store two-second times).
const DEFAULT_TOLERANCE: Duration = Duration::from_secs(2);

/// The message for a pair that cannot be chosen.
fn pair_error_text(error: PairError) -> String {
    match error {
        PairError::NothingSelected => {
            gettext("Select two files, or one file in each panel, to compare them by content")
        }
        PairError::TooManySelected => gettext("Select exactly two files to compare"),
        PairError::Folder => {
            gettext("Folders cannot be compared by content. Use Synchronize folders.")
        }
    }
}

/// Names match by the case rules of both file systems: insensitive only when
/// both are, and the coarser time resolution of the two is the tolerance.
fn rules(left: Option<&FsInfo>, right: Option<&FsInfo>) -> (CaseSensitivity, Duration, [bool; 2]) {
    let case = match (left, right) {
        (Some(left), Some(right)) => {
            if left.traits.case == CaseSensitivity::Sensitive
                || right.traits.case == CaseSensitivity::Sensitive
            {
                CaseSensitivity::Sensitive
            } else {
                left.traits.case
            }
        }
        _ => CaseSensitivity::Sensitive,
    };
    let tolerance = match (left, right) {
        (Some(left), Some(right)) => left
            .traits
            .mtime_resolution
            .max(right.traits.mtime_resolution),
        _ => DEFAULT_TOLERANCE,
    };
    let fat = [left, right].map(|info| info.is_some_and(FsInfo::has_fat_dates));
    (case, tolerance, fat)
}

impl LcmdWindow {
    /// The two files "Compare by content" would compare now, as (left, right).
    pub(crate) fn compare_pair(&self) -> Result<(Arc<Entry>, Arc<Entry>), PairError> {
        let active = self.active();
        let other = active.other();
        let active_entries = self.operation_entries(active);
        let other_entries = self.operation_entries(other);
        let folder: Vec<Arc<Entry>> = self
            .state_snapshot()
            .panel(other)
            .active_tab()
            .visible_entries()
            .cloned()
            .collect();
        let (case, ..) = rules(
            self.panel_fs_info(active).as_deref(),
            self.panel_fs_info(other).as_deref(),
        );
        pick_pair(
            &active_entries,
            &other_entries,
            &folder,
            case,
            active == Side::Left,
        )
    }

    /// Opens the compare view for the chosen pair, or says what to select.
    pub(crate) fn compare_by_content(&self) {
        match self.compare_pair() {
            Ok((left, right)) => crate::sync_window::open_pair(self, &left, &right),
            Err(error) => self.notify(Notice::new(pair_error_text(error)).high().timeout(4)),
        }
    }

    /// Marks the entries in which the two panels differ.
    pub(crate) fn compare_directories(&self) {
        if self.refuse_denied_action("compare-dirs") {
            return;
        }
        let state = self.state_snapshot();
        // A folder that is not there, or not read to the end, would look like
        // it lacks files, and everything in the other panel would be marked.
        for side in [Side::Left, Side::Right] {
            let text = match state.panel(side).active_tab().load {
                LoadState::Failed { .. } => {
                    gettext("Cannot compare: a panel's folder could not be opened")
                }
                LoadState::Loading { .. } => {
                    gettext("Cannot compare yet: a panel's folder is still being read")
                }
                LoadState::Idle | LoadState::Loaded { .. } => continue,
            };
            self.notify(Notice::new(text).high().timeout(4));
            return;
        }
        let (case, tolerance, fat) = rules(
            self.panel_fs_info(Side::Left).as_deref(),
            self.panel_fs_info(Side::Right).as_deref(),
        );
        let differences = compare_listings(
            state.panel(Side::Left).active_tab().visible_entries(),
            state.panel(Side::Right).active_tab().visible_entries(),
            case,
            tolerance,
            fat,
        );
        let count = differences.count();
        // Only the two folders themselves are compared, not what is in their
        // subfolders.
        let subfolders = [Side::Left, Side::Right].into_iter().any(|side| {
            state
                .panel(side)
                .active_tab()
                .visible_entries()
                .any(|entry| entry.is_dir_like())
        });
        self.dispatch(Msg::SetMarks {
            side: Side::Left,
            keys: differences.left,
        });
        self.dispatch(Msg::SetMarks {
            side: Side::Right,
            keys: differences.right,
        });
        if count == 0 {
            let text = if subfolders {
                gettext("No differences in this folder (subfolders not compared)")
            } else {
                gettext("No differences in this folder")
            };
            self.notify(Notice::new(text).high().timeout(8).action(
                gettext("Synchronize…"),
                |window| {
                    // Through the action, so that it is refused where the
                    // command is.
                    gtk::prelude::WidgetExt::activate_action(window, "win.synchronize", None).ok();
                },
            ));
            return;
        }
        // Translators: {n} is the number of marked entries in both panels together.
        let text =
            ngettext("{n} difference", "{n} differences", count as u64).fill(&[("n", &count)]);
        self.notify(Notice::new(text).high().timeout(3));
    }
}
