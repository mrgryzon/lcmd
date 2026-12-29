//! GUI tests of the Places popup (keyboard navigation and bookmarks). Each
//! test is ignored and must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, PlatformServices, Side};

use crate::window::{LcmdWindow, WindowOptions};

/// Saves a screenshot of the whole X display as `<name>.png` in the directory
/// named by `LCMD_SHOT_DIR` (nothing happens when it is unset).
pub(crate) fn screenshot(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    Harness::pump(Duration::from_millis(400));
    let path = std::path::PathBuf::from(dir).join(format!("{name}.png"));
    let status = std::process::Command::new("import")
        .arg("-display")
        .arg(display)
        .args(["-window", "root"])
        .arg(&path)
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
    directory: std::path::PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::with_drives_read(id, true)
    }

    /// `settle`: wait until the drives have been read (Windows).
    fn with_drives_read(id: &str, settle: bool) -> Self {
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
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::create_dir_all(directory.join("work/sub")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let work = directory.join("work");
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            _app: app,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        // Without a window manager, X input focus must be given explicitly.
        harness.press(&[]);
        // The toplevel's activation arrives asynchronously (on Windows after
        // the first frames). Activating it hands the focus back to the
        // window's own focus widget, which would take it from a popup opened
        // before.
        harness.wait("window active", &|| harness.window.is_active());
        // Windows lists its drives from a list read in the background since
        // the window was made; Places opened before it is there would be
        // rebuilt under the test when it arrives (a user finds it long ready).
        #[cfg(windows)]
        if settle {
            harness.wait("drives read", &|| !crate::places::volume_cache::loading());
        }
        let _ = settle;
        harness
    }

    fn work(&self) -> std::path::PathBuf {
        self.directory.join("work")
    }

    fn bookmarks(&self) -> Vec<(String, String)> {
        self.window
            .config_snapshot()
            .places
            .bookmarks
            .into_iter()
            .map(|b| (b.location, b.label))
            .collect()
    }

    fn seed(&self, bookmarks: &[(&str, &str)]) {
        let list = bookmarks
            .iter()
            .map(|(location, label)| lcmd_core::BookmarkConfig {
                location: (*location).to_owned(),
                label: (*label).to_owned(),
            })
            .collect::<Vec<_>>();
        self.window
            .save_config_setting("places.bookmarks", &list)
            .unwrap();
    }

    /// The name of a Places row.
    fn row_name(row: &gtk::ListBoxRow) -> String {
        let mut stack = vec![row.clone().upcast::<gtk::Widget>()];
        while let Some(widget) = stack.pop() {
            if let Ok(label) = widget.clone().downcast::<gtk::Label>()
                && label.has_css_class("place-name")
            {
                return label.text().to_string();
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
        }
        String::new()
    }

    fn focused_name(&self) -> Option<String> {
        self.focused_row().map(|row| Self::row_name(&row))
    }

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

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Real key events through XTEST.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    fn type_text(&self, text: &str) {
        for character in text.chars() {
            let name = match character {
                ' ' => "space".to_owned(),
                '-' => "minus".to_owned(),
                other => other.to_string(),
            };
            self.press(&[&name]);
        }
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window)
    }

    fn click_places(&self, side: Side) {
        self.click(&self.window.places_button_for(side));
    }

    /// A real pointer click (XTEST, from the smoke script) at the middle of
    /// `button`; returns once the click has been delivered.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn click(&self, button: &impl IsA<gtk::Widget>) {
        self.click_times(button, 1);
    }

    /// `count` quick left clicks in a row at the middle of `button`.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn click_times(&self, button: &impl IsA<gtk::Widget>, count: u32) {
        let middle =
            gtk::graphene::Point::new(button.width() as f32 / 2.0, button.height() as f32 / 2.0);
        let (dx, dy) = self
            .window
            .native()
            .map_or((0.0, 0.0), |native| native.surface_transform());
        // A popup is a surface of its own: its widgets are placed by the
        // popup's position in the window, not by their parents' layout.
        let popover = button
            .ancestor(gtk::Popover::static_type())
            .and_downcast::<gtk::Popover>();
        // The popup's position is in the window surface's coordinates.
        let in_popup = popover.and_then(|popover| {
            let inside = button.compute_point(&popover, &middle)?;
            let native = popover.native()?;
            let (nx, ny) = native.surface_transform();
            let popup = native.surface()?.downcast::<gtk::gdk::Popup>().ok()?;
            Some((
                f64::from(inside.x()) + nx + f64::from(popup.position_x()),
                f64::from(inside.y()) + ny + f64::from(popup.position_y()),
            ))
        });
        let (x, y) = in_popup.unwrap_or_else(|| {
            let point = button
                .compute_point(&self.window, &middle)
                .expect("button position");
            (f64::from(point.x()) + dx, f64::from(point.y()) + dy)
        });
        let mut child = crate::tests::test_input::command("places_click")
            .arg("click")
            .arg(std::process::id().to_string())
            .arg((x as i32).to_string())
            .arg((y as i32).to_string())
            .arg(count.to_string())
            .spawn()
            .expect("python3");
        // The main loop must keep running while the click is delivered.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            Self::pump(Duration::from_millis(20));
            match child.try_wait().expect("click script") {
                Some(status) => {
                    assert!(status.success(), "click injection failed");
                    break;
                }
                None => assert!(Instant::now() < deadline, "click injection timed out"),
            }
        }
    }

    /// Returns once `widget` kept the same place in `popup` for 400 ms.
    fn wait_still(&self, widget: &impl IsA<gtk::Widget>, popup: &gtk::Popover) {
        let place = || {
            (
                widget
                    .compute_bounds(popup)
                    .map(|b| (b.x(), b.y(), b.width(), b.height())),
                popup.width(),
                popup.height(),
            )
        };
        let mut seen = place();
        let mut since = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(8);
        while since.elapsed() < Duration::from_millis(400) && Instant::now() < deadline {
            Self::pump(Duration::from_millis(50));
            let now = place();
            if now != seen {
                seen = now;
                since = Instant::now();
            }
        }
        assert!(
            since.elapsed() >= Duration::from_millis(400),
            "the row kept moving"
        );
    }

    fn describe(widget: Option<&gtk::Widget>) -> String {
        match widget {
            None => "none".to_owned(),
            Some(widget) => match widget.clone().downcast::<gtk::ListBoxRow>() {
                Ok(row) => format!("row {:?}", Self::row_name(&row)),
                Err(_) => widget.type_().name().to_owned(),
            },
        }
    }

    fn open_places(&self, side: Side) -> gtk::Popover {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.window.panel(side).view().grab_focus();
        // The panel takes its focus (and the cursor row) in steps; popping
        // Places up before they are done lets them take the focus back.
        self.wait("panel focused", &|| {
            self.window.panel(side).list_has_focus()
        });
        self.window.show_places_for(side);
        let popup = self.window.places_popover_for(side);
        self.wait("places mapped", &|| popup.is_mapped());
        Self::pump(Duration::from_millis(300));
        self.wait("places focus", &|| self.focused_row().is_some());
        popup
    }

    fn focused_row(&self) -> Option<gtk::ListBoxRow> {
        self.focus()
            .and_then(|focus| {
                focus
                    .ancestor(gtk::ListBoxRow::static_type())
                    .or(Some(focus))
            })
            .and_then(|widget| widget.downcast::<gtk::ListBoxRow>().ok())
    }

    /// The focusable rows (not headings), top to bottom.
    fn rows(popup: &gtk::Popover) -> Vec<gtk::ListBoxRow> {
        let mut rows = Vec::new();
        let mut stack = vec![popup.clone().upcast::<gtk::Widget>()];
        while let Some(widget) = stack.pop() {
            if let Ok(row) = widget.clone().downcast::<gtk::ListBoxRow>()
                && row.is_focusable()
                && row.is_activatable()
            {
                rows.push(row);
            }
            let mut child = widget.last_child();
            while let Some(current) = child {
                child = current.prev_sibling();
                stack.push(current);
            }
        }
        rows
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_keyboard_stops_at_the_last_item_without_a_phantom() {
    let harness = Harness::new("placesphantom");
    let work = harness.work();
    for name in ["a", "b", "c"] {
        std::fs::create_dir_all(work.join(name)).unwrap();
    }
    let paths = ["a", "b", "c"].map(|name| work.join(name).to_string_lossy().into_owned());
    harness.seed(&[(&paths[0], "one"), (&paths[1], "two"), (&paths[2], "three")]);
    let popup = harness.open_places(Side::Left);
    let rows = Harness::rows(&popup);
    assert!(rows.len() >= 5, "need several rows, found {}", rows.len());
    let first = rows[0].clone();
    let last = rows.last().unwrap().clone();
    let before_last = rows[rows.len() - 2].clone();
    // Opening focuses the marked row (the folder, or what contains it).
    assert!(row_marker(&harness.focused_row().unwrap()).is_some());
    harness.press(&["Home"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&first));

    // Down far past the end stays on the last row; one Up then moves to the
    // row before it (no invisible stop below the list).
    for _ in 0..rows.len() + 6 {
        harness.press(&["Down"]);
    }
    assert_eq!(
        harness.focused_row().as_ref(),
        Some(&last),
        "Down stays on the last row, focus: {:?}",
        harness.focus()
    );
    harness.press(&["Up"]);
    assert_eq!(
        harness.focused_row().as_ref(),
        Some(&before_last),
        "one Up reaches the second-to-last row"
    );

    // Every row is visited in order going up, headings are skipped, and Up
    // past the first row stays there.
    let mut seen = vec![before_last.clone()];
    for _ in 0..rows.len() + 6 {
        harness.press(&["Up"]);
        let row = harness.focused_row().expect("focus stays on a row");
        assert!(row.is_activatable(), "headings are never focused");
        if seen.last() != Some(&row) {
            seen.push(row);
        }
    }
    assert_eq!(seen.last(), Some(&first), "Up stops at the first row");
    assert_eq!(seen.len(), rows.len() - 1, "one stop per row going up");
    harness.press(&["Up"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&first));

    // Home and End jump to the ends; going down visits one stop per row.
    harness.press(&["End"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&last));
    harness.press(&["Home"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&first));
    let mut seen = vec![first.clone()];
    for _ in 0..rows.len() + 2 {
        harness.press(&["Down"]);
        let row = harness.focused_row().expect("focus stays on a row");
        if seen.last() != Some(&row) {
            seen.push(row);
        }
    }
    assert_eq!(seen, rows, "Down visits every row once, skipping headings");
    popup.popdown();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn bookmarks_add_rename_delete_and_open_from_places() {
    let harness = Harness::new("placesbookmarks");
    let sub = harness.work().join("sub");
    let sub_text = sub.to_string_lossy().into_owned();
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(&sub)));
    harness.wait("navigated", &|| {
        harness.window.location(Side::Left) == Location::local(&sub)
    });
    harness.window.panel(Side::Left).view().grab_focus();

    // Ctrl+Shift+D bookmarks the folder and opens its label editor.
    harness.press(&["Control_L+Shift_L+d"]);
    let popup = harness.window.places_popover_for(Side::Left);
    harness.wait("places open", &|| popup.is_mapped());
    assert_eq!(harness.bookmarks(), [(sub_text.clone(), String::new())]);
    assert!(
        harness.focus().is_some_and(|focus| focus.is::<gtk::Text>()),
        "label editor focused: {:?}",
        harness.focus()
    );
    harness.type_text("mine");
    harness.press(&["Return"]);
    assert_eq!(harness.bookmarks(), [(sub_text.clone(), "mine".to_owned())]);
    assert_eq!(harness.focused_name().as_deref(), Some("mine"));
    assert!(popup.is_mapped(), "editing keeps the popup open");

    // F2 renames; Escape cancels without closing the popup.
    harness.press(&["F2"]);
    harness.type_text("other");
    screenshot("bookmark-editing");
    harness.press(&["Escape"]);
    assert!(popup.is_mapped());
    assert_eq!(harness.bookmarks()[0].1, "mine");
    assert_eq!(harness.focused_name().as_deref(), Some("mine"));
    harness.press(&["F2"]);
    harness.type_text("renamed");
    harness.press(&["Return"]);
    assert_eq!(harness.bookmarks()[0].1, "renamed");
    assert_eq!(harness.focused_name().as_deref(), Some("renamed"));

    // Adding the same folder again keeps a single bookmark.
    harness.press(&["Control_L+Shift_L+d"]);
    assert_eq!(harness.bookmarks().len(), 1);
    assert_eq!(harness.focused_name().as_deref(), Some("renamed"));

    // Delete removes at once; the popup stays and offers Undo.
    harness.press(&["Delete"]);
    harness.wait("removed", &|| harness.bookmarks().is_empty());
    assert!(popup.is_mapped());
    harness.wait("toast", &|| harness.window.removal_toast().is_some());
    assert_eq!(
        harness.window.removal_title().as_deref(),
        Some("Bookmark “renamed” removed")
    );
    assert_eq!(
        harness.focused_name().as_deref(),
        Some("Add current folder…")
    );
    screenshot("bookmark-removed");
    // Ctrl+Z in the popup brings it back, focused.
    harness.press(&["Control_L+z"]);
    harness.wait("back", &|| harness.bookmarks().len() == 1);
    assert_eq!(harness.bookmarks()[0].1, "renamed");
    harness.wait("focused", &|| {
        harness.focused_name().as_deref() == Some("renamed")
    });
    assert!(harness.window.removal_toast().is_none());
    harness.press(&["Delete"]);
    harness.wait("removed again", &|| harness.bookmarks().is_empty());
    assert!(popup.is_mapped());

    // A bookmark opens its folder in the panel; a missing one is dimmed and
    // refuses with an error.
    let missing = harness
        .directory
        .join("gone")
        .to_string_lossy()
        .into_owned();
    harness.seed(&[(&missing, "gone"), (&sub_text, "sub")]);
    popup.popdown();
    harness.wait("closed", &|| !popup.is_mapped());
    harness.window.dispatch(Msg::Navigate(Location::local("/")));
    harness.wait("at root", &|| {
        harness.window.location(Side::Left) == Location::local("/")
    });
    let popup = harness.open_places(Side::Left);
    let rows = Harness::rows(&popup);
    let gone = rows
        .iter()
        .find(|row| Harness::row_name(row) == "gone")
        .unwrap()
        .clone();
    harness.wait("dimmed", &|| gone.has_css_class("bookmark-missing"));
    screenshot("places-bookmarks");
    let sub_row = rows
        .iter()
        .find(|row| Harness::row_name(row) == "sub")
        .unwrap()
        .clone();
    assert!(!sub_row.has_css_class("bookmark-missing"));
    gone.grab_focus();
    harness.press(&["Return"]);
    assert!(!popup.is_mapped());
    assert_eq!(harness.window.location(Side::Left), Location::local("/"));
    let popup = harness.open_places(Side::Left);
    let sub_row = Harness::rows(&popup)
        .into_iter()
        .find(|row| Harness::row_name(row) == "sub")
        .unwrap();
    sub_row.grab_focus();
    harness.press(&["Return"]);
    harness.wait("bookmark opened", &|| {
        harness.window.location(Side::Left) == Location::local(&sub)
    });

    // Persisted: a fresh store reads the same list.
    let reopened = ConfigStore::open(Some(&harness.directory.join("config"))).unwrap();
    assert_eq!(reopened.config().places.bookmarks.len(), 2);
}

