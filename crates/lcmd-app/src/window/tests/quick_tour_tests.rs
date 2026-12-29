//! GUI tests of the quick tour: its steps and keys, what it points at, how it
//! is left, and that nothing behind it is operated.
//! Ignored: each must run in its own process on an isolated X11 display.
//! With `LCMD_SHOT_DIR` set, pictures of every step are saved there.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::launch::open::{Initial, Target};
use crate::window::quick_tour::{self, STEPS, Tour};
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    app: adw::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::with(id, "", (1100, 700))
    }

    /// A window over a configuration with the TOML `settings`.
    fn with(id: &str, settings: &str, size: (i32, i32)) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(left.join("Documents")).unwrap();
        std::fs::create_dir_all(right.join("Backup")).unwrap();
        std::fs::write(left.join("notes.txt"), "notes").unwrap();
        std::fs::write(left.join("report.pdf"), "report").unwrap();
        std::fs::write(right.join("old.txt"), "old").unwrap();
        let config_dir = directory.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        if !settings.is_empty() {
            std::fs::write(config_dir.join("settings.toml"), settings).unwrap();
        }
        let store = ConfigStore::open(Some(&config_dir)).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(size.0, size.1);
        window.present();
        let harness = Self {
            window,
            directory,
            app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
        });
        harness.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(300));
        harness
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
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn action(&self, name: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, name, None);
        Self::pump(Duration::from_millis(300));
    }

    fn tour(&self) -> Rc<Tour> {
        quick_tour::current(&self.window).expect("the tour is shown")
    }

    fn shown(&self) -> bool {
        quick_tour::current(&self.window).is_some()
    }

    fn step(&self) -> String {
        self.tour().labels().0
    }

    fn text(&self) -> String {
        self.tour().labels().2
    }

    /// Clicks "Next" up to step `number` (from 1).
    fn go_to(&self, number: usize) {
        for _ in 1..number {
            self.tour().buttons()[2].emit_clicked();
            Self::pump(Duration::from_millis(200));
        }
        assert_eq!(self.step(), format!("{number} of {STEPS}"));
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window)
    }

    fn next_has_focus(&self) -> bool {
        self.focus().as_ref() == Some(self.tour().buttons()[2].upcast_ref())
    }

    fn list_has_focus(&self) -> bool {
        let view: gtk::Widget = self
            .window
            .panel(self.window.active())
            .view()
            .clone()
            .upcast();
        self.focus()
            .is_some_and(|focus| focus == view || focus.is_ancestor(&view))
    }

    fn remembered(&self) -> bool {
        ConfigStore::open_at(self.directory.join("config"))
            .unwrap()
            .config()
            .general
            .tour_shown
    }

    /// Where `widget` is in the window.
    fn bounds(&self, widget: &impl IsA<gtk::Widget>) -> gtk::graphene::Rect {
        widget
            .compute_bounds(&self.window.palette_overlay())
            .expect("bounds")
    }

    /// What the pointer meets at the middle of `widget`.
    fn under_pointer(&self, widget: &impl IsA<gtk::Widget>) -> gtk::Widget {
        let spot = self.bounds(widget);
        self.pick(
            spot.x() + spot.width() / 2.0,
            spot.y() + spot.height() / 2.0,
        )
    }

    fn pick(&self, x: f32, y: f32) -> gtk::Widget {
        self.window
            .palette_overlay()
            .pick(f64::from(x), f64::from(y), gtk::PickFlags::DEFAULT)
            .expect("something there")
    }

    /// The window's own buttons and the empty title bar are within reach of
    /// the pointer, lcmd's buttons are not.
    fn assert_title_bar_reachable(&self) {
        let header: gtk::Widget = self.window.header_bar().clone().upcast();
        let mut controls = Vec::new();
        window_buttons(&header, false, &mut controls);
        assert!(controls.len() >= 3, "window buttons: {}", controls.len());
        for button in &controls {
            let hit = self.under_pointer(button);
            assert!(
                hit == *button || hit.is_ancestor(button),
                "window button {:?} covered by {}",
                button.css_classes(),
                hit.widget_name()
            );
        }
        let menu = self.under_pointer(self.window.main_menu_button());
        assert_eq!(menu.widget_name(), "quick-tour-scrim");
        let toolbar = self.under_pointer(self.window.toolbar_slot());
        assert_eq!(toolbar.widget_name(), "quick-tour-scrim");
        // The strip along the top edge of the title bar moves the window.
        let bar = self.bounds(&header);
        let empty = self.pick(bar.x() + bar.width() / 2.0, bar.y() + 2.0);
        assert!(
            empty == header || empty.is_ancestor(&header),
            "title bar covered by {}",
            empty.widget_name()
        );
        assert!(empty.ancestor(gtk::Button::static_type()).is_none() && !empty.is::<gtk::Button>());
    }

    /// The card is wholly inside the window.
    fn assert_card_inside(&self) {
        let tour = self.tour();
        let card = self.bounds(tour.widgets().0);
        let overlay = self.window.palette_overlay();
        #[allow(clippy::cast_precision_loss)]
        let (width, height) = (overlay.width() as f32, overlay.height() as f32);
        assert!(
            card.x() >= 0.0
                && card.y() >= 0.0
                && card.x() + card.width() <= width
                && card.y() + card.height() <= height
                && card.width() > 200.0,
            "step {}: card {card:?} in {width}x{height}",
            self.step()
        );
        // The buttons are not cut off.
        for button in tour.buttons().into_iter().filter(|b| b.is_visible()) {
            let button = self.bounds(button);
            assert!(
                button.x() >= card.x() && button.x() + button.width() <= card.x() + card.width(),
                "step {}: button {button:?} outside {card:?}",
                self.step()
            );
        }
    }
}

