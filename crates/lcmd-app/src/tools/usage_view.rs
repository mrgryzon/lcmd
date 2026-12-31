//! The disk usage tool: options dialog, background scan, and the usage panel.
//!
//! The scan and the cache live in `lcmd_core::disk_usage`. This module opens the
//! options dialog, runs a scan on a worker thread and polls its events from the main
//! loop (the UI never blocks), shows the finished result in a panel as a `usage:`
//! virtual location (a normal panel: history, marks, copy/move/delete on the real
//! files), and handles what is specific to such a panel: Enter on a folder drills down,
//! Target equals source shows the real content in the other panel, and file operations
//! keep the totals right without a rescan.
//!
//! State is per main thread (like `branch_view`): the shared [`UsageCache`], the
//! running scans (one per tab; a scan goes where its tab goes, also into another
//! window, and stops when the tab is closed) and the memoized info lines of usage
//! locations.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::{Arc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::disk_usage::{
    self, APP_USAGE_OTHERS, DiskUsageConfig, LinkPolicy, MAX_TOP, MIN_TOP, MountPolicy,
    SizeMeasure, UsageCache, UsageEvent, UsageMode, UsageOptions, UsageProgress, UsageScan,
    UsageVfs, UsageView,
};
use lcmd_core::plural::plural;
use lcmd_core::{
    CancelToken, Entry, EntryKey, Location, Msg, PropertyValue, Side, VfsError, VfsRegistry, n_,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::chooser::TooltipAway;
use crate::i18n::{Fill, gettext};
use crate::panel::PanelView;
use crate::window::LcmdWindow;

/// Cached trees kept for quick reopening.
const CACHED_TREES: usize = 8;

/// A control of the usage bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageAction {
    Mode(UsageMode),
    Top(usize),
    Measure(SizeMeasure),
    Rescan,
    Cancel,
    Leave,
}

/// What the bar of a usage panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageInfo {
    pub view: UsageView,
    /// The summary line: folder, total and item count.
    pub text: String,
    pub tooltip: String,
}

struct Running {
    scan: UsageScan,
    options: UsageOptions,
    /// The window and tab the scan belongs to; tab ids are only unique within
    /// a window.
    window: glib::WeakRef<LcmdWindow>,
    tab_id: u64,
    /// The panel that shows the progress, and its text.
    shown_in: Option<Side>,
    text: String,
    /// The usage location a rescan returns to once it is done.
    return_to: Option<Location>,
}

struct Shared {
    cache: Arc<UsageCache>,
    /// Running scans by a number of their own.
    scans: RefCell<HashMap<u64, Running>>,
    last_scan: Cell<u64>,
    infos: RefCell<HashMap<Location, Option<UsageInfo>>>,
}

thread_local! {
    static SHARED: Rc<Shared> = Rc::new(Shared {
        cache: Arc::new(UsageCache::new(CACHED_TREES)),
        scans: RefCell::new(HashMap::new()),
        last_scan: Cell::new(0),
        infos: RefCell::new(HashMap::new()),
    });
}

fn shared() -> Rc<Shared> {
    SHARED.with(Rc::clone)
}

/// Registers the `usage:` listing in `registry` and the CSS of the share bars.
pub(crate) fn install(registry: &Arc<VfsRegistry>) {
    let weak: Weak<VfsRegistry> = Arc::downgrade(registry);
    let resolver: disk_usage::Resolver = Arc::new(move |location| match weak.upgrade() {
        Some(registry) => registry.resolve(location),
        // The registry is gone (the window is closing): nothing to elevate.
        None => Arc::new(lcmd_core::LocalVfs),
    });
    registry.register_virtual_namespace(
        disk_usage::NAMESPACE,
        Arc::new(UsageVfs::new(shared().cache.clone(), resolver)),
    );
    install_css();
}

