pub(crate) mod about;
pub(crate) mod file_facts;
pub(crate) mod focus_ring;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod help;
pub(crate) mod ime_focus;
pub(crate) mod inline_host;
pub(crate) mod input_method;
pub(crate) mod layout_controller;
mod licenses;
pub(crate) mod location_title;
pub(crate) mod msg_channel;
pub(crate) mod new_window;
pub(crate) mod notice;
pub(crate) mod quick_tour;
pub(crate) mod quit;
pub(crate) mod removal;
pub(crate) mod saved_folders;
pub(crate) mod session_autosave;
pub(crate) mod session_windows;
#[cfg(unix)]
pub(crate) mod signals;
pub(crate) mod updates;
pub(crate) mod window_state;

mod accessors;
#[cfg(target_os = "linux")]
mod ancestor_watch;
#[cfg(test)]
#[path = "tests/changed_paths_tests.rs"]
mod changed_paths_tests;
mod chrome;
#[cfg(test)]
#[path = "tests/chunk_render_tests.rs"]
mod chunk_render_tests;
mod commands;
mod dispatch;
mod field_sort;
#[cfg(test)]
#[path = "tests/fixed_column_tests.rs"]
mod fixed_column_tests;
mod git_watch;
#[cfg(all(test, target_os = "linux"))]
#[path = "tests/layout_density_tests.rs"]
mod layout_density_tests;
mod listing;
pub(crate) mod logout;
pub(crate) use listing::without_nested;
mod panel_commands;
mod panel_layout;
mod panels;
#[cfg(all(test, target_os = "linux"))]
#[path = "tests/parent_scroll_tests.rs"]
mod parent_scroll_tests;
#[cfg(test)]
#[path = "tests/parent_watch_tests.rs"]
mod parent_watch_tests;
mod refresh;
#[cfg(test)]
#[path = "tests/release_watch_tests.rs"]
mod release_watch_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "tests/remote_watcher_tests.rs"]
mod remote_watcher_tests;
#[cfg(test)]
#[path = "tests/rescan_tests.rs"]
mod rescan_tests;
mod settings_update;
#[cfg(target_os = "linux")]
mod shutdown;
pub(crate) mod slow_loads;
#[cfg(test)]
#[path = "tests/watch_ended_tests.rs"]
mod watch_ended_tests;
pub(crate) use slow_loads::{place_name, waiting_text};
mod tab_windows;
mod terminal_panel;
#[cfg(all(test, embedded_terminal, unix))]
#[path = "tests/terminal_tests.rs"]
mod terminal_tests;
/// The terminal panel on Windows: PowerShell and cmd, typing, following the
/// panels and restarting after exit. The Linux tests of `terminal_tests` rely
/// on `/proc` and POSIX shells.
#[cfg(all(test, embedded_terminal, windows))]
#[path = "tests/windows_terminal_tests.rs"]
mod windows_terminal_tests;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use crate::window::msg_channel::MsgSender;
use std::time::{Duration, Instant};

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::platform::folder_watch;
use lcmd_core::{
    AppState, BasicPlatform, CancelToken, Location, Msg, PlatformServices, Side, Store, VfsRegistry,
};
use libadwaita as adw;
use notify::{RecursiveMode, Watcher};
use notify_debouncer_mini::{Config, new_debouncer_opt};

use crate::panel::PanelView;

/// Style class on the main window that enables the compact layout rules in style.css.
pub(crate) const COMPACT_LAYOUT_CLASS: &str = "compact";
/// Window class: the inactive panel draws no cursor row.
pub(crate) const HIDE_INACTIVE_CURSOR_CLASS: &str = "hide-inactive-cursor";
/// How much shorter file-list rows are in the compact layout than the row density asks for.
const COMPACT_ROW_HEIGHT_REDUCTION: i32 = 8;

pub(crate) fn is_compact_layout(config: &lcmd_core::Config) -> bool {
    crate::appearance::skins::effective(&config.appearance).layout_density == "compact"
}

pub struct WindowOptions {
    pub show_parent: bool,
    pub parallelism: usize,
    pub config: lcmd_core::Config,
    pub config_store: Rc<RefCell<Option<lcmd_core::ConfigStore>>>,
}