fn is_in(widget: &gtk::Widget, ancestor: &impl IsA<gtk::Widget>) -> bool {
    widget == ancestor.upcast_ref() || widget.is_ancestor(ancestor)
}

/// The popup's focus must be on a visible ring: a focused row (or button)
/// inside `popup` whose focus ring is drawn.
fn assert_focus_ring(harness: &Harness, popup: &gtk::Popover, what: &str) -> gtk::Widget {
    let focus = harness
        .focus()
        .unwrap_or_else(|| panic!("{what}: nothing has focus"));
    assert!(
        focus == *popup.upcast_ref::<gtk::Widget>() || focus.is_ancestor(popup),
        "{what}: focus is outside the popup: {}",
        Harness::describe(Some(&focus))
    );
    assert!(
        focus.has_visible_focus(),
        "{what}: the focus ring is hidden on {}",
        Harness::describe(Some(&focus))
    );
    focus
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn bookmark_editor_survives_quick_commit_and_cancel() {
    let harness = Harness::new("placesquickedit");
    let sub = harness.work().join("sub").to_string_lossy().into_owned();
    harness.seed(&[(&sub, "one")]);
    let popup = harness.open_places(Side::Left);
    let focus_first = |popup: &gtk::Popover| {
        if !popup.is_mapped() {
            harness.open_places(Side::Left);
        }
        Harness::rows(popup)
            .into_iter()
            .find(|row| Harness::row_name(row) == "one")
            .unwrap()
            .grab_focus();
    };
    focus_first(&popup);

    // Return and Escape right after opening the editor: the editor goes away
    // without a crash and focus returns to the row.
    harness.press(&["F2", "Return"]);
    assert_eq!(harness.focused_name().as_deref(), Some("one"));
    harness.press(&["F2", "Escape"]);
    assert_eq!(harness.focused_name().as_deref(), Some("one"));
    // Both in one burst: the second key may close the popup; only a crash or
    // a changed bookmark would be wrong.
    for keys in [["Return", "Escape"], ["Escape", "Return"]] {
        focus_first(&popup);
        harness.press(&["F2"]);
        harness.press(&keys);
    }
    assert_eq!(harness.bookmarks(), [(sub, "one".to_owned())]);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_open_by_click_focuses_a_row_and_arrows_move_it() {
    let harness = Harness::new("placesclick");
    let side = Side::Left;
    let work = harness.work();
    std::fs::create_dir_all(work.join("alpha")).unwrap();
    std::fs::create_dir_all(work.join("beta")).unwrap();
    let alpha = work.join("alpha").to_string_lossy().into_owned();
    let beta = work.join("beta").to_string_lossy().into_owned();
    harness.seed(&[(&alpha, "alpha"), (&beta, "beta")]);
    harness.window.dispatch(Msg::SwitchActiveTo(side));
    harness.window.panel(side).view().grab_focus();
    let popup = harness.window.places_popover_for(side);

    harness.click_places(side);
    harness.wait("places mapped", &|| popup.is_mapped());
    Harness::pump(Duration::from_millis(400));
    let rows = Harness::rows(&popup);
    let focus = assert_focus_ring(&harness, &popup, "after a click");
    assert!(
        harness
            .focused_row()
            .is_some_and(|row| row_marker(&row).is_some()),
        "the marked row is focused after a click, got {}",
        Harness::describe(Some(&focus))
    );
    harness.press(&["Home"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&rows[0]));
    crate::places::gui_tests::places_tests::screenshot("places-click-open");

    // Arrow keys work at once, with the ring staying visible.
    harness.press(&["Down"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&rows[1]));
    assert_focus_ring(&harness, &popup, "after Down");
    harness.press(&["Down"]);
    harness.press(&["Down"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&rows[3]));
    crate::places::gui_tests::places_tests::screenshot("places-click-after-arrows");
    harness.press(&["Up"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&rows[2]));
    harness.press(&["End"]);
    assert_eq!(harness.focused_row().as_ref(), rows.last());
    harness.press(&["Home"]);
    assert_eq!(harness.focused_row().as_ref(), Some(&rows[0]));
    harness.press(&["Page_Down"]);
    let after_page = harness.focused_row().expect("row after Page Down");
    assert_ne!(after_page, rows[0], "Page Down moves focus");
    // A long list (Windows adds a row per drive) needs more than one page.
    for _ in 0..rows.len() {
        if harness.focused_row().as_ref() == Some(&rows[0]) {
            break;
        }
        harness.press(&["Page_Up"]);
    }
    assert_eq!(harness.focused_row().as_ref(), Some(&rows[0]));

    // Type-ahead: letters jump to the next row whose name starts with them.
    harness.press(&["b"]);
    assert_eq!(harness.focused_name().as_deref(), Some("beta"));
    harness.press(&["Home"]);
    harness.type_text("al");
    assert_eq!(harness.focused_name().as_deref(), Some("alpha"));
    Harness::pump(Duration::from_millis(1200));
    // Linux lists the filesystem root; Windows lists drives instead (and a
    // drive named "RM (X:)" would take the letter, so it is not pressed there).
    if cfg!(unix) {
        harness.press(&["r"]);
        assert_eq!(harness.focused_name().as_deref(), Some("Root"));
    }

    // The row the last type-ahead stopped at (Windows has drives, no "Root").
    let last_row = if cfg!(unix) { "Root" } else { "alpha" };
    // Tab never leaves the list: focus stays on the row, ring visible.
    harness.press(&["Tab"]);
    assert_focus_ring(&harness, &popup, "after Tab");
    assert_eq!(harness.focused_name().as_deref(), Some(last_row));
    harness.press(&["Shift_L+Tab"]);
    assert_eq!(harness.focused_name().as_deref(), Some(last_row));
    // Enter activates the focused row and closes the popup.
    // (Windows lists the drives first: pick the Home row by its name.)
    Harness::rows(&popup)
        .into_iter()
        .find(|row| Harness::row_name(row) == "Home")
        .expect("Home row")
        .grab_focus();
    harness.press(&["Return"]);
    harness.wait("places closed", &|| !popup.is_mapped());
    assert_eq!(
        harness.window.location(side),
        // Not `glib::home_dir()`: on Windows that follows %USERPROFILE%, which
        // the test runner redirects, and the Home row is the known folder.
        Location::local(lcmd_core::BasicPlatform.user_dirs().home.expect("home")),
        "Enter opens Home"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_reopen_and_escape_keep_focus_working() {
    let harness = Harness::new("placesreopen");
    let side = Side::Left;
    harness.window.dispatch(Msg::SwitchActiveTo(side));
    harness.window.panel(side).view().grab_focus();
    let popup = harness.window.places_popover_for(side);
    let (grid, view) = (
        harness.window.panel(side).grid(),
        harness.window.panel(side).view(),
    );

    for attempt in 0..3 {
        // Click, shortcut, click: every way of opening gives a focused row.
        if attempt == 1 {
            harness.press(&["Alt_L+F1"]);
        } else {
            harness.click_places(side);
        }
        harness.wait("places mapped", &|| popup.is_mapped());
        Harness::pump(Duration::from_millis(300));
        let what = format!("open #{attempt}");
        assert_focus_ring(&harness, &popup, &what);
        // The row with the check mark (Root, or a drive) has the focus.
        let focused = harness.focused_row().expect("a focused row");
        assert!(
            row_marker(&focused).is_some(),
            "{what}: the marked row is focused"
        );
        let before = Harness::rows(&popup)
            .iter()
            .position(|row| *row == focused)
            .unwrap();
        harness.press(&["Home"]);
        harness.press(&["Down"]);
        assert_eq!(
            harness.focused_row().as_ref(),
            Some(&Harness::rows(&popup)[1]),
            "{what}: Down moves (focus was on row {before})"
        );
        // Escape closes and hands focus back to the panel's file list.
        harness.press(&["Escape"]);
        harness.wait("places closed", &|| !popup.is_mapped());
        Harness::pump(Duration::from_millis(200));
        let focus = harness.focus().expect("focus after Escape");
        assert!(
            is_in(&focus, &grid) || is_in(&focus, &view),
            "{what}: Escape returns focus to the panel, got {}",
            Harness::describe(Some(&focus))
        );
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_async_rebuild_keeps_focus_on_the_equivalent_row() {
    let harness = Harness::new("placesrebuild");
    let side = Side::Left;
    let work = harness.work();
    std::fs::create_dir_all(work.join("alpha")).unwrap();
    let alpha = work.join("alpha").to_string_lossy().into_owned();
    harness.seed(&[(&alpha, "alpha")]);
    let popup = harness.open_places(side);
    harness.press(&["a"]);
    assert_eq!(harness.focused_name().as_deref(), Some("alpha"));

    // A rebuild of the list (what an asynchronous update or an edit elsewhere
    // does) replaces every row; focus goes to the equivalent new row.
    let before = harness.focused_row().unwrap();
    harness.window.rebuild_places_for(side);
    Harness::pump(Duration::from_millis(300));
    let after = harness.focused_row().expect("focus kept after a rebuild");
    assert_ne!(before, after, "the row was replaced");
    assert_eq!(Harness::row_name(&after), "alpha");
    assert_focus_ring(&harness, &popup, "after a rebuild");
    let next = Harness::rows(&popup)
        .iter()
        .position(|row| Harness::row_name(row) == "alpha")
        .map(|index| index + 1);
    harness.press(&["Down"]);
    assert_eq!(
        harness.focused_row().as_ref(),
        next.and_then(|index| Harness::rows(&popup).get(index).cloned())
            .as_ref()
    );

    // Reopening focuses the row of the panel's folder when it is a listed place.
    harness.press(&["Escape"]);
    harness.wait("places closed", &|| !popup.is_mapped());
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(work.join("alpha"))));
    harness.wait("navigated", &|| {
        harness.window.location(side) == Location::local(work.join("alpha"))
    });
    harness.window.panel(side).view().grab_focus();
    harness.press(&["Alt_L+F1"]);
    harness.wait("places mapped", &|| popup.is_mapped());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        harness.focused_name().as_deref(),
        Some("alpha"),
        "the bookmark of the current folder is focused"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn history_popup_opened_by_click_has_focus_and_ring() {
    let harness = Harness::new("historyclick");
    let side = Side::Left;
    let sub = harness.work().join("sub");
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(&sub)));
    harness.wait("navigated", &|| {
        harness.window.location(side) == Location::local(&sub)
    });
    harness.window.panel(side).view().grab_focus();
    let popup = harness.window.history_popover_for(side);
    let button = popup.parent().expect("history button");
    harness.click(&button);
    harness.wait("history mapped", &|| popup.is_mapped());
    Harness::pump(Duration::from_millis(400));
    let focus = assert_focus_ring(&harness, &popup, "history after a click");
    assert!(focus.is::<gtk::Button>(), "a history entry has focus");
    harness.press(&["Escape"]);
    harness.wait("history closed", &|| !popup.is_mapped());
}

/// The marker widget of a Places row (the check mark), if it has one.
fn row_marker(row: &gtk::ListBoxRow) -> Option<gtk::Widget> {
    let mut stack = vec![row.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = stack.pop() {
        if widget.widget_name() == "places-current-marker" {
            return Some(widget);
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            stack.push(current);
        }
    }
    None
}

/// `(name, exact)` of every Places row that shows a marker.
fn marked(popup: &gtk::Popover) -> Vec<(String, bool)> {
    Harness::rows(popup)
        .iter()
        .filter(|row| row_marker(row).is_some())
        .map(|row| (Harness::row_name(row), row.has_css_class("place-current")))
        .collect()
}

impl Harness {
    fn go(&self, side: Side, path: &std::path::Path) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.window.dispatch(Msg::Navigate(Location::local(path)));
        self.wait("navigated", &|| {
            self.window.location(side) == Location::local(path)
        });
    }

    fn close(&self, popup: &gtk::Popover) {
        popup.popdown();
        self.wait("places closed", &|| !popup.is_mapped());
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_focused_row_is_the_selected_row_like_the_panel_cursor() {
    let harness = Harness::new("placesselect");
    let work = harness.work();
    let work_text = work.to_string_lossy().into_owned();
    harness.seed(&[(&work_text, "Work")]);
    let popup = harness.open_places(Side::Left);
    let list = harness.focused_row().unwrap().parent().unwrap();
    let list = list.downcast::<gtk::ListBox>().unwrap();
    for key in ["Down", "Down", "End", "Up", "Home"] {
        harness.press(&[key]);
        let focused = harness.focused_row().expect("a row has focus");
        let selected = list.selected_rows();
        assert_eq!(selected.len(), 1, "exactly one highlighted row after {key}");
        assert_eq!(selected[0], focused, "the highlight follows focus ({key})");
        assert!(
            focused.state_flags().contains(gtk::StateFlags::SELECTED),
            "the focused row has the toolkit's selected look, like the panel cursor"
        );
        assert!(focused.has_visible_focus(), "the focus ring is drawn");
    }
    // Opening the menu again focuses the panel's folder ("Work"), selected.
    harness.close(&popup);
    let popup = harness.open_places(Side::Left);
    assert_eq!(harness.focused_name().as_deref(), Some("Work"));
    assert_eq!(list.selected_rows(), [harness.focused_row().unwrap()]);
    popup.popdown();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn ctrl_d_opens_places_of_the_active_panel() {
    let harness = Harness::new("placesactive");
    let work = harness.work();
    let sub = work.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let (work_text, sub_text) = (
        work.to_string_lossy().into_owned(),
        sub.to_string_lossy().into_owned(),
    );
    harness.seed(&[(&work_text, "Work"), (&sub_text, "Sub")]);
    harness.go(Side::Right, &sub);
    for (side, name) in [(Side::Left, "Work"), (Side::Right, "Sub")] {
        harness.window.dispatch(Msg::SwitchActiveTo(side));
        harness.window.panel(side).view().grab_focus();
        harness.wait("panel focused", &|| {
            harness.window.panel(side).list_has_focus()
        });
        harness.press(&["Control_L+d"]);
        let popup = harness.window.places_popover_for(side);
        harness.wait("places mapped", &|| popup.is_mapped());
        Harness::pump(Duration::from_millis(300));
        assert!(!harness.window.places_popover_for(side.other()).is_mapped());
        assert_eq!(harness.window.active(), side);
        assert!(popup.is_ancestor(harness.window.panel(side)));
        // Same indicator and focus as Alt+F1 and Alt+F2.
        assert_eq!(marked(&popup), [(name.to_owned(), true)]);
        assert_eq!(harness.focused_name().as_deref(), Some(name));
        // Ctrl+D bookmarks nothing.
        assert_eq!(harness.bookmarks().len(), 2);
        harness.close(&popup);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_mark_the_panels_location_and_its_containing_entry() {
    let harness = Harness::new("placesmark");
    let work = harness.work();
    let sub = work.join("sub");
    std::fs::create_dir_all(sub.join("deep")).unwrap();
    let (work_text, sub_text) = (
        work.to_string_lossy().into_owned(),
        sub.to_string_lossy().into_owned(),
    );
    harness.seed(&[(&work_text, "Work"), (&sub_text, "Sub")]);
    harness.go(Side::Right, &sub);

    // Alt+F1: the left panel is in "Work".
    harness.window.panel(Side::Left).view().grab_focus();
    harness.press(&["Alt_L+F1"]);
    let left = harness.window.places_popover_for(Side::Left);
    harness.wait("left places mapped", &|| left.is_mapped());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(marked(&left), [("Work".to_owned(), true)]);
    let work_row = Harness::rows(&left)
        .into_iter()
        .find(|row| Harness::row_name(row) == "Work")
        .unwrap();
    assert_eq!(
        harness.focused_row().as_ref(),
        Some(&work_row),
        "the row of the panel's folder is focused"
    );
    let marker = row_marker(&work_row).unwrap();
    assert_eq!(marker.tooltip_text().as_deref(), Some("Current location"));
    crate::places::gui_tests::places_tests::screenshot("places-marker-exact");
    // The marker stays on its row when focus moves on.
    harness.press(&["Down"]);
    assert_eq!(marked(&left), [("Work".to_owned(), true)]);
    harness.press(&["Escape"]);
    harness.wait("closed", &|| !left.is_mapped());

    // Alt+F2: the right panel is in "Sub", its own entry.
    harness.window.panel(Side::Right).view().grab_focus();
    harness.press(&["Alt_L+F2"]);
    let right = harness.window.places_popover_for(Side::Right);
    harness.wait("right places mapped", &|| right.is_mapped());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(marked(&right), [("Sub".to_owned(), true)]);
    assert_eq!(harness.focused_name().as_deref(), Some("Sub"));
    harness.close(&right);

    // Moving into a subfolder: no exact entry any more, so only the deepest
    // entry that contains the folder gets the weaker marker and the focus.
    harness.go(Side::Left, &sub.join("deep"));
    let left = harness.open_places(Side::Left);
    assert_eq!(marked(&left), [("Sub".to_owned(), false)]);
    assert_eq!(
        harness.focused_name().as_deref(),
        Some("Sub"),
        "no exact match: the deepest containing entry is focused"
    );
    crate::places::gui_tests::places_tests::screenshot("places-marker-inside");
    harness.close(&left);

    // Back to an exact match: the weak marker is gone, the exact one is back.
    harness.go(Side::Left, &work);
    let left = harness.open_places(Side::Left);
    assert_eq!(marked(&left), [("Work".to_owned(), true)]);
    harness.close(&left);

    // The filesystem root is a place, too: it is the exact entry there.
    // (On Windows, the drive of the temporary directory.)
    #[cfg(unix)]
    let (root, name) = (std::path::PathBuf::from("/"), "Root".to_owned());
    #[cfg(windows)]
    let (root, name) = {
        let root = std::env::temp_dir()
            .ancestors()
            .last()
            .unwrap_or(std::path::Path::new("C:\\"))
            .to_path_buf();
        let mut left = None;
        harness.go(Side::Left, &root);
        let popup = harness.open_places(Side::Left);
        if let Some((name, true)) = marked(&popup).first() {
            left = Some(name.clone());
        }
        harness.close(&popup);
        (
            root,
            left.expect("the drive of the temporary directory is a place"),
        )
    };
    harness.go(Side::Left, &root);
    let left = harness.open_places(Side::Left);
    assert_eq!(marked(&left), [(name, true)]);
    left.popdown();
}

/// The titles of the rows under the "Devices" heading of an open Places popup.
fn device_names(popup: &gtk::Popover) -> Vec<String> {
    Harness::rows(popup)
        .iter()
        .filter(|row| {
            Harness::row_name(row) == "LCMDUSB"
                || crate::places::navigation::row_labels(row)
                    .1
                    .starts_with("/run/media")
        })
        .map(Harness::row_name)
        .collect()
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_follow_a_drive_mounted_and_unmounted_while_open() {
    let harness = Harness::new("placesmount");
    let usb = "36 35 8:1 / /run/media/test/LCMDUSB rw,nosuid,nodev - vfat /dev/sdz1 rw\n";
    crate::places::mounts::TEST_MOUNTINFO.with(|fake| *fake.borrow_mut() = Some(Vec::new()));
    let popup = harness.open_places(Side::Left);
    assert!(
        device_names(&popup).is_empty(),
        "{:?}",
        device_names(&popup)
    );

    // The drive is mounted while the popup is open (a mount nothing announces
    // is found by the poll): it shows up without reopening.
    crate::places::mounts::TEST_MOUNTINFO
        .with(|fake| *fake.borrow_mut() = Some(usb.as_bytes().to_vec()));
    harness.wait("drive listed", &|| device_names(&popup) == ["LCMDUSB"]);
    // Focus stays on its row when the list is rebuilt for the drive.
    let trash = Harness::rows(&popup)
        .into_iter()
        .find(|row| Harness::row_name(row) == "Trash")
        .expect("Trash row");
    trash.grab_focus();
    assert_eq!(harness.focused_name().as_deref(), Some("Trash"));

    // And it goes when it is unmounted.
    crate::places::mounts::TEST_MOUNTINFO.with(|fake| *fake.borrow_mut() = Some(Vec::new()));
    harness.wait("drive gone", &|| device_names(&popup).is_empty());
    assert_eq!(
        harness.focused_name().as_deref(),
        Some("Trash"),
        "focus kept by the rebuild"
    );
    popup.popdown();
    crate::places::mounts::TEST_MOUNTINFO.with(|fake| *fake.borrow_mut() = None);
}

fn drive_row(popup: &gtk::Popover, name: &str) -> gtk::ListBoxRow {
    Harness::rows(popup)
        .into_iter()
        .find(|row| Harness::row_name(row) == name)
        .unwrap_or_else(|| panic!("row {name}"))
}

/// The buttons ("Unmount", "Eject") at the end of a Places row.
fn row_buttons(row: &gtk::ListBoxRow) -> Vec<gtk::Button> {
    let mut buttons = Vec::new();
    let mut stack = vec![row.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = stack.pop() {
        if let Ok(button) = widget.clone().downcast::<gtk::Button>() {
            buttons.push(button);
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            stack.push(current);
        }
    }
    buttons
}

fn drive_log() -> Vec<String> {
    crate::places::drives::TEST_LOG.with(|log| log.borrow().clone())
}

fn reset_drive_fakes() {
    crate::places::mounts::TEST_MOUNTINFO.with(|fake| *fake.borrow_mut() = None);
    crate::places::drives::TEST_VOLUMES.with(|fake| *fake.borrow_mut() = None);
    crate::places::drives::TEST_TARGETS.with(|fake| fake.borrow_mut().clear());
    crate::places::drives::TEST_LOG.with(|log| log.borrow_mut().clear());
    crate::places::drives::TEST_BUSY.with(|busy| *busy.borrow_mut() = None);
    lcmd_core::platform::blockers::set_fake_blockers(None);
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_list_an_unmounted_volume_and_mount_it_on_activation() {
    let harness = Harness::new("placesvolume");
    let usb = "36 35 8:1 / /run/media/test/LCMDUSB rw,nosuid,nodev - vfat /dev/sdz1 rw\n";
    crate::places::mounts::TEST_MOUNTINFO
        .with(|fake| *fake.borrow_mut() = Some(usb.as_bytes().to_vec()));
    crate::places::drives::TEST_VOLUMES
        .with(|fake| *fake.borrow_mut() = Some(vec!["Backup stick".into()]));
    let popup = harness.open_places(Side::Left);
    let row = drive_row(&popup, "Backup stick");
    assert_eq!(crate::places::navigation::row_labels(&row).1, "Not mounted");
    assert!(row_buttons(&row).is_empty(), "nothing to unmount yet");
    // It sits under the Devices heading, after the mounted drive.
    let names = Harness::rows(&popup)
        .iter()
        .map(Harness::row_name)
        .collect::<Vec<_>>();
    let usb_at = names.iter().position(|name| name == "LCMDUSB").unwrap();
    let stick_at = names
        .iter()
        .position(|name| name == "Backup stick")
        .unwrap();
    assert_eq!(stick_at, usb_at + 1, "{names:?}");
    screenshot("drives-places-light");
    popup.popdown();

    // Return on the row mounts it (the fake only records the request).
    let popup = harness.open_places(Side::Left);
    drive_row(&popup, "Backup stick").grab_focus();
    harness.press(&["Return"]);
    assert_eq!(drive_log(), ["mount Backup stick"]);
    harness.wait("popup closed", &|| !popup.is_mapped());

    // A volume that goes away while the popup is open leaves the list.
    let popup = harness.open_places(Side::Left);
    crate::places::drives::TEST_VOLUMES.with(|fake| *fake.borrow_mut() = Some(Vec::new()));
    harness.wait("volume gone", &|| {
        !Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == "Backup stick")
    });
    popup.popdown();
    reset_drive_fakes();
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_plugged_in_volume_appears_in_the_open_places_popup_and_is_not_mounted_by_default() {
    let harness = Harness::new("placesplugged");
    crate::places::drives::TEST_VOLUMES.with(|fake| *fake.borrow_mut() = Some(Vec::new()));
    assert!(!harness.window.config_snapshot().general.automount_removable);
    let popup = harness.open_places(Side::Left);
    assert!(
        !Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == "Plugged stick")
    );
    crate::places::drives::simulate_volume_added(&harness.window, "Plugged stick", true);
    harness.wait("stick listed without reopening", &|| {
        Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == "Plugged stick")
    });
    let row = drive_row(&popup, "Plugged stick");
    assert_eq!(crate::places::navigation::row_labels(&row).1, "Not mounted");
    assert!(drive_log().is_empty(), "nothing is mounted by default");
    crate::places::drives::simulate_volume_removed("Plugged stick");
    harness.wait("stick gone", &|| {
        !Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == "Plugged stick")
    });
    popup.popdown();
    reset_drive_fakes();
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_plugged_in_volume_is_mounted_once_when_the_setting_is_on() {
    let harness = Harness::new("placesautomount");
    crate::places::drives::TEST_VOLUMES.with(|fake| *fake.borrow_mut() = Some(Vec::new()));
    harness
        .window
        .save_config_setting("general.automount_removable", &true)
        .unwrap();
    assert!(harness.window.config_snapshot().general.automount_removable);

    // A volume the desktop would not mount is only listed.
    crate::places::drives::simulate_volume_added(&harness.window, "Locked disc", false);
    assert!(drive_log().is_empty(), "{:?}", drive_log());

    crate::places::drives::simulate_volume_added(&harness.window, "Auto stick", true);
    assert_eq!(drive_log(), ["mount Auto stick"]);
    // GIO announcing it again (or a second window) does not mount it twice,
    // nor again after the user unmounted it.
    crate::places::drives::simulate_volume_added(&harness.window, "Auto stick", true);
    assert_eq!(drive_log(), ["mount Auto stick"]);
    // Unplugged and plugged in again is a new insertion.
    crate::places::drives::simulate_volume_removed("Auto stick");
    crate::places::drives::simulate_volume_added(&harness.window, "Auto stick", true);
    assert_eq!(drive_log(), ["mount Auto stick", "mount Auto stick"]);

    // Off again: nothing is mounted.
    harness
        .window
        .save_config_setting("general.automount_removable", &false)
        .unwrap();
    crate::places::drives::simulate_volume_removed("Auto stick");
    crate::places::drives::simulate_volume_added(&harness.window, "Auto stick", true);
    assert_eq!(drive_log().len(), 2);
    reset_drive_fakes();
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_drive_rows_have_unmount_and_eject_with_keys_and_never_for_system_mounts() {
    let harness = Harness::new("placesbuttons");
    let mounts = "\
36 35 8:1 / /run/media/test/LCMDUSB rw,nosuid,nodev - vfat /dev/sdz1 rw
37 35 8:2 / /run/media/test/LCMDCARD rw,nosuid,nodev - vfat /dev/sdy1 rw
38 35 8:3 / /mnt/data rw - ext4 /dev/sdx1 rw
";
    crate::places::mounts::TEST_MOUNTINFO
        .with(|fake| *fake.borrow_mut() = Some(mounts.as_bytes().to_vec()));
    crate::places::drives::TEST_TARGETS.with(|fake| {
        *fake.borrow_mut() = vec![
            ("/run/media/test/LCMDUSB".into(), true, true),
            ("/run/media/test/LCMDCARD".into(), true, false),
            ("/mnt/data".into(), false, false),
        ];
    });
    let popup = harness.open_places(Side::Left);
    let labels = |name: &str| {
        row_buttons(&drive_row(&popup, name))
            .iter()
            // Icon buttons: the tooltip starts with the action.
            .filter_map(gtk::prelude::WidgetExt::tooltip_text)
            .map(|tip| tip.split(' ').next().unwrap_or_default().to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(labels("LCMDUSB"), ["Eject", "Unmount"]);
    assert_eq!(labels("LCMDCARD"), ["Unmount"]);
    assert!(labels("data").is_empty(), "{:?}", labels("data"));
    // Buttons have tooltips and are not extra focus stops.
    for button in row_buttons(&drive_row(&popup, "LCMDUSB")) {
        assert!(button.tooltip_text().is_some());
        assert!(!button.is_focusable());
    }
    screenshot("drives-places-buttons-light");
    // Up and Down visit one stop per row: from the drive to the next row.
    drive_row(&popup, "LCMDUSB").grab_focus();
    harness.press(&["Down"]);
    assert_eq!(harness.focused_name().as_deref(), Some("LCMDCARD"));
    harness.press(&["Up"]);
    assert_eq!(harness.focused_name().as_deref(), Some("LCMDUSB"));
    harness.press(&["Control_L+e"]);
    assert_eq!(drive_log(), ["eject LCMDUSB"]);
    harness.wait("popup closed", &|| !popup.is_mapped());

    let popup = harness.open_places(Side::Left);
    drive_row(&popup, "LCMDCARD").grab_focus();
    // No eject on this one: the key does nothing.
    harness.press(&["Control_L+e"]);
    assert_eq!(drive_log(), ["eject LCMDUSB"]);
    harness.press(&["Control_L+u"]);
    assert_eq!(drive_log(), ["eject LCMDUSB", "unmount LCMDCARD"]);
    reset_drive_fakes();
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn unmount_command_moves_panels_off_the_drive_first_and_only_acts_on_drives() {
    let harness = Harness::new("drivecommand");
    let drive = harness.work();
    crate::places::drives::TEST_TARGETS
        .with(|fake| *fake.borrow_mut() = vec![(drive.clone(), true, true)]);
    let sub = drive.join("sub");
    harness.go(Side::Left, &sub);
    // A background tab and the other panel on the drive, one tab elsewhere.
    harness.window.dispatch(Msg::OpenTab);
    harness.go(Side::Left, &sub);
    harness.window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    assert!(crate::places::drives::command_available(
        &harness.window,
        false
    ));
    assert!(crate::places::drives::command_available(
        &harness.window,
        true
    ));

    gio::prelude::ActionGroupExt::activate_action(&harness.window, "unmount-drive", None);
    let outside = harness.directory.clone();
    harness.wait("panels left the drive", &|| {
        let state = harness.window.state_snapshot();
        state
            .panel(Side::Left)
            .tabs
            .iter()
            .all(|tab| tab.location == Location::local(&outside))
            && state.panel(Side::Right).tabs[0].location == Location::local(&outside)
    });
    // The path bar of the active panel follows (it showed the drive before).
    harness.wait("path bar left the drive", &|| {
        *harness.window.path_entry().text() == *outside.to_string_lossy()
    });
    // The unmount itself follows once the panels have let go.
    harness.wait("unmount requested", &|| !drive_log().is_empty());
    assert_eq!(drive_log(), ["unmount work"]);
    // The panels are off the drive, so the command is not available now.
    assert!(!crate::places::drives::command_available(
        &harness.window,
        false
    ));
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "eject-drive", None);
    Harness::pump(Duration::from_millis(400));
    assert_eq!(drive_log(), ["unmount work"], "nothing to eject here");
    reset_drive_fakes();
}

/// A busy drive: the error of the unmount names the program that holds it
/// (a fake one: a real stick held by a terminal is a check on the Linux VMs).
#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_unmount_of_a_busy_drive_names_the_program_that_holds_it() {
    let harness = Harness::new("placesbusy");
    let mounts = "36 35 8:1 / /run/media/test/LCMDUSB rw,nosuid,nodev - vfat /dev/sdz1 rw\n";
    crate::places::mounts::TEST_MOUNTINFO
        .with(|fake| *fake.borrow_mut() = Some(mounts.as_bytes().to_vec()));
    crate::places::drives::TEST_TARGETS.with(|fake| {
        *fake.borrow_mut() = vec![("/run/media/test/LCMDUSB".into(), true, true)];
    });
    crate::places::drives::TEST_BUSY
        .with(|busy| *busy.borrow_mut() = Some("target is busy".to_owned()));
    lcmd_core::platform::blockers::set_fake_blockers(Some(vec![
        lcmd_core::platform::blockers::Blocker {
            pid: 4242,
            name: "bash".to_owned(),
            path: None,
        },
    ]));
    let popup = harness.open_places(Side::Left);
    drive_row(&popup, "LCMDUSB").grab_focus();
    harness.press(&["Control_L+u"]);
    assert_eq!(
        drive_log(),
        [
            "unmount LCMDUSB",
            "failed LCMDUSB: target is busy\nIt is in use by bash (process 4242)."
        ]
    );
    reset_drive_fakes();
}

/// A pointer click on a Places row does what Enter does: the popup closes and
/// the panel shows the place; a double click navigates once and its second
/// click does not reach the panel under the closed popup.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_rows_activate_by_single_and_double_click() {
    let harness = Harness::new("placesrowclick");
    let side = Side::Left;
    let work = harness.work();
    std::fs::create_dir_all(work.join("alpha/inner")).unwrap();
    std::fs::create_dir_all(work.join("beta/inner")).unwrap();
    let alpha = work.join("alpha");
    let beta = work.join("beta");
    harness.seed(&[
        (&alpha.to_string_lossy(), "alpha"),
        (&beta.to_string_lossy(), "beta"),
    ]);
    for (clicks, target, label) in [(1, &alpha, "alpha"), (2, &beta, "beta")] {
        let popup = harness.open_places(side);
        let row = Harness::rows(&popup)
            .into_iter()
            .find(|row| Harness::row_name(row) == label)
            .expect("bookmark row");
        // The window can be taller than a small screen: bring the row into
        // the visible part of the list before clicking where it is drawn.
        row.grab_focus();
        harness.wait("row in view", &|| {
            row.compute_bounds(&popup).is_some_and(|bounds| {
                bounds.y() >= 0.0
                    && bounds.y() + bounds.height()
                        <= f32::from(u16::try_from(popup.height()).unwrap_or(u16::MAX))
            })
        });
        // The list can still be re-laid out (rows added, the popup resized):
        // click only once the row has stopped moving.
        harness.wait_still(&row, &popup);
        harness.click_times(&row, clicks);
        harness.wait("popup closed", &|| !popup.is_mapped());
        harness.wait("navigated", &|| {
            harness.window.location(side) == Location::local(target)
        });
        Harness::pump(Duration::from_millis(500));
        assert_eq!(
            harness.window.location(side),
            Location::local(target),
            "{clicks} click(s) on {label} show that folder and nothing else"
        );
    }
}

/// The path bar's completion popup of `entry`.
fn completion_popup(entry: &gtk::Entry) -> gtk::Popover {
    let mut child = entry.first_child();
    while let Some(widget) = child {
        if let Ok(popover) = widget.clone().downcast::<gtk::Popover>() {
            return popover;
        }
        child = widget.next_sibling();
    }
    panic!("the path entry has no completion popup");
}

fn completion_rows(popup: &gtk::Popover) -> Vec<String> {
    let mut rows = Vec::new();
    let list = popup
        .child()
        .and_downcast::<gtk::ScrolledWindow>()
        .and_then(|scroll| scroll.child())
        .and_then(|view| view.first_child().or(Some(view)))
        .and_then(|widget| widget.downcast::<gtk::ListBox>().ok());
    let mut row = list.as_ref().and_then(|list| list.row_at_index(0));
    while let Some(current) = row {
        if let Some(label) = current.child().and_downcast::<gtk::Label>() {
            rows.push(label.text().to_string());
        }
        row = list
            .as_ref()
            .and_then(|list| list.row_at_index(current.index() + 1));
    }
    rows
}

/// Ctrl+Space opens the completion list on demand; Tab or Left fill the
/// highlighted item in (a folder gets a separator) and keep editing without
/// navigating; Left without a highlighted item moves the caret; Enter still
/// navigates.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn path_completion_opens_on_ctrl_space_and_tab_or_left_accept_the_item() {
    let harness = Harness::new("pathcomplete");
    let side = Side::Left;
    let work = harness.work();
    std::fs::create_dir_all(work.join("alpha/inner")).unwrap();
    std::fs::create_dir_all(work.join("alpine")).unwrap();
    // Completed names use the platform's separator; what is typed may not.
    let sep = std::path::MAIN_SEPARATOR;
    let before = harness.window.location(side);
    harness.window.edit_path();
    let entry = harness.window.path_entry();
    let popup = completion_popup(&entry);
    let typed = format!("{}/al", work.display());
    entry.set_text(&typed);
    entry.set_position(-1);
    harness.wait("completion shown", &|| popup.is_visible());

    // Ctrl+Space brings the list back after it was closed.
    popup.popdown();
    assert!(!popup.is_visible());
    harness.press(&["Control_L+space"]);
    harness.wait("completion reopened", &|| popup.is_visible());
    assert_eq!(entry.text(), typed, "Ctrl+Space inserts nothing");
    assert_eq!(
        completion_rows(&popup),
        [
            format!("{}{sep}alpha", work.display()),
            format!("{}{sep}alpine", work.display())
        ]
    );

    // Alt+Down does the same, for input methods that take Ctrl+Space.
    popup.popdown();
    assert!(!popup.is_visible());
    harness.press(&["Alt_L+Down"]);
    harness.wait("completion reopened by Alt+Down", &|| popup.is_visible());
    assert_eq!(entry.text(), typed, "Alt+Down inserts nothing");

    // Tab on a highlighted item fills it in.
    harness.press(&["Down"]);
    harness.press(&["Tab"]);
    let alpha = format!("{}{sep}alpha{sep}", work.display());
    assert_eq!(entry.text(), alpha);
    assert_eq!(
        entry.position(),
        i32::try_from(alpha.chars().count()).unwrap()
    );
    assert!(
        harness
            .focus()
            .is_some_and(|focus| focus == entry || focus.is_ancestor(&entry)),
        "focus stays in the entry"
    );
    harness.wait("list shows the folder's content", &|| {
        completion_rows(&popup) == [format!("{alpha}inner")]
    });
    assert_eq!(harness.window.location(side), before, "nothing navigated");

    // Left on a highlighted item does the same, one level deeper.
    harness.press(&["Down"]);
    harness.press(&["Left"]);
    let inner = format!("{alpha}inner{sep}");
    assert_eq!(entry.text(), inner);
    assert_eq!(harness.window.location(side), before, "nothing navigated");

    // Without a highlighted item Left moves the caret.
    entry.set_text(&typed);
    entry.set_position(-1);
    harness.wait("completion shown again", &|| popup.is_visible());
    let end = entry.position();
    harness.press(&["Left"]);
    assert_eq!(entry.position(), end - 1);
    assert_eq!(entry.text(), typed);

    // Enter on a highlighted item still navigates.
    entry.set_position(-1);
    harness.wait("completion shown once more", &|| popup.is_visible());
    harness.press(&["Down"]);
    harness.press(&["Return"]);
    harness.wait("navigated", &|| {
        harness.window.location(side) == Location::local(work.join("alpha"))
    });

    // Esc closes the list first and keeps editing; a second Esc cancels the
    // editing and hands the focus back to the panel.
    let here = harness.window.location(side);
    harness.window.edit_path();
    entry.set_text(&typed);
    entry.set_position(-1);
    harness.wait("completion shown before Esc", &|| popup.is_visible());
    harness.press(&["Escape"]);
    assert!(!popup.is_visible(), "the first Esc closes the list");
    assert_eq!(entry.text(), typed, "the first Esc keeps the typed text");
    assert!(
        harness
            .focus()
            .is_some_and(|focus| focus == entry || focus.is_ancestor(&entry)),
        "the first Esc keeps the focus in the entry"
    );
    harness.press(&["Escape"]);
    assert_eq!(
        harness.window.location(side),
        here,
        "the second Esc navigates nowhere"
    );
    assert!(
        harness
            .focus()
            .is_some_and(|focus| focus != entry && !focus.is_ancestor(&entry)),
        "the second Esc leaves the entry"
    );
}

/// The drives of a PC with a network drive whose server is gone, read slowly.
fn slow_drives() -> Vec<lcmd_core::Volume> {
    std::thread::sleep(Duration::from_secs(3));
    let drive = |letter: &str, name: &str, kind, available| lcmd_core::Volume {
        location: Location::local(format!("{letter}:\\")),
        name: name.to_owned(),
        filesystem: Some("NTFS".to_owned()),
        kind,
        available,
    };
    vec![
        drive("C", "SlowDisk (C:)", lcmd_core::VolumeKind::Fixed, true),
        drive("Z", "Gone (Z:)", lcmd_core::VolumeKind::Network, false),
    ]
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_open_at_once_while_the_drives_are_read_slowly() {
    crate::places::volume_cache::set_test_loader(Some(std::sync::Arc::new(slow_drives)));
    let harness = Harness::with_drives_read("placesslow", false);
    let slow_open = |harness: &Harness| {
        let started = Instant::now();
        harness.window.show_places_for(Side::Left);
        let popup = harness.window.places_popover_for(Side::Left);
        harness.wait("places mapped", &|| popup.is_mapped());
        (popup, started.elapsed())
    };
    // The first popup shows what is cheap at once; the drives follow.
    let (popup, elapsed) = slow_open(&harness);
    eprintln!("places mapped after {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(1500),
        "the popup waited for the drives: {elapsed:?}"
    );
    assert!(
        Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == crate::i18n::gettext("Trash")),
        "the rest of the list is there"
    );
    assert!(
        !Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == "SlowDisk (C:)")
    );
    // Once they are read they appear in the open popup, the dead one marked.
    harness.wait("drives listed", &|| {
        Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == "SlowDisk (C:)")
    });
    let gone = drive_row(&popup, "Gone (Z:)");
    assert!(gone.has_css_class("bookmark-missing"));
    assert!(!drive_row(&popup, "SlowDisk (C:)").has_css_class("bookmark-missing"));
    popup.popdown();
    Harness::pump(Duration::from_millis(300));
    // Later popups have them from the start, however slow the reading is.
    let (popup, elapsed) = slow_open(&harness);
    assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
    assert!(
        Harness::rows(&popup)
            .iter()
            .any(|row| Harness::row_name(row) == "SlowDisk (C:)"),
        "the drives read earlier are listed at once"
    );
    popup.popdown();
    crate::places::volume_cache::set_test_loader(None);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_popup_fits_its_content_without_scrolling_or_empty_width() {
    let harness = Harness::new("placesfit");
    let side = Side::Left;
    let popup = harness.open_places(side);
    Harness::pump(Duration::from_millis(300));
    let scroll = popup
        .child()
        .and_downcast::<libadwaita::ToastOverlay>()
        .expect("the notices of the popup")
        .child()
        .and_downcast::<gtk::ScrolledWindow>()
        .expect("the list is all the popup shows");
    // A typical list is shown whole.
    let adjustment = scroll.vadjustment();
    assert!(
        adjustment.upper() <= adjustment.page_size() + 1.0,
        "the list scrolls: {} of {}",
        adjustment.page_size(),
        adjustment.upper()
    );
    // The popup is not wider than 60% of the window and not as wide as the
    // path bar when its rows are short.
    let window_width = harness.window.width();
    assert!(popup.width() <= window_width * 3 / 5 + 24, "popup too wide");
    let rows = Harness::rows(&popup);
    for row in &rows {
        // One line per row: the name and the dim text share the height.
        assert!(row.height() < 40, "a row is {} px high", row.height());
    }
    // The Connect to server entry is a row of the list, not a separate button.
    if crate::network::places_available() {
        assert_eq!(
            rows.last().map(Harness::row_name).as_deref(),
            Some("Connect to server…")
        );
    }
    harness.close(&popup);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_list_a_place_once_when_the_desktop_bookmarks_repeat_it() {
    // The test script gives the process its own XDG_CONFIG_HOME, where the
    // user folders and the desktop's bookmarks file are read from.
    let config = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("XDG"));
    let home = config.join("dedupe-home");
    let names = ["Documents", "Music", "Pictures", "Videos", "Downloads"];
    for name in names.iter().chain(&["Extra"]) {
        std::fs::create_dir_all(home.join(name)).unwrap();
    }
    std::fs::create_dir_all(config.join("gtk-3.0")).unwrap();
    let mut dirs = String::new();
    for (key, name) in [
        ("DOCUMENTS", "Documents"),
        ("MUSIC", "Music"),
        ("PICTURES", "Pictures"),
        ("VIDEOS", "Videos"),
        ("DOWNLOAD", "Downloads"),
    ] {
        let line = format!("XDG_{key}_DIR=\"{}/{name}\"\n", home.display());
        dirs.push_str(&line);
    }
    std::fs::write(config.join("user-dirs.dirs"), dirs).unwrap();
    // The folders of the user: from user-dirs.dirs on Linux; Windows has no
    // such file and takes them from the shell's known folders.
    let user_dir = |name: &str| -> std::path::PathBuf {
        if cfg!(windows) {
            let dirs = lcmd_core::BasicPlatform.user_dirs();
            match name {
                "Documents" => dirs.documents,
                "Music" => dirs.music,
                "Pictures" => dirs.pictures,
                "Videos" => dirs.videos,
                "Downloads" => dirs.downloads,
                _ => None,
            }
            .unwrap_or_else(|| home.join(name))
        } else {
            home.join(name)
        }
    };
    // A real file URI (`file:///C:/…` on Windows, where `file://C:\…` is not
    // one); the trailing slash is added by the caller.
    let uri = |path: &std::path::Path| gio::File::for_path(path).uri().to_string();
    // A trailing slash and a custom label do not make a new place.
    let mut lines = names
        .iter()
        .map(|name| format!("{}/ My {name}", uri(&user_dir(name))))
        .collect::<Vec<_>>();
    let extra = uri(&home.join("Extra"));
    lines.push(format!("{extra} Extra place"));
    lines.push(format!("{extra}/"));
    let bookmarks = lines.join("\n") + "\n";
    std::fs::write(config.join("gtk-3.0/bookmarks"), bookmarks).unwrap();
    let harness = Harness::new("placesdedupe");
    let popup = harness.open_places(Side::Left);
    let rows = Harness::rows(&popup)
        .iter()
        .map(Harness::row_name)
        .collect::<Vec<_>>();
    let count = |name: &str| rows.iter().filter(|n| n.as_str() == name).count();
    for name in names {
        assert_eq!(count(name), 1, "{name} once in {rows:?}");
        assert_eq!(count(&format!("My {name}")), 0, "{name} relabelled");
    }
    assert_eq!(count("Extra place"), 1, "the extra folder once: {rows:?}");
    assert_eq!(count("Extra"), 0, "its repeat is skipped: {rows:?}");
    screenshot("places-dedupe");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(300));
    screenshot("places-dedupe-dark");
    drop(harness);
    let _ = std::fs::remove_dir_all(home);
}

/// The user's folders: those that exist, under the names they have, with their
/// own icons; not the home folder, and not again what is bookmarked.
#[cfg(not(windows))]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_list_the_user_folders_that_exist() {
    let config = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("XDG"));
    let home = config.join("userdirs-home");
    for name in ["Dokumente", "Musik", "Bilder"] {
        std::fs::create_dir_all(home.join(name)).unwrap();
    }
    let base = home.display();
    std::fs::write(
        config.join("user-dirs.dirs"),
        format!(
            "XDG_DOCUMENTS_DIR=\"{base}/Dokumente\"\nXDG_MUSIC_DIR=\"{base}/Musik\"\n\
             XDG_PICTURES_DIR=\"{base}/Bilder\"\nXDG_DOWNLOAD_DIR=\"{base}/Laden\"\n\
             XDG_DESKTOP_DIR=\"$HOME/\"\n"
        ),
    )
    .unwrap();
    let harness = Harness::new("placesuserdirs");
    let music = home.join("Musik");
    harness.seed(&[(&music.to_string_lossy(), "My music")]);
    let popup = harness.open_places(Side::Left);
    let shown = || {
        Harness::rows(&popup)
            .into_iter()
            .filter(gtk::prelude::WidgetExt::is_visible)
            .collect::<Vec<_>>()
    };
    let names = || shown().iter().map(Harness::row_name).collect::<Vec<_>>();
    harness.wait("the missing folder to go", &|| {
        !names().contains(&"Laden".to_owned())
    });
    let listed = names();
    assert_eq!(
        listed[..3],
        ["Home", "Dokumente", "Bilder"],
        "Home, then the folders that exist: {listed:?}"
    );
    assert_eq!(listed[3], "Root", "{listed:?}");
    for absent in ["Desktop", "Musik", "Laden"] {
        assert!(!listed.iter().any(|name| name == absent), "{listed:?}");
    }
    assert_eq!(
        listed.iter().filter(|name| *name == "My music").count(),
        1,
        "{listed:?}"
    );
    let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&popup));
    for (row, icon) in [
        (1, "folder-documents-symbolic"),
        (2, "folder-pictures-symbolic"),
    ] {
        let image = shown()[row]
            .child()
            .and_then(|content| content.first_child())
            .and_downcast::<gtk::Image>()
            .expect("the icon");
        assert_eq!(image.icon_name().as_deref(), Some(icon));
        assert!(theme.has_icon(icon), "{icon}");
    }
    screenshot("places-user-folders");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("places-user-folders-dark");

    // Typing its name and Enter opens one, like any other row.
    harness.type_text("do");
    assert_eq!(harness.focused_name().as_deref(), Some("Dokumente"));
    harness.press(&["Return"]);
    harness.wait("the folder", &|| {
        harness.window.location(Side::Left) == Location::local(home.join("Dokumente"))
    });
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);
    harness.window.set_default_size(360, 640);
    Harness::pump(Duration::from_millis(900));
    let popup = harness.open_places(Side::Left);
    screenshot("places-user-folders-360");
    harness.close(&popup);
    drop(harness);
    let _ = std::fs::remove_dir_all(home);
}

impl Harness {
    /// Types `text` into the left panel's path bar and presses Enter.
    fn enter_path(&self, text: &str) -> gtk::Entry {
        self.window.edit_path();
        let entry = self.window.path_entry();
        entry.set_text(text);
        entry.emit_activate();
        entry
    }

    /// Enter on `text` opens `folder` with the cursor on `name`.
    fn expect_file(&self, text: &str, folder: &Location, name: &str) {
        // Somewhere else first, so that nothing is selected already.
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window.dispatch(Msg::Navigate(Location::local(
            self.directory.join("config"),
        )));
        let entry = self.enter_path(text);
        self.wait(&format!("cursor on {name} for {text:?}"), &|| {
            self.window.location(Side::Left) == *folder
                && self.cursor_name().as_deref() == Some(name)
        });
        assert!(!entry.has_css_class("error"), "{text:?}");
    }

    fn cursor_name(&self) -> Option<String> {
        let state = self.window.state_snapshot();
        state
            .panel(Side::Left)
            .active_tab()
            .cursor
            .as_ref()
            .map(|cursor| cursor.name.to_string_lossy().into_owned())
    }

    fn toast_shows(&self, part: &str) -> bool {
        fn find(widget: &gtk::Widget, part: &str) -> bool {
            if widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text().contains(part))
            {
                return true;
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if find(&current, part) {
                    return true;
                }
                child = current.next_sibling();
            }
            false
        }
        find(self.window.upcast_ref(), part)
    }
}

/// Windows hides by attribute, not by the dot.
#[cfg(windows)]
fn hide_by_attribute(path: &std::path::Path) {
    let status = std::process::Command::new("attrib")
        .arg("+h")
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "attrib +h {}", path.display());
}