/// `usage-bar-<n>` for 1..=100: a translucent accent fill over the first n percent of
/// a row (the class sits on the row widget, so the fill spans all columns). Adwaita named colours only, so light and dark both work.
fn install_css() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    if INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    let mut css = String::new();
    for percent in 1..=100 {
        let _ = writeln!(
            css,
            ".usage-bar-{percent} {{ background-image: linear-gradient(to right, \
             @lcmd_usage_bar {percent}%, transparent {percent}%); }}"
        );
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

pub(crate) fn is_others_entry(entry: &Entry) -> bool {
    is_others(entry)
}

pub(crate) fn is_usage(location: &Location) -> bool {
    disk_usage::parse_usage_location(location).is_some()
}

fn display(location: &Location) -> String {
    match location {
        Location::Local(path) => path.display().to_string(),
        other => {
            crate::plugins::places::shown(&other.to_string()).unwrap_or_else(|| other.to_string())
        }
    }
}

/// The real folder a usage location shows (also for an "Others" listing).
pub(crate) fn real_root(location: &Location) -> Option<Location> {
    let resolved = shared().cache.resolve(location)?;
    resolved.tree.location(resolved.node)
}

/// The tab title of a usage location.
pub(crate) fn title(location: &Location) -> Option<String> {
    let resolved = shared().cache.resolve(location)?;
    let real = resolved.tree.location(resolved.node)?;
    let name = match &real {
        Location::Local(path) => path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        other => other
            .to_string()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned(),
    };
    // Translators: tab title of a disk usage listing; {name} is the name of the scanned folder.
    Some(gettext("Usage: {name}").fill(&[("name", &name)]))
}

/// The bar content of a usage location (memoized until the tree changes).
pub(crate) fn info(location: &Location) -> Option<UsageInfo> {
    if !is_usage(location) {
        return None;
    }
    let shared = shared();
    if let Some(known) = shared.infos.borrow().get(location) {
        return known.clone();
    }
    let computed = compute_info(&shared.cache, location);
    shared
        .infos
        .borrow_mut()
        .insert(location.clone(), computed.clone());
    computed
}

fn compute_info(cache: &UsageCache, location: &Location) -> Option<UsageInfo> {
    let resolved = cache.resolve(location)?;
    let tree = &resolved.tree;
    let top = tree.top_page(resolved.node, &resolved.view, resolved.page);
    let count = top.count as u64;
    let folder = tree
        .location(resolved.node)
        .map(|real| display(&real))
        .unwrap_or_default();
    let mut text = if top.page == 0 {
        // Translators: summary of a disk usage listing; {folder} is a folder path,
        // {size} the total size and {items} the number of items, such as "3 items".
        gettext("{folder} \u{b7} {size} in {items}").fill(&[
            ("folder", &folder),
            ("size", &crate::appearance::size_format::format(top.total)),
            ("items", &plural(count, "1 item", "{n} items")),
        ])
    } else {
        // A later page of Others: say which items it shows.
        // Translators: summary of a later page of the "Others" row in a disk usage listing;
        // {folder} is a folder path, {size} the total size, {first} and {last} the numbers
        // of the first and last item shown and {count} the number of all items.
        gettext("{folder} \u{b7} {size} \u{b7} Items {first}\u{2013}{last} of {count}").fill(&[
            ("folder", &folder),
            ("size", &crate::appearance::size_format::format(top.total)),
            ("first", &(top.offset + 1)),
            ("last", &(top.offset + top.items.len())),
            ("count", &count),
        ])
    };
    let summary = tree.summary();
    let mut notes = Vec::new();
    if summary.truncated {
        notes.push(gettext("incomplete: the entry limit was reached"));
    }
    let unreadable = tree.errors(resolved.node);
    if unreadable > 0 {
        notes.push(plural(
            unreadable,
            "1 folder could not be read",
            "{n} folders could not be read",
        ));
    }
    if summary.other_file_systems > 0 {
        notes.push(plural(
            summary.other_file_systems,
            "1 mount point not entered",
            "{n} mount points not entered",
        ));
    }
    if !notes.is_empty() {
        text.push_str(" \u{b7} ");
        text.push_str(&notes.join(", "));
    }
    // Translators: tooltip of the disk usage summary; {text} is the summary line,
    // {files} the number of files and {root} the scanned folder.
    let tooltip = gettext("{text}\nFiles: {files}\nScanned: {root}").fill(&[
        ("text", &text),
        ("files", &tree.files(resolved.node)),
        ("root", &display(tree.root_location())),
    ]);
    Some(UsageInfo {
        view: resolved.view,
        text,
        tooltip,
    })
}

/// Drops the memoized bar texts (they contain sizes in the active format).
pub(crate) fn forget_infos() {
    shared().infos.borrow_mut().clear();
}

/// The scan runs in the background, so its result may go to the system.
fn toast(window: &LcmdWindow, message: &str) {
    window.notify(
        crate::window::notice::Notice::new(message)
            .anywhere()
            .replacing("disk-usage"),
    );
}

fn navigate(window: &LcmdWindow, side: Side, location: Location) {
    let active = window.active();
    window.dispatch(Msg::SwitchActiveTo(side));
    if window.location(side) == location {
        window.dispatch(Msg::Refresh);
    } else {
        window.dispatch(Msg::Navigate(location));
    }
    if active != side {
        window.dispatch(Msg::SwitchActiveTo(active));
    }
}

/// Which side shows `panel` as one of its tabs.
fn side_of(window: &LcmdWindow, panel: &PanelView) -> Option<Side> {
    [Side::Left, Side::Right].into_iter().find(|side| {
        window
            .panel(*side)
            .tab_content(panel.tab_id())
            .is_some_and(|content| content == *panel)
    })
}

fn window_of(panel: &PanelView) -> Option<LcmdWindow> {
    panel
        .root()
        .and_then(|root| root.downcast::<LcmdWindow>().ok())
}

fn active_tab_id(window: &LcmdWindow, side: Side) -> u64 {
    window.with_active_tab(side, |tab| tab.id)
}

// --- the options dialog -------------------------------------------------------------

fn is_others(entry: &Entry) -> bool {
    matches!(
        entry.extra.get(APP_USAGE_OTHERS),
        Some(PropertyValue::Bool(true))
    )
}

/// The folder the dialog starts with: the folder under the cursor, else the folder of
/// the active panel (the real folder of a usage panel).
fn default_folder(window: &LcmdWindow, side: Side) -> Location {
    let location = window.location(side);
    if let Some(entry) = window.panel(side).selected_entry()
        && entry.is_dir_like()
        && !is_others(&entry)
    {
        return entry.location.clone();
    }
    if is_usage(&location)
        && let Some(real) = real_root(&location)
    {
        return real;
    }
    match location {
        Location::Virtual { .. } => Location::local(glib::home_dir()),
        other => other,
    }
}

/// The folder the text of the dialog stands for.
fn parse_folder(text: &str, default: &Location) -> Result<Location, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(gettext("Choose a folder."));
    }
    if text == display(default) {
        return Ok(default.clone());
    }
    if let Some(place) = crate::plugins::places::parse(text) {
        return Ok(place);
    }
    if text.contains("://") {
        return if crate::network::valid_uri(text) || crate::network::cloud::valid_uri(text) {
            Ok(Location::Remote {
                uri: text.to_owned(),
            })
        } else {
            Err(gettext("This is not a valid address."))
        };
    }
    let mut path = std::path::PathBuf::from(text);
    if text == "~" || text.starts_with("~/") {
        path = glib::home_dir().join(text.trim_start_matches('~').trim_start_matches('/'));
    } else if path.is_relative()
        && let Location::Local(base) = default
    {
        path = base.join(path);
    }
    if path.is_dir() {
        Ok(Location::local(path))
    } else {
        Err(gettext("This is not a folder."))
    }
}

