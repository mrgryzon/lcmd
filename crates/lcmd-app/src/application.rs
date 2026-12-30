use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use glib::ExitCode;
use gtk::prelude::*;
use lcmd_core::{
    AppState, ConfigStore, EntryKey, Location, NavHistory, PanelState, SessionFilter,
    SessionLocation, SessionMark, SessionPanel, SessionStore, SessionTab, Side, TabLock, TabState,
    WindowSession,
};
use libadwaita as adw;

use crate::window::LcmdWindow;

fn state_tab(saved: &SessionTab, id: u64, fallback: &Location) -> TabState {
    let location = saved
        .location
        .to_location()
        .unwrap_or_else(|| fallback.clone());
    let mut tab = TabState::new(location, id);
    tab.sort = saved.sort.clone();
    tab.view_mode.clone_from(&saved.view_mode);
    tab.quick_view = saved.quick_view;
    tab.history = NavHistory::from_entries(
        saved
            .history_back
            .iter()
            .filter_map(SessionLocation::to_location)
            .collect(),
        saved
            .history_forward
            .iter()
            .filter_map(SessionLocation::to_location)
            .collect(),
    );
    tab.filter.show_hidden = saved.show_hidden;
    tab.filter.mask = lcmd_core::Mask::parse(&saved.filter).unwrap_or_default();
    tab.filter.quick_search.clone_from(&saved.quick_search);
    if saved.lock.is_locked() {
        tab.lock = saved.lock;
        tab.lock_home = Some(
            saved
                .lock_home
                .as_ref()
                .and_then(SessionLocation::to_location)
                .unwrap_or_else(|| tab.location.clone()),
        );
        // A tab that may change folders starts in its own folder.
        if saved.lock == TabLock::Roaming
            && let Some(home) = &tab.lock_home
        {
            tab.location = home.clone();
        }
    }
    for mark in &saved.marks {
        if let Some(location) = mark.location.to_location() {
            tab.marks.set(
                EntryKey {
                    location,
                    name: mark.name.as_os_str().to_os_string(),
                },
                true,
            );
        }
    }
    tab
}

fn state_panel(saved: &SessionPanel, fallback: &Location, next_id: &mut u64) -> PanelState {
    let tabs = saved
        .tabs
        .iter()
        .map(|saved| {
            *next_id = next_id.wrapping_add(1);
            state_tab(saved, *next_id, fallback)
        })
        .collect::<Vec<_>>();
    let mut panel = if tabs.is_empty() {
        *next_id = next_id.wrapping_add(1);
        PanelState::new(fallback.clone(), *next_id)
    } else {
        PanelState {
            tabs,
            active_tab: saved.active_tab,
            closed_tabs: Vec::new(),
        }
    };
    panel.active_tab = panel.active_tab.min(panel.tabs.len() - 1);
    panel.closed_tabs = saved
        .closed_tabs
        .iter()
        .map(|saved| {
            *next_id = next_id.wrapping_add(1);
            state_tab(saved, *next_id, fallback)
        })
        .collect();
    panel
}

fn session_tab(tab: &TabState, extra: SessionTab) -> SessionTab {
    SessionTab {
        location: SessionLocation::from_location(&tab.location),
        sort: tab.sort.clone(),
        view_mode: tab.view_mode.clone(),
        quick_view: tab.quick_view,
        history_back: tab
            .history
            .back_entries()
            .map(SessionLocation::from_location)
            .collect(),
        history_forward: tab
            .history
            .forward_entries()
            .map(SessionLocation::from_location)
            .collect(),
        marks: tab
            .marks
            .iter()
            .map(|key| SessionMark {
                location: SessionLocation::from_location(&key.location),
                name: key.name.clone().into(),
                ..SessionMark::default()
            })
            .collect(),
        show_hidden: tab.filter.show_hidden,
        filter: tab.filter.mask.pattern().to_owned(),
        quick_search: tab.filter.quick_search.clone(),
        lock: tab.lock,
        lock_home: tab
            .lock_home
            .as_ref()
            .filter(|_| tab.lock.is_locked())
            .map(SessionLocation::from_location),
        extra: extra.extra,
    }
}

fn session_panel(panel: &PanelState, old: SessionPanel) -> SessionPanel {
    SessionPanel {
        active_tab: panel.active_tab,
        tabs: panel
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| session_tab(tab, old.tabs.get(index).cloned().unwrap_or_default()))
            .collect(),
        closed_tabs: panel
            .closed_tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                session_tab(tab, old.closed_tabs.get(index).cloned().unwrap_or_default())
            })
            .collect(),
        extra: old.extra,
    }
}

/// Repairs a session an older version wrote with locations that cannot be opened again
/// (a disk usage view that existed only in memory): they become their origin when it
/// is known, else the nearest restorable history entry, else `home`.
pub(crate) fn repair_session(
    session: &mut lcmd_core::Session,
    config: &lcmd_core::Config,
    home: &Location,
) {
    let registry = crate::window::build_registry(config);
    let restorable = |location: &Location| registry.is_restorable(location);
    let origin = crate::panel::results_view::origin;
    let unelevate = crate::elevate::unelevated;
    session.retain_restorable(
        &SessionFilter::new(&restorable, &origin, home.clone()).with_unelevate(&unelevate),
    );
}

/// What `window` looks like in the session: its panels (tabs, histories, marks), active
/// side and geometry, on top of `base` (what the window was restored from, so that fields
/// this version does not know survive). Locations a new process could not open again are
/// saved as the real folder they stand for.
pub(crate) fn capture_window(window: &LcmdWindow, base: &WindowSession) -> WindowSession {
    let mut session = base.clone();
    capture_session(window, &mut session);
    session
}