/// The path of a file, plain or in quotes, opens its folder with
/// the cursor on it; a path of nothing stays invalid.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn path_bar_file_paths_put_the_cursor_on_the_file() {
    let harness = Harness::new("pathfile");
    let work = harness.work();
    let dir = work.join("a b");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["c.txt", "d.txt", "it's.txt", ".hidden"] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    // Before the folder is listed: a listing kept from a visit before would show
    // the file until the folder is read again, and the cursor would go to it.
    #[cfg(windows)]
    hide_by_attribute(&dir.join(".hidden"));
    // Windows lets a test create links only with a privilege (or Developer
    // Mode), so the two link cases are Unix only.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("dangling")).unwrap();
        std::os::unix::fs::symlink(&dir, work.join("to-dir")).unwrap();
    }
    let folder = Location::local(&dir);
    let path = dir.join("c.txt").display().to_string();

    harness.expect_file(&path, &folder, "c.txt");
    harness.expect_file(&format!("\"{path}\""), &folder, "c.txt");
    harness.expect_file(&format!("  '{path}'\n"), &folder, "c.txt");
    harness.expect_file(&format!(" {path} "), &folder, "c.txt");
    harness.expect_file(
        &format!("'{}/it'\\''s.txt'", dir.display()),
        &folder,
        "it's.txt",
    );
    #[cfg(unix)]
    harness.expect_file(&format!("{}/dangling", dir.display()), &folder, "dangling");

    // The folder already on show, and a relative path.
    harness.window.dispatch(Msg::Navigate(folder.clone()));
    harness.wait("listed", &|| {
        harness.window.location(Side::Left) == folder
            && harness.window.with_active_tab(Side::Left, |tab| {
                matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
            })
    });
    harness.enter_path("d.txt");
    harness.wait("cursor moved", &|| {
        harness.cursor_name().as_deref() == Some("d.txt")
    });

    // Folders, quoted or through a link, open as folders.
    for text in [format!("\"{}\"", dir.display()), "~".to_owned()] {
        harness.enter_path(&text);
        let expected = if text == "~" {
            glib::home_dir()
        } else {
            dir.clone()
        };
        harness.wait("folder opened", &|| {
            harness.window.location(Side::Left) == Location::local(&expected)
        });
    }
    #[cfg(unix)]
    {
        harness.enter_path(&work.join("to-dir").display().to_string());
        harness.wait("link to a folder opened", &|| {
            harness.window.location(Side::Left) == Location::local(work.join("to-dir"))
        });
    }

    // Something really named with the quotes comes first.
    #[cfg(unix)]
    {
        let quoted = dir.join("\"c.txt\"");
        std::fs::write(&quoted, "x").unwrap();
        harness.window.dispatch(Msg::Navigate(folder.clone()));
        harness.wait("back", &|| harness.window.location(Side::Left) == folder);
        harness.enter_path("\"c.txt\"");
        harness.wait("cursor on the quoted name", &|| {
            harness.cursor_name().as_deref() == Some("\"c.txt\"")
        });
    }

    // A path of nothing stays invalid and goes nowhere.
    harness.window.dispatch(Msg::Navigate(folder.clone()));
    harness.wait("back in the folder", &|| {
        harness.window.location(Side::Left) == folder
    });
    for text in [
        format!("{}/missing.txt", dir.display()),
        format!("\"{}/missing.txt\"", dir.display()),
        format!("{path}/"),
        "\"".to_owned(),
    ] {
        let entry = harness.enter_path(&text);
        Harness::pump(Duration::from_millis(200));
        assert!(entry.has_css_class("error"), "{text:?}");
        assert_eq!(harness.window.location(Side::Left), folder, "{text:?}");
    }

    // A hidden file while hidden files are off: the folder opens and a notice
    // says why the cursor is not on it.
    if harness.window.show_hidden(Side::Left) {
        harness.window.dispatch(Msg::ToggleHidden);
    }
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(&work)));
    harness.enter_path(&format!("{}/.hidden", dir.display()));
    harness.wait("folder of the hidden file", &|| {
        harness.window.location(Side::Left) == folder
    });
    harness.wait("notice", &|| {
        harness.toast_shows(".hidden is not shown because")
    });
    assert_ne!(harness.cursor_name().as_deref(), Some(".hidden"));
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// The same inside the archive on show: a member file gets the cursor.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn path_bar_archive_member_paths_put_the_cursor_on_the_member() {
    let harness = Harness::new("pathmember");
    let zip = harness.work().join("a.zip");
    crate::tests::test_input::write_zip(&zip, &[("dir/one.txt", "1"), ("dir/two.txt", "2")]);
    let archive = |inner: &str| Location::Archive {
        container: Box::new(Location::local(&zip)),
        inner: lcmd_core::location::ArchivePath(inner.into()),
    };
    // The path of the archive itself shows it in its folder.
    let folder = Location::local(harness.work());
    harness.expect_file(&zip.display().to_string(), &folder, "a.zip");
    harness.window.dispatch(Msg::Navigate(archive("")));
    harness.wait("archive listed", &|| {
        let state = harness.window.state_snapshot();
        !state
            .panel(Side::Left)
            .active_tab()
            .listing
            .entries
            .is_empty()
            && harness.window.location(Side::Left) == archive("")
    });
    harness.enter_path(&format!("\"{}!dir/two.txt\"", zip.display()));
    harness.wait("cursor on the member", &|| {
        harness.window.location(Side::Left) == archive("dir")
            && harness.cursor_name().as_deref() == Some("two.txt")
    });
    harness.enter_path("one.txt");
    harness.wait("cursor on the other member", &|| {
        harness.cursor_name().as_deref() == Some("one.txt")
    });
    let entry = harness.enter_path("missing.txt");
    Harness::pump(Duration::from_millis(200));
    assert!(entry.has_css_class("error"));
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// Runs the main loop until `condition` holds.
#[cfg(not(windows))]
fn settle(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        Harness::pump(Duration::from_millis(20));
        if condition() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
    }
}