fn combo(title: &str, name: &str, items: &[&str], selected: u32) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title(title);
    row.set_widget_name(name);
    let items: Vec<String> = items.iter().map(|item| gettext(item)).collect();
    row.set_model(Some(&gtk::StringList::new(
        &items.iter().map(String::as_str).collect::<Vec<_>>(),
    )));
    row.set_selected(selected);
    crate::dialogs::dialog_defaults::show_whole_choice(&row);
    row
}

/// The least and most items the "biggest" spin buttons accept.
pub(crate) fn top_bounds() -> (f64, f64) {
    let bound = |value: usize| f64::from(u32::try_from(value).unwrap_or(u32::MAX));
    (bound(MIN_TOP), bound(MAX_TOP))
}

/// The number of items a "biggest" spin button stands for.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn top_of(spin: f64) -> usize {
    // Clamped to the small range of the spin button first.
    spin.round().clamp(top_bounds().0, top_bounds().1) as usize
}

/// Opens the options dialog (command "Disk usage").
#[allow(clippy::too_many_lines)]
pub(crate) fn open_dialog(window: &LcmdWindow) {
    let side = window.active();
    let default = default_folder(window, side);
    let config = window.config_snapshot().disk_usage;
    let (dialog, content) = crate::dialogs::dialog_defaults::form(
        &gettext("Disk usage"),
        None,
        crate::dialogs::dialog_defaults::WIDE_FORM_WIDTH,
    );

    let folder = adw::EntryRow::new();
    folder.set_title(&gettext("Folder"));
    folder.set_widget_name("usage-dialog-folder");
    folder.set_text(&display(&default));
    folder.set_activates_default(true);
    let browse = gtk::Button::from_icon_name("folder-open-symbolic");
    browse.set_widget_name("usage-dialog-browse");
    browse.set_tooltip_text(Some(&gettext("Browse for a folder")));
    browse.set_valign(gtk::Align::Center);
    browse.add_css_class("flat");
    folder.add_suffix(&browse);

    let top = adw::SpinRow::with_range(top_bounds().0, top_bounds().1, 1.0);
    top.set_title(&gettext("Show the biggest"));
    top.set_subtitle(&gettext("Items listed before \u{201c}Others\u{201d}"));
    top.set_widget_name("usage-dialog-top");
    top.set_value(f64::from(u32::try_from(config.top()).unwrap_or(20)));

    let mode = combo(
        &gettext("List"),
        "usage-dialog-mode",
        &[n_!("Direct children"), n_!("Biggest items at any level")],
        u32::from(config.mode == UsageMode::AnyLevel),
    );
    let links = combo(
        &gettext("Symbolic links"),
        "usage-dialog-links",
        &[n_!("Do not follow"), n_!("Follow")],
        u32::from(config.links == LinkPolicy::Follow),
    );
    let mounts = combo(
        &gettext("Mounted volumes"),
        "usage-dialog-mounts",
        &[
            n_!("Stay on this file system"),
            n_!("Skip mount points"),
            n_!("Cross into other file systems"),
        ],
        match config.mounts {
            MountPolicy::StayOnFileSystem => 0,
            MountPolicy::Skip => 1,
            MountPolicy::Cross => 2,
        },
    );
    let measure = combo(
        &gettext("Size"),
        "usage-dialog-measure",
        &[n_!("File size"), n_!("Disk usage")],
        u32::from(config.measure == SizeMeasure::Allocated),
    );
    measure.set_subtitle(&gettext("Disk usage counts the blocks a file occupies"));

    let group = adw::PreferencesGroup::new();
    for row in [
        folder.upcast_ref::<gtk::Widget>(),
        top.upcast_ref(),
        mode.upcast_ref(),
        links.upcast_ref(),
        mounts.upcast_ref(),
        measure.upcast_ref(),
    ] {
        group.add(row);
    }
    let error = gtk::Label::new(None);
    error.set_widget_name("usage-dialog-error");
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);

    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    cancel.set_widget_name("usage-dialog-cancel");
    let start = gtk::Button::with_label(&gettext("Scan"));
    start.set_widget_name("usage-dialog-start");
    start.add_css_class("suggested-action");
    let buttons = crate::dialogs::dialog_defaults::button_row();
    buttons.append(&cancel);
    buttons.append(&start);

    content.append(&group);
    content.append(&error);
    content.append(&buttons);

    {
        let dialog = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let weak_window = window.downgrade();
        // Weak: the button is in the row.
        let folder = folder.downgrade();
        browse.connect_clicked(move |button| {
            let Some(window) = weak_window.upgrade() else {
                return;
            };
            let chooser = gtk::FileDialog::builder()
                .title(gettext("Choose a folder"))
                .modal(true)
                .build();
            let folder = folder.clone();
            let quiet = TooltipAway::of(button);
            chooser.select_folder(Some(&window), None::<&gio::Cancellable>, move |result| {
                drop(quiet);
                if let Ok(file) = result
                    && let Some(path) = file.path()
                    && let Some(folder) = folder.upgrade()
                {
                    folder.set_text(&path.display().to_string());
                }
            });
        });
    }
    {
        let weak_window = window.downgrade();
        let dialog = dialog.downgrade();
        let default = default.clone();
        let folder = folder.clone();
        start.connect_clicked(move |_| {
            let (Some(window), Some(dialog)) = (weak_window.upgrade(), dialog.upgrade()) else {
                return;
            };
            let root = match parse_folder(&folder.text(), &default) {
                Ok(root) => root,
                Err(message) => {
                    folder.add_css_class("error");
                    error.set_label(&message);
                    error.set_visible(true);
                    return;
                }
            };
            let options = UsageOptions {
                root,
                top: top_of(top.value()),
                mode: if mode.selected() == 1 {
                    UsageMode::AnyLevel
                } else {
                    UsageMode::Children
                },
                links: if links.selected() == 1 {
                    LinkPolicy::Follow
                } else {
                    LinkPolicy::DontFollow
                },
                mounts: match mounts.selected() {
                    1 => MountPolicy::Skip,
                    2 => MountPolicy::Cross,
                    _ => MountPolicy::StayOnFileSystem,
                },
                measure: if measure.selected() == 1 {
                    SizeMeasure::Allocated
                } else {
                    SizeMeasure::Apparent
                },
                ..UsageOptions::new(default.clone())
            };
            remember(&window, &options);
            dialog.close();
            start_usage(&window, window.active(), options);
        });
    }
    folder.connect_changed(|row| {
        row.remove_css_class("error");
    });
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &start);
    // Into the folder's text, not onto its row.
    if let Some(text) = folder.delegate().and_downcast::<gtk::Text>() {
        crate::dialogs::dialog_defaults::initial_focus(&dialog, &text);
    }
    dialog.present(Some(window));
}

