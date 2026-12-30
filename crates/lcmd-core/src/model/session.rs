use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{atomic_write, keep_copy};
use crate::i18n::{Fill, gettext};
use crate::{Location, SortSpec};

const SESSION_FILE_NAME: &str = "session.toml";
/// Version 2 holds a list of main windows; version 1 had one window's fields
/// (`window`, `active_panel`, `panels`) at the top of the file.
const SESSION_VERSION: u32 = 2;
/// The most windows a session file restores: a damaged or edited file must
/// not open hundreds of windows.
pub const MAX_WINDOWS: usize = 16;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("{}", crate::i18n::gettext("could not resolve the session folder"))]
    NoSessionDirectory,
    #[error("{}", crate::i18n::gettext("session I/O error: {error}").fill(&[("error", .0)]))]
    Io(#[from] io::Error),
    #[error("{}", crate::i18n::gettext("invalid session TOML: {error}").fill(&[("error", .0)]))]
    Parse(#[from] toml::de::Error),
    #[error("{}", crate::i18n::gettext("could not serialize session: {error}").fill(&[("error", .0)]))]
    Serialize(#[from] toml::ser::Error),
}

/// The session file: what several main windows and the whole application
/// remember between runs.
///
/// Per window ([`WindowSession`]): the panels with their tabs, the active
/// side, the geometry. Shared by all windows and saved once: the dialog
/// histories (copy, unpack and pack targets, patterns, searches, command
/// lines), the multi-rename divider, the recent locations. Settings and
/// bookmarks are not here; they are in the configuration.
///
/// `windows` holds the main windows that were open when the application quit
/// and `last_window` the one to restore by default (the window closed last);
/// see [`Session::record_quit`] and [`Session::restore_set`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub version: u32,
    pub windows: Vec<WindowSession>,
    /// Index into `windows` of the window closed last.
    pub last_window: usize,
    pub multi_rename: SessionMultiRename,
    pub dialog_histories: DialogHistories,
    pub recent_locations: Vec<SessionLocation>,
    /// The way to the cloud connections of the locations above that were not
    /// saved (never a secret).
    #[serde(
        deserialize_with = "crate::network::cloud::read_session_connections",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub cloud_connections: Vec<crate::network::SessionCloudConnection>,
    // Version 1 kept one window's fields here; they are read (and moved into
    // `windows` by `migrate`) but never written.
    #[serde(skip_serializing)]
    window: Option<SessionWindow>,
    #[serde(skip_serializing)]
    active_panel: Option<usize>,
    #[serde(skip_serializing)]
    panels: Option<[SessionPanel; 2]>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            windows: Vec::new(),
            last_window: 0,
            multi_rename: SessionMultiRename::default(),
            dialog_histories: DialogHistories::default(),
            recent_locations: Vec::new(),
            cloud_connections: Vec::new(),
            window: None,
            active_panel: None,
            panels: None,
            extra: BTreeMap::new(),
        }
    }
}

