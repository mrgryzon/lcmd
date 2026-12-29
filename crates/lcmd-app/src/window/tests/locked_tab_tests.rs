//! GUI tests of locked tabs (both kinds, closing, the saved session) and of
//! moving tabs between main windows (the commands, a page dropped on another
//! window's tab bar, a page dropped outside every window).
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{ConfigStore, Location, Msg, Session, SessionStore, Side, TabLock};
use libadwaita as adw;

use crate::application;
use crate::window::LcmdWindow;
use crate::window::session_windows;

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while !done() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

/// One application and a folder tree `a/left/{sub,other}`, `a/right`,
/// `b/left`, `b/right` for windows to show.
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
        for folder in [
            "a/left/sub",
            "a/left/other",
            "a/right",
            "b/left",
            "b/right",
            "config",
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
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

    fn window(&self, name: &str) -> LcmdWindow {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let state = application::fresh_state(
            &config,
            &self.folder(&format!("{name}/left")),
            &self.folder(&format!("{name}/right")),
        );
        let window = application::build_window(&self.app, &self.store, state);
        window.set_default_size(1000, 700);
        window.present();
        assert!(pump(PATIENCE_SECS, &|| !window.is_loading()));
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window
    }

    fn session_file(&self) -> PathBuf {
        self.root.join("session.toml")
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

fn action(window: &LcmdWindow, name: &str) {
    gio::prelude::ActionGroupExt::activate_action(window, name, None);
}

fn settled(window: &LcmdWindow) {
    assert!(pump(PATIENCE_SECS, &|| !window.is_loading()));
}

fn tabs(window: &LcmdWindow) -> Vec<(Location, TabLock)> {
    window
        .state_snapshot()
        .panel(Side::Left)
        .tabs
        .iter()
        .map(|tab| (tab.location.clone(), tab.lock))
        .collect()
}

/// The texts of the toasts the window shows.
fn toasts(window: &LcmdWindow) -> Vec<String> {
    fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
        let inside = inside || widget.css_name() == "toast";
        if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            collect(&current, inside, found);
            child = current.next_sibling();
        }
    }
    let mut found = Vec::new();
    collect(window.upcast_ref(), false, &mut found);
    found
}

fn pages(window: &LcmdWindow) -> usize {
    window.panel(Side::Left).tab_pages().len()
}