/// The registry with the app's file-system providers: the `usage:` listing and GIO for
/// remote locations.
pub(crate) fn build_registry(config: &lcmd_core::Config) -> Arc<VfsRegistry> {
    let registry = Arc::new(VfsRegistry::with_archives_config(config.archives.clone()));
    crate::tools::usage_view::install(&registry);
    // Cloud object stores (S3, Azure Blob): one backend for the whole process.
    crate::network::cloud::install(&registry);
    // SFTP through the built-in client (always on Windows, a setting on
    // Linux); else GVfs below.
    crate::network::sftp::install(&registry, config);
    // FTP and FTPS likewise.
    crate::network::ftp::install(&registry, config);
    // The trash: `trash:///` with original locations and deletion dates, from GVfs
    // where it is there, else from the `trash` crate (chosen on first use).
    registry.register_scheme(
        lcmd_core::trash::SCHEME,
        Arc::new(lcmd_core::trash::TrashVfs::new(Arc::new(
            lcmd_gio::trash::AutoTrash::default(),
        ))),
    );
    // GioVfs handles every `Remote` location whose scheme GIO supports; others
    // resolve to `UnsupportedVfs` (a clear error, never a local file access).
    registry.set_fallback_remote(
        Arc::new(lcmd_gio::GioVfs),
        lcmd_core::RemoteSchemes::only(lcmd_gio::supported_uri_schemes()),
    );
    // The archive types and places of the plugins that are on.
    crate::plugins::attach(&registry, config);
    registry
}

mod imp {
    #[allow(clippy::wildcard_imports)]
    use super::*;
    use gtk::subclass::prelude::*;
    use gtk::subclass::widget::{CompositeTemplateClass, CompositeTemplateInitializingExt};

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/mrgryzon/lcmd/ui/generated/window.ui")]
    pub struct LcmdWindow {
        #[template_child]
        pub left_panel: TemplateChild<PanelView>,
        #[template_child]
        pub right_panel: TemplateChild<PanelView>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        /// See `WidgetImpl::snapshot`.
        skin_picture: crate::appearance::cover_picture::Drawn,
        /// Buttons of the system notifications sent by this window.
        pub notice_actions: RefCell<crate::window::notice::PendingActions>,
        /// Whether the notification service is there (system mode only).
        pub system_watch: crate::window::notice::SystemWatch,
        /// The toast of the last rename, which the next one replaces.
        pub renamed_toast: glib::WeakRef<adw::Toast>,
        /// Toasts shown over a page or dialog that must outlive it.
        pub covered_toasts: RefCell<Vec<crate::window::notice::CoveredToast>>,
        /// Removed entries of the settings that can still be put back.
        pub removals: RefCell<crate::window::removal::RemovalState>,
        /// The toast that later ones go before, while it is there.
        pub yielding_toast: RefCell<Option<adw::Toast>>,
        /// Tests: forces whether system notifications count as available and
        /// records what would be sent instead of sending it.
        #[cfg(test)]
        pub system_available_override: std::cell::Cell<Option<bool>>,
        #[cfg(test)]
        pub sent_notifications: RefCell<Vec<crate::window::notice::SentNotification>>,
        /// The cursor as a screen reader was last told about its mark.
        pub marked_cursor: RefCell<crate::panel::marked_cursor::MarkedCursor>,
        /// The quick tour, while it is shown.
        pub(crate) tour: RefCell<Option<Rc<crate::window::quick_tour::Tour>>>,
        /// What sorting by fields of plugins waits for.
        pub(super) field_sorts: RefCell<super::field_sort::FieldSorts>,
        #[template_child]
        pub header_bar: TemplateChild<adw::HeaderBar>,
        /// Shown while the window works with administrator rights.
        #[template_child]
        pub elevation_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub content_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub palette_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub jobs_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub jobs_count: TemplateChild<gtk::Label>,
        #[template_child]
        pub jobs_list: TemplateChild<gtk::Box>,
        #[template_child]
        pub main_menu_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub panels: TemplateChild<gtk::Paned>,
        #[template_child]
        pub terminal_pane: TemplateChild<gtk::Paned>,
        #[template_child]
        pub terminal_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub toolbar_slot: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub command_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub button_slot: TemplateChild<adw::Bin>,
        pub(super) controller: OnceCell<Rc<Controller>>,
        pub(super) layout: OnceCell<Rc<crate::window::layout_controller::LayoutController>>,
        /// State of `layout.auto_single_panel`; kept apart from the saved
        /// `layout.visible_panels`, which automatic changes never touch.
        pub(super) auto_panels: Cell<lcmd_core::auto_panels::AutoPanels>,
        /// Last allocated width of the window.
        pub(super) allocated_width: Cell<i32>,
        pub(super) command_line: OnceCell<lcmd_app::command_line::CommandLine>,
        pub(super) command_result: RefCell<Option<String>>,
        #[cfg(embedded_terminal)]
        pub(super) terminal: RefCell<Option<lcmd_app::terminal::Terminal>>,
        /// Shown in the terminal panel instead of a shell that cannot start.
        #[cfg(embedded_terminal)]
        pub(super) terminal_missing: RefCell<Option<gtk::Label>>,
        #[cfg(embedded_terminal)]
        pub(super) terminal_location: RefCell<Option<Location>>,
        /// The shell covers the panels, command line and function-key bar.
        pub(super) shell_fullscreen: std::cell::Cell<bool>,
        /// Whether the split terminal was shown before the full-size shell.
        #[cfg(embedded_terminal)]
        pub(super) split_before_fullscreen: std::cell::Cell<bool>,
        pub(super) directories: RefCell<lcmd_app::command_line::DirectoryTracker>,
        pub(super) status_visible: std::cell::Cell<bool>,
        pub(super) tabs_visible: std::cell::Cell<bool>,
        pub(super) config_store: OnceCell<Rc<RefCell<Option<lcmd_core::ConfigStore>>>>,
        pub(super) shortcut_controller: RefCell<Option<gtk::ShortcutController>>,
        /// The panel key router (`panel::key_routing`), kept ahead of the
        /// shortcut controller.
        pub(super) key_router: RefCell<Option<gtk::EventControllerKey>>,
        pub(super) quick_search_installed: std::cell::Cell<bool>,
        pub(super) visual_css: RefCell<Option<gtk::CssProvider>>,
        pub(crate) operations: OnceCell<Rc<crate::operations::Operations>>,
        pub(crate) interactions: OnceCell<Rc<crate::panel::interactions::Interactions>>,
        pub(super) quick_view: RefCell<Option<crate::viewer::viewer_integration::QuickView>>,
        pub(super) inline_viewer: RefCell<Option<crate::viewer::viewer_integration::InlineViewer>>,
        pub(super) inline_host: RefCell<crate::window::inline_host::HostState>,
        pub(super) window_state: crate::window::window_state::State,
        /// The session this window was restored from (or the default): what
        /// saving it starts from, so fields this version does not know survive.
        pub(super) session_base: RefCell<lcmd_core::WindowSession>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LcmdWindow {
        const NAME: &'static str = "LcmdWindow";
        type Type = super::LcmdWindow;
        type ParentType = adw::ApplicationWindow;
        fn class_init(klass: &mut Self::Class) {
            PanelView::static_type();
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for LcmdWindow {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj()
                .add_css_class(lcmd_core::appearance::skin::css::MAIN_WINDOW_CLASS);
        }
    }
    impl WidgetImpl for LcmdWindow {
        /// A skin's picture behind the window, under everything in it.
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let window = self.obj();
            self.skin_picture.draw(
                &*window,
                crate::appearance::cover_picture::Slot::Window,
                snapshot,
            );
            self.parent_snapshot(snapshot);
        }

        /// Every size change of the window (resize, maximize, tiling) passes
        /// here with the allocated width, which excludes the client-side
        /// shadow and resize border; it feeds `layout.auto_single_panel`.
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if self.allocated_width.replace(width) != width {
                // Showing or hiding a panel inside an allocation would queue
                // another resize; evaluate once the allocation is done.
                let weak = self.obj().downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(window) = weak.upgrade() {
                        window.apply_auto_panels();
                    }
                });
            }
        }
    }
    impl WindowImpl for LcmdWindow {}
    impl ApplicationWindowImpl for LcmdWindow {}
    impl adw::subclass::prelude::AdwApplicationWindowImpl for LcmdWindow {}
}

