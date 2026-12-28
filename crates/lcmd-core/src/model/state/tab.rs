use std::sync::Arc;

use crate::{EntryKey, Listing, Location, Mask, SortSpec};

use super::{MarkSet, NavHistory, ViewModeId};

pub type TabId = u64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LoadState {
    #[default]
    Idle,
    Loading {
        r#gen: u64,
    },
    Loaded {
        r#gen: u64,
    },
    Failed {
        r#gen: u64,
        message: String,
        /// The details of a volume or disk image that cannot be browsed
        /// (shown as a page of its own instead of the message).
        diagnosis: Option<Arc<crate::vfs::archive::vdisk::VolumeDiagnosis>>,
        /// The location could not be read for lack of permission
        /// ([`crate::VfsError::is_permission_denied`]).
        denied: bool,
        /// Its server is not connected ([`crate::VfsError::is_unconnected`]).
        unconnected: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickFilterMode {
    #[default]
    StartsWith,
    EndsWith,
    Contains,
    Regex,
}

impl QuickFilterMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StartsWith => "starts_with",
            Self::EndsWith => "ends_with",
            Self::Contains => "contains",
            Self::Regex => "regex",
        }
    }
}

/// A case-insensitive filename filter. Invalid regular expressions leave the
/// listing unfiltered and expose their error so the UI can report it.
#[derive(Clone, Debug)]
pub struct QuickFilterState {
    enabled: bool,
    query: String,
    lowercase_query: String,
    mode: QuickFilterMode,
    regex: Option<regex::Regex>,
    error: Option<String>,
}

impl Default for QuickFilterState {
    fn default() -> Self {
        let mut filter = Self::new(String::new(), QuickFilterMode::default());
        filter.enabled = false;
        filter
    }
}

