//! GUI tests of columns that hide themselves in a narrow panel.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{
    AppState, ColumnConfig, ConfigStore, CustomColumnConfig, Location, Msg, Side, SortKey,
    ViewModeConfig,
};

use crate::window::{LcmdWindow, WindowOptions};

/// The threshold of the Date column in the Full view of these tests.
const DATE: u32 = 470;
/// The threshold of Attr, Owner, Comment and the custom column.
const WIDE: u32 = 580;

/// Window widths that leave each of two panels above [`WIDE`], between
/// [`DATE`] and [`WIDE`], and below [`DATE`]. The test display is 1280 wide.
const BIG: i32 = 1260;
const MEDIUM: i32 = 1040;
const SMALL: i32 = 840;

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(20));
    }
}

/// The titles of the columns the visible tab of `side` shows, in their order.
fn titles(window: &LcmdWindow, side: Side) -> Vec<String> {
    let columns = window.panel(side).view().columns();
    (0..columns.n_items())
        .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
        .filter(gtk::ColumnViewColumn::is_visible)
        .filter_map(|column| column.title().map(Into::into))
        .collect()
}

fn column(window: &LcmdWindow, side: Side, title: &str) -> gtk::ColumnViewColumn {
    let columns = window.panel(side).view().columns();
    (0..columns.n_items())
        .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
        .find(|column| column.title().as_deref() == Some(title))
        .unwrap_or_else(|| panic!("column {title}"))
}

/// What the Full view of these tests shows in a panel `width` wide.
fn expected(width: u32) -> Vec<&'static str> {
    let mut titles = vec!["Name", "Size"];
    if width >= DATE {
        titles.push("Date");
    }
    if width >= WIDE {
        titles.extend(["Attr", "Comment", "Owner", "KiB"]);
    }
    titles
}

fn right(window: &LcmdWindow, side: Side) -> bool {
    titles(window, side) == expected(window.panel(side).panel_width())
}

fn labels(root: &gtk::Widget, out: &mut Vec<String>) {
    if let Some(label) = root.downcast_ref::<gtk::Label>()
        && label.is_mapped()
    {
        out.push(label.text().into());
    }
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        labels(&next, out);
    }
}

fn shows_text(window: &LcmdWindow, side: Side, text: &str) -> bool {
    let mut found = Vec::new();
    labels(window.panel(side).view().upcast_ref(), &mut found);
    found.iter().any(|label| label == text)
}

struct Harness {
    app: libadwaita::Application,
    directory: PathBuf,
    store: Rc<RefCell<Option<ConfigStore>>>,
}

impl Harness {
    fn new(name: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{name}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let files = directory.join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::write(files.join("a.txt"), vec![b'x'; 300]).unwrap();
        std::fs::write(files.join("b.txt"), vec![b'x'; 100]).unwrap();
        std::fs::write(files.join("c.txt"), vec![b'x'; 200]).unwrap();
        std::fs::write(files.join("descript.ion"), "a.txt remember me\n").unwrap();

        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let column = |id: &str, hide_below| ColumnConfig {
            id: id.to_owned(),
            hide_below,
            ..ColumnConfig::default()
        };
        // Narrow widths set by hand, so that all the columns have room next
        // to the Name column from WIDE on: these tests are about thresholds.
        let narrow = |id: &str, hide_below| ColumnConfig {
            width: 40,
            ..column(id, hide_below)
        };
        let columns = vec![
            // Name is never hidden, whatever its threshold says.
            column("name", 5000),
            column("size", 0),
            column("modified", DATE),
            narrow("attrs", WIDE),
            column("comment", WIDE),
            narrow("owner", WIDE),
            narrow("custom:kib", WIDE),
            ColumnConfig {
                visible: false,
                ..column("git", 0)
            },
        ];
        let full = ViewModeConfig {
            columns,
            ..ViewModeConfig::default()
        };
        let custom = ViewModeConfig {
            id: "custom-1".to_owned(),
            name: "Other".to_owned(),
            columns: vec![
                column("name", 0),
                column("size", WIDE),
                column("modified", 0),
            ],
            ..ViewModeConfig::default()
        };
        store
            .set(
                "custom_columns",
                &[CustomColumnConfig {
                    id: "kib".to_owned(),
                    title: "KiB".to_owned(),
                    template: "custom cell".to_owned(),
                    ..CustomColumnConfig::default()
                }],
            )
            .unwrap();
        store.set("view_modes", vec![full, custom]).unwrap();
        Self {
            app,
            directory,
            store: Rc::new(RefCell::new(Some(store))),
        }
    }