glib::wrapper! {
    pub struct LcmdWindow(ObjectSubclass<imp::LcmdWindow>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

/// What the watchers of a listing have reported and is not shown yet.
#[derive(Default)]
struct PendingChanges {
    paths: HashSet<PathBuf>,
    /// The folder's whole list is to be compared with what is shown.
    rescan: bool,
}

struct Controller {
    store: RefCell<Store>,
    tokens: RefCell<HashMap<(Side, u64, u64), CancelToken>>,
    sender: MsgSender,
    watchers: RefCell<HashMap<(Side, u64), Box<dyn std::any::Any>>>,
    git_watches: RefCell<git_watch::GitWatches>,
    pending: RefCell<HashMap<(Side, u64, u64), PendingChanges>>,
    delta_in_flight: RefCell<HashSet<(Side, u64, u64)>>,
    /// When each rescan that is under way was started.
    rescans: RefCell<HashMap<(Side, u64, u64), Instant>>,
    /// What the trash looked like when a tab that shows it was last read.
    trash_stamps: crate::window::listing::TrashStamps,
    /// Whether a look at the trash is due after a job.
    trash_check_due: std::cell::Cell<bool>,
    /// Archives whose changed member names were told about already
    /// ([`crate::archives::archive_names`]).
    name_notices: RefCell<HashSet<Location>>,
    /// Renders of listings that are still arriving, see [`ChunkRender`].
    chunk_renders: RefCell<HashMap<(Side, u64, u64), ChunkRender>>,
    navigation: RefCell<Vec<crate::places::navigation::Navigation>>,
    view_modes: RefCell<Vec<lcmd_core::ViewModeConfig>>,
    registry: Arc<VfsRegistry>,
    /// What each tab's file comments were read from (`comments_ui`).
    comment_sources: crate::tools::comments_ui::Sources,
}

/// How often a listing that is still arriving is shown. Every chunk of a big
/// folder used to render the whole listing again (quadratic in the entry
/// count: 33 s for 100,000 entries), so a render waits until the previous one
/// is `RENDER_IDLE_FACTOR` times its own duration (and at least
/// `MIN_CHUNK_RENDER_INTERVAL`) in the past; the chunks that arrive meanwhile
/// are shown by one render, and the end of the listing always renders.
#[derive(Default)]
struct ChunkRender {
    /// When the last render of this listing ended and how long it took.
    last: Option<(Instant, Duration)>,
    /// A render is scheduled for later.
    scheduled: bool,
}

const MIN_CHUNK_RENDER_INTERVAL: Duration = Duration::from_millis(100);
const RENDER_IDLE_FACTOR: u32 = 3;

/// How much longer to wait before showing a listing again, given when and how
/// fast its last render was (zero: now).
fn chunk_render_delay(ended: Instant, cost: Duration, now: Instant) -> Duration {
    (ended + MIN_CHUNK_RENDER_INTERVAL.max(cost * RENDER_IDLE_FACTOR))
        .saturating_duration_since(now)
}

impl Drop for Controller {
    fn drop(&mut self) {
        for token in self.tokens.get_mut().values() {
            token.cancel();
        }
    }
}

/// The events a panel's folder watcher asks for: creating, removing, renaming
/// and modifying entries, and closing a file written to. Opening and closing
/// for reading (notify's default includes `ACCESS_OPEN`) are left out: a search,
/// a thumbnailer, the viewer or any other program reading the folder's entries
/// would otherwise make the panel stat and re-sort its whole listing several
/// times a second while nothing changed.
fn watcher_config() -> notify::Config {
    notify::Config::default()
        .with_poll_interval(Duration::from_millis(200))
        .with_event_kinds(notify::EventKindMask::CORE | notify::EventKindMask::ACCESS_CLOSE)
}

/// The paths of `events` in a list of just their size. The debouncer makes
/// room for every path it still holds back in each of its many small batches,
/// and collecting in place would keep that room: with 100,000 files deleted, the
/// messages waiting for the main loop held 2 GB.
fn changed_paths(events: Vec<notify_debouncer_mini::DebouncedEvent>) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(events.len());
    paths.extend(events.into_iter().map(|event| event.path));
    paths
}

/// Called when a watcher reports an error: the watch may have ended with it.
type WatchFailed = std::sync::Arc<dyn Fn() + Send + Sync>;

fn start_watcher<W: Watcher + Send + 'static>(
    path: &std::path::Path,
    sender: MsgSender,
    side: Side,
    tab_id: u64,
    r#gen: u64,
    failed: WatchFailed,
) -> notify::Result<Box<dyn std::any::Any + Send>> {
    let config = Config::default()
        .with_timeout(Duration::from_millis(150))
        .with_batch_mode(false)
        .with_notify_config(watcher_config());
    let watched = path.to_path_buf();
    let mut debouncer = new_debouncer_opt::<_, W>(
        config,
        move |result: notify_debouncer_mini::DebounceEventResult| match result {
            Ok(events) => {
                // `Rescan` (missed events: the system's queue was full)
                // names no paths.
                let (paths, rescan) = match events {
                    notify_debouncer_mini::DebouncedEventBatch::Events(events) => {
                        (changed_paths(events), false)
                    }
                    _ => (Vec::new(), true),
                };
                let _ = sender.send(Msg::WatchChanged {
                    side,
                    tab_id,
                    r#gen,
                    paths,
                    rescan,
                });
            }
            // Deleting the watched directory makes the Windows watcher fail
            // with "Access is denied"; like the directory disappearing on
            // Linux, that is not an error: a look at the folder finds out what
            // happened.
            Err(error) => {
                if watched.exists() {
                    eprintln!("File watcher error: {error}");
                } else {
                    let _ = sender.send(Msg::WatchChanged {
                        side,
                        tab_id,
                        r#gen,
                        paths: Vec::new(),
                        rescan: false,
                    });
                }
                failed();
            }
        },
    )?;
    debouncer
        .watcher()
        .watch(path, RecursiveMode::NonRecursive)?;
    Ok(Box::new(debouncer))
}