fn go(window: &LcmdWindow, location: &Location) {
    window.dispatch(Msg::Navigate(location.clone()));
    settled(window);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_locked_tab_keeps_its_folder_and_navigation_opens_a_new_tab_next_to_it() {
    let h = Harness::new("locked-fixed");
    let w = h.window("a");
    let left = h.folder("a/left");
    action(&w, "lock-tab");
    assert_eq!(tabs(&w), [(left.clone(), TabLock::Fixed)]);
    // The lock shows in the tab: an icon with a name.
    let page = w.panel(Side::Left).tab_pages().remove(0).1;
    assert!(page.indicator_icon().is_some());
    assert_eq!(page.indicator_tooltip(), "Locked tab");
    // The bar shows the page's tooltip, also to assistive technology.
    assert!(
        page.tooltip().unwrap().ends_with("\nLocked tab"),
        "{:?}",
        page.tooltip()
    );
    // A name with markup characters stays readable. Windows allows no `<` in
    // a name.
    let (name, markup) = if cfg!(windows) {
        ("R&D (x)", "R&amp;D (x)")
    } else {
        ("R&D <x>", "R&amp;D &lt;x&gt;")
    };
    let odd = h.root.join("a/left").join(name);
    std::fs::create_dir_all(&odd).unwrap();
    // Entering a folder.
    go(&w, &h.folder("a/left/sub"));
    assert_eq!(
        tabs(&w),
        [
            (left.clone(), TabLock::Fixed),
            (h.folder("a/left/sub"), TabLock::Unlocked)
        ]
    );
    assert_eq!(pages(&w), 2);
    assert_eq!(w.state_snapshot().panel(Side::Left).active_tab, 1);
    assert_eq!(w.panel(Side::Left).selected_tab_index(), Some(1));
    go(&w, &Location::local(&odd));
    let tooltip = w.panel(Side::Left).tab_pages()[1].1.tooltip().unwrap();
    assert!(tooltip.ends_with(markup), "{tooltip}");
    go(&w, &h.folder("a/left/sub"));
    // Going up from the new tab goes on in the new tab, the locked one stays.
    w.dispatch(Msg::GoParent);
    settled(&w);
    assert_eq!(tabs(&w).len(), 2);
    assert_eq!(tabs(&w)[1].0, left);
    // Select the locked tab and go up: a third tab, next to the locked one.
    w.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    w.dispatch(Msg::GoParent);
    settled(&w);
    let all = tabs(&w);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0], (left.clone(), TabLock::Fixed));
    assert_eq!(all[1].0, h.folder("a"));
    assert_eq!(pages(&w), 3);
    // The tab's menu offers the unlock.
    w.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    let menu = w.tab_menu(Side::Left, w.state_snapshot().panel(Side::Left).tabs[0].id);
    let labels = (0..menu.n_items())
        .filter_map(|section| menu.item_link(section, "section"))
        .flat_map(|section| {
            (0..section.n_items())
                .filter_map(|item| {
                    section
                        .item_attribute_value(item, "label", None)
                        .and_then(|label| label.get::<String>())
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert!(labels.contains(&"Unlock tab".to_owned()), "{labels:?}");
    action(&w, "lock-tab");
    assert_eq!(tabs(&w)[0].1, TabLock::Unlocked);
    assert!(
        w.panel(Side::Left).tab_pages()[0]
            .1
            .indicator_icon()
            .is_none()
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_tab_locked_with_folder_changes_allowed_returns_to_its_folder_when_switched_to() {
    let h = Harness::new("locked-roaming");
    let w = h.window("a");
    let left = h.folder("a/left");
    action(&w, "lock-tab-roaming");
    assert_eq!(tabs(&w), [(left.clone(), TabLock::Roaming)]);
    let page = w.panel(Side::Left).tab_pages().remove(0).1;
    assert_eq!(
        page.indicator_tooltip(),
        "Locked tab, folder changes allowed"
    );
    // It changes folders itself.
    go(&w, &h.folder("a/left/sub"));
    assert_eq!(tabs(&w), [(h.folder("a/left/sub"), TabLock::Roaming)]);
    // Switching away and back returns it.
    w.dispatch(Msg::OpenTab);
    settled(&w);
    assert_eq!(pages(&w), 2);
    action(&w, "tab-1");
    settled(&w);
    assert_eq!(tabs(&w)[0], (left, TabLock::Roaming));
    assert_eq!(tabs(&w).len(), 2);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn ctrl_w_refuses_to_close_a_locked_tab_until_it_is_unlocked() {
    let h = Harness::new("locked-close");
    let w = h.window("a");
    w.dispatch(Msg::OpenTab);
    settled(&w);
    action(&w, "tab-1");
    action(&w, "lock-tab");
    assert_eq!(pages(&w), 2);
    action(&w, "close-tab");
    assert_eq!(tabs(&w).len(), 2, "a locked tab stays");
    assert_eq!(pages(&w), 2);
    // The close button of the tab, too.
    let page = w.panel(Side::Left).tab_pages().remove(0).1;
    w.panel(Side::Left).tab_view().close_page(&page);
    pump(2, &|| false);
    assert_eq!(tabs(&w).len(), 2);
    assert_eq!(pages(&w), 2);
    // The refusal is explained.
    assert!(
        toasts(&w).iter().any(|text| text.contains("is locked")),
        "{:?}",
        toasts(&w)
    );
    action(&w, "lock-tab");
    action(&w, "close-tab");
    assert_eq!(tabs(&w).len(), 1);
    assert!(pump(PATIENCE_SECS, &|| pages(&w) == 1));
}

/// Saves the windows as the application does at the end of a run.
fn quit(h: &Harness) -> Session {
    let mut store = SessionStore::open_at(h.session_file()).unwrap();
    session_windows::record_quit(store.session_mut());
    store.save().unwrap();
    store.session().clone()
}

fn restart(h: &Harness) -> Vec<LcmdWindow> {
    let store = SessionStore::open_at(h.session_file()).unwrap();
    let restore = application::restore_set(Some(&store), true);
    let home = Location::local(&h.root);
    let mut windows = Vec::new();
    if let Some(saved) = &restore.primary {
        let state =
            application::window_state_of(saved, [None, None], &[home.clone(), home.clone()]);
        let window = application::build_window(&h.app, &h.store, state);
        window.set_session_base(saved.clone());
        window.present();
        windows.push(window);
    }
    windows
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_restart_keeps_the_locks_of_both_kinds() {
    let h = Harness::new("locked-session");
    let w = h.window("a");
    action(&w, "lock-tab");
    go(&w, &h.folder("a/left/sub"));
    action(&w, "lock-tab-roaming");
    go(&w, &h.folder("a/left/other"));
    let session = quit(&h);
    let saved = &session.windows[0].panels[0].tabs;
    assert_eq!(saved[0].lock, TabLock::Fixed);
    assert_eq!(saved[1].lock, TabLock::Roaming);
    for window in session_windows::open_windows() {
        window.close();
    }
    let restored = restart(&h);
    assert_eq!(restored.len(), 1);
    let kinds = tabs(&restored[0]);
    assert_eq!(kinds[0], (h.folder("a/left"), TabLock::Fixed));
    // A tab that may change folders starts in its folder.
    assert_eq!(kinds[1], (h.folder("a/left/sub"), TabLock::Roaming));
    let page = restored[0].panel(Side::Left).tab_pages().remove(0).1;
    assert!(page.indicator_icon().is_some());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_move_commands_take_a_tab_with_its_folder_history_and_lock_to_another_window() {
    let h = Harness::new("tab-move-command");
    let a = h.window("a");
    let b = h.window("b");
    // A tab with a history and a lock.
    a.dispatch(Msg::SwitchActiveTo(Side::Left));
    go(&a, &h.folder("a/left/sub"));
    a.dispatch(Msg::OpenTab);
    settled(&a);
    action(&a, "tab-1");
    action(&a, "lock-tab");
    let moved = a.state_snapshot().panel(Side::Left).tabs[0].clone();
    assert_eq!(moved.location, h.folder("a/left/sub"));
    action(&a, "move-tab-other-window");
    assert!(pump(PATIENCE_SECS, &|| tabs(&b).len() == 2));
    settled(&b);
    // It is in b (at the end of the same panel), unchanged; a lost it.
    let in_b = b.state_snapshot().panel(Side::Left).tabs[1].clone();
    assert_eq!(in_b.location, moved.location);
    assert_eq!(in_b.lock, TabLock::Fixed);
    assert_eq!(
        in_b.history.back_entries().collect::<Vec<_>>(),
        moved.history.back_entries().collect::<Vec<_>>()
    );
    assert_eq!(pages(&b), 2);
    assert_eq!(tabs(&a).len(), 1);
    assert_eq!(pages(&a), 1);
    // To a new window (the active tab of b is the one that arrived).
    let before = session_windows::open_windows().len();
    action(&b, "move-tab-new-window");
    assert!(pump(PATIENCE_SECS, &|| session_windows::open_windows()
        .len()
        == before + 1));
    let c = session_windows::open_windows()
        .into_iter()
        .find(|window| *window != a && *window != b)
        .unwrap();
    assert!(pump(PATIENCE_SECS, &|| tabs(&c).len() == 1 && pages(&c) == 1));
    assert_eq!(
        tabs(&c)[0],
        (h.folder("a/left/sub"), TabLock::Fixed).clone()
    );
    assert_eq!(tabs(&b).len(), 1);
    assert_eq!(tabs(&b)[0].0, h.folder("b/left"));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_tab_page_dropped_on_another_windows_tab_bar_moves_the_tab() {
    let h = Harness::new("tab-move-drop");
    let a = h.window("a");
    let b = h.window("b");
    a.dispatch(Msg::SwitchActiveTo(Side::Left));
    go(&a, &h.folder("a/left/sub"));
    a.dispatch(Msg::OpenTabAt(h.folder("a/left/other")));
    settled(&a);
    action(&a, "tab-1");
    action(&a, "lock-tab-roaming");
    let moved = a.state_snapshot().panel(Side::Left).tabs[0].clone();
    // What a drop of a tab on the other tab bar does: the page changes the
    // tab view (libadwaita's own transfer).
    let (_, page) = a.panel(Side::Left).tab_pages().remove(0);
    a.panel(Side::Left)
        .tab_view()
        .transfer_page(&page, b.panel(Side::Left).tab_view(), 0);
    assert!(pump(PATIENCE_SECS, &|| tabs(&b).len() == 2
        && tabs(&a).len() == 1));
    settled(&b);
    let in_b = b.state_snapshot().panel(Side::Left).tabs[0].clone();
    assert_eq!(in_b.location, moved.location);
    assert_eq!(in_b.lock, TabLock::Roaming);
    assert_eq!(
        in_b.history.back_entries().collect::<Vec<_>>(),
        moved.history.back_entries().collect::<Vec<_>>()
    );
    assert_eq!(pages(&b), 2);
    assert_eq!(pages(&a), 1);
    assert_eq!(b.panel(Side::Left).selected_tab_index(), Some(0));
    // Its page shows the lock again.
    assert!(
        b.panel(Side::Left).tab_pages()[0]
            .1
            .indicator_icon()
            .is_some()
    );
    // Where the other window's own tab is, nothing was lost.
    assert_eq!(tabs(&b)[1].0, h.folder("b/left"));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_tab_dropped_outside_every_window_opens_in_a_new_window() {
    let h = Harness::new("tab-move-outside");
    let a = h.window("a");
    a.dispatch(Msg::SwitchActiveTo(Side::Left));
    go(&a, &h.folder("a/left/sub"));
    a.dispatch(Msg::OpenTabAt(h.folder("a/left/other")));
    settled(&a);
    action(&a, "tab-1");
    let before = session_windows::open_windows().len();
    // What a drag out of every window does: libadwaita takes the page out of
    // the bar (which selects the other tab), signals the drop that no tab bar
    // accepted and, without a new view, puts the page back.
    let view = a.panel(Side::Left).tab_view().clone();
    let (_, page) = a.panel(Side::Left).tab_pages().remove(0);
    let dragged = adw::TabView::new();
    view.transfer_page(&page, &dragged, 0);
    let created: Option<adw::TabView> = view.emit_by_name("create-window", &[]);
    assert!(created.is_none(), "the move is made by state");
    dragged.transfer_page(&page, &view, 0);
    assert!(pump(PATIENCE_SECS, &|| session_windows::open_windows()
        .len()
        == before + 1));
    let c = session_windows::open_windows()
        .into_iter()
        .find(|window| *window != a)
        .unwrap();
    assert!(pump(PATIENCE_SECS, &|| tabs(&c).len() == 1 && pages(&c) == 1));
    assert_eq!(tabs(&c)[0].0, h.folder("a/left/sub"));
    assert!(pump(PATIENCE_SECS, &|| tabs(&a).len() == 1 && pages(&a) == 1));
    assert_eq!(tabs(&a)[0].0, h.folder("a/left/other"));
    let history = c.state_snapshot().panel(Side::Left).tabs[0]
        .history
        .back_entries()
        .count();
    assert_eq!(history, 1);
}

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = Vec::new();
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        found.push(current.clone());
        found.extend(descendants(&current));
    }
    found
}

/// The tab bar's own popup (the Menu key, Shift+F10 and a right click open it)
/// shows the tab's menu: libadwaita opens it only when the view has a menu
/// model before it asks for one.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_context_menu_of_a_tab_opens() {
    let h = Harness::new("tab-menu");
    let w = h.window("a");
    action(&w, "new-tab");
    settled(&w);
    // The bar has a box for pinned tabs (empty here) and one for the others.
    let tab_box = descendants(w.panel(Side::Left).upcast_ref())
        .into_iter()
        .filter(|widget| widget.type_().name() == "AdwTabBox")
        .max_by_key(|widget| widget.observe_children().n_items())
        .expect("the tab bar's tabs");
    let open_menu = || {
        descendants(w.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::PopoverMenu>().ok())
            .find(|menu| {
                menu.is_mapped() && menu.menu_model().is_some_and(|model| model.n_items() > 0)
            })
    };
    // Twice: closing the menu must not take it away.
    for _ in 0..2 {
        tab_box.activate_action("menu.popup", None).unwrap();
        assert!(pump(PATIENCE_SECS, &|| open_menu().is_some()), "no menu");
        open_menu().unwrap().popdown();
        assert!(pump(PATIENCE_SECS, &|| open_menu().is_none()));
    }
}

/// The menu of the selected tab of the left panel, opened as the Menu key does.
fn open_tab_menu(window: &LcmdWindow) -> gtk::PopoverMenu {
    let tab_box = descendants(window.panel(Side::Left).upcast_ref())
        .into_iter()
        .filter(|widget| widget.type_().name() == "AdwTabBox")
        .max_by_key(|widget| widget.observe_children().n_items())
        .expect("the tab bar's tabs");
    let find = || {
        descendants(window.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::PopoverMenu>().ok())
            .find(|menu| {
                menu.is_mapped() && menu.menu_model().is_some_and(|model| model.n_items() > 0)
            })
    };
    tab_box.activate_action("menu.popup", None).unwrap();
    assert!(
        pump(PATIENCE_SECS, &|| find().is_some()),
        "the tab menu opens"
    );
    pump(1, &|| false);
    find().unwrap()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_menu_of_a_locked_tab_shows_all_its_entries() {
    let h = Harness::new("locked-menu");
    let w = h.window("a");
    // The tab bar is hidden with one tab.
    w.dispatch(Msg::OpenTab);
    settled(&w);
    action(&w, "tab-1");
    // The menu was cut from its second opening on, whatever the lock.
    for lock in [None, None, Some("lock-tab"), Some("lock-tab-roaming"), None] {
        if let Some(lock) = lock {
            action(&w, lock);
        }
        settled(&w);
        let popover = open_tab_menu(&w);
        for scrolled in descendants(popover.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::ScrolledWindow>().ok())
        {
            let adjustment = scrolled.vadjustment();
            let (upper, page) = (adjustment.upper(), adjustment.page_size());
            assert!(upper <= page, "{:?}: {upper} in {page}", tabs(&w)[0].1);
        }
        popover.popdown();
        pump(1, &|| false);
    }
}