/// [`capture_window`] into `session`.
pub(crate) fn capture_session(window: &LcmdWindow, session: &mut WindowSession) {
    let state = window.state_snapshot();
    for side in [Side::Left, Side::Right] {
        let old = session.panels[side.index()].clone();
        session.panels[side.index()] = session_panel(&state.panels[side.index()], old);
    }
    session.active_panel = state.active.index();
    crate::window::window_state::capture(window, &mut session.window);
    let registry = window.registry();
    let restorable = |location: &Location| registry.is_restorable(location);
    let origin = crate::panel::results_view::origin;
    let home = Location::local(glib::home_dir());
    let unelevate = crate::elevate::unelevated;
    session.retain_restorable(
        &SessionFilter::new(&restorable, &origin, home).with_unelevate(&unelevate),
    );
}

/// The state a start from `session` begins with (what `activate` does without
/// command-line locations), for GUI tests of save and restore.
#[cfg(test)]
pub(crate) fn restored_state(session: &WindowSession, fallback: &Location) -> AppState {
    window_state_of(session, [None, None], &[fallback.clone(), fallback.clone()])
}

/// The panels of a saved window. A side in `overrides` (given on the command line) is
/// not restored; `fallbacks` are the locations of sides without a saved tab.
pub(crate) fn window_state_of(
    saved: &WindowSession,
    overrides: [Option<&Location>; 2],
    fallbacks: &[Location; 2],
) -> AppState {
    let mut state = AppState::new(fallbacks[0].clone(), fallbacks[1].clone());
    let mut next_id = 1;
    for side in [Side::Left, Side::Right] {
        if overrides[side.index()].is_none() {
            state.panels[side.index()] = state_panel(
                &saved.panels[side.index()],
                &fallbacks[side.index()],
                &mut next_id,
            );
        }
    }
    state.active = if saved.active_panel == 1 {
        Side::Right
    } else {
        Side::Left
    };
    state
}

/// The absolute form of a local location (a relative command-line folder).
pub(crate) fn absolute(location: Location) -> Location {
    match location {
        Location::Local(path) => std::path::absolute(&path)
            .map_or_else(|_| Location::local(path.clone()), Location::local),
        other => other,
    }
}

/// The state of a window that starts fresh: the two folders, one tab each, the
/// configured visibility of hidden files.
pub(crate) fn fresh_state(
    config: &lcmd_core::Config,
    left: &Location,
    right: &Location,
) -> AppState {
    let mut state = AppState::new(left.clone(), right.clone());
    if !config.general.show_hidden {
        for panel in &mut state.panels {
            for tab in &mut panel.tabs {
                tab.filter.show_hidden = false;
            }
        }
    }
    state
}

/// Writes what the application remembers as a whole when it quits: the layout
/// and the view modes (with their column widths) of `source`.
pub(crate) fn save_at_quit(
    config: &mut ConfigStore,
    source: &LcmdWindow,
) -> Result<(), lcmd_core::ConfigError> {
    config.config_mut().view_modes = source.view_modes();
    config.config_mut().layout = source.layout().config();
    config.save()
}

/// A main window of `app` showing `state`, with the application's one configuration.
pub(crate) fn build_window(
    app: &adw::Application,
    config_store: &Rc<RefCell<Option<ConfigStore>>>,
    state: AppState,
) -> LcmdWindow {
    let config = config_store
        .borrow()
        .as_ref()
        .map_or_else(lcmd_core::Config::default, |store| store.config().clone());
    let window = LcmdWindow::new(
        app,
        state,
        crate::window::WindowOptions {
            show_parent: config.general.show_parent_entry,
            parallelism: config.file_ops.max_parallel_jobs as usize,
            config: config.clone(),
            config_store: config_store.clone(),
        },
    );
    window.set_view_modes(config.view_modes.clone());
    window
}

/// The windows a start restores from the session file.
pub(crate) struct Restore {
    /// The window closed last (it gets the command-line locations and the focus).
    pub(crate) primary: Option<WindowSession>,
    /// The other windows that were open, with `general.restore_all_windows`.
    pub(crate) others: Vec<WindowSession>,
}

/// Reads which windows to restore: the one closed last, or with `all` every
/// window that was open. Nothing for a first start (no file or no windows).
pub(crate) fn restore_set(session: Option<&SessionStore>, all: bool) -> Restore {
    let Some(session) = session.map(SessionStore::session) else {
        return Restore {
            primary: None,
            others: Vec::new(),
        };
    };
    let last = session.last_index();
    Restore {
        primary: last.map(|index| session.windows[index].clone()),
        others: session
            .restore_set(all)
            .into_iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != last)
            .map(|(_, window)| window.clone())
            .filter(|_| all)
            .collect(),
    }
}

/// Opens the windows of the last run besides the one closed last, each with
/// the panels, tabs and geometry it had.
pub(crate) fn restore_other_windows(
    app: &adw::Application,
    config: &Rc<RefCell<Option<ConfigStore>>>,
    saved: &[WindowSession],
    home: &Location,
    with_geometry: bool,
) -> Vec<LcmdWindow> {
    saved
        .iter()
        .map(|saved| {
            let state = window_state_of(saved, [None, None], &[home.clone(), home.clone()]);
            let window = build_window(app, config, state);
            window.set_session_base(saved.clone());
            if with_geometry {
                crate::window::window_state::apply(&window, &saved.window);
            }
            window.present();
            crate::network::cloud::restore(&window);
            window
        })
        .collect()
}

/// What to do with locations that come from outside (the command line of this
/// or another process, forwarded through D-Bus): with `new_window` they open in
/// a new main window of the running instance, otherwise as tabs of the last
/// active one. Without a window (the first start) they are kept for it.
pub(crate) fn open_request(
    app: &adw::Application,
    initial: crate::launch::open::Initial,
    new_window: bool,
    pending: &RefCell<Option<crate::launch::open::Initial>>,
) {
    match main_window(app) {
        Some(window) if new_window => {
            let opened = crate::window::new_window::open(&window, &initial);
            #[cfg(windows)]
            if let Some(opened) = opened {
                crate::window::window_state::raise(&opened);
            }
            #[cfg(not(windows))]
            let _ = opened;
        }
        Some(window) => {
            crate::launch::open::open_in_running(&window, &initial.all());
            #[cfg(windows)]
            crate::window::window_state::raise(&window);
        }
        None => {
            *pending.borrow_mut() = Some(initial);
            app.activate();
        }
    }
}