/// The shown buttons of the title bar's window controls.
fn window_buttons(widget: &gtk::Widget, inside: bool, found: &mut Vec<gtk::Widget>) {
    let inside = inside || widget.is::<gtk::WindowControls>();
    if inside && widget.is::<gtk::Button>() && widget.is_mapped() {
        found.push(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        window_buttons(&current, inside, found);
        child = current.next_sibling();
    }
}

fn save_picture(window: &LcmdWindow, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    Harness::pump(Duration::from_millis(500));
    crate::devtools::window_texture(window)
        .expect("window texture")
        .save_to_png(Path::new(&dir).join(format!("{name}.png")))
        .expect("PNG");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_steps_point_at_what_they_speak_of() {
    let harness = Harness::new("tour-steps");
    crate::a11y::take_announcements();
    assert!(!harness.remembered());
    harness.action("tour");
    // Written as soon as it is shown.
    assert!(harness.remembered());
    let window = &harness.window;
    let targets: [gtk::Widget; STEPS] = [
        window.panel(Side::Right).clone().upcast(),
        // The function-key bar.
        quick_tour::button_bar(window).expect("the function-key bar is shown"),
        window.places_button_for(Side::Left).upcast(),
        window.main_menu_button().clone().upcast(),
        window.main_menu_button().clone().upcast(),
    ];
    let titles = [
        "Two panels",
        "Copy and move",
        "Places",
        "Menu and command palette",
        "Help",
    ];
    for (index, target) in targets.iter().enumerate() {
        let tour = harness.tour();
        let (counter, title, text) = tour.labels();
        assert_eq!(counter, format!("{} of 5", index + 1));
        assert_eq!(title, titles[index]);
        assert_eq!(tour.target().as_ref(), Some(target), "step {counter}");
        assert!(harness.next_has_focus(), "step {counter}");
        let [_, back, next] = tour.buttons();
        assert_eq!(back.is_visible(), index > 0);
        assert_eq!(
            next.label().unwrap(),
            if index + 1 < STEPS { "Next" } else { "Done" }
        );
        harness.assert_card_inside();
        // The frame is around the target.
        let ring = harness.bounds(tour.widgets().1);
        let spot = harness.bounds(target);
        assert!(
            ring.x() <= spot.x() + 0.5 && ring.x() + ring.width() >= spot.x() + spot.width() - 0.5,
            "step {counter}: frame {ring:?} around {spot:?}"
        );
        let said = crate::a11y::take_announcements();
        if index == 0 && !cfg!(windows) {
            // The focus comes into the card: a screen reader reads it then.
            assert_eq!(said, Vec::<String>::new(), "step {counter}");
        } else {
            assert!(
                said.iter()
                    .any(|line| line.contains(&title) && line.contains(&text)),
                "step {counter} announced {said:?}"
            );
        }
        next.emit_clicked();
        Harness::pump(Duration::from_millis(250));
    }
    // "Done" closed it, with the focus back in the active list.
    assert!(!harness.shown());
    assert!(harness.list_has_focus());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_goes_to_the_step_before() {
    let harness = Harness::new("tour-back");
    harness.action("tour");
    harness.go_to(3);
    harness.tour().buttons()[1].emit_clicked();
    Harness::pump(Duration::from_millis(250));
    assert_eq!(harness.step(), "2 of 5");
    assert!(harness.next_has_focus());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn escape_and_skip_leave_it_at_every_step() {
    let harness = Harness::new("tour-skip");
    let before = harness.window.state_snapshot().active;
    for number in 1..=STEPS {
        for escape in [true, false] {
            harness.action("tour");
            assert_eq!(harness.step(), "1 of 5", "it starts over");
            harness.go_to(number);
            let skip = harness.tour().buttons()[0].clone();
            assert_eq!(skip.is_visible(), number < STEPS, "step {number}");
            if escape || number == STEPS {
                harness.press(&["Escape"]);
            } else {
                harness.tour().buttons()[0].emit_clicked();
                Harness::pump(Duration::from_millis(250));
            }
            assert!(!harness.shown(), "step {number}, escape {escape}");
            assert!(harness.list_has_focus(), "step {number}, escape {escape}");
        }
    }
    assert_eq!(harness.window.state_snapshot().active, before);
    assert!(harness.window.panel(Side::Left).view().is_sensitive());
    // The keys of the window work again.
    harness.press(&["Tab"]);
    assert_eq!(harness.window.active(), before.other());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_window_behind_is_not_operated() {
    let harness = Harness::new("tour-modal");
    let location = harness.window.location(Side::Left);
    harness.action("tour");
    let active = harness.window.active();
    for key in ["F5", "F7", "F9", "Delete", "a", "BackSpace"] {
        harness.press(&[key]);
        assert!(harness.window.visible_dialog().is_none(), "{key}");
        assert!(!harness.window.main_menu_has_focus(), "{key}");
        assert_eq!(harness.window.location(Side::Left), location, "{key}");
        assert_eq!(harness.window.active(), active, "{key}");
        assert!(harness.next_has_focus(), "{key}");
    }
    // Tab goes round the buttons of the card.
    let [skip, back, next] = [0, 1, 2].map(|index| harness.tour().buttons()[index].clone());
    harness.press(&["Tab"]);
    assert_eq!(harness.focus().as_ref(), Some(skip.upcast_ref()));
    harness.press(&["Tab"]);
    assert_eq!(
        harness.focus().as_ref(),
        Some(next.upcast_ref()),
        "no Back yet"
    );
    next.emit_clicked();
    Harness::pump(Duration::from_millis(250));
    for (press, wanted) in [&skip, &back, &next, &skip].into_iter().enumerate() {
        harness.press(&["Tab"]);
        let focused = harness.focus().and_downcast::<gtk::Button>();
        assert_eq!(
            focused.and_then(|button| button.label()),
            wanted.label(),
            "press {press}"
        );
    }
    harness.press(&["Shift_L+Tab"]);
    assert_eq!(
        harness.focus().as_ref(),
        Some(next.upcast_ref()),
        "back again"
    );
    // Enter presses the button with the focus.
    harness.press(&["Return"]);
    assert_eq!(harness.step(), "3 of 5");
    // The last step has "Back" and "Done" only.
    for _ in 3..STEPS {
        harness.press(&["Return"]);
    }
    for wanted in [&back, &next, &back] {
        harness.press(&["Tab"]);
        assert_eq!(harness.focus().as_ref(), Some(wanted.upcast_ref()));
    }
    next.grab_focus();
    // A panel that takes the focus gives it back.
    harness.window.panel(Side::Right).view().grab_focus();
    Harness::pump(Duration::from_millis(250));
    assert!(harness.next_has_focus());
    // The pointer meets the layer over the window, not what is under it.
    let picked = harness.under_pointer(harness.window.panel(Side::Left));
    assert_eq!(picked.widget_name(), "quick-tour-scrim");
    harness.assert_title_bar_reachable();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn it_waits_for_a_dialog_at_the_start() {
    let harness = Harness::new("tour-dialog");
    harness.action("mkdir");
    let dialog = harness.window.visible_dialog().expect("the dialog");
    let focus = harness.focus();
    quick_tour::at_start(&harness.window, true, &Initial::default());
    Harness::pump(Duration::from_millis(800));
    assert!(!harness.shown());
    assert_eq!(harness.focus(), focus, "the dialog keeps the focus");
    assert!(!harness.remembered());
    dialog.force_close();
    harness.wait("the tour after the dialog", &|| harness.shown());
    Harness::pump(Duration::from_millis(500));
    assert!(harness.next_has_focus());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn it_comes_by_itself_only_at_a_new_users_plain_start() {
    let harness = Harness::new("tour-start");
    let window = &harness.window;
    let folder = Initial::assign(Some(Target::dir(&harness.directory)), None, Vec::new());
    quick_tour::at_start(window, false, &Initial::default());
    quick_tour::at_start(window, true, &folder);
    Harness::pump(Duration::from_millis(800));
    assert!(!harness.shown());
    quick_tour::at_start(window, true, &Initial::default());
    harness.wait("the tour", &|| harness.shown());
    // A second window does not show it.
    let second = crate::window::new_window::open(window, &Initial::default()).expect("a window");
    Harness::pump(Duration::from_millis(800));
    assert!(quick_tour::current(&second).is_none());
    assert_eq!(
        harness
            .app
            .windows()
            .iter()
            .filter_map(|window| window.downcast_ref::<LcmdWindow>())
            .filter(|window| quick_tour::current(window).is_some())
            .count(),
        1
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_command_starts_it_from_the_palette_and_over_itself() {
    let harness = Harness::new("tour-command");
    harness.action("tour");
    harness.go_to(4);
    harness.action("tour");
    assert_eq!(harness.step(), "1 of 5");
    harness.press(&["Escape"]);
    harness.press(&["Control_L+Shift_L+p"]);
    harness.press(&["t", "o", "u", "r"]);
    harness.press(&["Return"]);
    harness.wait("the tour from the palette", &|| harness.shown());
    Harness::pump(Duration::from_millis(300));
    assert!(harness.next_has_focus());
    harness.press(&["Escape"]);
    assert!(harness.list_has_focus());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_texts_name_the_configured_keys() {
    let harness = Harness::with(
        "tour-keys",
        "[keymap.bindings]\n\
         \"file.copy\" = [\"<Control>F9\"]\n\
         \"file.move\" = []\n\
         \"nav.places-active\" = []\n\
         \"app.command-palette\" = [\"<Control>F12\"]\n\
         \"help.contents\" = []\n",
        (1100, 700),
    );
    harness.action("tour");
    harness.go_to(2);
    let text = harness.text();
    assert!(text.starts_with("Ctrl+F9 copies"), "{text}");
    assert!(
        text.contains("Files menu") && !text.contains("F6"),
        "{text}"
    );
    harness.action("tour");
    harness.go_to(3);
    let text = harness.text();
    assert!(
        !text.contains("Ctrl+D") && text.contains("folder button"),
        "{text}"
    );
    harness.action("tour");
    harness.go_to(4);
    assert!(harness.text().contains("Ctrl+F12"), "{}", harness.text());
    harness.action("tour");
    harness.go_to(5);
    let text = harness.text();
    assert!(!text.contains("F1 ") && text.contains("Ctrl+?"), "{text}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn without_the_function_key_bar_it_points_at_the_panel() {
    let harness = Harness::with(
        "tour-nobar",
        "[appearance]\nshow_button_bar = false\n",
        (1100, 700),
    );
    harness.action("tour");
    harness.go_to(2);
    let tour = harness.tour();
    assert_eq!(
        tour.target(),
        Some(harness.window.panel(Side::Left).clone().upcast())
    );
    assert!(
        !harness.text().contains("bar at the bottom"),
        "{}",
        harness.text()
    );
    harness.assert_card_inside();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn with_one_panel_it_says_how_to_show_both() {
    let harness = Harness::new("tour-single");
    harness.action("show-only-left");
    harness.action("tour");
    let text = harness.text();
    assert!(
        text.contains("only one is shown") && text.contains("Shift+Alt+F1"),
        "{text}"
    );
    assert_eq!(
        harness.tour().target(),
        Some(harness.window.panel(Side::Left).clone().upcast())
    );
}

/// Every step, in a wide window and in one of a phone's size, light and dark.
fn every_step_fits(id: &str, size: (i32, i32)) {
    let harness = Harness::with(id, "", size);
    // Without a window manager the window keeps a border's width off the size.
    let size = (harness.window.width(), harness.window.height());
    for (scheme, name) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        harness.action("tour");
        for number in 1..=STEPS {
            Harness::pump(Duration::from_millis(300));
            assert_eq!(harness.step(), format!("{number} of {STEPS}"));
            assert_eq!(
                (harness.window.width(), harness.window.height()),
                size,
                "the card does not widen the window"
            );
            harness.assert_card_inside();
            harness.assert_title_bar_reachable();
            save_picture(
                &harness.window,
                &format!("tour-{}x{}-{name}-{number}", size.0, size.1),
            );
            harness.tour().buttons()[2].emit_clicked();
        }
        Harness::pump(Duration::from_millis(300));
        assert!(!harness.shown());
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn every_step_fits_a_wide_window() {
    every_step_fits("tour-wide", (1100, 700));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn every_step_fits_a_small_window() {
    every_step_fits("tour-small", (360, 500));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn it_follows_a_window_that_changes_size() {
    let harness = Harness::new("tour-resize");
    harness.action("tour");
    harness.go_to(3);
    crate::tests::test_input::resize_shown_window(&harness.window, 500, 500);
    harness.wait("the narrow window", &|| harness.window.width() <= 500);
    Harness::pump(Duration::from_millis(500));
    harness.assert_card_inside();
    let ring = harness.bounds(harness.tour().widgets().1);
    let button = harness.bounds(&harness.window.places_button_for(Side::Left));
    assert!(
        (ring.x() - button.x()).abs() <= 2.5 && (ring.y() - button.y()).abs() <= 2.5,
        "the frame moved with the button: {ring:?} {button:?}"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_to_left_it_stays_inside_and_keeps_its_keys() {
    adw::init().unwrap();
    gtk::Widget::set_default_direction(gtk::TextDirection::Rtl);
    let harness = Harness::new("tour-rtl");
    harness.action("tour");
    // "Skip" stands to the right of "Next" here.
    harness.press(&["Right"]);
    assert_eq!(
        harness.focus().as_ref(),
        Some(harness.tour().buttons()[0].upcast_ref())
    );
    harness.press(&["Left"]);
    assert!(harness.next_has_focus());
    for number in 1..=STEPS {
        assert_eq!(harness.step(), format!("{number} of {STEPS}"));
        harness.assert_card_inside();
        harness.assert_title_bar_reachable();
        save_picture(&harness.window, &format!("tour-rtl-{number}"));
        harness.press(&["Return"]);
    }
    assert!(!harness.shown());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn over_a_tool_in_the_window_escape_leaves_only_the_tour() {
    let harness = Harness::new("tour-inline");
    harness.action("preferences");
    harness.wait("Preferences in the window", &|| {
        crate::window::inline_host::any_active(&harness.window)
    });
    Harness::pump(Duration::from_millis(500));
    harness.action("tour");
    assert!(harness.next_has_focus());
    for number in 1..=STEPS {
        assert_eq!(harness.step(), format!("{number} of {STEPS}"));
        harness.assert_card_inside();
        if number < STEPS {
            harness.press(&["Return"]);
        }
    }
    harness.press(&["Escape"]);
    assert!(!harness.shown());
    assert!(crate::window::inline_host::any_active(&harness.window));
    assert!(harness.focus().is_some(), "the tool has the focus again");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn with_quick_view_it_frames_the_list_and_says_so() {
    let harness = Harness::new("tour-quickview");
    harness.action("quick-view");
    harness.action("tour");
    assert!(harness.text().contains("Quick view"), "{}", harness.text());
    assert_eq!(
        harness.tour().target(),
        Some(harness.window.panel(Side::Left).clone().upcast())
    );
    harness.press(&["Escape"]);
    assert!(!harness.shown());
    assert!(harness.list_has_focus());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_window_closed_during_the_tour_is_freed() {
    let harness = Harness::new("tour-closed");
    let second =
        crate::window::new_window::open(&harness.window, &Initial::default()).expect("a window");
    harness.wait("the second window", &|| second.is_mapped());
    quick_tour::start(&second);
    Harness::pump(Duration::from_millis(300));
    // The close button of the title bar, as the pointer finds it.
    let mut buttons = Vec::new();
    window_buttons(second.header_bar().upcast_ref(), false, &mut buttons);
    let close = buttons
        .into_iter()
        .find(|button| button.css_classes().iter().any(|class| class == "close"))
        .expect("a close button");
    let spot = close
        .compute_bounds(&second.palette_overlay())
        .expect("bounds");
    let hit = second
        .palette_overlay()
        .pick(
            f64::from(spot.x() + spot.width() / 2.0),
            f64::from(spot.y() + spot.height() / 2.0),
            gtk::PickFlags::DEFAULT,
        )
        .expect("something there");
    assert!(hit == close || hit.is_ancestor(&close));
    let weak = second.downgrade();
    drop(second);
    close
        .downcast::<gtk::Button>()
        .expect("a button")
        .emit_clicked();
    harness.wait("the window is freed", &|| weak.upgrade().is_none());
}