/// Watches the parent of `folder` for `folder` itself being renamed or removed,
/// which the watcher of the folder does not report on Windows
/// ([`folder_watch`]); it is reported as a change that names nothing, which has
/// the folder looked for but not read.
fn start_parent_watcher<W: Watcher + Send + 'static>(
    folder: &std::path::Path,
    sender: MsgSender,
    side: Side,
    tab_id: u64,
    r#gen: u64,
    failed: WatchFailed,
) -> Option<Box<dyn std::any::Any + Send>> {
    let parent = folder.parent()?.to_path_buf();
    let config = Config::default()
        .with_timeout(Duration::from_millis(150))
        .with_batch_mode(false)
        .with_notify_config(watcher_config());
    let folder = folder.to_path_buf();
    let mut debouncer = new_debouncer_opt::<_, W>(
        config,
        move |result: notify_debouncer_mini::DebounceEventResult| {
            let concerned = match result {
                Ok(notify_debouncer_mini::DebouncedEventBatch::Events(events)) => {
                    folder_watch::names_folder(&folder, &changed_paths(events), cfg!(windows))
                }
                Ok(_) => true,
                Err(_) => {
                    failed();
                    !folder.exists()
                }
            };
            if concerned {
                let _ = sender.send(Msg::WatchChanged {
                    side,
                    tab_id,
                    r#gen,
                    paths: Vec::new(),
                    rescan: false,
                });
            }
        },
    )
    .ok()?;
    debouncer
        .watcher()
        .watch(&parent, RecursiveMode::NonRecursive)
        .ok()?;
    Some(Box::new(debouncer))
}