fn remember(window: &LcmdWindow, options: &UsageOptions) {
    let mut config: DiskUsageConfig = window.config_snapshot().disk_usage;
    config.remember(options);
    if let Err(message) = window.save_config_setting("disk_usage", &config) {
        window.show_setting_error(&message);
    }
}

// --- scanning -----------------------------------------------------------------------

fn progress_text(options: &UsageOptions, progress: Option<&UsageProgress>) -> String {
    match progress {
        // Translators: progress of a disk usage scan; {root} is the scanned folder,
        // {items} the number of items counted so far, {size} their total size and
        // {current} the folder being read.
        Some(progress) => gettext("Scanning {root} \u{b7} {items} \u{b7} {size} \u{b7} {current}")
            .fill(&[
                ("root", &display(&options.root)),
                (
                    "items",
                    &plural(progress.entries, "1 item counted", "{n} items counted"),
                ),
                (
                    "size",
                    &crate::appearance::size_format::format(progress.bytes),
                ),
                ("current", &display(&progress.directory)),
            ]),
        // Translators: {root} is the folder being scanned.
        None => gettext("Scanning {root}\u{2026}").fill(&[("root", &display(&options.root))]),
    }
}

/// Shows the usage of `options.root` in `side`: at once when a cached scan covers it,
/// else after a background scan.
pub(crate) fn start_usage(window: &LcmdWindow, side: Side, options: UsageOptions) {
    let shared = shared();
    if let Some(location) = shared.cache.open(&options) {
        forget_infos();
        show(window, side, location);
        return;
    }
    start_scan(window, side, options, None);
}