/// A mount operation that asks about programs using the drive as `GVfs` does:
/// the volume monitor's D-Bus signal with the process ids, then
/// `show-processes` (whose `GArray` of ids cannot be built in safe code: it
/// is null here and lcmd does not read it).
#[cfg(not(windows))]
fn ask_about(operation: &gio::MountOperation, pids: &[u32]) {
    let ids: Vec<i32> = pids
        .iter()
        .map(|pid| i32::try_from(*pid).unwrap())
        .collect();
    let choices = vec!["Unmount Anyway".to_owned(), "Cancel".to_owned()];
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .unwrap()
        .emit_signal(
            None,
            "/org/gtk/Private/RemoteVolumeMonitor",
            crate::places::busy::MONITOR_INTERFACE,
            crate::places::busy::MONITOR_SIGNAL,
            Some(&("monitor", "1", "Volume is busy", ids, choices.clone()).to_variant()),
        )
        .unwrap();
    // The signal is on its way through the bus.
    Harness::pump(Duration::from_millis(300));
    let array = glib::Value::from_type(glib::Type::from_name("GArray").unwrap());
    let choices = glib::StrV::from_iter(choices.iter().map(glib::GString::from));
    operation.emit_by_name::<()>("show-processes", &[&"Volume is busy", &array, &choices]);
}