/// The main window a request from outside (the command line, D-Bus) goes to:
/// the active window if it is one, else the main window used last. Other
/// windows (viewer, tools) are no target for folders.
pub(crate) fn main_window(app: &adw::Application) -> Option<LcmdWindow> {
    use gtk::prelude::GtkApplicationExt;
    app.active_window()
        .and_downcast::<LcmdWindow>()
        .or_else(crate::window::session_windows::last_active)
        .or_else(|| {
            app.windows()
                .into_iter()
                .find_map(|window| window.downcast::<LcmdWindow>().ok())
        })
}

pub struct AppOptions {
    pub self_test: bool,
    pub screenshot: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub initial: crate::launch::open::Initial,
    pub scenario: Option<String>,
    /// `--diagnostics`: keep a diagnostic log for this run.
    pub diagnostics: bool,
    /// `--no-native-input`: no system input method for this run.
    pub no_native_input: bool,
}

struct OperationsSmokeFixture(PathBuf);

impl Drop for OperationsSmokeFixture {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!(
                "Could not remove smoke fixture {}: {error}",
                self.0.display()
            );
        }
    }
}

fn create_operations_smoke_fixture(scenario: &str) -> Result<OperationsSmokeFixture, String> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "lcmd-{scenario}-smoke-{}-{timestamp}",
        std::process::id()
    ));
    std::fs::create_dir(&root).map_err(|error| error.to_string())?;
    let result = (|| {
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir(&left).map_err(|error| error.to_string())?;
        std::fs::create_dir(&right).map_err(|error| error.to_string())?;
        std::fs::write(left.join("operation-smoke.txt"), b"source")
            .map_err(|error| error.to_string())?;
        if scenario == "navigation" {
            // Navigation walks into the first directory and back.
            std::fs::create_dir(left.join("subdir")).map_err(|error| error.to_string())?;
        }
        Ok::<_, String>((left, right))
    })();
    match result {
        Ok(_) => Ok(OperationsSmokeFixture(root)),
        Err(error) => {
            if let Err(cleanup_error) = std::fs::remove_dir_all(&root) {
                eprintln!(
                    "Could not remove incomplete smoke fixture {}: {cleanup_error}",
                    root.display()
                );
            }
            Err(error)
        }
    }
}

/// The local time zone's offset from UTC at a Unix time, for the times ZIP
/// archives store as local wall clock time.
fn local_utc_offset(unix_seconds: i64) -> i32 {
    glib::DateTime::from_unix_utc(unix_seconds)
        .and_then(|time| time.to_local())
        .map_or(0, |time| {
            i32::try_from(time.utc_offset().as_seconds()).unwrap_or(0)
        })
}

/// The application ID, also the `AppUserModelID` of the Start menu shortcut
/// the Windows installer creates.
const APP_ID: &str = "io.github.mrgryzon.lcmd";

/// Windows: gives the process the shortcut's `AppUserModelID`, so that the
/// taskbar groups the windows of an `lcmd.exe` started directly with a pinned
/// shortcut. A portable copy keeps the ID Windows derives from its path: with
/// this one, its windows would join the installed lcmd's button, and pinning
/// them would pin the installed program.
#[cfg(windows)]
fn set_app_user_model_id() {
    if lcmd_core::portable::is_active() {
        return;
    }
    if let Err(error) = winsafe::SetCurrentProcessExplicitAppUserModelID(APP_ID) {
        eprintln!("AppUserModelID: {error}");
    }
}