/// Opens a usage location in `side`. A panel in Brief or Thumbnails mode switches to
/// Full first: the usage list needs the Size column and the share bars.
fn show(window: &LcmdWindow, side: Side, location: Location) {
    let panel = window.panel(side);
    if panel.is_brief() || panel.is_thumbnail_mode() {
        let active = window.active();
        window.dispatch(Msg::SwitchActiveTo(side));
        window.dispatch(Msg::SetViewMode("full".to_owned()));
        window.dispatch(Msg::SwitchActiveTo(active));
    }
    navigate(window, side, location);
}

/// The scan of the tab `tab_id` of `window`.
fn scan_of(window: &LcmdWindow, tab_id: u64) -> Option<u64> {
    shared()
        .scans
        .borrow()
        .iter()
        .find(|(_, running)| {
            running.tab_id == tab_id && running.window.upgrade().as_ref() == Some(window)
        })
        .map(|(number, _)| *number)
}

/// The panel of `window` that has the tab `tab_id`.
fn side_of_tab(window: &LcmdWindow, tab_id: u64) -> Option<Side> {
    let state = window.state_snapshot();
    [Side::Left, Side::Right]
        .into_iter()
        .find(|side| state.panel(*side).tabs.iter().any(|tab| tab.id == tab_id))
}

fn start_scan(window: &LcmdWindow, side: Side, options: UsageOptions, return_to: Option<Location>) {
    let shared = shared();
    let tab_id = active_tab_id(window, side);
    let vfs = window.registry().resolve(&options.root);
    let scan = disk_usage::start_scan(vfs, options.clone());
    let text = progress_text(&options, None);
    // Replacing a running scan of the tab cancels it (dropping it cancels).
    if let Some(old) = scan_of(window, tab_id) {
        shared.scans.borrow_mut().remove(&old);
    }
    let number = shared.last_scan.get() + 1;
    shared.last_scan.set(number);
    shared.scans.borrow_mut().insert(
        number,
        Running {
            scan,
            options,
            window: window.downgrade(),
            tab_id,
            shown_in: Some(side),
            text: text.clone(),
            return_to,
        },
    );
    if let Some(content) = window.panel(side).tab_content(tab_id) {
        content.set_usage_scan(Some(text));
    }
    glib::timeout_add_local(Duration::from_millis(80), move || poll(number));
}