    fn files(&self) -> Location {
        Location::local(self.directory.join("files"))
    }

    fn state(&self) -> AppState {
        AppState::new(self.files(), self.files())
    }

    /// A window `width` wide, not shown yet.
    fn build(&self, state: AppState, width: i32) -> LcmdWindow {
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let window = LcmdWindow::new(
            &self.app,
            state,
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config: config.clone(),
                config_store: self.store.clone(),
            },
        );
        window.set_view_modes(config.view_modes);
        window.set_default_size(width, 700);
        window
    }

    fn window(&self, width: i32) -> LcmdWindow {
        let window = self.build(self.state(), width);
        show(&window);
        window
    }
}

fn show(window: &LcmdWindow) {
    window.present();
    wait("both listings", &|| {
        window.is_mapped()
            && [Side::Left, Side::Right]
                .iter()
                .all(|side| window.panel(*side).entries().len() == 4)
    });
    pump(Duration::from_millis(300));
}

/// Resizes the shown window as a window manager would.
fn set_width(window: &LcmdWindow, width: i32) {
    crate::tests::test_input::resize_shown_window(window, width, 700);
}

/// Resizes the window and waits for both panels to follow.
fn resize(window: &LcmdWindow, width: i32, panels: impl Fn(u32) -> bool) {
    set_width(window, width);
    wait(&format!("panels of a window {width} px wide"), &|| {
        [Side::Left, Side::Right]
            .iter()
            .all(|side| panels(window.panel(*side).panel_width()) && right(window, *side))
    });
}

/// Every frame drawn, as (panel width, column titles) of the left panel.
type Frames = Rc<RefCell<Vec<(u32, Vec<String>)>>>;

fn record_frames(window: &LcmdWindow) -> Frames {
    WidgetExt::realize(window);
    let frames = Frames::default();
    let recorded = frames.clone();
    let weak = window.downgrade();
    window
        .frame_clock()
        .expect("a frame clock")
        .connect_after_paint(move |_| {
            let Some(window) = weak.upgrade() else { return };
            let width = u32::try_from(window.panel(Side::Left).width()).unwrap_or(0);
            if window.is_mapped() && width > 0 {
                recorded
                    .borrow_mut()
                    .push((width, titles(&window, Side::Left)));
            }
        });
    frames
}