#[allow(clippy::too_many_lines)]
pub fn run(mut options: AppOptions) -> ExitCode {
    // First: every folder lcmd writes to depends on it (portable mode).
    lcmd_core::portable::init(
        &lcmd_core::portable::Probe::from_environment(),
        options.config_dir.as_deref(),
    );
    // Before any window exists.
    #[cfg(windows)]
    set_app_user_model_id();
    // Before anything writes the files of a new user.
    let first_use = ConfigStore::is_first_use(options.config_dir.as_deref());
    // Before GTK starts: the interface language comes from the configuration.
    let language = ConfigStore::peek_language(options.config_dir.as_deref()).unwrap_or_default();
    if let Some(code) = crate::i18n::init(&language) {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    lcmd_core::set_local_utc_offset(local_utc_offset);
    // The user's locales for sorting names and for writing numbers, which need
    // not be the language of the texts.
    crate::appearance::name_order::set_locale(lcmd_core::platform::locale::collation_locale());
    lcmd_core::units::set_decimal_separator(lcmd_core::platform::locale::decimal_separator());
    if options.scenario.as_deref().is_some_and(|s| {
        ![
            "two-panels",
            "places",
            "navigation",
            "full",
            "brief",
            "miller",
            "disk-usage",
            "disk-usage-narrow",
            "marking",
            "pictures",
            "tabs",
            "operations",
            "copy-dialog",
            "copy-dialog-mask-error",
            "delete-dialog",
            "progress-dialog",
            "progress-finishing",
            "toast-show",
            "conflict-dialog",
            "jobs-popover",
            "trash",
            "empty-trash",
            "interactions",
            "layout",
            "layout-resize",
            "layout-narrow",
            "command-line",
            "settings",
            "settings-keyboard",
            "settings-terminal",
            "settings-appearance",
            "settings-narrow",
            "viewer-x11",
            "multi-rename",
            "sync",
            "thumbnail-x11",
            "quick-filter-x11",
            "arrow-navigation-x11",
            "scroll-perf",
        ]
        .contains(&s)
            && !crate::devtools::doc_shots::SCENARIOS.contains(&s)
    }) {
        eprintln!("Unknown scenario: {}", options.scenario.unwrap_or_default());
        return ExitCode::FAILURE;
    }

    // These scenarios create files, so without explicit locations they run in
    // a private temporary fixture (and never touch the saved session) instead
    // of whatever directory the user's session or home happens to hold, which
    // may be read-only.
    let operations_fixture = if options.self_test
        && matches!(
            options.scenario.as_deref(),
            Some("operations" | "navigation")
        )
        && options.initial.is_empty()
    {
        match create_operations_smoke_fixture(options.scenario.as_deref().unwrap_or_default()) {
            Ok(fixture) => {
                let root = &fixture.0;
                options.initial = crate::launch::open::Initial::assign(
                    Some(crate::launch::open::Target::dir(root.join("left"))),
                    Some(crate::launch::open::Target::dir(root.join("right"))),
                    Vec::new(),
                );
                Some(fixture)
            }
            Err(error) => {
                eprintln!("Could not create smoke fixture: {error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let persist_session = operations_fixture.is_none();

    // Test runs (and anything with its own configuration directory) never
    // forward to, or take over from, a user's running instance.
    let unique = !options.self_test
        && options.screenshot.is_none()
        && options.scenario.is_none()
        && options.config_dir.is_none()
        // A portable copy has its own data: it never hands over to (or takes
        // over from) an installed instance with other settings.
        && !lcmd_core::portable::is_active();
    let application = adw::Application::builder()
        .application_id(APP_ID)
        // To hear that the session ends (see `window::logout`).
        .register_session(cfg!(unix))
        .flags(if unique {
            gio::ApplicationFlags::HANDLES_COMMAND_LINE
        } else {
            gio::ApplicationFlags::NON_UNIQUE
        })
        .build();
    // Locations for the next window; unique instances take them from the
    // command line GApplication hands over (which may come from another process).
    let pending = Rc::new(RefCell::new(if unique {
        None
    } else {
        Some(std::mem::take(&mut options.initial))
    }));
    if unique {
        // Windows lets only a just started process bring a window forward;
        // when this one hands over, it passes that right to the running lcmd.
        // It fails when there is no right to pass on, which is fine.
        #[cfg(windows)]
        let _ = winsafe::AllowSetForegroundWindow(None);
        let pending = Rc::clone(&pending);
        application.connect_command_line(move |app, command_line| {
            use gio::prelude::*;
            let args = command_line.arguments();
            let cli = match <crate::cli::Cli as clap::Parser>::try_parse_from(&args) {
                Ok(cli) => cli,
                Err(error) => {
                    eprintln!("{}", error.render());
                    return ExitCode::from(2);
                }
            };
            let cwd = command_line.cwd().unwrap_or_else(|| "/".into());
            // Kept running while the paths are looked at.
            let hold = app.hold();
            let app = app.clone();
            let pending = Rc::clone(&pending);
            crate::cli::initial_within(cli, cwd, move |new_window, initial, errors| {
                let _hold = hold;
                for error in errors {
                    eprintln!("lcmd: {error}");
                }
                open_request(app.upcast_ref(), initial, new_window, &pending);
            });
            ExitCode::SUCCESS
        });
        application.connect_startup(|app| {
            let enabled = ConfigStore::open(None)
                .map_or(true, |store| store.config().general.own_file_manager_dbus);
            if enabled {
                crate::launch::dbus_service::register(app);
            }
        });
    }
    // Only in the instance that shows the windows (a second start that hands
    // over to it never gets here). Test runs leave no marks and take none.
    if options.scenario.is_none() && !options.self_test && options.screenshot.is_none() {
        let config_dir = options.config_dir.clone();
        application.connect_startup(move |_| {
            crate::diagnostics::crash::start(config_dir.as_deref());
            crate::operations::unfinished::start(config_dir.as_deref());
        });
    }
    let failed = Rc::new(Cell::new(false));
    let result = failed.clone();
    application.connect_activate(move |app| {
        if let Some(window) = main_window(app) {
            window.present();
            return;
        }
        let initial = pending.borrow_mut().take().unwrap_or_default();
        if let Err(error) = gio::resources_register_include!("lcmd.gresource") {
            eprintln!("Could not load resources: {error}");
            result.set(true);
            app.quit();
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        if options.screenshot.is_some() {
            crate::devtools::doc_shots::prepare();
        }
        crate::network::credentials::set_config_dir(options.config_dir.clone());
        let config = ConfigStore::open(options.config_dir.as_deref())
            .map_err(|error| eprintln!("Configuration: {error}"))
            .ok();
        if let Some(diagnostic) = config.as_ref().and_then(ConfigStore::diagnostic) {
            eprintln!("{diagnostic}");
        }
        {
            let general = config
                .as_ref()
                .map_or_else(lcmd_core::GeneralConfig::default, |store| {
                    store.config().general.clone()
                });
            // Before any window exists: the input method is chosen when a
            // text widget is realized, and the log should see the start.
            crate::window::input_method::configure(general.native_input, options.no_native_input);
            crate::diagnostics::configure(
                options.config_dir.as_deref(),
                general.diagnostic_log,
                options.diagnostics,
            );
        }
        // Before the session is read: its tabs take the order of names.
        if let Some(store) = config.as_ref() {
            crate::appearance::name_order::apply(&store.config().panels);
        }
        // Before the session is read: it saves real hosts, mapped to the
        // SSH alias of a location with a key file as it is loaded.
        let mut config = config;
        if let Some(store) = config.as_mut() {
            crate::network::ssh_alias::set_locations(&store.config().network.locations);
            if lcmd_core::model::places::real_bookmarks(&mut store.config_mut().places.bookmarks)
                && let Err(error) = store.save()
            {
                eprintln!("Configuration: {error}");
            }
        }
        let mut session = SessionStore::open(options.config_dir.as_deref())
            .map_err(|error| eprintln!("Session: {error}"))
            .ok();
        if let Some(diagnostic) = session.as_ref().and_then(SessionStore::diagnostic) {
            eprintln!("{diagnostic}");
        }
        let home = Location::local(glib::home_dir());
        if let Some(store) = session.as_mut() {
            repair_session(
                store.session_mut(),
                config
                    .as_ref()
                    .map_or(&lcmd_core::Config::default(), ConfigStore::config),
                &home,
            );
        }
        // Before any window lists a cloud folder, or a job reaches one.
        {
            let network = config
                .as_ref()
                .map(|config| config.config().network.clone())
                .unwrap_or_default();
            crate::network::cloud::prepare(
                session.as_ref().map(SessionStore::session),
                &network.locations,
                network.connect_timeout_seconds,
            );
        }
        // Remote targets are mounted once the window exists (see `apply_cold`).
        let initial_location = |target: &Option<crate::launch::open::Target>, fallback: &Location| {
            target
                .as_ref()
                .map(|target| target.location.clone())
                .filter(|location| matches!(location, Location::Local(_)))
                .map_or_else(|| fallback.clone(), absolute)
        };
        let left = initial_location(&initial.left, &home);
        let right = initial_location(&initial.right, &home);
        // The windows this start restores: the one closed last, or all that
        // were open (`general.restore_all_windows`). Scenarios and self-tests
        // open one window.
        let restore_all = config.as_ref().is_some_and(|c| c.config().general.restore_all_windows)
            && options.scenario.is_none()
            && !options.self_test
            && options.screenshot.is_none();
        let restore = restore_set(session.as_ref(), restore_all);
        let primary = restore.primary.clone();
        let (overridden_left, overridden_right) = (initial.left.is_some(), initial.right.is_some());
        let mut state = match &primary {
            Some(saved) => window_state_of(
                saved,
                [
                    overridden_left.then_some(&left),
                    overridden_right.then_some(&right),
                ],
                &[left.clone(), right.clone()],
            ),
            None => AppState::new(left.clone(), right.clone()),
        };
        if primary.is_none() {
            state.active = Side::Left;
        }
        if config
            .as_ref()
            .is_some_and(|config| !config.config().general.show_hidden)
        {
            for panel in &mut state.panels {
                for tab in &mut panel.tabs {
                    tab.filter.show_hidden = false;
                }
            }
        }
        let expected_button_bar = config
            .as_ref()
            .map_or_else(
                || lcmd_core::Config::default().appearance.show_button_bar,
                |c| c.config().appearance.show_button_bar,
            );
        let config = Rc::new(RefCell::new(config));
        let window = build_window(app, &config, state);
        window.set_session_base(primary.clone().unwrap_or_default());
        if let Some(session) = &mut session {
            // Name masks of older versions become multi-rename presets.
            let masks = std::mem::take(&mut session.session_mut().dialog_histories.rename_presets);
            if !masks.is_empty() {
                let mut rename = window.config_snapshot().rename;
                if rename.import_masks(&masks) > 0
                    && let Err(error) = window.save_config_setting("rename", &rename)
                {
                    eprintln!("Could not save migrated rename presets: {error}");
                    // Keep the masks for the next start.
                    session.session_mut().dialog_histories.rename_presets = masks;
                }
            }
            crate::search::search_form::load_prefs(session.session().dialog_histories.extra.get("search"));
            crate::tools::multi_rename_split::load(&session.session().multi_rename);
            // The dialog histories belong to the application, not to a window.
            window.set_pattern_history(crate::dialogs::pattern_dialog::load_history(
                &session.session().dialog_histories,
            ));
            let histories = &session.session().dialog_histories;
            window
                .operations()
                .set_history(histories.copy_targets.clone());
            window.operations().set_dialog_histories(
                histories.unpack_targets.clone(),
                histories.pack_targets.clone(),
            );
        }
        if options.scenario.as_deref() == Some("tabs") {
            window.dispatch(lcmd_core::Msg::OpenTabAt(Location::local(
                std::env::temp_dir(),
            )));
            window.dispatch(lcmd_core::Msg::OpenTabAt(Location::local(
                std::path::MAIN_SEPARATOR_STR,
            )));
        }
        let active = window.active();
        if options.scenario.as_deref() == Some("brief") {
            window.dispatch(lcmd_core::Msg::SetViewMode("brief".into()));
            window.dispatch(lcmd_core::Msg::SwitchActive);
            window.dispatch(lcmd_core::Msg::SetViewMode("brief".into()));
            window.dispatch(lcmd_core::Msg::SwitchActiveTo(active));
        }
        if options.scenario.as_deref() == Some("miller") {
            window.dispatch(lcmd_core::Msg::SetViewMode("miller".into()));
            // Put the cursor on the first item so the preview column has content.
            let window = window.clone();
            glib::timeout_add_local_once(Duration::from_millis(100), move || {
                window.panel(active).selection().set_selected(1);
            });
        }
        if matches!(
            options.scenario.as_deref(),
            Some("disk-usage" | "disk-usage-narrow")
        ) {
            // Scan the active panel's folder with the remembered options.
            let window = window.clone();
            glib::timeout_add_local_once(Duration::from_millis(100), move || {
                let root = window.location(active);
                let options = window.config_snapshot().disk_usage.options(root);
                crate::tools::usage_view::start_usage(&window, active, options);
            });
        }
        // Scenarios and self-tests fix their own size, so only a plain start
        // restores the saved one.
        if persist_session
            && options.scenario.is_none()
            && let Some(saved) = &primary
        {
            crate::window::window_state::apply(&window, &saved.window);
        } else if options.scenario.is_none() {
            // A fresh start keeps the template's size, within the monitor.
            crate::window::window_state::fit_to_monitor(&window);
        }
        if matches!(
            options.scenario.as_deref(),
            Some("layout-narrow" | "settings-narrow")
        ) {
            window.set_default_size(700, 800);
        }
        if options.scenario.as_deref() == Some("disk-usage-narrow") {
            // Narrow, but wide enough for the panels to stay side by side.
            window.set_default_size(820, 600);
        }
        // The other windows of the last run (`general.restore_all_windows`),
        // opened before the one closed last so that this one is in front.
        let others = restore_other_windows(app, &config, &restore.others, &home, persist_session);
        // Scenarios and self-tests show what they set up.
        let restored = (primary.is_some() && options.scenario.is_none() && !options.self_test)
            .then(|| {
                std::iter::once((window.clone(), [overridden_left, overridden_right]))
                    .chain(others.into_iter().map(|window| (window, [false; 2])))
                    .collect::<Vec<_>>()
            });
        window.present();
        // Before the command line's own tabs are opened.
        if let Some(restored) = restored {
            crate::window::saved_folders::check(&restored);
        }
        if let Some(diagnostic) = config.borrow().as_ref().and_then(ConfigStore::diagnostic) {
            window.report_config_problem(diagnostic);
        }
        crate::launch::open::apply_cold(&window, &initial);
        // Before the tour, which waits for it.
        crate::diagnostics::crash::offer(&window);
        crate::operations::unfinished::follow();
        // A new user's plain start shows the quick tour, once.
        if options.scenario.is_none()
            && !options.self_test
            && options.screenshot.is_none()
            && config.borrow().is_some()
        {
            crate::window::quick_tour::at_start(&window, first_use, &initial);
        }
        // The automatic check for new releases (Windows).
        if options.scenario.is_none() && !options.self_test && options.screenshot.is_none() {
            crate::window::updates::schedule(app);
        }
        // Restored cloud folders need their saved locations' credentials.
        crate::network::cloud::restore(&window);
        if matches!(
            options.scenario.as_deref(),
            Some("settings" | "settings-narrow")
        ) {
            gio::prelude::ActionGroupExt::activate_action(&window, "preferences", None);
        }
        if options.scenario.as_deref() == Some("sync") {
            crate::sync_window::open(&window);
        }
        if options.scenario.as_deref() == Some("settings-terminal") {
            gio::prelude::ActionGroupExt::activate_action(
                &window,
                "preferences-page",
                Some(&"terminal".to_variant()),
            );
        }
        if options.scenario.as_deref() == Some("settings-appearance") {
            gio::prelude::ActionGroupExt::activate_action(
                &window,
                "preferences-page",
                Some(&"appearance".to_variant()),
            );
        }
        if options.scenario.as_deref() == Some("settings-keyboard") {
            gio::prelude::ActionGroupExt::activate_action(
                &window,
                "preferences-page",
                Some(&"keyboard".to_variant()),
            );
        }

        // Folders of earlier runs' files opened from archives (see archive_open).
        std::thread::spawn(crate::archives::archive_open::remove_stale_roots);
        // And the folders of earlier runs' skin icons (see skin_icons).
        #[cfg(windows)]
        std::thread::spawn(crate::appearance::remove_left_folders);

        let shutdown_window = window.clone();
        if let Some(store) = session.filter(|_| persist_session) {
            crate::window::session_autosave::install(store);
            #[cfg(unix)]
            if options.scenario.is_none() && !options.self_test && options.screenshot.is_none() {
                crate::window::signals::install(app);
            }
        }
        crate::window::logout::install(app);
        app.connect_shutdown(move |_| {
            crate::archives::archive_open::remove_own_root();
            crate::network::ftp::disconnect_all();
            // What the application remembers as a whole (the layout, the view
            // modes, the histories) comes from the window used last.
            let source = crate::window::session_windows::last_used()
                .unwrap_or_else(|| shutdown_window.clone());
            if let Some(mut config) = config.borrow_mut().take()
                && let Err(error) = save_at_quit(&mut config, &source)
            {
                eprintln!("Could not save configuration: {error}");
            }
            crate::window::session_autosave::finish(&shutdown_window);
            // After saving: a job may take its time to stop.
            crate::window::quit::stop_jobs_at_shutdown(&source);
            // Last: hides the windows when a plugin must be waited for.
            crate::plugins::shutdown();
        });

        if options.self_test || options.screenshot.is_some() {
            let screenshot = options.screenshot.clone();
            let self_test = options.self_test;
            let app = app.clone();
            let failed = result.clone();
            let started = Instant::now();
            let mut test = if options.scenario.as_deref() == Some("navigation") {
                crate::devtools::SelfTest::navigation()
            } else {
                crate::devtools::SelfTest::default()
            };
            let places = options.scenario.as_deref() == Some("places");
            let marking = options.scenario.as_deref() == Some("marking");
            let pictures = options.scenario.as_deref() == Some("pictures");
            let tabs = options.scenario.as_deref() == Some("tabs");
            let operations = options.scenario.as_deref() == Some("operations");
            let interactions = options.scenario.as_deref() == Some("interactions");
            let layout = matches!(options.scenario.as_deref(), Some("layout" | "layout-resize"));
            let command_line = options.scenario.as_deref() == Some("command-line");
            let settings = options.scenario.as_deref() == Some("settings");
            let viewer = options.scenario.as_deref() == Some("viewer-x11");
            let multi_rename = options.scenario.as_deref() == Some("multi-rename");
            let thumbnail = options.scenario.as_deref() == Some("thumbnail-x11");
            let quick_filter = options.scenario.as_deref() == Some("quick-filter-x11");
            let arrow_navigation = options.scenario.as_deref() == Some("arrow-navigation-x11");
            let mut arrow_navigation_test = crate::devtools::arrow_navigation_smoke::Smoke::default();
            let scroll_perf = options.scenario.as_deref() == Some("scroll-perf");
            let mut scroll_perf_test = scroll_perf.then(|| crate::devtools::perf_scenario::PerfScenario::new(&window));
            let mut quick_filter_test = crate::devtools::quick_filter_smoke::Smoke::default();
            let mut thumbnail_test = crate::devtools::ThumbnailSmoke::default();
            let mut multi_rename_test = crate::devtools::multi_rename_smoke::Smoke::default();
            let mut viewer_test = crate::devtools::ViewerSmoke::default();
            let mut command_started = false;
            #[cfg(embedded_terminal)]
            let command_output = Rc::new(RefCell::new(None::<Result<String, String>>));
            let mut layout_test = crate::devtools::layout_smoke::Smoke::new(
                expected_button_bar,
                options.scenario.as_deref() == Some("layout-resize"),
            );
            let mut operations_test = crate::operations::Smoke::default();
            let mut interactions_test = crate::panel::interactions::Smoke::default();
            let screenshot_scenario = options.scenario.clone().filter(|s| {
                [
                    "copy-dialog",
                    "copy-dialog-mask-error",
                    "delete-dialog",
                    "progress-dialog",
                    "progress-finishing",
                    "toast-show",
                    "conflict-dialog",
                    "jobs-popover",
                    "trash",
                    "empty-trash",
                ]
                .contains(&s.as_str())
            });
            let mut screenshot_test = crate::operations::ScreenshotScenario::default();
            let mut screenshot_ready = None;
            let doc_scenario = options
                .scenario
                .clone()
                .filter(|s| crate::devtools::doc_shots::SCENARIOS.contains(&s.as_str()));
            let mut doc_test = crate::devtools::doc_shots::DocShot::default();
            let mut doc_ready = None;
            let mut places_opened = None;
            glib::timeout_add_local(Duration::from_millis(50), move || {
                if screenshot.is_some() && started.elapsed() < Duration::from_millis(350) {
                    return glib::ControlFlow::Continue;
                }
                let busy = window.is_loading() || crate::tools::usage_view::scan_running();
                // Big folders (the scroll-perf scenario) take longer to list, and
                // its memory phases go on listing for hours.
                let busy_limit = Duration::from_secs(if scroll_perf { 6 * 3600 } else { 10 });
                if busy && started.elapsed() < busy_limit {
                    return glib::ControlFlow::Continue;
                }
                if busy {
                    eprintln!("Timed out waiting for directory listings");
                    failed.set(true);
                }
                if let Some(scenario) = &screenshot_scenario {
                    if screenshot_ready.is_none() {
                        match screenshot_test.step(&window, scenario) {
                            Ok(true) => screenshot_ready = Some(Instant::now()),
                            Ok(false) if started.elapsed() < Duration::from_secs(10) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(false) => {
                                eprintln!("Screenshot scenario timed out");
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Screenshot scenario failed: {error}");
                                failed.set(true);
                            }
                        }
                        if screenshot_ready.is_some() {
                            return glib::ControlFlow::Continue;
                        }
                    }
                    if screenshot_ready
                        .is_some_and(|time| time.elapsed() < Duration::from_millis(500))
                    {
                        return glib::ControlFlow::Continue;
                    }
                }
                if let Some(scenario) = &doc_scenario
                    && doc_ready.is_none()
                {
                    match doc_test.step(&window, scenario) {
                        Ok(true) => doc_ready = Some(Instant::now()),
                        Ok(false) if started.elapsed() < Duration::from_secs(30) => {
                            return glib::ControlFlow::Continue;
                        }
                        Ok(false) => {
                            eprintln!("Screenshot scenario timed out");
                            failed.set(true);
                        }
                        Err(error) => {
                            eprintln!("Screenshot scenario failed: {error}");
                            failed.set(true);
                        }
                    }
                    if doc_ready.is_some() {
                        return glib::ControlFlow::Continue;
                    }
                }
                if places && places_opened.is_none() {
                    window.show_places();
                    places_opened = Some(Instant::now());
                    return glib::ControlFlow::Continue;
                }
                if places_opened.is_some_and(|time| time.elapsed() < Duration::from_millis(500)) {
                    return glib::ControlFlow::Continue;
                }
                if multi_rename && !failed.get() {
                    match multi_rename_test.step(&window, screenshot.as_deref()) {
                        Ok(false) if started.elapsed() < Duration::from_secs(15) => {
                            return glib::ControlFlow::Continue;
                        }
                        Ok(true) => {}
                        Ok(false) => {
                            eprintln!("Multi-rename self-test timed out");
                            failed.set(true);
                        }
                        Err(error) => {
                            eprintln!("Multi-rename self-test failed: {error}");
                            failed.set(true);
                        }
                    }
                }
                if self_test && !multi_rename && !failed.get() {
                    if operations {
                        match operations_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(30) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => {}
                            Ok(false) => {
                                eprintln!(
                                    "Operations self-test timed out at stage {}",
                                    operations_test.stage()
                                );
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Operations self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if interactions {
                        match interactions_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(300) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => {}
                            Ok(false) => {
                                eprintln!(
                                    "Interactions self-test timed out at stage {}",
                                    interactions_test.stage()
                                );
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Interactions self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if command_line {
                        if !command_started {
                            window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
                            let Some(line) = window.command_line() else {
                                eprintln!("Command line is unavailable");
                                failed.set(true);
                                app.quit();
                                return glib::ControlFlow::Break;
                            };
                            #[cfg(windows)]
                            line.entry().set_text("dir /b");
                            #[cfg(not(windows))]
                            line.entry().set_text("ls");
                            line.entry().emit_activate();
                            command_started = true;
                            return glib::ControlFlow::Continue;
                        }
                        #[cfg(embedded_terminal)]
                        let output = {
                            if let Some(text) = window.terminal_text_for_smoke() {
                                *command_output.borrow_mut() = Some(Ok(text));
                            }
                            match command_output.borrow().as_ref() {
                                Some(Ok(content)) if content.contains("report.txt") => {
                                    Some(content.clone())
                                }
                                Some(Err(error)) => Some(error.clone()),
                                _ => None,
                            }
                        };
                        #[cfg(not(embedded_terminal))]
                        let output = window.command_result();
                        if let Some(output) = output {
                            if !output.contains("report.txt") {
                                eprintln!("Command line did not list the active fixture directory: {output}");
                                failed.set(true);
                            }
                        } else if started.elapsed() < Duration::from_secs(10) {
                            return glib::ControlFlow::Continue;
                        } else {
                            eprintln!("Command line self-test timed out");
                            failed.set(true);
                        }
                    } else if layout {
                        match layout_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(10) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => {}
                            Ok(false) => {
                                eprintln!(
                                    "Layout self-test timed out at {}x{}",
                                    window.width(),
                                    window.height()
                                );
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Layout self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if let Some(scroll_perf_test) = &mut scroll_perf_test {
                        match scroll_perf_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_mins(30) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => {}
                            Ok(false) => {
                                eprintln!("Scroll performance scenario timed out");
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Scroll performance scenario failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if arrow_navigation {
                        match arrow_navigation_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(60) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => eprintln!("arrow-navigation-smoke: passed"),
                            Ok(false) => {
                                eprintln!("Arrow navigation self-test timed out");
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Arrow navigation self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if quick_filter {
                        match quick_filter_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(30) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => eprintln!("quick-filter-smoke: passed"),
                            Ok(false) => {
                                eprintln!("Quick filter self-test timed out");
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Quick filter self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if thumbnail {
                        match thumbnail_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(60) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => eprintln!("thumbnail-smoke: passed"),
                            Ok(false) => {
                                eprintln!("Thumbnail self-test timed out at stage {}", thumbnail_test.stage());
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Thumbnail self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if viewer {
                        match viewer_test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(30) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => eprintln!("viewer-smoke: passed"),
                            Ok(false) => {
                                eprintln!("Viewer self-test timed out at stage {}", viewer_test.stage());
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Viewer self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    } else if settings {
                        if let Err(error) = crate::settings::smoke(&window) {
                            eprintln!("Settings self-test failed: {error}");
                            failed.set(true);
                        }
                    } else if marking {
                        if let Err(error) = crate::devtools::marking_test(&window) {
                            eprintln!("Marking self-test failed: {error}");
                            failed.set(true);
                        }
                    } else if pictures {
                        if let Err(error) = crate::devtools::pictures_test(&window) {
                            eprintln!("Pictures self-test failed: {error}");
                            failed.set(true);
                        }
                    } else if tabs {
                        if let Err(error) = crate::devtools::tabs_test(&window) {
                            eprintln!("Tabs self-test failed: {error}");
                            failed.set(true);
                        }
                    } else {
                        match test.step(&window) {
                            Ok(false) if started.elapsed() < Duration::from_secs(10) => {
                                return glib::ControlFlow::Continue;
                            }
                            Ok(true) => {}
                            Ok(false) => {
                                eprintln!("Two-panel self-test timed out");
                                failed.set(true);
                            }
                            Err(error) => {
                                eprintln!("Two-panel self-test failed: {error}");
                                failed.set(true);
                            }
                        }
                    }
                }
                if let Some(output) = &screenshot
                    && !multi_rename
                    && !crate::devtools::capture_screenshot(
                        &window,
                        output,
                        places || screenshot_scenario.as_deref() == Some("jobs-popover"),
                        screenshot_test.background.as_ref(),
                        screenshot_test.progress.as_ref(),
                    )
                {
                    failed.set(true);
                }
                app.quit();
                glib::ControlFlow::Break
            });
        }
    });
    let code = if unique {
        application.run_with_args_os(&std::env::args_os().collect::<Vec<_>>())
    } else {
        application.run_with_args(&["lcmd"])
    };
    // The last thing: whatever ended the program before is found next time.
    crate::diagnostics::crash::finish();
    lcmd_core::unfinished::finish();
    drop(operations_fixture);
    if failed.get() {
        ExitCode::FAILURE
    } else {
        code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_conversion_restores_independent_tab_state_and_closed_tabs() {
        let mut saved = SessionPanel::default();
        let mut first = SessionTab {
            location: SessionLocation::from_location(&Location::local("/first")),
            view_mode: "brief".into(),
            ..SessionTab::default()
        };
        first
            .history_back
            .push(SessionLocation::from_location(&Location::local("/parent")));
        first.marks.push(SessionMark {
            location: SessionLocation::from_location(&Location::local("/first/file.txt")),
            name: PathBuf::from("file.txt"),
            ..SessionMark::default()
        });
        let second = SessionTab {
            location: SessionLocation::from_location(&Location::local("/second")),
            filter: "*.rs".into(),
            quick_search: "main".into(),
            ..SessionTab::default()
        };
        saved.tabs = vec![first, second];
        saved.active_tab = 1;
        saved.closed_tabs.push(SessionTab {
            location: SessionLocation::from_location(&Location::local("/closed")),
            ..SessionTab::default()
        });
        let extra = saved.extra.clone();

        let mut next_id = 1;
        let panel = state_panel(&saved, &Location::local("/fallback"), &mut next_id);
        assert_eq!(panel.active_tab, 1);
        assert_eq!(panel.tabs[0].location, Location::local("/first"));
        assert_eq!(panel.tabs[0].view_mode, "brief");
        assert_eq!(
            panel.tabs[0].history.back_entries().next(),
            Some(&Location::local("/parent"))
        );
        assert!(panel.tabs[0].marks.contains(&EntryKey {
            location: Location::local("/first/file.txt"),
            name: "file.txt".into(),
        }));
        assert_eq!(panel.tabs[1].filter.mask.pattern(), "*.rs");
        assert_eq!(panel.tabs[1].filter.quick_search, "main");
        assert_eq!(panel.closed_tabs[0].location, Location::local("/closed"));

        let restored = session_panel(&panel, saved);
        assert_eq!(restored.active_tab, 1);
        assert_eq!(
            restored.tabs[0].location.to_location(),
            Some(Location::local("/first"))
        );
        assert_eq!(restored.tabs[1].filter, "*.rs");
        assert_eq!(
            restored.closed_tabs[0].location.to_location(),
            Some(Location::local("/closed"))
        );
        assert_eq!(restored.extra, extra);
    }
}