/// One main window's part of the session: its geometry, the active side and
/// the two panels with their tabs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSession {
    pub window: SessionWindow,
    pub active_panel: usize,
    pub panels: [SessionPanel; 2],
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Session {
    /// Turns what an older version wrote into the current layout: a version 1
    /// file (one window's fields at the top) becomes a list of one window.
    /// Called when the file is read.
    fn migrate(&mut self) {
        let window = self.window.take();
        let active_panel = self.active_panel.take();
        let panels = self.panels.take();
        if self.windows.is_empty()
            && (window.is_some() || active_panel.is_some() || panels.is_some())
        {
            self.windows.push(WindowSession {
                window: window.unwrap_or_default(),
                active_panel: active_panel.unwrap_or_default(),
                panels: panels.unwrap_or_default(),
                extra: BTreeMap::new(),
            });
            self.last_window = 0;
        }
        self.version = self.version.max(SESSION_VERSION);
        self.windows.truncate(MAX_WINDOWS);
        self.last_window = self.last_window.min(self.windows.len().saturating_sub(1));
    }

    /// Records the windows at the end of a run.
    ///
    /// `open` are the windows still open when the application quits, oldest
    /// first, `active` the index of the one that was used last (a quit with
    /// several windows open closes them all at once; the one in use counts as
    /// closed last). `closed_last` is the window that was closed most
    /// recently, kept while others remained: it is the one to restore when no
    /// window is open any more (the last one was closed before the session is
    /// written). Without either the file's windows stay as they are.
    ///
    /// Closing a window while others remain changes nothing in the file; only
    /// this call, at the end, writes the windows.
    pub fn record_quit(
        &mut self,
        mut open: Vec<WindowSession>,
        active: usize,
        closed_last: Option<WindowSession>,
    ) {
        if open.is_empty() {
            let Some(closed) = closed_last else {
                return;
            };
            open.push(closed);
        }
        let mut last = active.min(open.len() - 1);
        if open.len() > MAX_WINDOWS {
            // Keep the one to restore by default, then the oldest others.
            let keep = open.remove(last);
            open.truncate(MAX_WINDOWS - 1);
            open.push(keep);
            last = open.len() - 1;
        }
        self.windows = open;
        self.last_window = last;
    }

    /// Every server address the session names: the tabs, closed tabs,
    /// histories and marks of all windows, the recent locations and the
    /// target folders of the dialogs.
    #[must_use]
    pub fn remote_uris(&self) -> Vec<&str> {
        fn add<'a>(found: &mut Vec<&'a str>, mut location: &'a SessionLocation) {
            while let Some(container) = &location.container {
                location = container;
            }
            found.extend(location.uri.as_deref());
        }
        let mut found = Vec::new();
        for panel in self.windows.iter().flat_map(|window| &window.panels) {
            for tab in panel.tabs.iter().chain(&panel.closed_tabs) {
                add(&mut found, &tab.location);
                let others = tab.history_back.iter().chain(&tab.history_forward);
                for location in others.chain(&tab.lock_home) {
                    add(&mut found, location);
                }
                for mark in &tab.marks {
                    add(&mut found, &mark.location);
                }
            }
        }
        for location in &self.recent_locations {
            add(&mut found, location);
        }
        let histories = &self.dialog_histories;
        for list in [
            &histories.copy_targets,
            &histories.unpack_targets,
            &histories.pack_targets,
        ] {
            found.extend(
                list.iter()
                    .map(String::as_str)
                    .filter(|item| item.contains("://")),
            );
        }
        found
    }

    /// The index in `windows` of the window closed last, if there is any.
    #[must_use]
    pub fn last_index(&self) -> Option<usize> {
        (!self.windows.is_empty()).then(|| self.last_window.min(self.windows.len() - 1))
    }

    /// The windows a start opens: only the one closed last, or all that were
    /// open when `all` is set. Empty for a file without windows (a first
    /// start): the caller opens one window with the defaults.
    #[must_use]
    pub fn restore_set(&self, all: bool) -> Vec<&WindowSession> {
        if all {
            self.windows.iter().take(MAX_WINDOWS).collect()
        } else {
            self.last_index()
                .map(|index| &self.windows[index])
                .into_iter()
                .collect()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionWindow {
    /// The size of the window when it is neither maximized nor tiled.
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    /// Where the unmaximized window was (Windows only: other platforms cannot
    /// place windows); saved and restored together, `None` when never saved.
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub panel_ratio: f64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for SessionWindow {
    fn default() -> Self {
        Self {
            width: 1200,
            height: 800,
            maximized: false,
            x: None,
            y: None,
            panel_ratio: 0.5,
            extra: BTreeMap::new(),
        }
    }
}

impl SessionWindow {
    /// Smallest and largest size a saved window is restored with: a damaged
    /// file must not produce an unusable or absurdly large window.
    pub const MIN_SIZE: (u32, u32) = (640, 400);
    pub const MAX_SIZE: (u32, u32) = (16_384, 16_384);

    /// The saved size, kept within `MIN_SIZE..=MAX_SIZE`.
    #[must_use]
    pub fn clamped_size(&self) -> (u32, u32) {
        (
            self.width.clamp(Self::MIN_SIZE.0, Self::MAX_SIZE.0),
            self.height.clamp(Self::MIN_SIZE.1, Self::MAX_SIZE.1),
        )
    }

    /// The smallest size a window can be shrunk to by [`fit_to_monitor`] or
    /// [`fit_saved_to_monitors`]: the size the main window requests at least.
    pub const FLOOR_SIZE: (u32, u32) = (360, 294);
    /// What is kept free around a window on its monitor (logical pixels, per
    /// axis): its client-side shadow (50 px of the window's frame on Windows,
    /// which the size does not include), the title bar, a taskbar or panel.
    pub const MONITOR_MARGIN: (u32, u32) = (80, 96);
    /// What a window's frame adds to the size it is given (logical pixels, per
    /// axis): on Windows GDK draws a 50 px client-side shadow outside the
    /// size; elsewhere nothing. A saved size is only shrunk when it, plus
    /// this, does not fit a monitor at all.
    pub const FRAME_ALLOWANCE: (u32, u32) = if cfg!(windows) { (50, 50) } else { (0, 0) };

    /// The saved position, only when both coordinates are known and sane.
    #[must_use]
    pub fn position(&self) -> Option<(i32, i32)> {
        const LIMIT: i32 = 1_000_000;
        let (x, y) = (self.x?, self.y?);
        (x.abs() < LIMIT && y.abs() < LIMIT).then_some((x, y))
    }
}

/// Shrinks a window `size` so that it fits a monitor of `monitor` logical
/// pixels with `margin` kept free on each axis. A size that fits is returned
/// unchanged; the result never goes below [`SessionWindow::FLOOR_SIZE`], and an
/// unknown monitor (a zero size) leaves the size alone.
#[must_use]
pub fn fit_to_monitor(size: (u32, u32), monitor: (u32, u32), margin: (u32, u32)) -> (u32, u32) {
    let fit = |size: u32, monitor: u32, margin: u32, floor: u32| {
        if monitor == 0 {
            size
        } else {
            size.min(monitor.saturating_sub(margin))
                .max(floor.min(size))
        }
    };
    (
        fit(size.0, monitor.0, margin.0, SessionWindow::FLOOR_SIZE.0),
        fit(size.1, monitor.1, margin.1, SessionWindow::FLOOR_SIZE.1),
    )
}

/// The size a restored window gets: the saved `size` unchanged when it fits
/// (with `allowance` for the frame) one of the `monitors` (logical sizes) the
/// window may open on, else shrunk to the largest of them. The user's own
/// choice is thus never trimmed by a margin, only by a screen too small for it.
#[must_use]
pub fn fit_saved_to_monitors(
    size: (u32, u32),
    monitors: &[(u32, u32)],
    allowance: (u32, u32),
) -> (u32, u32) {
    let fits = |monitor: &(u32, u32)| {
        size.0 <= monitor.0.saturating_sub(allowance.0)
            && size.1 <= monitor.1.saturating_sub(allowance.1)
    };
    if monitors.iter().any(|m| m.0 == 0 || m.1 == 0 || fits(m)) {
        return size;
    }
    monitors
        .iter()
        .max_by_key(|m| u64::from(m.0) * u64::from(m.1))
        .map_or(size, |&monitor| fit_to_monitor(size, monitor, allowance))
}

/// Where the divider between the items and the settings sits in the
/// multi-rename window, as a fraction of the height it divides. The default is
/// the former fixed look: 330 px of the 678 px the window's content has at its
/// default size.
pub const DEFAULT_SPLIT_RATIO: f64 = 0.49;
/// The divider keeps both parts visible: at least this fraction ...
pub const MIN_SPLIT_RATIO: f64 = 0.1;
/// ... and at most this one.
pub const MAX_SPLIT_RATIO: f64 = 0.9;

/// A usable divider ratio: finite values are clamped to
/// `MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO`, anything else becomes the default.
pub fn sanitize_split_ratio(ratio: f64) -> f64 {
    if ratio.is_finite() {
        ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    } else {
        DEFAULT_SPLIT_RATIO
    }
}

/// The ratio of a divider at `position` in a container `extent` pixels long, or
/// `None` while the container has no size yet.
pub fn split_ratio_of(position: i32, extent: i32) -> Option<f64> {
    (extent > 0).then(|| sanitize_split_ratio(f64::from(position) / f64::from(extent)))
}

/// The pixel position of a divider with `ratio` in a container `extent` pixels
/// long (rounded; an invalid ratio counts as the default).
#[allow(clippy::cast_possible_truncation)]
pub fn split_position_of(ratio: f64, extent: i32) -> i32 {
    // The ratio is finite and below 1, the extent an i32: the product fits.
    (sanitize_split_ratio(ratio) * f64::from(extent.max(0))).round() as i32
}

/// Layout state of the multi-rename window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionMultiRename {
    /// Divider between the items list and the settings, as a fraction of the
    /// height (so it fits other window sizes). Read it with
    /// [`Self::split_ratio`]: the stored value may come from an edited file.
    pub split_ratio: f64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for SessionMultiRename {
    fn default() -> Self {
        Self {
            split_ratio: DEFAULT_SPLIT_RATIO,
            extra: BTreeMap::new(),
        }
    }
}

impl SessionMultiRename {
    pub fn split_ratio(&self) -> f64 {
        sanitize_split_ratio(self.split_ratio)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionPanel {
    pub active_tab: usize,
    pub tabs: Vec<SessionTab>,
    pub closed_tabs: Vec<SessionTab>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for SessionPanel {
    fn default() -> Self {
        Self {
            active_tab: 0,
            tabs: vec![SessionTab::default()],
            closed_tabs: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionTab {
    pub location: SessionLocation,
    pub sort: SortSpec,
    pub view_mode: String,
    pub quick_view: bool,
    pub history_back: Vec<SessionLocation>,
    pub history_forward: Vec<SessionLocation>,
    pub marks: Vec<SessionMark>,
    pub show_hidden: bool,
    pub filter: String,
    pub quick_search: String,
    /// Whether the tab is locked and how (see [`crate::state::TabLock`]).
    pub lock: crate::state::TabLock,
    /// The folder a locked tab belongs to (what a tab locked with "folder
    /// changes allowed" returns to); `None` while unlocked.
    pub lock_home: Option<SessionLocation>,
    #[serde(flatten, deserialize_with = "deserialize_tab_extra")]
    pub extra: BTreeMap<String, toml::Value>,
}

fn deserialize_tab_extra<'de, D>(deserializer: D) -> Result<BTreeMap<String, toml::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut extra = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
    extra.remove("locked");
    Ok(extra)
}

impl Default for SessionTab {
    fn default() -> Self {
        Self {
            location: SessionLocation::from_location(&Location::local("/")),
            sort: SortSpec::default(),
            view_mode: "full".to_owned(),
            quick_view: false,
            history_back: Vec::new(),
            history_forward: Vec::new(),
            marks: Vec::new(),
            show_hidden: true,
            filter: "*".to_owned(),
            quick_search: String::new(),
            lock: crate::state::TabLock::Unlocked,
            lock_home: None,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionMark {
    pub location: SessionLocation,
    pub name: PathBuf,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for SessionMark {
    fn default() -> Self {
        Self {
            location: SessionLocation::default(),
            name: PathBuf::new(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DialogHistories {
    pub copy_targets: Vec<String>,
    /// Earlier destination folders of the Unpack dialog, most recent first.
    pub unpack_targets: Vec<String>,
    /// Earlier archive paths of the Pack dialog, most recent first.
    pub pack_targets: Vec<String>,
    /// Legacy plain-text mask history; converted to `patterns` on load and no
    /// longer written.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub masks: Vec<String>,
    /// Recently used select/deselect/filter patterns, most recent first.
    pub patterns: Vec<crate::Pattern>,
    pub searches: Vec<String>,
    pub command_lines: Vec<String>,
    pub rename_presets: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl DialogHistories {
    /// Converts the pre-pattern `masks` history (mask sources such as `*.txt`
    /// or `regex:^a`) into `patterns`, most recent first, and clears it. Does
    /// nothing when `patterns` already has entries (the old list is dropped).
    /// Maps the folders and URIs of the target histories (copy, unpack,
    /// pack): to the real host when saving, through a key file's alias when
    /// loading.
    pub fn map_locations(&mut self, map: impl Fn(&str) -> String) {
        for list in [
            &mut self.copy_targets,
            &mut self.unpack_targets,
            &mut self.pack_targets,
        ] {
            for item in list.iter_mut() {
                *item = map(item);
            }
        }
    }

    pub fn migrate_legacy_masks(&mut self) {
        if self.patterns.is_empty() {
            for mask in &self.masks {
                crate::push_recent_last(
                    &mut self.patterns,
                    crate::Pattern::from_mask_source(mask),
                    crate::RECENT_PATTERN_LIMIT,
                );
            }
        }
        self.masks.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionLocation {
    pub kind: String,
    pub path: Option<PathBuf>,
    pub uri: Option<String>,
    pub id: Option<String>,
    pub container: Option<Box<SessionLocation>>,
    pub inner: Option<PathBuf>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for SessionLocation {
    fn default() -> Self {
        Self::from_location(&Location::local("/"))
    }
}

impl SessionLocation {
    pub fn from_location(location: &Location) -> Self {
        match location {
            Location::Local(path) => Self {
                kind: "local".to_owned(),
                path: Some(path.clone()),
                ..Self::empty()
            },
            Location::Archive { container, inner } => Self {
                kind: "archive".to_owned(),
                container: Some(Box::new(Self::from_location(container))),
                inner: Some(inner.0.clone()),
                ..Self::empty()
            },
            // Saved with the real host, never a key file's SSH alias.
            Location::Remote { uri } => Self {
                kind: "remote".to_owned(),
                uri: Some(crate::network::ssh_alias::to_real_uri(uri)),
                ..Self::empty()
            },
            Location::Virtual { id } => Self {
                kind: "virtual".to_owned(),
                id: Some(id.clone()),
                ..Self::empty()
            },
        }
    }

    pub fn to_location(&self) -> Option<Location> {
        match self.kind.as_str() {
            "local" => self.path.clone().map(Location::Local),
            "archive" => Some(Location::Archive {
                container: Box::new(self.container.as_ref()?.to_location()?),
                inner: crate::location::ArchivePath(self.inner.clone()?),
            }),
            // A location with a key file is opened through its alias.
            "remote" => Some(Location::Remote {
                uri: crate::network::ssh_alias::to_mount_uri(self.uri.as_deref()?),
            }),
            "virtual" => Some(Location::Virtual {
                id: self.id.clone()?,
            }),
            _ => None,
        }
    }

    fn empty() -> Self {
        Self {
            kind: String::new(),
            path: None,
            uri: None,
            id: None,
            container: None,
            inner: None,
            extra: BTreeMap::new(),
        }
    }
}

/// Maps a location to another one, or `None` when it has no counterpart.
type LocationMapper<'a> = dyn Fn(&Location) -> Option<Location> + 'a;

/// Decides which locations a session may hold and what replaces the others.
///
/// A location that cannot be opened in a new process (an in-memory search result, a
/// disk usage view; see [`Vfs::restorable`](crate::Vfs::restorable)) is never saved:
/// a tab showing one is saved at its *origin*, the real folder the view stands for
/// (`origin`, known only to the running application), else at the newest restorable
/// entry of its back history, else at `home`. History lists and marks drop such
/// locations. The same rules repair session files written by older versions when
/// they are loaded (the origin is then unknown).
pub struct SessionFilter<'a> {
    restorable: &'a dyn Fn(&Location) -> bool,
    origin: &'a dyn Fn(&Location) -> Option<Location>,
    home: Location,
    unelevate: Option<&'a LocationMapper<'a>>,
}

impl<'a> SessionFilter<'a> {
    pub fn new(
        restorable: &'a dyn Fn(&Location) -> bool,
        origin: &'a dyn Fn(&Location) -> Option<Location>,
        home: Location,
    ) -> Self {
        Self {
            restorable,
            origin,
            home,
            unelevate: None,
        }
    }

    /// Saves locations opened with administrator rights without them:
    /// `unelevate` maps such a location to its normal form (`None` for any
    /// other). `admin:` locations need a new authentication in a new process,
    /// so a restart opens the same place with normal rights.
    #[must_use]
    pub fn with_unelevate(mut self, unelevate: &'a LocationMapper<'a>) -> Self {
        self.unelevate = Some(unelevate);
        self
    }

    fn unelevated(&self, location: &mut SessionLocation) {
        if let Some(unelevate) = self.unelevate
            && let Some(plain) = location.to_location().and_then(|l| unelevate(&l))
        {
            *location = SessionLocation::from_location(&plain);
        }
    }

    fn keeps(&self, location: &SessionLocation) -> bool {
        // A kind this version does not know is kept untouched.
        location
            .to_location()
            .is_none_or(|location| (self.restorable)(&location))
    }

    /// The location to save for `current`, given the tab's back history (oldest
    /// first, already filtered).
    fn replacement(&self, current: &Location, back: &[SessionLocation]) -> Location {
        let mut location = current.clone();
        // An origin can itself be a view (search results fed from a usage view).
        for _ in 0..8 {
            if (self.restorable)(&location) {
                return location;
            }
            match (self.origin)(&location) {
                Some(origin) if origin != location => location = origin,
                _ => break,
            }
        }
        back.iter()
            .rev()
            .filter_map(SessionLocation::to_location)
            .find(|entry| (self.restorable)(entry))
            .unwrap_or_else(|| self.home.clone())
    }

    fn history(&self, entries: &mut Vec<SessionLocation>) {
        for entry in entries.iter_mut() {
            self.unelevated(entry);
        }
        entries.retain(|entry| self.keeps(entry));
        entries.dedup();
    }

    fn tab(&self, tab: &mut SessionTab) {
        self.history(&mut tab.history_back);
        self.history(&mut tab.history_forward);
        self.unelevated(&mut tab.location);
        if let Some(home) = &mut tab.lock_home {
            self.unelevated(home);
            // The folder of the lock must be one a new process can open;
            // without it the tab's own (saved) location is the folder.
            if !self.keeps(home) {
                tab.lock_home = None;
            }
        }
        for mark in &mut tab.marks {
            self.unelevated(&mut mark.location);
        }
        tab.marks.retain(|mark| self.keeps(&mark.location));
        if self.keeps(&tab.location) {
            return;
        }
        let Some(current) = tab.location.to_location() else {
            return;
        };
        let replacement =
            SessionLocation::from_location(&self.replacement(&current, &tab.history_back));
        // Going back must not lead to the place the tab already shows.
        while tab.history_back.last() == Some(&replacement) {
            tab.history_back.pop();
        }
        tab.location = replacement;
    }
}

impl WindowSession {
    /// Removes what a new process could not open again (see [`SessionFilter`]) from
    /// the tabs, closed tabs and marks.
    pub fn retain_restorable(&mut self, filter: &SessionFilter<'_>) {
        for panel in &mut self.panels {
            for tab in panel.tabs.iter_mut().chain(&mut panel.closed_tabs) {
                filter.tab(tab);
            }
        }
    }
}

impl Session {
    /// Removes what a new process could not open again (see [`SessionFilter`]) from
    /// the tabs, closed tabs, marks and recent locations of every window.
    pub fn retain_restorable(&mut self, filter: &SessionFilter<'_>) {
        for window in &mut self.windows {
            window.retain_restorable(filter);
        }
        for location in &mut self.recent_locations {
            filter.unelevated(location);
        }
        self.recent_locations
            .retain(|location| filter.keeps(location));
        self.recent_locations.dedup();
    }
}

pub struct SessionStore {
    path: PathBuf,
    session: Session,
    diagnostic: Option<String>,
    writer: Arc<Writer>,
}

/// What the writes of one [`SessionStore`] share: they happen one at a time,
/// and a write that waited behind a newer one is dropped.
#[derive(Debug, Default)]
struct Writer {
    /// The number of the newest [`PendingSave`].
    newest: AtomicU64,
    done: Mutex<Written>,
}

/// The last successful write.
#[derive(Debug, Default)]
struct Written {
    number: u64,
    text: Option<String>,
    /// The file could not be read and no copy of it could be made: it is
    /// written only after one.
    uncopied: bool,
}

/// The session as it was when [`SessionStore::prepare_save`] took it, to be
/// written on any thread: serializing 100,000 marks takes long.
#[derive(Debug)]
#[must_use = "nothing is written until `write` is called"]
pub struct PendingSave {
    path: PathBuf,
    session: Session,
    number: u64,
    writer: Arc<Writer>,
}

impl PendingSave {
    /// Writes the file atomically, unless it holds this text already or a
    /// later save has written since this one was prepared. Waits for a write
    /// that is going on. Returns whether the file was written.
    ///
    /// # Errors
    /// Serializing or writing fails; the next save tries again.
    pub fn write_if_changed(self) -> Result<bool, SessionError> {
        self.write_with(false)
    }

    fn write_with(self, always: bool) -> Result<bool, SessionError> {
        let mut done = self
            .writer
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.number < done.number {
            return Ok(false);
        }
        let contents = session_text(&self.session)?;
        if !always && done.text.as_ref() == Some(&contents) {
            done.number = self.number;
            return Ok(false);
        }
        if done.uncopied {
            if self.path.exists() {
                keep_copy(&self.path)?;
            }
            done.uncopied = false;
        }
        atomic_write(&self.path, contents.as_bytes())?;
        done.number = self.number;
        done.text = Some(contents);
        Ok(true)
    }
}

impl SessionStore {
    /// Opens the session file. An explicit config directory or `LCMD_CONFIG_DIR` also
    /// determines the session location, which makes isolated runs easy to test.
    pub fn open(config_dir: Option<&Path>) -> Result<Self, SessionError> {
        let path = resolve_session_path(config_dir)?;
        Self::open_at(path)
    }

    pub fn open_at(path: impl Into<PathBuf>) -> Result<Self, SessionError> {
        let path = path.into();
        let mut store = Self {
            path,
            session: Session::default(),
            diagnostic: None,
            writer: Arc::default(),
        };
        match fs::read(&store.path) {
            Ok(contents) => store.load(&contents),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(store)
    }

    /// Takes the session from `contents`. A file that cannot be read is
    /// copied, and the defaults stay.
    fn load(&mut self, contents: &[u8]) {
        let parsed = std::str::from_utf8(contents)
            .map_err(|_| gettext("the text is not valid UTF-8"))
            .and_then(|text| {
                toml::from_str(text).map_err(|error: toml::de::Error| error.to_string())
            });
        match parsed {
            Ok(session) => {
                self.session = session;
                self.session.migrate();
                self.session.dialog_histories.migrate_legacy_masks();
                self.session
                    .dialog_histories
                    .map_locations(crate::network::ssh_alias::to_mount_uri);
            }
            Err(error) => {
                self.diagnostic = Some(match keep_copy(&self.path) {
                    // Translators: {error} is the parse error, {path} the backup file.
                    Ok(backup) => gettext(
                        "Could not load session ({error}); starting with defaults. Backed up to {path}.",
                    )
                    .fill(&[("error", &error), ("path", &backup.display())]),
                    Err(backup_error) => {
                        self.writer
                            .done
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .uncopied = true;
                        // Translators: {error} is the parse error, {backup_error} why the backup failed.
                        gettext(
                            "Could not load session ({error}); starting with defaults. Backup failed: {backup_error}.",
                        )
                        .fill(&[("error", &error), ("backup_error", &backup_error)])
                    }
                });
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    pub fn diagnostic(&self) -> Option<&str> {
        self.diagnostic.as_deref()
    }

    /// Writes the session now (after a write going on in another thread, which
    /// cannot write over it afterwards).
    ///
    /// # Errors
    /// Serializing or writing fails.
    pub fn save(&self) -> Result<(), SessionError> {
        self.prepare_save().write_with(true).map(|_| ())
    }

    /// Takes the session as it is now, to be written later
    /// ([`PendingSave::write_if_changed`]).
    pub fn prepare_save(&self) -> PendingSave {
        let mut session = self.session.clone();
        session
            .dialog_histories
            .map_locations(crate::network::ssh_alias::to_real_uri);
        PendingSave {
            path: self.path.clone(),
            session,
            number: self.writer.newest.fetch_add(1, Ordering::Relaxed) + 1,
            writer: Arc::clone(&self.writer),
        }
    }
}

/// `session` as `toml::to_string_pretty` writes it. That function moves the
/// rest of the text once for every table, so quitting with 100,000 marked
/// items hung for half a minute; writing the buffer out goes through it once.
fn session_text(session: &Session) -> Result<String, toml::ser::Error> {
    let mut buffer = toml::ser::Buffer::new();
    session.serialize(toml::ser::Serializer::pretty(&mut buffer))?;
    Ok(buffer.to_string())
}

pub(crate) fn resolve_session_path(
    config_override: Option<&Path>,
) -> Result<PathBuf, SessionError> {
    if let Some(directory) = config_override
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("LCMD_CONFIG_DIR").map(PathBuf::from))
    {
        return Ok(directory.join(SESSION_FILE_NAME));
    }
    if let Some(directory) = crate::config::portable::data_dir() {
        return Ok(directory.join(SESSION_FILE_NAME));
    }
    ProjectDirs::from("io.github", "mrgryzon", "lcmd")
        .map(|directories| {
            directories
                .state_dir()
                .unwrap_or_else(|| directories.config_dir())
                .join(SESSION_FILE_NAME)
        })
        .ok_or(SessionError::NoSessionDirectory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn one_window_session() -> Session {
        Session {
            windows: vec![WindowSession::default()],
            ..Session::default()
        }
    }

    /// A store on a path without a file, holding one default window.
    fn fresh_store(path: &Path) -> SessionStore {
        let mut store = SessionStore::open_at(path).unwrap();
        store.session_mut().windows.push(WindowSession::default());
        store
    }

    #[test]
    fn very_many_marks_are_written_at_once_and_as_toml_writes_them() {
        let mark = |index: usize| {
            let name = format!("file-{index}.txt");
            SessionMark {
                location: SessionLocation::from_location(&Location::local(
                    Path::new("/home/test").join(&name),
                )),
                name: PathBuf::from(name),
                ..SessionMark::default()
            }
        };
        let mut session = one_window_session();
        let tab = &mut session.windows[0].panels[0].tabs[0];
        tab.history_back
            .push(SessionLocation::from_location(&Location::local("/home")));
        tab.marks = (0..3).map(mark).collect();
        assert_eq!(
            session_text(&session).unwrap(),
            toml::to_string_pretty(&session).unwrap()
        );
        assert_eq!(
            session_text(&Session::default()).unwrap(),
            toml::to_string_pretty(&Session::default()).unwrap()
        );

        session.windows[0].panels[0].tabs[0].marks = (0..100_000).map(mark).collect();
        let started = std::time::Instant::now();
        let text = session_text(&session).unwrap();
        // Under half a second; some 16 s here and half a minute in the app on
        // Windows when the text is moved for every mark.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(text.contains("file-99999.txt"));
    }

    #[test]
    fn remote_locations_are_saved_with_the_real_host_and_loaded_through_the_alias() {
        let (alias, real) = crate::network::ssh_alias::set_test_registry();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.toml");
        let mut store = fresh_store(&path);
        let remote = |uri: String| Location::Remote { uri };
        let tab = &mut store.session_mut().windows[0].panels[0].tabs[0];
        tab.location = SessionLocation::from_location(&remote(format!("{alias}/srv")));
        tab.history_back
            .push(SessionLocation::from_location(&remote(format!(
                "{alias}/home"
            ))));
        let archive = Location::Archive {
            container: Box::new(remote(format!("{alias}/a.zip"))),
            inner: crate::location::ArchivePath(std::path::PathBuf::from("/")),
        };
        store.session_mut().windows[0].panels[1].tabs[0].location =
            SessionLocation::from_location(&archive);
        store
            .session_mut()
            .dialog_histories
            .copy_targets
            .push(format!("{alias}/backup"));
        store.save().unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("lcmd-"), "{text}");
        assert!(text.contains(&format!("{real}/srv")), "{text}");
        assert!(text.contains(&format!("{real}/backup")), "{text}");
        // Saving does not change the session in memory.
        assert_eq!(
            store.session().dialog_histories.copy_targets,
            vec![format!("{alias}/backup")]
        );

        let loaded = SessionStore::open_at(&path).unwrap();
        let tab = &loaded.session().windows[0].panels[0].tabs[0];
        assert_eq!(
            tab.location.to_location(),
            Some(remote(format!("{alias}/srv")))
        );
        assert_eq!(
            tab.history_back[0].to_location(),
            Some(remote(format!("{alias}/home")))
        );
        assert_eq!(
            loaded.session().windows[0].panels[1].tabs[0]
                .location
                .to_location(),
            Some(archive)
        );
        assert_eq!(
            loaded.session().dialog_histories.copy_targets,
            vec![format!("{alias}/backup")]
        );
    }

    #[test]
    fn window_state_round_trips_and_old_files_still_load() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.toml");
        // A session from before the position was saved.
        fs::write(
            &path,
            "[window]\nwidth = 1000\nheight = 700\nmaximized = true\n",
        )
        .unwrap();
        let mut store = SessionStore::open_at(&path).unwrap();
        assert!(store.diagnostic().is_none());
        let window = &store.session().windows[0].window;
        assert_eq!(
            (window.width, window.height, window.maximized),
            (1000, 700, true)
        );
        assert_eq!(window.position(), None);
        let window = &mut store.session_mut().windows[0].window;
        window.width = 1111;
        window.x = Some(-1500);
        window.y = Some(40);
        store.save().unwrap();
        let reopened = SessionStore::open_at(&path).unwrap();
        let window = &reopened.session().windows[0].window;
        assert_eq!(
            (window.width, window.height, window.maximized),
            (1111, 700, true)
        );
        assert_eq!(window.position(), Some((-1500, 40)));
    }

    #[test]
    fn fit_to_monitor_keeps_fitting_sizes_and_shrinks_others() {
        let margin = SessionWindow::MONITOR_MARGIN;
        assert_eq!(
            fit_to_monitor((1200, 800), (2560, 1440), margin),
            (1200, 800)
        );
        assert_eq!(fit_to_monitor((1280, 800), (960, 540), margin), (880, 444));
        assert_eq!(
            fit_to_monitor((1280, 800), (1920, 1080), margin),
            (1280, 800)
        );
        // Only the axis that does not fit shrinks.
        assert_eq!(
            fit_to_monitor((1200, 800), (1366, 768), margin),
            (1200, 672)
        );
        // A tiny monitor never goes below the floor; an unknown one changes nothing.
        assert_eq!(
            fit_to_monitor((1200, 800), (200, 100), margin),
            SessionWindow::FLOOR_SIZE
        );
        assert_eq!(fit_to_monitor((1200, 800), (0, 0), margin), (1200, 800));
        // A size already below the floor is not enlarged.
        assert_eq!(fit_to_monitor((300, 200), (200, 100), margin), (300, 200));
    }

    #[test]
    fn a_saved_size_is_only_shrunk_when_no_monitor_holds_it() {
        let a = SessionWindow::FRAME_ALLOWANCE;
        let laptop = (1366, 768);
        let big = (2560, 1440);
        // Nearly the whole screen is the user's choice: kept, no margin.
        let near = (1366 - a.0, 768 - a.1);
        assert_eq!(fit_saved_to_monitors(near, &[laptop], a), near);
        // Larger than every monitor: clamped to the largest.
        assert_eq!(
            fit_saved_to_monitors((5000, 3000), &[laptop, big], a),
            (2560 - a.0, 1440 - a.1)
        );
        // Fits the big monitor listed second, not the first: unchanged.
        assert_eq!(
            fit_saved_to_monitors((2000, 1200), &[laptop, big], a),
            (2000, 1200)
        );
        // Too big for the only monitor: shrunk to it, frame included.
        assert_eq!(
            fit_saved_to_monitors((1366, 768), &[laptop], (50, 50)),
            (1316, 718)
        );
        // No monitor known: unchanged.
        assert_eq!(fit_saved_to_monitors((5000, 3000), &[], a), (5000, 3000));
    }

    #[test]
    fn silly_window_values_are_clamped() {
        let window = SessionWindow {
            width: 0,
            height: u32::MAX,
            x: Some(i32::MAX),
            y: Some(0),
            ..SessionWindow::default()
        };
        assert_eq!(
            window.clamped_size(),
            (SessionWindow::MIN_SIZE.0, SessionWindow::MAX_SIZE.1)
        );
        assert_eq!(window.position(), None);
        assert_eq!(
            SessionWindow {
                x: Some(5),
                ..SessionWindow::default()
            }
            .position(),
            None
        );
    }

    #[test]
    fn multi_rename_split_ratio_round_trips_and_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.toml");
        let mut store = SessionStore::open_at(&path).unwrap();
        assert_eq!(
            store.session().multi_rename.split_ratio(),
            DEFAULT_SPLIT_RATIO
        );
        store.session_mut().multi_rename.split_ratio = 0.62;
        store.save().unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("[multi_rename]")
        );
        let loaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(loaded.session().multi_rename.split_ratio(), 0.62);
        // A session without the section (older versions) uses the default.
        fs::write(&path, "version = 1\n").unwrap();
        let old = SessionStore::open_at(&path).unwrap();
        assert_eq!(old.session().multi_rename, SessionMultiRename::default());
    }

    #[test]
    fn split_ratio_is_clamped_and_invalid_values_fall_back() {
        assert_eq!(sanitize_split_ratio(0.4), 0.4);
        assert_eq!(sanitize_split_ratio(-1.0), MIN_SPLIT_RATIO);
        assert_eq!(sanitize_split_ratio(0.0), MIN_SPLIT_RATIO);
        assert_eq!(sanitize_split_ratio(7.0), MAX_SPLIT_RATIO);
        assert_eq!(sanitize_split_ratio(f64::INFINITY), DEFAULT_SPLIT_RATIO);
        assert_eq!(sanitize_split_ratio(f64::NAN), DEFAULT_SPLIT_RATIO);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.toml");
        fs::write(&path, "version = 1\n[multi_rename]\nsplit_ratio = nan\n").unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert_eq!(
            store.session().multi_rename.split_ratio(),
            DEFAULT_SPLIT_RATIO
        );
        fs::write(&path, "version = 1\n[multi_rename]\nsplit_ratio = 12.5\n").unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert_eq!(store.session().multi_rename.split_ratio(), MAX_SPLIT_RATIO);
    }

    #[test]
    fn split_positions_and_ratios_convert() {
        assert_eq!(split_position_of(0.5, 600), 300);
        assert_eq!(split_position_of(f64::NAN, 600), 294);
        assert_eq!(split_position_of(0.5, -5), 0);
        assert_eq!(split_ratio_of(300, 600), Some(0.5));
        assert_eq!(split_ratio_of(10, 0), None);
        assert_eq!(split_ratio_of(-20, 600), Some(MIN_SPLIT_RATIO));
        assert_eq!(split_ratio_of(600, 600), Some(MAX_SPLIT_RATIO));
    }

    #[test]
    fn legacy_mask_history_is_converted_and_only_the_new_format_is_saved() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.toml");
        fs::write(
            &path,
            "version = 1\n[dialog_histories]\ncopy_targets = [\"/x\"]\nmasks = [\"*.txt\", \"regex:^a\", \"(?i)*.JPG\", \"*.txt\", \"\"]\n",
        )
        .unwrap();
        let mut store = SessionStore::open_at(&path).unwrap();
        assert_eq!(store.diagnostic(), None);
        let histories = &store.session().dialog_histories;
        assert_eq!(
            histories.patterns,
            [
                crate::Pattern::glob("*.txt"),
                crate::Pattern::regex("^a"),
                crate::Pattern {
                    case_sensitive: false,
                    ..crate::Pattern::glob("*.JPG")
                },
            ]
        );
        assert_eq!(histories.masks.len(), 0);
        assert_eq!(histories.copy_targets, ["/x"]);
        store.session_mut().dialog_histories.patterns.remove(0);
        store.save().unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("masks"), "{saved}");
        assert!(saved.contains("[[dialog_histories.patterns]]"), "{saved}");
        let reloaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(reloaded.session().dialog_histories.patterns.len(), 2);

        // A file that already has patterns keeps them; stale masks are dropped.
        fs::write(
            &path,
            "[dialog_histories]\nmasks = [\"*.old\"]\n[[dialog_histories.patterns]]\nkind = \"glob\"\ntext = \"*.new\"\ncase_sensitive = true\n",
        )
        .unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert_eq!(
            store.session().dialog_histories.patterns,
            [crate::Pattern::glob("*.new")]
        );
    }

    #[test]
    fn pattern_recents_round_trip_in_dialog_histories() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.toml");
        let mut store = SessionStore::open_at(&path).unwrap();
        store.session_mut().dialog_histories.patterns = vec![
            crate::Pattern::regex("^a$"),
            crate::Pattern {
                case_sensitive: false,
                ..crate::Pattern::glob("*.TXT")
            },
        ];
        store.save().unwrap();
        let loaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(
            loaded.session().dialog_histories.patterns,
            store.session().dialog_histories.patterns
        );
    }

    #[test]
    fn session_round_trips_a_custom_column_sort_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        let mut store = fresh_store(&path);
        store.session_mut().windows[0].panels[0].tabs[0].sort.key =
            crate::SortKey::Custom("owner".to_owned());
        store.save().unwrap();
        let loaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(
            loaded.session().windows[0].panels[0].tabs[0].sort.key,
            crate::SortKey::Custom("owner".to_owned())
        );
    }

    #[test]
    fn session_keeps_the_miller_view_mode_of_a_tab() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        let mut store = fresh_store(&path);
        store.session_mut().windows[0].panels[0].tabs[0].view_mode = "miller".to_owned();
        store.save().unwrap();
        let loaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(
            loaded.session().windows[0].panels[0].tabs[0].view_mode,
            "miller"
        );
    }

    #[test]
    fn session_round_trips_panel_tabs_sort_and_dialog_histories() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        let mut store = fresh_store(&path);
        let tab = &mut store.session_mut().windows[0].panels[0].tabs[0];
        tab.location = SessionLocation::from_location(&Location::local("/home/test"));
        tab.sort.ascending = false;
        tab.view_mode = "brief".to_owned();
        tab.history_back
            .push(SessionLocation::from_location(&Location::local("/home")));
        tab.history_forward
            .push(SessionLocation::from_location(&Location::local("/tmp")));
        tab.marks.push(SessionMark {
            location: SessionLocation::from_location(&Location::local("/home/test/file.txt")),
            name: PathBuf::from("file.txt"),
            ..SessionMark::default()
        });
        tab.show_hidden = false;
        tab.filter = "*.txt".to_owned();
        tab.quick_search = "fi".to_owned();
        store
            .session_mut()
            .dialog_histories
            .copy_targets
            .push("/destination".to_owned());
        store
            .session_mut()
            .dialog_histories
            .unpack_targets
            .push("/unpacked".to_owned());
        store
            .session_mut()
            .dialog_histories
            .pack_targets
            .push("/packed/a.zip".to_owned());
        store.save().unwrap();

        let loaded = SessionStore::open_at(&path).unwrap();
        let tab = &loaded.session().windows[0].panels[0].tabs[0];
        assert_eq!(
            tab.location.to_location(),
            Some(Location::local("/home/test"))
        );
        assert!(!tab.sort.ascending);
        assert_eq!(tab.view_mode, "brief");
        assert_eq!(
            tab.history_back[0].to_location(),
            Some(Location::local("/home"))
        );
        assert_eq!(
            tab.history_forward[0].to_location(),
            Some(Location::local("/tmp"))
        );
        assert_eq!(tab.marks[0].name, PathBuf::from("file.txt"));
        assert!(!tab.show_hidden);
        assert_eq!(tab.filter, "*.txt");
        assert_eq!(tab.quick_search, "fi");
        assert_eq!(
            loaded.session().dialog_histories.copy_targets,
            ["/destination"]
        );
        assert_eq!(
            loaded.session().dialog_histories.unpack_targets,
            ["/unpacked"]
        );
        assert_eq!(
            loaded.session().dialog_histories.pack_targets,
            ["/packed/a.zip"]
        );
    }

    #[test]
    fn obsolete_tab_lock_is_discarded_but_other_extra_fields_survive() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        fs::write(
            &path,
            r#"
                [[panels]]
                active_tab = 0
                [[panels.tabs]]
                locked = true
                future_field = "kept"
                [panels.tabs.location]
                kind = "local"
                path = "/open"
                [[panels.closed_tabs]]
                locked = true
                [panels.closed_tabs.location]
                kind = "local"
                path = "/closed"
                [[panels]]
            "#,
        )
        .unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert!(store.diagnostic().is_none());
        let panel = &store.session().windows[0].panels[0];
        assert_eq!(
            panel.tabs[0].location.to_location(),
            Some(Location::local("/open"))
        );
        assert_eq!(
            panel.closed_tabs[0].location.to_location(),
            Some(Location::local("/closed"))
        );
        assert_eq!(
            panel.tabs[0]
                .extra
                .get("future_field")
                .and_then(toml::Value::as_str),
            Some("kept")
        );
        assert!(!panel.tabs[0].extra.contains_key("locked"));
        assert!(!panel.closed_tabs[0].extra.contains_key("locked"));
        store.save().unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("locked ="));
        assert!(saved.contains("future_field"));
    }

    #[test]
    fn a_tab_lock_is_saved_and_old_sessions_without_one_load_unlocked() {
        use crate::state::TabLock;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        fs::write(
            &path,
            r#"
                [[panels]]
                [[panels.tabs]]
                [panels.tabs.location]
                kind = "local"
                path = "/old"
                [[panels]]
            "#,
        )
        .unwrap();
        let mut store = SessionStore::open_at(&path).unwrap();
        let tab = &mut store.session_mut().windows[0].panels[0].tabs[0];
        assert_eq!(tab.lock, TabLock::Unlocked);
        assert_eq!(tab.lock_home, None);
        tab.lock = TabLock::Roaming;
        tab.lock_home = Some(SessionLocation::from_location(&Location::local("/home")));
        store.save().unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("lock = \"roaming\"")
        );
        let loaded = SessionStore::open_at(&path).unwrap();
        let tab = &loaded.session().windows[0].panels[0].tabs[0];
        assert_eq!(tab.lock, TabLock::Roaming);
        assert_eq!(
            tab.lock_home
                .as_ref()
                .and_then(SessionLocation::to_location),
            Some(Location::local("/home"))
        );
    }

    #[test]
    fn missing_session_fields_use_defaults_and_unknown_fields_survive() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        fs::write(&path, "future_field = \"kept\"\n").unwrap();

        let store = SessionStore::open_at(&path).unwrap();

        // No window saved: the start opens one with the defaults.
        assert_eq!(store.session().windows.len(), 0);
        assert_eq!(store.session().restore_set(false).len(), 0);
        assert_eq!(store.session().restore_set(true).len(), 0);
        assert_eq!(WindowSession::default().window.width, 1200);
        assert_eq!(WindowSession::default().panels[0].tabs[0].view_mode, "full");
        assert_eq!(
            store
                .session()
                .extra
                .get("future_field")
                .and_then(toml::Value::as_str),
            Some("kept")
        );
    }

    fn local(path: &str) -> SessionLocation {
        SessionLocation::from_location(&Location::local(path))
    }

    fn virtual_location(id: &str) -> SessionLocation {
        SessionLocation::from_location(&Location::Virtual { id: id.into() })
    }

    fn registry() -> crate::VfsRegistry {
        let registry = crate::VfsRegistry::default();
        for namespace in ["usage:", "search-", "branch-"] {
            registry.register_virtual_namespace(
                namespace,
                std::sync::Arc::new(crate::MemoryVfs::new(Vec::new())),
            );
        }
        registry.register(
            Location::Virtual {
                id: "memory".into(),
            },
            std::sync::Arc::new(crate::MemoryVfs::new(Vec::new())),
        );
        registry
    }

    fn filter_with<'a>(
        registry: &'a crate::VfsRegistry,
        origin: &'a dyn Fn(&Location) -> Option<Location>,
    ) -> SessionFilter<'a> {
        // The closure borrows the registry for the duration of the test.
        let restorable: &'a dyn Fn(&Location) -> bool =
            Box::leak(Box::new(move |location: &Location| {
                registry.is_restorable(location)
            }));
        SessionFilter::new(restorable, origin, Location::local("/home/u"))
    }

    fn tab(location: SessionLocation, back: Vec<SessionLocation>) -> SessionTab {
        SessionTab {
            location,
            history_back: back,
            ..SessionTab::default()
        }
    }

    #[test]
    fn virtual_locations_are_saved_as_their_origin_and_dropped_from_histories() {
        let registry = registry();
        let origin = |location: &Location| match location {
            Location::Virtual { id } if id == "usage:3" => Some(Location::local("/data")),
            Location::Virtual { id } if id == "search-1" => {
                Some(virtual_location("usage:3").to_location().unwrap())
            }
            _ => None,
        };
        let filter = filter_with(&registry, &origin);
        let mut session = one_window_session();
        session.windows[0].panels[0].tabs = vec![
            // Usage view: its scan root.
            tab(
                virtual_location("usage:3"),
                vec![local("/a"), local("/data")],
            ),
            // A view whose origin is a view: follows the chain.
            tab(virtual_location("search-1"), vec![local("/a")]),
            // Unknown origin: the newest restorable history entry.
            tab(
                virtual_location("branch-9"),
                vec![local("/old"), local("/newest"), virtual_location("memory")],
            ),
            // Nothing else: home.
            tab(
                virtual_location("memory"),
                vec![virtual_location("usage:1")],
            ),
            // Real folders are untouched; dead history entries go, duplicates merge.
            SessionTab {
                location: local("/x"),
                history_back: vec![
                    local("/a"),
                    virtual_location("usage:3"),
                    local("/a"),
                    local("/b"),
                ],
                history_forward: vec![virtual_location("search-1"), local("/c")],
                marks: vec![
                    SessionMark {
                        location: virtual_location("search-1"),
                        name: "gone".into(),
                        ..SessionMark::default()
                    },
                    SessionMark {
                        location: local("/x"),
                        name: "kept".into(),
                        ..SessionMark::default()
                    },
                ],
                ..SessionTab::default()
            },
        ];
        session.windows[0].panels[0].closed_tabs =
            vec![tab(virtual_location("usage:3"), Vec::new())];
        session.recent_locations = vec![local("/r"), virtual_location("usage:3"), local("/r")];
        session.retain_restorable(&filter);

        let tabs = &session.windows[0].panels[0].tabs;
        assert_eq!(tabs[0].location, local("/data"));
        assert_eq!(
            tabs[0].history_back,
            [local("/a")],
            "the origin is not its own Back"
        );
        assert_eq!(tabs[1].location, local("/data"));
        assert_eq!(tabs[2].location, local("/newest"));
        assert_eq!(tabs[2].history_back, [local("/old")]);
        assert_eq!(tabs[3].location, local("/home/u"));
        assert_eq!(tabs[3].history_back.len(), 0);
        assert_eq!(tabs[4].location, local("/x"));
        assert_eq!(tabs[4].history_back, [local("/a"), local("/b")]);
        assert_eq!(tabs[4].history_forward, [local("/c")]);
        assert_eq!(tabs[4].marks.len(), 1);
        assert_eq!(
            session.windows[0].panels[0].closed_tabs[0].location,
            local("/data")
        );
        assert_eq!(session.recent_locations, [local("/r")]);
    }

    #[test]
    fn a_saved_file_holds_only_restorable_locations_and_an_old_file_is_repaired() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        let registry = registry();
        let none = |_: &Location| None;
        let filter = filter_with(&registry, &none);

        let mut store = fresh_store(&path);
        store.session_mut().windows[0].panels[1].tabs =
            vec![tab(virtual_location("usage:3"), vec![local("/before")])];
        store.session_mut().retain_restorable(&filter);
        store.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("virtual"), "{text}");
        assert!(!text.contains("usage"), "{text}");

        // A file an older version wrote.
        fs::write(
            &path,
            "[[panels]]\n\n[[panels]]\n[[panels.tabs]]\n\
             [panels.tabs.location]\nkind = \"virtual\"\nid = \"usage:3\"\n",
        )
        .unwrap();
        let mut store = SessionStore::open_at(&path).unwrap();
        assert_eq!(store.diagnostic(), None);
        store.session_mut().retain_restorable(&filter);
        assert_eq!(
            store.session().windows[0].panels[1].tabs[0]
                .location
                .to_location(),
            Some(Location::local("/home/u"))
        );
    }

    // POSIX paths: `/root` is not absolute on Windows, where nothing is elevated.
    #[cfg(unix)]
    #[test]
    fn elevated_locations_are_saved_with_normal_rights() {
        let registry = registry();
        let none = |_: &Location| None;
        let restorable: &dyn Fn(&Location) -> bool = &|location| registry.is_restorable(location);
        let unelevate = |location: &Location| {
            crate::elevate::unelevated(location, |uri| {
                uri.strip_prefix("admin://").map(PathBuf::from)
            })
        };
        let filter = SessionFilter::new(restorable, &none, Location::local("/home/u"))
            .with_unelevate(&unelevate);
        let admin = |path: &str| {
            SessionLocation::from_location(&Location::Remote {
                uri: format!("admin://{path}"),
            })
        };
        let admin_archive = SessionLocation::from_location(&Location::Archive {
            container: Box::new(Location::Remote {
                uri: "admin:///srv/d.vdi".into(),
            }),
            inner: crate::location::ArchivePath(PathBuf::from("p1")),
        });
        let mut session = one_window_session();
        session.windows[0].panels[0].tabs = vec![
            SessionTab {
                location: admin("/root"),
                history_back: vec![local("/a"), admin("/root/x"), admin("/root")],
                history_forward: vec![admin("/etc")],
                marks: vec![SessionMark {
                    location: admin("/etc"),
                    name: "m".into(),
                    ..SessionMark::default()
                }],
                ..SessionTab::default()
            },
            tab(admin_archive, Vec::new()),
        ];
        session.recent_locations = vec![admin("/root"), local("/root")];
        session.retain_restorable(&filter);
        let tabs = &session.windows[0].panels[0].tabs;
        assert_eq!(tabs[0].location, local("/root"));
        assert_eq!(
            tabs[0].history_back,
            [local("/a"), local("/root/x"), local("/root")]
        );
        assert_eq!(tabs[0].history_forward, [local("/etc")]);
        assert_eq!(tabs[0].marks[0].location, local("/etc"));
        assert_eq!(
            tabs[1].location.to_location(),
            Some(Location::Archive {
                container: Box::new(Location::local("/srv/d.vdi")),
                inner: crate::location::ArchivePath(PathBuf::from("p1")),
            })
        );
        assert_eq!(session.recent_locations, [local("/root")]);

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        let mut store = SessionStore::open_at(&path).unwrap();
        *store.session_mut() = session;
        store.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("admin"), "{text}");
    }

    #[test]
    fn remote_and_archive_locations_stay() {
        let registry = registry();
        let none = |_: &Location| None;
        let filter = filter_with(&registry, &none);
        let remote = SessionLocation::from_location(&Location::Remote {
            uri: "smb://host/share".into(),
        });
        let archive = SessionLocation::from_location(&Location::Archive {
            container: Box::new(Location::local("/missing.zip")),
            inner: crate::location::ArchivePath(PathBuf::new()),
        });
        let mut session = one_window_session();
        session.windows[0].panels[0].tabs = vec![tab(remote.clone(), vec![archive.clone()])];
        session.retain_restorable(&filter);
        assert_eq!(session.windows[0].panels[0].tabs[0].location, remote);
        assert_eq!(session.windows[0].panels[0].tabs[0].history_back, [archive]);
    }

    /// A window whose left panel shows `folder`, to tell windows apart.
    fn window_at(folder: &str) -> WindowSession {
        let mut window = WindowSession::default();
        window.panels[0].tabs[0].location = local(folder);
        window
    }

    fn folders(windows: &[&WindowSession]) -> Vec<String> {
        windows
            .iter()
            .map(|window| {
                window.panels[0].tabs[0]
                    .location
                    .path
                    .as_ref()
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect()
    }

    const VERSION_1_FILE: &str = r#"
version = 1
active_panel = 1

[window]
width = 1000
height = 700
maximized = true
panel_ratio = 0.4
future_window_field = "w"

[multi_rename]
split_ratio = 0.3

[dialog_histories]
copy_targets = ["/copy"]

[[recent_locations]]
kind = "local"
path = "/recent"

[[panels]]
active_tab = 1
[[panels.tabs]]
[panels.tabs.location]
kind = "local"
path = "/left/one"
[[panels.tabs]]
view_mode = "brief"
[panels.tabs.location]
kind = "local"
path = "/left/two"

[[panels]]
[[panels.tabs]]
[panels.tabs.location]
kind = "local"
path = "/right"
"#;

    #[test]
    fn a_single_window_file_loads_as_one_window_and_is_saved_in_the_new_format() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        fs::write(&path, VERSION_1_FILE).unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert_eq!(store.diagnostic(), None);
        let session = store.session();
        assert_eq!(session.version, SESSION_VERSION);
        assert_eq!(session.windows.len(), 1);
        let window = &session.windows[0];
        assert_eq!(
            (
                window.window.width,
                window.window.height,
                window.window.maximized
            ),
            (1000, 700, true)
        );
        assert_eq!(window.window.panel_ratio, 0.4);
        assert_eq!(
            window
                .window
                .extra
                .get("future_window_field")
                .and_then(toml::Value::as_str),
            Some("w")
        );
        assert_eq!(window.active_panel, 1);
        assert_eq!(window.panels[0].active_tab, 1);
        assert_eq!(window.panels[0].tabs.len(), 2);
        assert_eq!(window.panels[0].tabs[1].view_mode, "brief");
        assert_eq!(window.panels[1].tabs[0].location, local("/right"));
        // Shared things stay at the top, once.
        assert_eq!(session.dialog_histories.copy_targets, ["/copy"]);
        assert_eq!(session.multi_rename.split_ratio(), 0.3);
        assert_eq!(session.recent_locations, [local("/recent")]);
        // Both the default and "all windows" restore that one window.
        assert_eq!(session.restore_set(false), [window]);
        assert_eq!(session.restore_set(true), [window]);

        store.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("version = 2"), "{text}");
        assert!(text.contains("[[windows]]"), "{text}");
        assert!(!text.contains("\n[window]"), "{text}");
        assert!(!text.contains("\n[[panels]]"), "{text}");
        // The window's own fields moved under `[[windows]]`; nothing is left at the top.
        let top = &text[..text.find("[[windows]]").unwrap()];
        assert!(!top.contains("active_panel"), "{text}");
        assert!(!top.contains("panel_ratio"), "{text}");
        let reloaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(reloaded.session(), store.session());
    }

    #[test]
    fn a_partial_single_window_file_still_gets_a_window() {
        // Only the geometry was written (the oldest files).
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        fs::write(&path, "[window]\nwidth = 900\nheight = 600\n").unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert_eq!(store.session().windows.len(), 1);
        assert_eq!(store.session().windows[0].window.width, 900);
        assert_eq!(
            store.session().windows[0].panels,
            WindowSession::default().panels
        );
    }

    #[test]
    fn several_windows_round_trip_with_their_own_tabs_and_geometry() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        let mut store = SessionStore::open_at(&path).unwrap();
        let mut first = window_at("/first");
        first.window.width = 1111;
        first.panels[0].tabs.push(SessionTab {
            location: local("/first/second-tab"),
            ..SessionTab::default()
        });
        first.panels[0].active_tab = 1;
        let mut second = window_at("/second");
        second.window.maximized = true;
        second.active_panel = 1;
        second.panels[1].closed_tabs.push(SessionTab::default());
        store.session_mut().windows = vec![first, second];
        store.session_mut().last_window = 1;
        store.session_mut().dialog_histories.copy_targets = vec!["/shared".to_owned()];
        store.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("[[windows]]").count(), 2, "{text}");
        assert_eq!(text.matches("copy_targets").count(), 1, "{text}");
        let loaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(loaded.session(), store.session());
        assert_eq!(loaded.session().windows[0].window.width, 1111);
        assert_eq!(loaded.session().windows[0].panels[0].tabs.len(), 2);
        assert!(loaded.session().windows[1].window.maximized);
        assert_eq!(loaded.session().windows[1].active_panel, 1);
        assert_eq!(loaded.session().last_window, 1);
    }

    #[test]
    fn the_default_restore_is_the_window_closed_last_and_the_setting_restores_all() {
        // (windows saved, last_window, restore all?, expected folders)
        let cases: [(&[&str], usize, bool, &[&str]); 7] = [
            (&[], 0, false, &[]),
            (&[], 0, true, &[]),
            (&["/a"], 0, false, &["/a"]),
            (&["/a", "/b", "/c"], 1, false, &["/b"]),
            (&["/a", "/b", "/c"], 2, true, &["/a", "/b", "/c"]),
            // A damaged index falls back to the last window, never panics.
            (&["/a", "/b"], 9, false, &["/b"]),
            (&["/a", "/b"], 9, true, &["/a", "/b"]),
        ];
        for (saved, last, all, expected) in cases {
            let mut session = Session {
                windows: saved.iter().map(|folder| window_at(folder)).collect(),
                last_window: last,
                ..Session::default()
            };
            // The same clamping as when a file is read.
            session.migrate();
            assert_eq!(
                folders(&session.restore_set(all)),
                expected,
                "saved {saved:?}, last {last}, all {all}"
            );
        }
    }

    #[test]
    fn a_file_with_too_many_windows_restores_a_limited_number() {
        let mut text = String::from("version = 2\nlast_window = 100\n");
        for index in 0..MAX_WINDOWS + 5 {
            let _ = write!(
                text,
                "[[windows]]\n[[windows.panels]]\n[[windows.panels.tabs]]\n[windows.panels.tabs.location]\nkind = \"local\"\npath = \"/w{index}\"\n[[windows.panels]]\n"
            );
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        fs::write(&path, text).unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert_eq!(store.diagnostic(), None);
        assert_eq!(store.session().windows.len(), MAX_WINDOWS);
        assert_eq!(store.session().restore_set(true).len(), MAX_WINDOWS);
        assert_eq!(store.session().last_window, MAX_WINDOWS - 1);
    }

    #[test]
    fn recording_a_quit_keeps_the_windows_open_and_marks_the_one_closed_last() {
        struct Case {
            name: &'static str,
            /// The file before the run.
            before: &'static [&'static str],
            open: &'static [&'static str],
            active: usize,
            closed_last: Option<&'static str>,
            windows: &'static [&'static str],
            last: usize,
        }
        let cases = [
            Case {
                name: "one window closed",
                before: &["/old"],
                open: &["/a"],
                active: 0,
                closed_last: None,
                windows: &["/a"],
                last: 0,
            },
            Case {
                name: "quit with three windows: the one in use is the last closed",
                before: &[],
                open: &["/a", "/b", "/c"],
                active: 1,
                closed_last: Some("/gone"),
                windows: &["/a", "/b", "/c"],
                last: 1,
            },
            Case {
                name: "two closed one by one, the last is the one that remained",
                before: &["/old"],
                open: &["/c"],
                active: 0,
                closed_last: Some("/b"),
                windows: &["/c"],
                last: 0,
            },
            Case {
                name: "nothing open any more: the window closed last",
                before: &["/old1", "/old2"],
                open: &[],
                active: 0,
                closed_last: Some("/b"),
                windows: &["/b"],
                last: 0,
            },
            Case {
                name: "nothing known: the file stays",
                before: &["/old1", "/old2"],
                open: &[],
                active: 0,
                closed_last: None,
                windows: &["/old1", "/old2"],
                last: 0,
            },
            Case {
                name: "an index past the end counts as the last window",
                before: &[],
                open: &["/a", "/b"],
                active: 7,
                closed_last: None,
                windows: &["/a", "/b"],
                last: 1,
            },
        ];
        for case in cases {
            let mut session = Session {
                windows: case.before.iter().map(|folder| window_at(folder)).collect(),
                ..Session::default()
            };
            session.record_quit(
                case.open.iter().map(|folder| window_at(folder)).collect(),
                case.active,
                case.closed_last.map(window_at),
            );
            assert_eq!(
                folders(&session.windows.iter().collect::<Vec<_>>()),
                case.windows,
                "{}",
                case.name
            );
            assert_eq!(session.last_window, case.last, "{}", case.name);
            // The default restore is the window closed last.
            assert_eq!(
                folders(&session.restore_set(false)),
                [case.windows[case.last]],
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn recording_more_windows_than_the_limit_keeps_the_one_closed_last() {
        let open: Vec<_> = (0..MAX_WINDOWS + 4)
            .map(|index| window_at(&format!("/w{index}")))
            .collect();
        let mut session = Session::default();
        session.record_quit(open, 2, None);
        assert_eq!(session.windows.len(), MAX_WINDOWS);
        assert_eq!(
            folders(&session.restore_set(false)),
            ["/w2"],
            "the window in use stays the one to restore"
        );
    }

    #[test]
    fn unrestorable_locations_are_dropped_in_every_window() {
        let registry = registry();
        let none = |_: &Location| None;
        let filter = filter_with(&registry, &none);
        let mut session = Session {
            windows: vec![
                window_at("/a"),
                WindowSession {
                    panels: [
                        SessionPanel {
                            tabs: vec![tab(virtual_location("usage:3"), vec![local("/before")])],
                            ..SessionPanel::default()
                        },
                        SessionPanel::default(),
                    ],
                    ..WindowSession::default()
                },
            ],
            ..Session::default()
        };
        session.retain_restorable(&filter);
        assert_eq!(session.windows[0].panels[0].tabs[0].location, local("/a"));
        assert_eq!(
            session.windows[1].panels[0].tabs[0].location,
            local("/before")
        );
    }

    #[test]
    fn a_prepared_save_skips_unchanged_text_and_never_undoes_a_newer_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.toml");
        let mut store = fresh_store(&path);
        assert!(store.prepare_save().write_if_changed().unwrap());
        assert!(!store.prepare_save().write_if_changed().unwrap());
        store.session_mut().last_window = 0;
        store.session_mut().dialog_histories.searches = vec!["old".into()];
        let old = store.prepare_save();
        store.session_mut().dialog_histories.searches = vec!["new".into()];
        store.save().unwrap();
        // The older one runs after the save of the quit: it is dropped.
        assert!(!old.write_if_changed().unwrap());
        let reloaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(reloaded.session().dialog_histories.searches, ["new"]);
    }

    #[test]
    fn cloud_connections_round_trip_and_damaged_ones_keep_the_session() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE_NAME);
        let location = crate::network::NetworkLocation {
            uri: "s3://photos/".to_owned(),
            endpoint: Some("http://127.0.0.1:9000".to_owned()),
            path_style: true,
            ..crate::network::NetworkLocation::default()
        };
        let connection = crate::network::SessionCloudConnection::of(&location).unwrap();
        let mut store = SessionStore::open_at(&path).unwrap();
        let mut tab = SessionTab {
            location: SessionLocation::from_location(&Location::Remote {
                uri: "s3://photos/a".to_owned(),
            }),
            ..SessionTab::default()
        };
        tab.history_back
            .push(SessionLocation::from_location(&Location::Remote {
                uri: "s3://older/".to_owned(),
            }));
        let mut window = WindowSession::default();
        window.panels[0].tabs = vec![tab];
        store.session_mut().windows = vec![window];
        store.session_mut().cloud_connections = vec![connection.clone()];
        store.save().unwrap();
        let loaded = SessionStore::open_at(&path).unwrap();
        assert_eq!(loaded.session().cloud_connections, vec![connection]);
        let uris = loaded.session().remote_uris();
        assert!(uris.contains(&"s3://photos/a") && uris.contains(&"s3://older/"));

        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("\"http://127.0.0.1:9000\"", "17")).unwrap();
        let damaged = SessionStore::open_at(&path).unwrap();
        assert_eq!(damaged.diagnostic(), None);
        assert!(damaged.session().cloud_connections[0].damaged);
        assert_eq!(damaged.session().windows.len(), 1);

        fs::write(&path, "cloud_connections = 3\n").unwrap();
        let wrong = SessionStore::open_at(&path).unwrap();
        assert_eq!(wrong.diagnostic(), None);
        assert_eq!(wrong.session().cloud_connections, []);
    }
}