/// lcmd answers `GVfs`'s "busy" question itself: one dialog that names the
/// programs, follows the list, and replies what the user chose.
#[cfg(not(windows))]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_busy_drive_asks_in_lcmds_dialog_and_names_the_programs() {
    use libadwaita::prelude::*;
    let harness = Harness::new("placesbusyask");
    let window = harness.window.clone();
    // A `cat` that has answered: `spawn` can return while the child still has
    // this process's name.
    let mut child = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"x").unwrap();
    std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut [0]).unwrap();
    let pid = child.id();
    let roots = [lcmd_core::places::MountRoot::Local(
        "/run/media/test/LCMDUSB".into(),
    )];
    let dialog = || {
        window
            .visible_dialog()
            .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
    };
    let start = || {
        let operation = gio::MountOperation::new();
        let replies = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = replies.clone();
        operation.connect_reply(move |operation, result| {
            seen.borrow_mut().push((result, operation.choice()));
        });
        let question = crate::places::busy::install(&operation, &window, "LCMDUSB", &roots);
        (operation, replies, question)
    };

    // Named from the ids; a new list updates the open dialog; Cancel.
    let (operation, replies, question) = start();
    ask_about(&operation, &[pid]);
    settle("the question", || dialog().is_some());
    let first = dialog().unwrap();
    assert_eq!(first.heading().as_deref(), Some("LCMDUSB is in use"));
    assert_eq!(
        first.body(),
        format!("It is in use by cat (process {pid}).")
    );
    assert_eq!(first.default_response().as_deref(), Some("choice-1"));
    assert!(first.has_response("choice-0"));
    assert_eq!(
        first.response_appearance("choice-0"),
        libadwaita::ResponseAppearance::Destructive
    );
    ask_about(&operation, &[pid, u32::from(u16::MAX) * 1000]);
    settle("the new list", || first.body().contains("2 programs"));
    assert_eq!(dialog().as_ref(), Some(&first), "no second dialog");
    assert!(
        replies.borrow().is_empty(),
        "nothing is answered for the user"
    );
    harness.press(&["Escape"]);
    settle("the answer", || !replies.borrow().is_empty());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(*replies.borrow(), [(gio::MountOperationResult::Handled, 1)]);
    assert!(question.cancelled());
    assert!(dialog().is_none());

    // The forced choice.
    let (operation, replies, question) = start();
    ask_about(&operation, &[pid]);
    settle("the question", || dialog().is_some());
    dialog().unwrap().respond("choice-0");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(*replies.borrow(), [(gio::MountOperationResult::Handled, 0)]);
    assert!(!question.cancelled());

    // GVfs withdraws the question, and the operation ends: both close it.
    let (operation, replies, mut question) = start();
    ask_about(&operation, &[pid]);
    settle("the question", || dialog().is_some());
    operation.emit_by_name::<()>("aborted", &[]);
    settle("withdrawn", || dialog().is_none());
    ask_about(&operation, &[pid]);
    settle("asked again", || dialog().is_some());
    question.finish();
    settle("ended", || dialog().is_none());
    assert!(replies.borrow().is_empty());
    assert!(!question.cancelled());
    let _ = child.kill();
    let _ = child.wait();
}

