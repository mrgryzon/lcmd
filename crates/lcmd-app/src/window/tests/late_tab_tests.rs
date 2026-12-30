//! GUI tests of tabs that get their view when first shown: a start with
//! several tabs, what changes before a tab is shown, the saved session, and
//! closing, moving and reordering tabs that were never shown.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{
    ConfigStore, LoadState, Location, Msg, Session, SessionStore, Side, SortKey, SortSpec, TabLock,
};
use libadwaita as adw;

use crate::application;
use crate::window::LcmdWindow;
use crate::window::session_windows;

fn pump(done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(PATIENCE_SECS);
    while !done() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

/// The left panel's folders, one for each of its tabs.
const FOLDERS: [&str; 4] = ["left", "brief", "sorted", "filtered"];

struct Harness {
    app: adw::Application,
    store: Rc<RefCell<Option<ConfigStore>>>,
    root: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        for folder in FOLDERS.iter().chain(&["right", "config"]) {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for folder in FOLDERS {
            std::fs::write(root.join(folder).join("a.txt"), "aaaaaaaa").unwrap();
            std::fs::write(root.join(folder).join("b.log"), "b").unwrap();
        }
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            root,
        }
    }

    fn folder(&self, name: &str) -> Location {
        Location::local(self.root.join(name))
    }

    fn session_file(&self) -> PathBuf {
        self.root.join("session.toml")
    }

    /// Saves the windows as the application does at the end of a run.
    fn quit(&self) -> Session {
        let mut store = SessionStore::open_at(self.session_file()).unwrap();
        session_windows::record_quit(store.session_mut());
        store.save().unwrap();
        store.session().clone()
    }

    fn restart(&self) -> LcmdWindow {
        let store = SessionStore::open_at(self.session_file()).unwrap();
        let restore = application::restore_set(Some(&store), true);
        let saved = restore.primary.expect("a saved window");
        let home = Location::local(&self.root);
        let state = application::window_state_of(&saved, [None, None], &[home.clone(), home]);
        let window = application::build_window(&self.app, &self.store, state);
        window.set_session_base(saved);
        window.set_default_size(1000, 700);
        window.present();
        settled(&window);
        window
    }

    /// A start from a session with a tab for each of [`FOLDERS`] on the left:
    /// a locked first one, a Brief view, a sort by size and a filter.
    /// The second tab is the shown one if `shown` is 1, and so on.
    fn start(&self, shown: usize) -> (LcmdWindow, Session) {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let state = application::fresh_state(&config, &self.folder("left"), &self.folder("right"));
        let window = application::build_window(&self.app, &self.store, state);
        window.present();
        settled(&window);
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        action(&window, "lock-tab-roaming");
        for folder in &FOLDERS[1..] {
            window.dispatch(Msg::OpenTab);
            window.dispatch(Msg::Navigate(self.folder(folder)));
            settled(&window);
            match *folder {
                "brief" => window.dispatch(Msg::SetViewMode("brief".to_owned())),
                "sorted" => window.dispatch(Msg::SetSort(SortSpec {
                    key: SortKey::Size,
                    ascending: false,
                    ..SortSpec::default()
                })),
                _ => window.dispatch(Msg::SetFilter(lcmd_core::Mask::parse("*.log").unwrap())),
            }
        }
        window.dispatch(Msg::SelectTab {
            side: Side::Left,
            index: shown,
        });
        settled(&window);
        let session = self.quit();
        for open in session_windows::open_windows() {
            open.close();
        }
        (self.restart(), session)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for window in session_windows::open_windows() {
            window.close();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn has_class(widget: &gtk::Widget, class: &str) -> bool {
    widget.has_css_class(class)
        || std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .any(|child| has_class(&child, class))
}

fn action(window: &LcmdWindow, name: &str) {
    gio::prelude::ActionGroupExt::activate_action(window, name, None);
}

fn settled(window: &LcmdWindow) {
    assert!(pump(&|| !window.is_loading()));
}

fn set(window: &LcmdWindow, key: &str, value: impl serde::Serialize) {
    window.save_config_setting(key, &value).unwrap();
}

/// (tabs, tabs with a view) of `side`.
fn built(window: &LcmdWindow, side: Side) -> (usize, usize) {
    let panel = window.panel(side);
    (panel.tab_pages().len(), panel.built_tabs().len())
}

fn titles(window: &LcmdWindow, side: Side) -> Vec<String> {
    window
        .panel(side)
        .tab_pages()
        .iter()
        .map(|(_, page)| page.title().to_string())
        .collect()
}

fn names(window: &LcmdWindow) -> Vec<String> {
    window
        .panel(Side::Left)
        .entries()
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

/// Waits for the left list to show `expected` with the keyboard focus on it.
fn shows(window: &LcmdWindow, expected: &[&str]) {
    let panel = window.panel(Side::Left);
    assert!(
        pump(&|| names(window) == expected && panel.list_has_focus()),
        "{:?}, focus {}: {:?}",
        names(window),
        panel.list_has_focus(),
        gtk::prelude::GtkWindowExt::focus(window)
    );
}

/// What a click on the tab `index` in the left tab bar does.
fn click_tab(window: &LcmdWindow, index: usize) {
    let panel = window.panel(Side::Left);
    let page = panel.tab_pages()[index].1.clone();
    panel.tab_view().set_selected_page(&page);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_start_builds_only_the_shown_tabs_and_reads_no_other_folder() {
    let h = Harness::new("late-start");
    let (window, session) = h.start(2);
    assert_eq!(built(&window, Side::Left), (4, 1));
    assert_eq!(built(&window, Side::Right), (1, 1));
    assert_eq!(titles(&window, Side::Left), FOLDERS);
    let pages = window.panel(Side::Left).tab_pages();
    assert!(pages[0].1.indicator_icon().is_some());
    assert!(pages[3].1.tooltip().unwrap().ends_with("filtered"));
    assert_eq!(window.panel(Side::Left).selected_tab_index(), Some(2));
    assert_eq!(names(&window), ["a.txt", "b.log"]);
    let state = window.state_snapshot();
    for (index, tab) in state.panel(Side::Left).tabs.iter().enumerate() {
        assert_eq!(tab.load == LoadState::Idle, index != 2, "tab {index}");
    }
    // Saved again, the tabs never shown are what they were.
    assert_eq!(h.quit().windows[0].panels, session.windows[0].panels);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_first_switch_shows_the_tab_as_saved_and_focuses_its_list() {
    let h = Harness::new("late-switch");
    let (window, _) = h.start(0);
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.panel(Side::Left).focus_list();
    shows(&window, &["a.txt", "b.log"]);
    // A click on the tab bar. The tab view hands the focus on at once, to a
    // view that has to be there by then.
    click_tab(&window, 1);
    let focus = gtk::prelude::GtkWindowExt::focus(&window);
    let slot = window.panel(Side::Left).tab_pages()[1].0.clone();
    assert!(
        focus.as_ref().is_some_and(|focus| focus.is_ancestor(&slot)),
        "focus right after the click: {focus:?}"
    );
    shows(&window, &["a.txt", "b.log"]);
    assert!(window.panel(Side::Left).is_brief());
    assert_eq!(built(&window, Side::Left), (4, 2));
    // A shortcut.
    action(&window, "tab-3");
    shows(&window, &["a.txt", "b.log"]);
    assert_eq!(
        window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .sort
            .key,
        SortKey::Size
    );
    click_tab(&window, 3);
    shows(&window, &["b.log"]);
    assert!(window.panel(Side::Left).filter_chip().0.is_visible());
    assert_eq!(built(&window, Side::Left), (4, 4));
    // The view made later is wired: moving its cursor reaches the state.
    window.panel(Side::Left).selection().set_selected(1);
    assert!(pump(&|| {
        window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .cursor
            .as_ref()
            .is_some_and(|key| key.name == "b.log")
    }));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn settings_changed_before_a_tab_is_shown_apply_to_it() {
    let h = Harness::new("late-settings");
    let (window, session) = h.start(0);
    set(&window, "general.show_parent_entry", false);
    set(&window, "appearance.show_status_bars", false);
    set(&window, "general.extension_display", "separate");
    set(&window, "appearance.row_density", "compact");
    set(
        &window,
        "color_rules",
        vec![lcmd_core::ColorRuleConfig {
            mask: "*.log".to_owned(),
            css_class: "entry-color-error".to_owned(),
        }],
    );
    // None of them made a view.
    assert_eq!(built(&window, Side::Left), (4, 1));
    assert_eq!(h.quit().windows[0].panels, session.windows[0].panels);
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.panel(Side::Left).focus_list();
    action(&window, "tab-3");
    shows(&window, &["a.txt", "b.log"]);
    let panel = window.panel(Side::Left);
    assert_eq!(panel.selection().n_items(), 2, "no parent row");
    assert!(!panel.status_bar_visible());
    let view = panel.view();
    let shown = |id: &str| {
        let columns = view.columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .any(|column| panel.column_id(&column).as_deref() == Some(id) && column.is_visible())
    };
    assert!(shown("ext"));
    assert!(pump(&|| has_class(
        panel.active_content().upcast_ref(),
        "entry-color-error"
    )));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn closing_and_reordering_tabs_never_shown() {
    let h = Harness::new("late-close");
    let (window, _) = h.start(0);
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.panel(Side::Left).focus_list();
    let view = window.panel(Side::Left).tab_view().clone();
    // The close button of a tab never shown.
    view.close_page(&window.panel(Side::Left).tab_pages()[2].1);
    assert!(pump(&|| built(&window, Side::Left) == (3, 1)));
    assert_eq!(titles(&window, Side::Left), ["left", "brief", "filtered"]);
    action(&window, "reopen-tab");
    settled(&window);
    assert_eq!(titles(&window, Side::Left).len(), 4);
    assert_eq!(
        built(&window, Side::Left),
        (4, 2),
        "the reopened tab is shown"
    );
    action(&window, "tab-1");
    // Dragged along the tab bar.
    let filtered = window
        .panel(Side::Left)
        .tab_pages()
        .into_iter()
        .map(|(_, page)| page)
        .find(|page| page.title() == "filtered")
        .unwrap();
    view.reorder_page(&filtered, 1);
    assert_eq!(
        window.state_snapshot().panel(Side::Left).tabs[1].location,
        h.folder("filtered")
    );
    assert_eq!(built(&window, Side::Left), (4, 2));
    // Closing the shown tab shows one never shown: it gets its view and the
    // focus, and its folder is read.
    window.panel(Side::Left).focus_list();
    action(&window, "lock-tab-roaming");
    action(&window, "close-tab");
    shows(&window, &["b.log"]);
    assert_eq!(built(&window, Side::Left), (3, 2));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_tab_never_shown_dragged_to_the_other_panel_belongs_to_it() {
    let h = Harness::new("late-move");
    let (window, _) = h.start(0);
    let left = window.panel(Side::Left).tab_view().clone();
    let right = window.panel(Side::Right).tab_view().clone();
    let page = window.panel(Side::Left).tab_pages()[2].1.clone();
    left.transfer_page(&page, &right, 1);
    assert!(pump(&|| built(&window, Side::Right).0 == 2));
    assert_eq!(built(&window, Side::Left), (3, 1));
    window.dispatch(Msg::SelectTab {
        side: Side::Right,
        index: 1,
    });
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    settled(&window);
    let panel = window.panel(Side::Right);
    assert!(pump(&|| panel.entries().len() == 2));
    assert_eq!(built(&window, Side::Right), (2, 2));
    // The view's signals act for the right panel.
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    panel.selection().set_selected(2);
    assert!(pump(&|| window.active() == Side::Right));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_tab_locked_in_place_stays_locked_when_built_later() {
    let h = Harness::new("late-lock");
    let (window, _) = h.start(1);
    assert_eq!(
        window.state_snapshot().panel(Side::Left).tabs[0].lock,
        TabLock::Roaming
    );
    action(&window, "tab-1");
    settled(&window);
    assert!(pump(&|| built(&window, Side::Left) == (4, 2)));
    assert!(
        window.panel(Side::Left).tab_pages()[0]
            .1
            .indicator_icon()
            .is_some()
    );
}