impl QuickFilterState {
    pub fn new(query: String, mode: QuickFilterMode) -> Self {
        let compiled = if mode == QuickFilterMode::Regex && !query.is_empty() {
            Some(
                regex::RegexBuilder::new(&query)
                    .case_insensitive(true)
                    .build(),
            )
        } else {
            None
        };
        let (regex, error) = match compiled {
            Some(Ok(regex)) => (Some(regex), None),
            Some(Err(error)) => (None, Some(error.to_string())),
            None => (None, None),
        };
        Self {
            enabled: true,
            lowercase_query: query.to_lowercase(),
            query,
            mode,
            regex,
            error,
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn mode(&self) -> QuickFilterMode {
        self.mode
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn matches(&self, name: &str) -> bool {
        if self.query.is_empty() {
            return true;
        }
        match self.mode {
            QuickFilterMode::Regex => self.regex.as_ref().is_none_or(|regex| regex.is_match(name)),
            mode if name.is_ascii() && self.lowercase_query.is_ascii() => {
                // No lowercase copy of the name: compares ignoring ASCII case.
                let (name, query) = (name.as_bytes(), self.lowercase_query.as_bytes());
                match mode {
                    QuickFilterMode::StartsWith => {
                        name.len() >= query.len() && name[..query.len()].eq_ignore_ascii_case(query)
                    }
                    QuickFilterMode::EndsWith => {
                        name.len() >= query.len()
                            && name[name.len() - query.len()..].eq_ignore_ascii_case(query)
                    }
                    QuickFilterMode::Contains => {
                        query.is_empty()
                            || name
                                .windows(query.len())
                                .any(|window| window.eq_ignore_ascii_case(query))
                    }
                    QuickFilterMode::Regex => unreachable!(),
                }
            }
            mode => {
                let name = name.to_lowercase();
                match mode {
                    QuickFilterMode::StartsWith => name.starts_with(&self.lowercase_query),
                    QuickFilterMode::EndsWith => name.ends_with(&self.lowercase_query),
                    QuickFilterMode::Contains => name.contains(&self.lowercase_query),
                    QuickFilterMode::Regex => unreachable!(),
                }
            }
        }
    }
}

/// Whether `entry` is listed only while hidden files are shown.
/// `descript.ion` holds the file comments: it counts as hidden.
fn is_hidden(entry: &crate::Entry) -> bool {
    entry.attrs.hidden || entry.name.eq_ignore_ascii_case(crate::comments::FILE_NAME)
}

#[derive(Clone, Debug)]
pub struct FilterState {
    pub show_hidden: bool,
    pub mask: Mask,
    pub quick_search: String,
    pub quick_filter: QuickFilterState,
}

impl Default for FilterState {
    fn default() -> Self {
        Self {
            show_hidden: true,
            mask: Mask::default(),
            quick_search: String::new(),
            quick_filter: QuickFilterState::default(),
        }
    }
}

/// What a tab showed before it navigated elsewhere, kept until the new location
/// is listed. When that location turns out to be an archive that needs a
/// password, the tab goes back to this (the panel keeps its old listing while
/// the prompt is open) and the navigation waits in [`PasswordPending`].
#[derive(Clone, Debug)]
pub struct NavOrigin {
    pub location: Location,
    pub history: NavHistory,
    pub listing: Arc<Listing>,
    pub load: LoadState,
    pub marks: MarkSet,
    pub cursor: Option<EntryKey>,
    pub fs_info: Option<Arc<crate::FsInfo>>,
    pub git: Option<crate::git::GitView>,
    pub comments: Option<Arc<crate::comments::FolderComments>>,
    pub archive_return: Option<ArchiveReturn>,
}

/// A navigation that waits for an archive password: the tab still shows its
/// previous content ([`NavOrigin`]) and nothing is committed (no history entry)
/// until the password is given.
#[derive(Clone, Debug)]
pub struct PasswordPending {
    /// The generation of the listing that asked for the password.
    pub r#gen: u64,
    /// Where the navigation was going.
    pub target: Location,
    /// The history as the navigation would have left it.
    pub history: NavHistory,
    pub cursor: Option<EntryKey>,
}

/// Largest listing whose entry keys are remembered across a refresh.
pub const REFRESH_KEYS_LIMIT: usize = 50_000;

/// The fresh read of a folder whose cached listing is shown meanwhile. The
/// chunks wait here and replace the shown entries in one step when the read
/// is done.
#[derive(Clone, Debug)]
pub struct FreshRead {
    pub entries: Vec<Arc<crate::Entry>>,
    /// The sort `entries` is in (the tab's may change while reading).
    pub sort: SortSpec,
}

/// Where leaving an archive leads back to, see [`TabState::archive_return`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveReturn {
    /// The archive file that was entered (the outermost container).
    pub archive: Location,
    /// The virtual location it was entered from.
    pub from: Location,
}

/// Whether a tab keeps its folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabLock {
    #[default]
    Unlocked,
    /// The tab never leaves its folder: a navigation opens the new folder in a
    /// new tab next to it.
    Fixed,
    /// "Locked, folder changes allowed": the tab can move, but returns to its
    /// folder ([`TabState::lock_home`]) when it is switched to again.
    Roaming,
}

impl TabLock {
    /// Whether the tab is locked in either way (it cannot be closed).
    pub fn is_locked(self) -> bool {
        self != Self::Unlocked
    }
}

#[derive(Clone, Debug)]
pub struct TabState {
    pub id: TabId,
    pub location: Location,
    pub history: NavHistory,
    pub listing: Arc<Listing>,
    pub load: LoadState,
    pub sort: SortSpec,
    pub filter: FilterState,
    pub view_mode: ViewModeId,
    pub marks: MarkSet,
    pub cursor: Option<EntryKey>,
    /// Position of the cursor among the visible entries before a refresh of
    /// the same location. If the cursor's entry is gone when the refresh
    /// completes (renamed, deleted) the cursor stays at that position.
    pub cursor_hint: Option<usize>,
    /// The visible entries before a refresh of the same location (kept only for
    /// listings of at most [`REFRESH_KEYS_LIMIT`] entries). When the refresh
    /// finds the cursor's entry gone along with others (deleted together), the
    /// cursor goes to the first surviving entry at or after the first vanished
    /// position instead of to the cursor's own old position.
    pub refresh_keys: Vec<EntryKey>,
    pub quick_view: bool,
    /// Cursor and scroll position of the folder this tab left last.
    pub view_memory: crate::state::ViewMemory,
    /// Set while the shown listing comes from the [`crate::ListingCache`] and the
    /// fresh read of the folder is still running.
    pub fresh: Option<FreshRead>,
    /// What the file system at `location` is and can do, resolved by the listing
    /// worker off the GTK thread ([`crate::Msg::ListingInfo`]). `None` until it
    /// arrives after navigating elsewhere; kept across refreshes of one location.
    /// The UI checks operations against it with [`crate::policy::check`].
    pub fs_info: Option<Arc<crate::FsInfo>>,
    /// The Git status of the folder when it is inside a working tree
    /// ([`crate::git`]); filled in later by [`crate::Msg::SetGitView`] and cleared
    /// when the tab navigates elsewhere.
    pub git: Option<crate::git::GitView>,
    /// The comments of the folder's entries ([`crate::comments`]); filled in
    /// later by [`crate::Msg::SetComments`] and cleared when the tab navigates
    /// elsewhere.
    pub comments: Option<Arc<crate::comments::FolderComments>>,
    pub(crate) next_generation: u64,
    /// The state before the running navigation, see [`NavOrigin`]. Only set
    /// while the new location loads.
    pub origin: Option<Box<NavOrigin>>,
    /// The navigation waiting for an archive password, see [`PasswordPending`].
    pub password_pending: Option<Box<PasswordPending>>,
    /// Set while the tab browses an archive it entered from a virtual view (disk
    /// usage, branch view, search results): leaving the archive root goes back to
    /// that view instead of the archive's folder.
    pub archive_return: Option<ArchiveReturn>,
    /// See [`TabLock`]; navigation messages respect it in the reducer.
    pub lock: TabLock,
    /// The folder a locked tab belongs to: where a [`TabLock::Roaming`] tab
    /// returns to. Set when the lock is set; `None` while unlocked.
    pub lock_home: Option<Location>,
    /// The folder the tab has listed successfully last: one that disappears
    /// after it was shown is left for its parent ([`crate::Msg::FolderGone`]).
    pub listed: Option<Location>,
    /// The shown folder was seen missing while the tab was not on show (or
    /// could not be left): looked at when the tab is shown.
    pub vanished: bool,
    /// The running read has made no progress for a while
    /// ([`crate::Msg::ListingWaiting`]).
    pub waiting: bool,
}

impl TabState {
    /// Every place the tab shows or can still go to (Back, Forward, a navigation
    /// that fails or waits, leaving an archive, the home of a locked tab).
    pub fn places(&self) -> impl Iterator<Item = &Location> {
        let origin = self.origin.as_deref();
        let pending = self.password_pending.as_deref();
        let histories = [
            Some(&self.history),
            origin.map(|origin| &origin.history),
            pending.map(|pending| &pending.history),
        ];
        let returns = [
            self.archive_return.as_ref(),
            origin.and_then(|origin| origin.archive_return.as_ref()),
        ];
        [
            Some(&self.location),
            origin.map(|origin| &origin.location),
            pending.map(|pending| &pending.target),
            self.lock_home.as_ref(),
            self.listed.as_ref(),
        ]
        .into_iter()
        .flatten()
        .chain(returns.into_iter().flatten().map(|back| &back.from))
        .chain(
            histories
                .into_iter()
                .flatten()
                .flat_map(|history| history.back_entries().chain(history.forward_entries())),
        )
    }