/// The tab `tab_id` of `from` is now the tab `new_id` of `to`: its scan goes
/// with it.
pub(crate) fn tab_moved(from: &LcmdWindow, tab_id: u64, to: &LcmdWindow, new_id: u64) {
    let Some(number) = scan_of(from, tab_id) else {
        return;
    };
    if let Some(running) = shared().scans.borrow_mut().get_mut(&number) {
        running.window = to.downgrade();
        running.tab_id = new_id;
        // The new window has yet to be told.
        running.shown_in = None;
    }
}

/// Delivers the events of the scan `number`; ends the polling when it is over.
fn poll(number: u64) -> glib::ControlFlow {
    let shared = shared();
    let mut finished = None;
    let (window, side) = {
        let mut scans = shared.scans.borrow_mut();
        let Some(running) = scans.get_mut(&number) else {
            return glib::ControlFlow::Break;
        };
        let window = running.window.upgrade();
        let side = window
            .as_ref()
            .and_then(|window| side_of_tab(window, running.tab_id));
        // The tab or its window is closed: dropping the scan cancels it.
        let (Some(window), Some(side)) = (window, side) else {
            scans.remove(&number);
            return glib::ControlFlow::Break;
        };
        while let Ok(event) = running.scan.events.try_recv() {
            match event {
                UsageEvent::Progress(update) => {
                    running.text = progress_text(&running.options, Some(&update));
                    running.shown_in = None;
                }
                UsageEvent::Finished(result) => {
                    finished = Some(*result);
                    break;
                }
            }
        }
        (window, side)
    };
    if let Some(result) = finished {
        let Some(running) = shared.scans.borrow_mut().remove(&number) else {
            return glib::ControlFlow::Break;
        };
        finish(&window, side, running, result);
        return glib::ControlFlow::Break;
    }
    // Progress, or the tab is in another panel by now.
    let text = shared
        .scans
        .borrow_mut()
        .get_mut(&number)
        .and_then(|running| {
            let new = running.shown_in != Some(side);
            running.shown_in = Some(side);
            new.then(|| (running.tab_id, running.text.clone()))
        });
    if let Some((tab_id, text)) = text
        && let Some(content) = window.panel(side).tab_content(tab_id)
    {
        content.set_usage_scan(Some(text));
    }
    glib::ControlFlow::Continue
}

fn finish(
    window: &LcmdWindow,
    side: Side,
    running: Running,
    result: Result<disk_usage::UsageTree, VfsError>,
) {
    let tab_id = running.tab_id;
    if let Some(content) = window.panel(side).tab_content(tab_id) {
        content.set_usage_scan(None);
    }
    let tree = match result {
        Ok(tree) => tree,
        Err(VfsError::Cancelled) => return,
        Err(error) => {
            window.notify(
                crate::window::notice::Notice::new(
                    gettext("Could not scan the folder: {error}").fill(&[("error", &error)]),
                )
                .anywhere()
                .high(),
            );
            return;
        }
    };
    let cache = shared().cache.clone();
    let root = cache.insert(&running.options, tree);
    forget_infos();
    let tab_is_active = window
        .state_snapshot()
        .panel(side)
        .tabs
        .get(window.state_snapshot().panel(side).active_tab)
        .is_some_and(|tab| tab.id == tab_id);
    if !tab_is_active {
        toast(
            window,
            // Translators: {root} is the folder that was scanned; "Disk usage" is a command name.
            &gettext("Scanned {root}. Run Disk usage again to open it.")
                .fill(&[("root", &display(&running.options.root))]),
        );
        return;
    }
    let target = running
        .return_to
        .filter(|location| cache.resolve(location).is_some())
        .unwrap_or(root);
    show(window, side, target);
}

// --- the usage panel ----------------------------------------------------------------

/// A control of the usage bar of `panel` was used.
pub(crate) fn bar_action(panel: &PanelView, action: &UsageAction) {
    let (Some(window), shared) = (window_of(panel), shared()) else {
        return;
    };
    let Some(side) = side_of(&window, panel) else {
        return;
    };
    let location = window.location(side);
    match *action {
        UsageAction::Cancel => {
            cancel(&window, panel.tab_id());
        }
        UsageAction::Leave => crate::panel::results_view::leave(&window, side),
        UsageAction::Rescan => {
            let Some(resolved) = shared.cache.resolve(&location) else {
                return;
            };
            let key = resolved.tree.key().clone();
            let options = UsageOptions {
                root: key.root,
                links: key.links,
                mounts: key.mounts,
                top: resolved.view.top,
                mode: resolved.view.mode,
                measure: resolved.view.measure,
                ..UsageOptions::new(resolved.tree.root_location().clone())
            };
            start_scan(&window, side, options, Some(location));
        }
        UsageAction::Mode(mode) => {
            change_view(&window, side, &location, |view| view.mode = mode);
        }
        UsageAction::Measure(measure) => {
            change_view(&window, side, &location, |view| view.measure = measure);
        }
        UsageAction::Top(top) => change_view(&window, side, &location, |view| {
            view.top = top.clamp(MIN_TOP, MAX_TOP);
        }),
    }
}