/// A tooltip lies over the rows below the pointer: a Places row that shows its
/// whole location has none, one with a cut-off location keeps it.
#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn places_rows_have_a_tooltip_only_for_what_they_do_not_show() {
    use crate::places::navigation::tooltip_repeats_row;

    let h = Harness::new("placestip");
    let long = format!("/tmp/{}", "a-rather-long-folder-name/".repeat(12));
    h.seed(&[(&long, "Long")]);
    let popup = h.open_places(Side::Left);
    let rows = Harness::rows(&popup);
    let row = |name: &str| {
        rows.iter()
            .find(|row| Harness::row_name(row) == name)
            .unwrap_or_else(|| panic!("no row {name}"))
    };
    for name in ["Home", "Root", "Trash"] {
        assert!(tooltip_repeats_row(row(name)), "{name}");
    }
    assert!(!tooltip_repeats_row(row("Long")));
    let first = row("Home");
    let middle = gtk::graphene::Point::new(40.0, 8.0);
    let (dx, dy) = h
        .window
        .native()
        .map_or((0.0, 0.0), |native| native.surface_transform());
    let surface = popup.surface().and_downcast::<gtk::gdk::Popup>().unwrap();
    let inside = first.compute_point(&popup, &middle).unwrap();
    let (px, py) = popup.surface_transform();
    let x = f64::from(surface.position_x()) + px + f64::from(inside.x()) + dx;
    let y = f64::from(surface.position_y()) + py + f64::from(inside.y()) + dy;
    for offset in [0.0, 4.0] {
        let status = crate::tests::test_input::command("send_click")
            .args([(x + offset).to_string(), y.to_string(), "release".into()])
            .status()
            .expect("python3");
        assert!(status.success());
        Harness::pump(Duration::from_millis(300));
    }
    Harness::pump(Duration::from_millis(1000));
    screenshot("places-tooltip");
}