#[cfg(target_os = "linux")]
struct RemoteWatcher {
    cancel: CancelToken,
    context: glib::MainContext,
}

#[cfg(target_os = "linux")]
impl Drop for RemoteWatcher {
    fn drop(&mut self) {
        self.cancel.cancel();
        // Wakes the watcher thread, which blocks in its main context.
        self.context.wakeup();
    }
}

/// URIs of remote folders whose directory monitor could not be installed
/// (`GVfs` sftp, for one, answers "not supported"): nothing reports changes in
/// them.
static UNMONITORED_REMOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Records whether a monitor could be installed for the remote folder `uri`;
/// returns `true` when this is news (the failure is worth a log line once).
#[cfg(target_os = "linux")]
fn note_remote_monitor(uri: &str, works: bool) -> bool {
    let Ok(mut failed) = UNMONITORED_REMOTES.lock() else {
        return false;
    };
    let position = failed.iter().position(|known| known == uri);
    match (works, position) {
        (true, Some(index)) => {
            failed.swap_remove(index);
            false
        }
        (false, None) => {
            // Bounded: a long session visits many folders.
            if failed.len() >= 1024 {
                failed.remove(0);
            }
            failed.push(uri.to_owned());
            true
        }
        _ => false,
    }
}

/// Whether the panel showing the remote folder `uri` refreshes by itself when
/// its content changes: the scheme can report changes
/// ([`lcmd_core::network::remote_reports_changes`]) and the monitor was not
/// refused at run time. Otherwise the application reloads the panel after every
/// operation it performs.
pub(crate) fn remote_is_watched(uri: &str) -> bool {
    lcmd_core::network::remote_reports_changes(uri)
        && UNMONITORED_REMOTES
            .lock()
            .is_ok_and(|failed| !failed.iter().any(|known| known == uri))
}