/// The view options chosen in the bar become the remembered ones, so the next
/// Disk usage dialog starts with what the user last had on screen (the bar shows the
/// view itself, never the saved setting; the tree is reused, nothing is rescanned).
fn remember_view(window: &LcmdWindow, view: &UsageView) {
    let mut config: DiskUsageConfig = window.config_snapshot().disk_usage;
    let top = u32::try_from(view.top.clamp(MIN_TOP, MAX_TOP)).unwrap_or(config.top);
    if config.top == top && config.mode == view.mode && config.measure == view.measure {
        return;
    }
    config.top = top;
    config.mode = view.mode;
    config.measure = view.measure;
    if let Err(message) = window.save_config_setting("disk_usage", &config) {
        window.show_setting_error(&message);
    }
}

/// Shows the same folder with another view; the cached tree is reused.
fn change_view(
    window: &LcmdWindow,
    side: Side,
    location: &Location,
    change: impl FnOnce(&mut UsageView),
) {
    let cache = shared().cache.clone();
    let Some(resolved) = cache.resolve(location) else {
        return;
    };
    let mut view = resolved.view;
    change(&mut view);
    if view == resolved.view {
        return;
    }
    if let Some(next) = cache.with_view(location, view) {
        navigate(window, side, next);
        remember_view(window, &view);
    }
}

fn cancel(window: &LcmdWindow, tab_id: u64) -> bool {
    let Some(number) = scan_of(window, tab_id) else {
        return false;
    };
    let Some(running) = shared().scans.borrow_mut().remove(&number) else {
        return false;
    };
    running.scan.cancel();
    if let Some(side) = side_of_tab(window, tab_id)
        && let Some(content) = window.panel(side).tab_content(tab_id)
    {
        content.set_usage_scan(None);
    }
    true
}

/// Esc in a panel cancels the scan started from its tab. True when it did.
pub(crate) fn escape(panel: &PanelView) -> bool {
    let Some(window) = window_of(panel) else {
        return false;
    };
    cancel(&window, panel.tab_id())
}

/// Whether any scan is running (screenshots wait for it).
pub(crate) fn scan_running() -> bool {
    !shared().scans.borrow().is_empty()
}

/// Whether a scan started from `side`'s active tab is running.
#[cfg(test)]
pub(crate) fn scanning(window: &LcmdWindow, side: Side) -> bool {
    scan_of(window, active_tab_id(window, side)).is_some()
}

#[cfg(test)]
pub(crate) fn cache() -> Arc<UsageCache> {
    shared().cache.clone()
}

/// Enter on a row of a usage panel: a folder opens its own usage view, the Others
/// row the next page of items. False for everything the normal activation
/// handles (files, other panels).
pub(crate) fn activate(window: &LcmdWindow, entry: &Entry) -> bool {
    let location = window.location(window.active());
    if !is_usage(&location) {
        return false;
    }
    if is_others(entry) {
        window.dispatch(Msg::Navigate(entry.location.clone()));
        return true;
    }
    if !entry.is_dir_like() {
        return false;
    }
    match shared().cache.usage_location_of(&location, &entry.location) {
        Some(target) => {
            window.dispatch(Msg::Navigate(target));
            true
        }
        None => false,
    }
}

/// `GoParent` at the root of an archive that was entered from a usage view whose
/// result is gone (cache dropped): the message that opens the archive's folder with
/// the cursor on it instead, because the core would return to the missing view.
pub(crate) fn leave_archive_without_view(window: &LcmdWindow) -> Option<Msg> {
    let (current, back) = window.with_active_tab(window.active(), |tab| {
        (tab.location.clone(), tab.archive_return.clone())
    });
    let back = back?;
    if !is_usage(&back.from) || shared().cache.resolve(&back.from).is_some() {
        return None;
    }
    let Location::Archive { container, inner } = &current else {
        return None;
    };
    if !inner.0.as_os_str().is_empty() || **container != back.archive {
        return None;
    }
    let location = lcmd_core::parent_location(&current)?;
    let name = lcmd_core::location_name(&back.archive).unwrap_or_default();
    Some(Msg::OpenAt {
        location,
        cursor: Some(EntryKey {
            location: back.archive,
            name,
        }),
        new_tab: false,
    })
}