#[track_caller]
fn assert_every_frame_is_right(frames: &Frames) {
    let frames = frames.borrow();
    assert!(!frames.is_empty(), "no frame was drawn");
    for (width, shown) in frames.iter() {
        assert_eq!(*shown, expected(*width), "a frame at {width} px");
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn columns_follow_the_window_width_from_the_first_frame_on() {
    let harness = Harness::new("fitresize");
    let window = harness.build(harness.state(), SMALL);
    let frames = record_frames(&window);
    show(&window);
    assert!(window.panel(Side::Left).panel_width() < DATE);
    assert_eq!(titles(&window, Side::Left), expected(0));
    assert_every_frame_is_right(&frames);

    resize(&window, BIG, |width| width >= WIDE);
    assert!(shows_text(&window, Side::Left, "custom cell"));
    // A width set by hand stays while the column is away and comes back.
    column(&window, Side::Left, "Owner").set_fixed_width(70);
    let name_before = column(&window, Side::Left, "Name").fixed_width();
    resize(&window, MEDIUM, |width| (DATE..WIDE).contains(&width));
    assert!(!shows_text(&window, Side::Left, "custom cell"));
    // Name takes the room of the hidden columns.
    assert!(column(&window, Side::Left, "Name").expands());
    assert_eq!(
        column(&window, Side::Left, "Name").fixed_width(),
        name_before
    );
    let saved = window.view_modes();
    let owner = saved[0].columns.iter().find(|c| c.id == "owner").unwrap();
    assert_eq!(
        (owner.width, owner.hide_below, owner.visible),
        (70, WIDE, true)
    );
    resize(&window, BIG, |width| width >= WIDE);
    assert_eq!(column(&window, Side::Left, "Owner").fixed_width(), 70);
    // The Comment column takes the free width while it is there.
    assert!(!column(&window, Side::Left, "Name").expands());
    resize(&window, SMALL, |width| width < DATE);
    assert_every_frame_is_right(&frames);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn each_panel_follows_its_own_width_at_the_divider_and_alone() {
    let harness = Harness::new("fitdivider");
    let window = harness.window(MEDIUM);
    let frames = record_frames(&window);
    let (left, right_panel) = (window.panel(Side::Left), window.panel(Side::Right));
    let paned = left
        .parent()
        .and_downcast::<gtk::Paned>()
        .expect("the panels are in a paned");
    paned.set_position(780);
    wait("a wide left and a narrow right panel", &|| {
        left.panel_width() >= WIDE
            && right_panel.panel_width() < DATE
            && right(&window, Side::Left)
            && right(&window, Side::Right)
    });
    paned.set_position(420);
    wait("the other way round", &|| {
        left.panel_width() < DATE
            && right_panel.panel_width() >= WIDE
            && right(&window, Side::Left)
            && right(&window, Side::Right)
    });
    // One panel only: it has the whole window.
    gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
    wait("the only panel", &|| {
        left.panel_width() >= WIDE && right(&window, Side::Left)
    });
    gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
    wait("both panels again", &|| {
        right_panel.is_mapped()
            && left.width() < i32::try_from(WIDE).unwrap()
            && u32::try_from(left.width()) == Ok(left.panel_width())
            && right(&window, Side::Left)
            && right(&window, Side::Right)
    });
    assert_every_frame_is_right(&frames);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_restored_session_sorted_by_a_hidden_column_keeps_its_order() {
    let harness = Harness::new("fitsorted");
    let mut state = harness.state();
    state.panels[0].tabs[0].view_mode = "custom-1".to_owned();
    state.panels[0].tabs[0].sort.key = SortKey::Size;
    let window = harness.build(state, MEDIUM);
    let frames = record_frames(&window);
    show(&window);
    let names = || {
        window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let by_size = ["descript.ion", "b.txt", "c.txt", "a.txt"];
    let indicator = || {
        window
            .panel(Side::Left)
            .view()
            .sorter()
            .and_downcast::<gtk::ColumnViewSorter>()
            .unwrap()
            .primary_sort_column()
            .and_then(|column| column.title())
    };
    // The restored session shows the right columns at once.
    for (_, shown) in frames.borrow().iter() {
        assert_eq!(*shown, ["Name", "Date"]);
    }
    assert_eq!(names(), by_size);
    assert_eq!(indicator(), None);
    set_width(&window, BIG);
    wait("the Size column", &|| {
        titles(&window, Side::Left) == ["Name", "Size", "Date"]
    });
    assert_eq!(names(), by_size);
    assert_eq!(indicator().as_deref(), Some("Size"));
    set_width(&window, MEDIUM);
    wait("no Size column", &|| {
        titles(&window, Side::Left) == ["Name", "Date"]
    });
    assert_eq!(names(), by_size);
    assert_eq!(indicator(), None);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn views_and_tabs_show_the_columns_of_their_own_thresholds() {
    let harness = Harness::new("fitviews");
    let window = harness.window(MEDIUM);
    let full = expected(window.panel(Side::Left).panel_width());
    assert_eq!(titles(&window, Side::Left), full);
    window.dispatch(Msg::SetViewMode("custom-1".into()));
    wait("the other view", &|| {
        titles(&window, Side::Left) == ["Name", "Date"]
    });
    // A new tab of the narrow panel, then back to the first one.
    gio::prelude::ActionGroupExt::activate_action(&window, "new-tab", None);
    wait("the new tab", &|| {
        window.panel(Side::Left).tab_view().n_pages() == 2
            && titles(&window, Side::Left) == ["Name", "Date"]
    });
    window.dispatch(Msg::SetViewMode("full".into()));
    wait("Full in the new tab", &|| {
        titles(&window, Side::Left) == full
    });
    // The width changes while the first tab is in the background.
    resize_left(&window, BIG, |width| width >= WIDE);
    assert_eq!(titles(&window, Side::Left), expected(WIDE));
    window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    wait("the first tab, wide", &|| {
        titles(&window, Side::Left) == ["Name", "Size", "Date"]
    });
}

fn resize_left(window: &LcmdWindow, width: i32, panel: impl Fn(u32) -> bool) {
    set_width(window, width);
    wait("the left panel", &|| {
        panel(window.panel(Side::Left).panel_width())
            && titles(window, Side::Left) == expected(window.panel(Side::Left).panel_width())
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn hidden_costly_columns_read_nothing_until_they_come_back() {
    let harness = Harness::new("fitwork");
    let window = harness.window(MEDIUM);
    let comments =
        |side: Side| window.with_state(|state| state.panel(side).active_tab().comments.is_some());
    let comment_of_a = || shows_text(&window, Side::Left, "remember me");
    // The cursor is on the first row, "a.txt" is not read for its column.
    assert!(!comment_of_a());
    assert!(!shows_text(&window, Side::Left, "custom cell"));
    #[cfg(unix)]
    assert_eq!(crate::tools::owner_names::asked(), Vec::<u32>::new());
    let read_while_hidden = comments(Side::Left);
    resize(&window, BIG, |width| width >= WIDE);
    wait("the comment", &comment_of_a);
    assert!(
        comments(Side::Left),
        "read while hidden: {read_while_hidden}"
    );
    assert!(shows_text(&window, Side::Left, "custom cell"));
    #[cfg(unix)]
    wait("the account lookup", &|| {
        !crate::tools::owner_names::asked().is_empty()
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_threshold_set_in_preferences_applies_at_once() {
    let harness = Harness::new("fitsettings");
    let window = harness.window(MEDIUM);
    let (close, root) = crate::settings::test_open_panels(&window);
    pump(Duration::from_millis(600));
    let caption = find(&root, "panel-widths")
        .and_downcast::<gtk::Label>()
        .expect("caption")
        .text();
    for side in [Side::Left, Side::Right] {
        let width = window.panel(side).panel_width();
        assert!(caption.contains(&format!("{width} px")), "{caption}");
    }
    let field = |id: &str| {
        find(&root, id)
            .and_then(|row| find(&row, "hide-below"))
            .and_downcast::<gtk::SpinButton>()
    };
    assert!(field("name").is_none(), "Name is never hidden");
    let size = field("size").expect("the field of the Size column");
    assert_eq!(size.value_as_int(), 0);
    let date = field("modified").expect("the field of the Date column");
    assert_eq!(date.value_as_int(), i32::try_from(DATE).unwrap());
    size.set_value(f64::from(WIDE));
    wait("no Size column", &|| {
        [Side::Left, Side::Right]
            .iter()
            .all(|side| !titles(&window, *side).contains(&"Size".to_owned()))
    });
    date.set_value(0.0);
    size.set_value(0.0);
    wait("both columns", &|| {
        titles(&window, Side::Left) == expected(DATE)
    });
    let modes = harness
        .store
        .borrow()
        .as_ref()
        .unwrap()
        .config()
        .view_modes
        .clone();
    assert!(
        modes[0]
            .columns
            .iter()
            .any(|c| c.id == "modified" && c.hide_below == 0)
    );
    close();
}

fn find(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if root.widget_name() == name {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(next) = child {
        if let Some(found) = find(&next, name) {
            return Some(found);
        }
        child = next.next_sibling();
    }
    None
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_extension_column_hidden_by_width_leaves_the_extension_in_the_name() {
    let harness = Harness::new("fitext");
    let mut modes = harness
        .store
        .borrow()
        .as_ref()
        .unwrap()
        .config()
        .view_modes
        .clone();
    modes[0].columns.push(ColumnConfig {
        id: "ext".to_owned(),
        hide_below: WIDE,
        ..ColumnConfig::default()
    });
    {
        let mut store = harness.store.borrow_mut();
        let store = store.as_mut().unwrap();
        store.set("view_modes", &modes).unwrap();
        store
            .set(
                "general.extension_display",
                lcmd_core::ExtensionDisplay::Separate,
            )
            .unwrap();
    }
    crate::panel::set_extension_display(lcmd_core::ExtensionDisplay::Separate);
    let window = harness.window(BIG);
    wait("the Ext column", &|| {
        shows_text(&window, Side::Left, "a") && !shows_text(&window, Side::Left, "a.txt")
    });
    set_width(&window, MEDIUM);
    wait("the whole name", &|| {
        shows_text(&window, Side::Left, "a.txt")
    });
}

/// Frame-clock updates during one idle second (see `window/tests/idle_tests.rs`).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn following_the_width_keeps_an_idle_window_idle() {
    let harness = Harness::new("fitidle");
    let window = harness.window(BIG);
    resize(&window, SMALL, |width| width < DATE);
    pump(Duration::from_millis(1500));
    let clock = window.frame_clock().expect("a frame clock");
    let frames = Rc::new(std::cell::Cell::new(0_u32));
    let counter = Rc::clone(&frames);
    let handler = clock.connect_update(move |_| counter.set(counter.get() + 1));
    pump(Duration::from_millis(1000));
    clock.disconnect(handler);
    assert!(
        frames.get() <= 5,
        "{} frames in an idle second",
        frames.get()
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn columns_give_way_to_the_name_column_in_a_narrow_panel() {
    let harness = Harness::new("fitname");
    let window = harness.window(BIG);
    let view = ViewModeConfig::default();
    window.set_view_modes(vec![view.clone()]);
    let all = ["Name", "Size", "Date", "Attr"];
    wait("all columns", &|| titles(&window, Side::Left) == all);
    let name_minimum = || {
        let layout = window
            .panel(Side::Left)
            .view()
            .create_pango_layout(Some("abcdefghijklmn"));
        layout.pixel_size().0
    };
    let name_width = || {
        let label = window.panel(Side::Left).view().observe_children();
        let header = label
            .item(0)
            .and_downcast::<gtk::Widget>()
            .expect("the header");
        header.first_child().expect("the Name title").width()
    };
    let shows = |expected: &'static [&'static str]| {
        move |window: &LcmdWindow| titles(window, Side::Left) == expected
    };
    // Narrower and narrower: the columns leave one after another, the last
    // ones first in the fixed order, and Name keeps its room.
    let mut seen = vec![titles(&window, Side::Left)];
    let paned = window
        .panel(Side::Left)
        .parent()
        .and_downcast::<gtk::Paned>()
        .expect("the panels are in a paned");
    let start = paned.position();
    let mut position = start;
    while position > 180 {
        position -= 10;
        paned.set_position(position);
        pump(Duration::from_millis(30));
        let now = titles(&window, Side::Left);
        if seen.last() != Some(&now) {
            seen.push(now);
        }
        if window.panel(Side::Left).width() > name_minimum() + 60 {
            assert!(
                name_width() >= name_minimum(),
                "Name {} at {position}: {:?}",
                name_width(),
                seen.last()
            );
        }
    }
    let expected: [&[&str]; 4] = [
        &all,
        &["Name", "Size", "Date"],
        &["Name", "Size"],
        &["Name"],
    ];
    assert!(
        seen.iter().all(|shown| expected.iter().any(|e| shown == e)) && seen.len() >= 3,
        "{seen:?}"
    );
    // And back, with nothing of it in the config.
    paned.set_position(start);
    wait("all columns again", &|| {
        shows(&["Name", "Size", "Date", "Attr"])(&window)
    });
    let saved = window.view_modes();
    assert_eq!(saved, vec![view]);
    // A width set by hand is kept while the column is away and is saved as it was.
    column(&window, Side::Left, "Date").set_fixed_width(260);
    paned.set_position(230);
    wait("no Date column", &|| {
        !titles(&window, Side::Left).contains(&"Date".to_owned())
    });
    paned.set_position(start);
    wait("the Date column", &|| {
        titles(&window, Side::Left).contains(&"Date".to_owned())
    });
    assert_eq!(column(&window, Side::Left, "Date").fixed_width(), 260);
    let saved = window.view_modes();
    let widths: Vec<(&str, u32)> = saved[0]
        .columns
        .iter()
        .filter(|column| column.width != 0)
        .map(|column| (column.id.as_str(), column.width))
        .collect();
    assert_eq!(widths, [("modified", 260)]);
}