#[cfg(target_os = "linux")]
fn start_remote_watcher(
    location: Location,
    sender: MsgSender,
    side: Side,
    tab_id: u64,
    r#gen: u64,
) -> RemoteWatcher {
    let cancel = CancelToken::default();
    let worker_cancel = cancel.clone();
    let context = glib::MainContext::new();
    let worker_context = context.clone();
    std::thread::spawn(move || {
        let context = worker_context;
        let _ = context.with_thread_default(|| {
            let changed_at = Rc::new(std::cell::Cell::new(None::<Instant>));
            // Wakes the blocked main context when the debounce time is over.
            let arm = {
                let context = context.clone();
                move || {
                    glib::timeout_source_new(
                        Duration::from_millis(150),
                        None,
                        glib::Priority::DEFAULT,
                        || glib::ControlFlow::Break,
                    )
                    .attach(Some(&context));
                }
            };
            let callback_changed = changed_at.clone();
            let callback_arm = arm.clone();
            let monitor = match lcmd_gio::GioVfs.monitor_directory(&location, move |_, _, _| {
                if callback_changed.get().is_none() {
                    callback_changed.set(Some(Instant::now()));
                    callback_arm();
                }
            }) {
                Ok(monitor) => monitor,
                Err(error) => {
                    // Expected for most network backends: no log unless new.
                    if let Location::Remote { uri } = &location
                        && note_remote_monitor(uri, false)
                        && !worker_cancel.is_cancelled()
                        && !matches!(error, lcmd_core::VfsError::Unsupported)
                    {
                        eprintln!("Could not monitor {location}: {error}");
                    }
                    return;
                }
            };
            if let Location::Remote { uri } = &location {
                note_remote_monitor(uri, true);
            }
            // Reconcile changes between starting the listing and installing the monitor.
            changed_at.set(Some(Instant::now()));
            arm();
            while !worker_cancel.is_cancelled() {
                context.iteration(true);
                if changed_at
                    .get()
                    .is_some_and(|at| at.elapsed() >= Duration::from_millis(150))
                {
                    changed_at.set(None);
                    if sender
                        .send(Msg::WatchChanged {
                            side,
                            tab_id,
                            r#gen,
                            paths: Vec::new(),
                            // A remote folder is read anew at every change.
                            rescan: false,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
            monitor.cancel();
        });
    });
    RemoteWatcher { cancel, context }
}

fn needs_polling(path: &std::path::Path) -> bool {
    // The network file systems that need polling are Linux's; on Windows
    // listing drives can take seconds (an unreachable network drive).
    if cfg!(windows) {
        return false;
    }
    BasicPlatform
        .volumes()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|volume| match volume.location {
            Location::Local(mount) if path.starts_with(&mount) => Some((mount, volume.filesystem)),
            _ => None,
        })
        .max_by_key(|(mount, _)| mount.components().count())
        .is_some_and(|(_, filesystem)| {
            matches!(filesystem.as_deref(), Some("9p" | "cifs" | "nfs" | "nfs4"))
        })
}

/// Shows `panel` in the view mode of `tab`, with the Group column added while it
/// lists the result of a duplicate search.
fn configure_tab_mode(
    panel: &PanelView,
    tab: &lcmd_core::TabState,
    modes: &[lcmd_core::ViewModeConfig],
) {
    if lcmd_core::trash::is_trash(&tab.location) {
        let mode = crate::tools::trash_view::mode();
        panel.configure_mode(&mode.id, Some(&mode));
    } else if let Some(mode) =
        crate::tools::duplicates_view::results_mode(&tab.location, &tab.view_mode, modes)
    {
        panel.configure_mode(&mode.id, Some(&mode));
    } else {
        panel.configure_mode(
            &tab.view_mode,
            modes.iter().find(|mode| mode.id == tab.view_mode),
        );
    }
}

/// What the thumbnail size commands do to `appearance.thumbnail_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThumbnailSizeChange {
    Larger,
    Smaller,
    Reset,
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Left => "left",
        Side::Right => "right",
    }
}

impl LcmdWindow {
    pub(crate) fn imp_state(&self) -> &crate::window::window_state::State {
        &self.imp().window_state
    }

    #[allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
    pub fn new(application: &adw::Application, state: AppState, options: WindowOptions) -> Self {
        crate::appearance::desktop::register_icon_fallback();
        // The skin and its icon theme first: what follows then looks icons up
        // once, in the theme that stays.
        let skin_folder = crate::appearance::skins::folder_in(
            options
                .config_store
                .borrow()
                .as_ref()
                .map(lcmd_core::ConfigStore::dir),
        );
        let prepared = crate::appearance::skins::prepare(&options.config.appearance, skin_folder);
        crate::appearance::icon_aliases::install();
        crate::appearance::kept_icons::install();
        crate::diagnostics::watch_windows();
        crate::window::ime_focus::install();
        crate::places::user_folders::prime();
        crate::window::focus_ring::install();
        crate::window::notice::install_app_action(application);
        let initial_active = state.active;
        let mut state = state;
        state.custom_columns =
            crate::panel::custom_columns::compile(&options.config.custom_columns);
        let names = crate::appearance::name_order::apply(&options.config.panels);
        lcmd_core::update(&mut state, lcmd_core::Msg::SetNameOrder(names));
        crate::tools::git_view::set_enabled(options.config.panels.git_status);
        crate::network::ssh_alias::set_locations(&options.config.network.locations);
        crate::tools::comments_ui::set_storage(options.config.comments.storage);
        let window: Self = glib::Object::builder()
            .property("application", application)
            .build();
        // First: a close that waits for an answer must reach no other handler.
        crate::window::quit::guard_close(&window);
        window
            .panel(Side::Left)
            .set_show_parent(options.show_parent);
        window
            .panel(Side::Right)
            .set_show_parent(options.show_parent);
        let (sender, receiver) = crate::window::msg_channel::channel();
        // One job queue and one registry for every window of the application.
        let shared = crate::operations::AppJobs::for_application(
            application,
            &options.config,
            options.parallelism,
        );
        let registry = shared.registry();
        crate::plugins::fields::set_files(registry.clone());
        window
            .imp()
            .controller
            .set(Rc::new(Controller {
                store: RefCell::new(Store::new(state)),
                tokens: RefCell::new(HashMap::new()),
                sender,
                watchers: RefCell::new(HashMap::new()),
                git_watches: RefCell::default(),
                pending: RefCell::new(HashMap::new()),
                delta_in_flight: RefCell::new(HashSet::new()),
                rescans: RefCell::new(HashMap::new()),
                trash_stamps: std::sync::Arc::default(),
                trash_check_due: std::cell::Cell::new(false),
                name_notices: RefCell::new(HashSet::new()),
                chunk_renders: RefCell::new(HashMap::new()),
                navigation: RefCell::new(Vec::new()),
                view_modes: RefCell::new(Vec::new()),
                registry,
                comment_sources: RefCell::default(),
            }))
            .ok();
        window
            .imp()
            .config_store
            .set(options.config_store.clone())
            .ok();
        crate::appearance::date_format::set_active(&options.config.general.date_format);
        crate::appearance::size_format::set_active(options.config.general.size_units);
        crate::panel::set_extension_display(options.config.general.extension_display);
        window.setup_panels();
        window.keep_focus_after_dialogs();
        window
            .imp()
            .status_visible
            .set(options.config.appearance.show_status_bars);
        window
            .imp()
            .tabs_visible
            .set(options.config.appearance.show_tab_bars != "never");
        for side in [Side::Left, Side::Right] {
            window
                .panel(side)
                .tab_bar()
                .set_autohide(options.config.appearance.show_tab_bars != "always");
        }
        window.update_panel_bars();
        let initial_active = window.install_layout(&options, initial_active);
        crate::appearance::skins::update(&window);
        window.apply_settings_update_here("appearance.theme");
        // The first window had the icons set up before it was built.
        if !prepared {
            crate::appearance::theming::apply_settings(&crate::appearance::skins::effective(
                &options.config.appearance,
            ));
        }
        window.apply_settings_update_here("appearance.mark_color");
        window.apply_settings_update_here("appearance.layout_density");
        window.apply_settings_update_here("appearance.hide_inactive_cursor");
        window.apply_font_settings();
        window.sync_system_watch();
        crate::elevate::init(&window);
        window.apply_settings_update_here("color_rules");
        for side in [Side::Left, Side::Right] {
            let navigation = crate::places::navigation::Navigation::new(&window, side);
            window.controller().navigation.borrow_mut().push(navigation);
        }
        // The user commands join the registry before the shortcuts and the
        // surfaces are built from it.
        crate::commands::user_commands::sync(&options.config);
        crate::commands::shortcuts::install(&window, &options.config.keymap.bindings);
        let router = crate::panel::key_routing::install(&window);
        window.imp().key_router.replace(Some(router));
        window.install_panel_actions();
        crate::operations::Operations::install(&window, &shared);
        crate::panel::interactions::Interactions::install(&window);
        window.restore_focus_when_main_menu_closes();
        window.install_command_surfaces(&options.config);
        crate::settings::install(&window);
        window.install_command_line();
        crate::places::drives::install(&window);
        crate::window::window_state::follow_system_changes(&window);
        window.connect_close_request(|window| {
            crate::window::window_state::note_closing(window);
            crate::viewer::viewer_integration::release_files(window);
            #[cfg(embedded_terminal)]
            window.save_terminal_height();
            glib::Propagation::Proceed
        });
        crate::window::session_windows::track(&window);
        window.start_receiver(receiver);
        for side in [Side::Left, Side::Right] {
            window.dispatch(Msg::SwitchActiveTo(side));
            window.dispatch(Msg::Refresh);
        }
        window.dispatch(Msg::SwitchActiveTo(initial_active));
        // Keyboard focus starts in the active panel, so focus and the active
        // side agree from the first frame.
        window.focus_active_panel();
        window
    }
}

/// Whether `entry` is browsed like a folder: an archive name, or a local file
/// whose name only says "image" (`.img`) and that is a disc image by content.
/// An image name whose file cannot be read is opened, too: the panel then says
/// why it cannot be browsed (and offers to open it as administrator) instead
/// of treating it as a plain file that nothing opens. `archives` knows the types
/// of plugins.
fn opens_as_archive(archives: &lcmd_core::vfs::ArchiveVfs, entry: &lcmd_core::Entry) -> bool {
    let local = match &entry.location {
        Location::Local(path) => Some(path.clone()),
        // Opened as administrator: probe the file itself where it can be read.
        Location::Remote { uri } => lcmd_gio::admin::local_path(uri),
        _ => None,
    };
    let name = entry.name.to_string_lossy();
    archives.is_plugin_name(&name)
        || lcmd_core::vfs::archive::probe_archive_file(&name, local.as_deref()).unwrap_or(true)
}

/// Whether Enter gives `entry` to its default application, as any file, although
/// lcmd can browse it: an e-mail message. Told by the name alone, so that nothing is
/// read. The archive type of a plugin for such a name works as for its other names.
fn is_message_for_application(
    archives: &lcmd_core::vfs::ArchiveVfs,
    entry: &lcmd_core::Entry,
) -> bool {
    let name = entry.name.to_string_lossy();
    lcmd_core::vfs::archive::is_message_name(&name) && !archives.is_plugin_name(&name)
}

/// [`opens_as_archive`] for a local file that does not answer, without reading
/// it: an archive by name, or a name only the content can tell about.
fn archive_by_name(archives: &lcmd_core::vfs::ArchiveVfs, entry: &lcmd_core::Entry) -> bool {
    use lcmd_core::vfs::archive::{needs_content_probe, probe_archive_file};
    let name = entry.name.to_string_lossy();
    archives.is_plugin_name(&name)
        || needs_content_probe(&name)
        || probe_archive_file(&name, None).unwrap_or(true)
}

/// Whether `entry` is a file of a remote location (`GVfs`, not opened as
/// administrator: those are read as local files) whose name needs its content
/// to tell whether it is a disc or disk image ([`opens_as_archive`] cannot
/// say), or a file in an archive that may be an e-mail message by a name that does not
/// tell (`.msg`, such as one attached to another, or a file of a Maildir):
/// [`LcmdWindow::probe_remote_archive`] reads it. Enter asks this only for files that
/// are no messages ([`is_message_for_application`]). Also a file that may be a mailbox by
/// its name, on a server, in an archive or opened as administrator.
pub(crate) fn needs_remote_probe(entry: &lcmd_core::Entry) -> bool {
    let name = entry.name.to_string_lossy();
    matches!(
        entry.kind,
        lcmd_core::EntryKind::File | lcmd_core::EntryKind::Symlink { to_dir: false, .. }
    ) && match &entry.location {
        Location::Remote { uri } => {
            (lcmd_gio::admin::local_path(uri).is_none()
                && lcmd_core::vfs::archive::needs_content_probe(&name))
                || may_be_mailbox(entry)
        }
        Location::Archive { .. } => {
            let folder = folder_name(entry);
            (lcmd_core::vfs::archive::is_message_name(&name)
                && lcmd_core::vfs::archive::needs_content_probe(&name)
                && !lcmd_core::vfs::archive::is_outside_maildir(&name, folder.as_deref()))
                || may_be_mailbox(entry)
        }
        _ => false,
    }
}

/// The name of the folder `entry` is in.
fn folder_name(entry: &lcmd_core::Entry) -> Option<String> {
    let folder = lcmd_core::parent_location(&entry.location)?;
    Some(
        lcmd_core::location_name(&folder)?
            .to_string_lossy()
            .into_owned(),
    )
}

/// Whether `entry` may be a mailbox in one file by its name and folder. Nothing is read.
fn may_be_mailbox(entry: &lcmd_core::Entry) -> bool {
    lcmd_core::vfs::archive::may_be_mailbox(
        &entry.name.to_string_lossy(),
        folder_name(entry).as_deref(),
    )
}

/// Whether Ctrl+PgDn may open `entry` as an archive although its name says
/// nothing ([`opens_as_archive`] is false): any file (or link to one), read
/// by the archive layer, which recognises archives by content, also after
/// the program of a self-extracting archive.
fn forced_archive(entry: &lcmd_core::Entry) -> bool {
    matches!(
        entry.kind,
        lcmd_core::EntryKind::File | lcmd_core::EntryKind::Symlink { to_dir: false, .. }
    ) && !matches!(entry.location, Location::Virtual { .. })
}

/// The first focusable, visible descendant of `widget` in tree order. Pages of
/// a `GtkStack` that are not showing are not child-visible and are skipped.
fn first_focusable_item(widget: &gtk::Widget) -> Option<gtk::Widget> {
    let mut child = widget.first_child();
    while let Some(current) = child {
        if current.is_visible() && current.is_child_visible() {
            if current.is::<gtk::Button>() || current.type_().name() == "GtkModelButton" {
                if current.is_focusable() && current.is_sensitive() {
                    return Some(current);
                }
            } else if let Some(found) = first_focusable_item(&current) {
                return Some(found);
            }
        }
        child = current.next_sibling();
    }
    None
}