/// Backspace and ".." in a usage panel: one folder up in the result; at the scanned
/// root the real parent of that folder (the usage panel is left, Back returns to it).
pub(crate) fn go_parent(window: &LcmdWindow) {
    let location = window.location(window.active());
    if !is_usage(&location) {
        window.dispatch(Msg::GoParent);
        return;
    }
    if let Some(parent) = lcmd_core::parent_location(&location) {
        // The cursor lands on the row that leads back: the Others row of the page we
        // leave, or the folder we leave.
        let cursor = shared().cache.resolve(&location).and_then(|resolved| {
            if resolved.page > 0 {
                Some(EntryKey {
                    location: location.clone(),
                    name: "Others".into(),
                })
            } else {
                Some(EntryKey {
                    location: resolved.tree.location(resolved.node)?,
                    name: resolved.tree.name(resolved.node).to_owned(),
                })
            }
        });
        window.dispatch(Msg::OpenAt {
            location: parent,
            cursor,
            new_tab: false,
        });
        return;
    }
    let scanned = shared()
        .cache
        .resolve(&location)
        .map(|resolved| resolved.tree.root_location().clone());
    match scanned.and_then(|root| Some((lcmd_core::parent_location(&root)?, root))) {
        Some((parent, root)) => {
            let name = match &root {
                Location::Local(path) => path.file_name().map(std::ffi::OsString::from),
                _ => None,
            }
            .unwrap_or_default();
            window.dispatch(Msg::OpenAt {
                location: parent,
                cursor: Some(EntryKey {
                    location: root,
                    name,
                }),
                new_tab: false,
            });
        }
        None => window.dispatch(Msg::HistoryBack),
    }
}

/// Target equals source in a usage panel: the other panel shows the real content of the
/// item under the cursor (a folder: its content; a file: its folder with the cursor on
/// it; no item or the Others row: the folder the view shows). False outside usage
/// panels, where the normal command runs.
pub(crate) fn show_in_other_panel(window: &LcmdWindow) -> bool {
    let side = window.active();
    let location = window.location(side);
    if !is_usage(&location) {
        return false;
    }
    let (target, cursor) = match window.panel(side).selected_entry() {
        Some(entry) if !is_others(&entry) && entry.is_dir_like() => (entry.location.clone(), None),
        Some(entry) if !is_others(&entry) => match lcmd_core::parent_location(&entry.location) {
            Some(parent) => (parent, Some(entry.key())),
            None => return true,
        },
        _ => match real_root(&location) {
            Some(root) => (root, None),
            None => return true,
        },
    };
    let other = side.other();
    window.dispatch(Msg::SwitchActiveTo(other));
    window.dispatch(Msg::OpenAt {
        location: target,
        cursor,
        new_tab: false,
    });
    window.dispatch(Msg::SwitchActiveTo(side));
    true
}

/// Counts entries again that undo put back where they were. Returns whether any
/// cached scan had one.
pub(crate) fn restored(returned: &[Location]) -> bool {
    let cache = shared().cache.clone();
    let changed: usize = returned
        .iter()
        .map(|location| cache.apply_restored(location))
        .sum();
    if changed > 0 {
        forget_infos();
    }
    changed > 0
}

/// What is at `gone` no longer exists: it leaves the cached trees.
pub(crate) fn forget_gone(gone: &std::collections::HashSet<Location>) {
    let cache = shared().cache.clone();
    for location in gone {
        cache.apply_removed(location);
    }
    forget_infos();
}

/// A job started in the usage panel `location` of `side` ended: what it removed from the
/// file system leaves the cached tree (totals and shares follow) and the list is read
/// again.
pub(crate) fn after_operation(window: &LcmdWindow, location: &Location, keys: &[EntryKey]) {
    let cache = shared().cache.clone();
    for key in keys {
        let gone = window
            .registry()
            .resolve(&key.location)
            .stat_with_cancel(&key.location, &CancelToken::default())
            .is_err_and(|error| error.is_not_found());
        if gone {
            cache.apply_removed(&key.location);
        }
    }
    forget_infos();
    crate::panel::results_check::refresh_tabs(location);
}
