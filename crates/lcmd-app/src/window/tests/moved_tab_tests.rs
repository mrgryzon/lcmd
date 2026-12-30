//! GUI tests of a tab shown before it is moved to the other panel or to
//! another window: what its lists do acts for the panel it is in.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{ConfigStore, Location, Msg, Side};
use libadwaita as adw;

use crate::application;
use crate::panel::PanelView;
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
        for folder in ["left/sub", "right", "config"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("left/a.txt"), "a").unwrap();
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

    /// A window with two tabs of `left` in the left panel, the second shown.
    fn window(&self) -> LcmdWindow {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let state = application::fresh_state(&config, &self.folder("left"), &self.folder("right"));
        let window = application::build_window(&self.app, &self.store, state);
        window.set_default_size(1000, 700);
        window.present();
        settled(&window);
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window.dispatch(Msg::OpenTab);
        settled(&window);
        window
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

fn settled(window: &LcmdWindow) {
    assert!(pump(&|| !window.is_loading()));
}

fn shown(window: &LcmdWindow, side: Side) -> PanelView {
    window.panel(side).active_content()
}

fn names(window: &LcmdWindow, side: Side) -> Vec<String> {
    window
        .panel(side)
        .entries()
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

/// The names of the files a drag from the list of `view` carries.
fn dragged(view: &gtk::ColumnView) -> Vec<String> {
    let controllers = view.observe_controllers();
    let source = (0..controllers.n_items())
        .find_map(|index| controllers.item(index).and_downcast::<gtk::DragSource>())
        .expect("the list is a drag source");
    let content = source
        .emit_by_name::<Option<gtk::gdk::ContentProvider>>("prepare", &[&0.0_f64, &0.0_f64])
        .expect("something to drag");
    content
        .value(gtk::gdk::FileList::static_type())
        .unwrap()
        .get::<gtk::gdk::FileList>()
        .unwrap()
        .files()
        .iter()
        .map(|file| file.basename().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// What the lists of the shown tab of `side` do acts for that side, with the
/// other panel active each time.
fn acts_for(window: &LcmdWindow, side: Side) {
    let other = side.other();
    let view = shown(window, side);
    let away = || window.dispatch(Msg::SwitchActiveTo(other));

    // A click on a row moves the cursor.
    away();
    view.selection().set_selected(2);
    assert!(pump(&|| window.active() == side));
    let cursor = window
        .state_snapshot()
        .panel(side)
        .active_tab()
        .cursor
        .clone();
    assert_eq!(cursor.unwrap().name, "a.txt");

    // A click on the mark.
    away();
    let key = view.selected_entry().unwrap().key();
    view.mark_click(key.clone(), gtk::gdk::ModifierType::empty());
    assert_eq!(window.active(), side);
    assert!(
        window
            .state_snapshot()
            .panel(side)
            .active_tab()
            .marks
            .contains(&key)
    );

    // A drag from the list carries this tab's files.
    assert_eq!(dragged(&view.view()), ["a.txt"]);

    // A click on the panel beside the rows.
    away();
    let controllers = view.observe_controllers();
    let mut clicked = false;
    for index in 0..controllers.n_items() {
        if let Some(click) = controllers.item(index).and_downcast::<gtk::GestureClick>() {
            click.emit_by_name::<()>("pressed", &[&1_i32, &1.0_f64, &1.0_f64]);
            clicked = true;
        }
    }
    assert!(clicked);
    assert_eq!(window.active(), side);

    // The context menu.
    away();
    view.context_click(None, view.upcast_ref(), 10.0, 10.0, false);
    assert!(pump(&|| window.active() == side));
    if let Some(menu) = window.interactions().context_popover() {
        menu.popdown();
    }

    // Opening a folder.
    away();
    view.view().emit_by_name::<()>("activate", &[&1_u32]);
    settled(window);
    assert_eq!(window.active(), side);
    assert!(
        window.location(side).to_string().ends_with("sub"),
        "{}",
        window.location(side)
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_shown_tab_dragged_to_the_other_panel_acts_for_it() {
    let h = Harness::new("moved-panel");
    let window = h.window();
    let left = window.panel(Side::Left).tab_view().clone();
    let right = window.panel(Side::Right).tab_view().clone();
    let page = window.panel(Side::Left).tab_pages()[1].1.clone();
    left.transfer_page(&page, &right, 1);
    settled(&window);
    assert!(pump(&|| names(&window, Side::Right) == ["sub", "a.txt"]));
    assert_eq!(window.location(Side::Left), h.folder("left"));
    acts_for(&window, Side::Right);
    assert_eq!(window.location(Side::Left), h.folder("left"));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_shown_tab_moved_to_another_window_acts_there() {
    let h = Harness::new("moved-window");
    let window = h.window();
    let tab_id = window.state_snapshot().panel(Side::Left).active_tab().id;
    let target = window
        .move_tab_to_new_window(Side::Left, tab_id)
        .expect("a new window");
    settled(&target);
    settled(&window);
    assert!(pump(&|| names(&target, Side::Left) == ["sub", "a.txt"]));
    acts_for(&target, Side::Left);
    assert_eq!(window.location(Side::Left), h.folder("left"));
}