    pub fn visible_entries(&self) -> impl Iterator<Item = &Arc<crate::Entry>> {
        self.listing
            .entries
            .iter()
            .filter(move |entry| self.shows(entry))
    }

    /// Whether the filters let `entry` through.
    pub fn shows(&self, entry: &crate::Entry) -> bool {
        if !self.filter.show_hidden && is_hidden(entry) {
            return false;
        }
        let all_names = self.filter.mask.matches_everything();
        if all_names && self.filter.quick_filter.query().is_empty() {
            return true;
        }
        let name = entry.name.to_string_lossy();
        (all_names || self.filter.mask.matches(&name)) && self.filter.quick_filter.matches(&name)
    }

    /// How many items of a folder are left out because hidden files are not
    /// shown, when that is all it has; `None` when it has anything else, or
    /// nothing.
    #[must_use]
    pub fn only_hidden(&self) -> Option<usize> {
        let entries = &self.listing.entries;
        (!self.filter.show_hidden
            && !entries.is_empty()
            && entries.iter().all(|entry| is_hidden(entry)))
        .then_some(entries.len())
    }

    pub fn new(location: Location, id: TabId) -> Self {
        Self {
            listing: Arc::new(Listing {
                location: location.clone(),
                entries: Vec::new(),
                generation: 0,
                complete: true,
            }),
            id,
            location,
            history: NavHistory::default(),
            load: LoadState::Idle,
            sort: SortSpec::default(),
            filter: FilterState::default(),
            view_mode: "full".to_owned(),
            marks: MarkSet::default(),
            cursor: None,
            cursor_hint: None,
            refresh_keys: Vec::new(),
            quick_view: false,
            view_memory: crate::state::ViewMemory::default(),
            fresh: None,
            fs_info: None,
            git: None,
            comments: None,
            next_generation: 0,
            origin: None,
            password_pending: None,
            archive_return: None,
            lock: TabLock::Unlocked,
            lock_home: None,
            listed: None,
            vanished: false,
            waiting: false,
        }
    }
}

#[cfg(test)]
mod quick_filter_tests {
    use super::*;

    /// The allocating matcher the ASCII fast path replaced.
    fn reference(mode: QuickFilterMode, query: &str, name: &str) -> bool {
        let (name, query) = (name.to_lowercase(), query.to_lowercase());
        match mode {
            QuickFilterMode::StartsWith => name.starts_with(&query),
            QuickFilterMode::EndsWith => name.ends_with(&query),
            QuickFilterMode::Contains => name.contains(&query),
            QuickFilterMode::Regex => unreachable!(),
        }
    }

    proptest::proptest! {
        #[test]
        fn quick_filter_matching_ignores_case_like_lowercasing(
            query in "[a-cA-C.é-]{1,4}",
            name in "[a-cA-C.é-]{0,10}",
            mode in 0_usize..3,
        ) {
            let mode = [
                QuickFilterMode::StartsWith,
                QuickFilterMode::EndsWith,
                QuickFilterMode::Contains,
            ][mode];
            let filter = QuickFilterState::new(query.clone(), mode);
            assert_eq!(filter.matches(&name), reference(mode, &query, &name));
        }
    }

    #[test]
    fn places_are_all_a_tab_can_go_to() {
        use crate::{Location, state::ViewPos};
        let place = |name: &str| Location::Virtual { id: name.into() };
        let mut tab = TabState::new(place("here"), 1);
        tab.history.push(place("back"), ViewPos::default());
        tab.lock_home = Some(place("home"));
        tab.archive_return = Some(super::ArchiveReturn {
            archive: Location::local("/a.zip"),
            from: place("archive from"),
        });
        let mut before = crate::NavHistory::default();
        before.push(place("back before"), ViewPos::default());
        tab.password_pending = Some(Box::new(super::PasswordPending {
            r#gen: 1,
            target: place("locked"),
            history: before,
            cursor: None,
        }));
        let places: Vec<String> = tab.places().map(ToString::to_string).collect();
        for name in [
            "here",
            "back",
            "home",
            "archive from",
            "locked",
            "back before",
        ] {
            assert!(places.contains(&place(name).to_string()), "{name}");
        }
    }

    #[test]
    fn the_default_filters_show_every_entry() {
        use crate::{Attrs, Entry, EntryKind, Location};
        let mut tab = TabState::new(Location::local("/x"), 1);
        let entries = ["a", "b.rs", "c"].map(|name| {
            Arc::new(Entry {
                name: name.into(),
                location: Location::local(format!("/x/{name}")),
                kind: EntryKind::File,
                size: None,
                modified: None,
                created: None,
                attrs: Attrs::default(),
                content_type: None,
                extra: crate::Properties::default(),
            })
        });
        Arc::make_mut(&mut tab.listing).entries = entries.to_vec();
        assert_eq!(tab.visible_entries().count(), 3);
        tab.filter.mask = crate::Mask::parse("*.rs").unwrap();
        assert_eq!(tab.visible_entries().count(), 1);
        tab.filter.mask = crate::Mask::default();
        tab.filter.quick_filter = QuickFilterState::new("C".into(), QuickFilterMode::Contains);
        assert_eq!(tab.visible_entries().count(), 1);
    }
}
