//! GUI tests of the notification routing: toasts by default, system
//! notifications on request, toasts again where the desktop has none. The
//! D-Bus side is not exercised (a headless container has no notification
//! server): the window records what it would send.
//! Ignored: each must run in its own process on an isolated X11 display.

#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;

use crate::window::notice::Notice;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: adw::Application,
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
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(left.join("a.txt"), "a").unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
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
        window.set_default_size(900, 600);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| {
            !harness.window.panel(Side::Left).entries().is_empty()
        });
        harness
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

    fn toasts(&self) -> Vec<String> {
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
        collect(self.window.upcast_ref(), false, &mut found);
        found
    }

    fn set_mode(&self, mode: &str) {
        self.window
            .save_config_setting("general.notifications", &mode)
            .unwrap();
        self.window.apply_settings_update("general.notifications");
    }

    fn sent(&self) -> Vec<crate::window::notice::SentNotification> {
        self.window.imp_sent_notifications()
    }
}

fn job_notice(text: &str, shown: &Rc<Cell<u32>>) -> Notice {
    let shown = shown.clone();
    Notice::new(text)
        .anywhere()
        .action("Show", move |_| shown.set(shown.get() + 1))
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn in_app_is_the_default_and_shows_toasts_with_their_button() {
    let h = Harness::new("noticedefault");
    assert_eq!(
        h.window.config_snapshot().general.notifications,
        lcmd_core::NotificationMode::InApp
    );
    h.window.set_system_notifications_for_test(Some(true));
    let shown = Rc::new(Cell::new(0));
    h.window.notify(job_notice("Copy · 1 item", &shown));
    h.wait("toast", &|| {
        h.toasts().iter().any(|text| text == "Copy · 1 item")
    });
    assert!(
        h.toasts().iter().any(|text| text == "Show"),
        "{:?}",
        h.toasts()
    );
    assert!(h.sent().is_empty(), "nothing goes to the system");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn system_mode_sends_results_and_keeps_window_hints_in_the_window() {
    let h = Harness::new("noticesystem");
    h.window.set_system_notifications_for_test(Some(true));
    h.set_mode("system");
    assert_eq!(
        h.window.config_snapshot().general.notifications,
        lcmd_core::NotificationMode::System,
        "the switch applies live"
    );

    let shown = Rc::new(Cell::new(0));
    h.window.notify(job_notice("Copy · 1 item", &shown));
    h.window.notify(
        Notice::new("Move failed: no space")
            .anywhere()
            .high()
            .replacing("job"),
    );
    Harness::pump(Duration::from_millis(300));
    let sent = h.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0].body, "Copy · 1 item");
    assert_eq!(sent[0].button.as_deref(), Some("Show"));
    assert!(!sent[0].high);
    assert_eq!(sent[1].id.as_deref(), Some("job"));
    assert!(sent[1].high, "errors have high priority");
    assert!(h.toasts().is_empty(), "no toast: {:?}", h.toasts());

    // The button of the notification does what the toast's does.
    h.window.run_notice_action(1);
    assert_eq!(shown.get(), 1);
    h.window.run_notice_action(1);
    assert_eq!(shown.get(), 1, "a button works once");

    // Feedback about what the user just did stays in the window.
    h.window.notify(Notice::new("Nothing to paste").high());
    h.wait("toast", &|| {
        h.toasts().iter().any(|text| text == "Nothing to paste")
    });
    assert_eq!(h.sent().len(), 2);

    // And back, live.
    h.set_mode("in-app");
    h.window
        .notify(Notice::new("Back in the window").anywhere());
    h.wait("toast", &|| {
        h.toasts().iter().any(|text| text == "Back in the window")
    });
    assert_eq!(h.sent().len(), 2);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn without_a_notification_service_system_mode_falls_back_to_toasts() {
    let h = Harness::new("noticefallback");
    h.window.set_system_notifications_for_test(Some(false));
    h.set_mode("system");
    h.window.notify(Notice::new("Delete · 2 items").anywhere());
    h.wait("toast", &|| {
        h.toasts().iter().any(|text| text == "Delete · 2 items")
    });
    assert!(h.sent().is_empty(), "never sent");
}

/// The toast's Show button on a folder that takes longer than the retry window to
/// list: the cursor still ends on the file, not on "..".
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn show_result_puts_the_cursor_on_the_file_of_a_slow_listing() {
    let h = Harness::new("noticeshowslow");
    let slow = h.root.join("right").join("slow");
    std::fs::create_dir_all(&slow).unwrap();
    for name in ["a.txt", "b.txt", "result.txt", "z.txt"] {
        std::fs::write(slow.join(name), name).unwrap();
    }
    h.window.registry().register(
        Location::local(&slow),
        std::sync::Arc::new(crate::tests::slow_vfs::SlowVfs(
            lcmd_core::LocalVfs,
            Duration::from_secs(7),
        )),
    );
    h.window.show_result(
        &Location::local(&slow),
        Some(Location::local(slow.join("result.txt"))),
    );
    // The right panel became the active one at once.
    assert_eq!(h.window.active(), Side::Right);
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    let on_result = || {
        h.window
            .panel(Side::Right)
            .selected_entry()
            .is_some_and(|entry| entry.name == "result.txt")
    };
    while !on_result() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(on_result(), "the cursor is on result.txt after the load");
    assert_eq!(h.window.active(), Side::Right);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_toast_shows_markup_characters_as_text() {
    let h = Harness::new("noticemarkup");
    let text = "Cannot open \u{201c}a&b <1>.txt\u{201d}: permission denied";
    h.window.notify(Notice::new(text));
    h.wait("toast", &|| h.toasts().iter().any(|shown| shown == text));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_configuration_that_cannot_be_read_is_told_with_its_reason() {
    let h = Harness::new("noticeconfig");
    let broken = h.root.join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("settings.toml"), "[general\n").unwrap();
    let mut store = ConfigStore::open(Some(&broken)).unwrap();
    // Quitting leaves the file as it is.
    h.window.set_view_modes(store.config().view_modes.clone());
    crate::application::save_at_quit(&mut store, &h.window).unwrap();
    assert_eq!(
        std::fs::read_to_string(broken.join("settings.toml")).unwrap(),
        "[general\n"
    );
    h.window
        .report_config_problem(store.diagnostic().expect("a diagnostic"));
    h.wait("the toast", &|| {
        h.toasts()
            .iter()
            .any(|text| text == "Some settings could not be loaded; defaults are used.")
    });
    assert!(h.toasts().iter().any(|text| text == "Details"));
}

/// A toast cut its title short with "…": a long one is wrapped instead.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_long_notice_is_shown_in_full() {
    let h = Harness::new("noticelong");
    let labels = || {
        fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<gtk::Label>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        collect(h.window.upcast_ref(), false, &mut found);
        found
    };
    let name = format!("Cannot rename “{}.odt”", "Quarterly_report_".repeat(8));
    let sentence = "Die Datei konnte nicht verschoben werden, weil das Zielverzeichnis \
        schreibgeschützt ist und keine weiteren Einträge aufnehmen kann.";
    for width in [900, 360] {
        crate::tests::test_input::resize_shown_window(&h.window, width, 600);
        h.wait("the width", &|| h.window.width() <= width);
        for text in [name.as_str(), sentence] {
            h.window.notify(
                Notice::new(text)
                    .high()
                    .timeout(0)
                    .action("Details", |_| {}),
            );
            let shown = || labels().into_iter().find(|label| label.text() == text);
            h.wait("toast", &|| {
                shown().is_some_and(|label| label.is_mapped() && label.width() > 0)
            });
            Harness::pump(Duration::from_millis(500));
            let label = shown().unwrap();
            assert!(!label.layout().is_ellipsized(), "{width}: {text}");
            assert!(label.layout().line_count() > 1, "{width}: {text}");
            // All of it is in the window.
            let bounds = label.compute_bounds(&h.window).unwrap();
            assert!(
                bounds.x() >= 0.0
                    && f64::from(bounds.x() + bounds.width()) <= f64::from(h.window.width())
                    && bounds.y() >= 0.0,
                "{width}: {bounds:?} in {}",
                h.window.width()
            );
            let (_, height) = label.layout().pixel_size();
            assert!(height <= label.height(), "{width}: cut at the bottom");
            h.window.current_toast_overlay().dismiss_all();
            h.wait("the toast is gone", &|| shown().is_none());
        }
    }
    // A short one stays the toast's own title, which it announces.
    h.window.notify(Notice::new("Created file").timeout(0));
    h.wait("toast", &|| {
        h.toasts().iter().any(|text| text == "Created file")
    });
    assert!(
        labels()
            .iter()
            .all(|label| label.ellipsize() != gtk::pango::EllipsizeMode::None
                || label.text() != "Created file")
    );
}

/// A screen reader gets the whole text of a long message once, although the
/// toast itself then only says that it appeared.
#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn atspi_long_notices_reach_the_bus_once() {
    use crate::tests::a11y_bus::{ASSERTIVE, Listener, POLITE};
    use gtk::subclass::prelude::ObjectSubclassIsExt;

    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let bus = Listener::new();
    let h = Harness::new("noticebus");
    let long = |start: &str| format!("{start}: {}", "a rather long message ".repeat(6));
    let say = |notice: Notice, text: &str, politeness: i32| {
        h.window.notify(notice.timeout(0));
        h.wait("the text on the bus", &|| bus.has(text));
        Harness::pump(Duration::from_millis(600));
        let said: Vec<i32> = bus
            .heard()
            .into_iter()
            .filter(|(_, said)| said == text)
            .map(|(politeness, _)| politeness)
            .collect();
        assert_eq!(said, [politeness], "{:?}", bus.heard());
        h.window.current_toast_overlay().dismiss_all();
        Harness::pump(Duration::from_millis(600));
    };
    let text = long("Plain");
    say(Notice::new(text.as_str()), &text, POLITE);
    let text = long("Error");
    say(Notice::new(text.as_str()).high(), &text, ASSERTIVE);
    // Over a page that covers the panels.
    gio::prelude::ActionGroupExt::activate_action(&h.window, "preferences", None);
    h.wait("Preferences", &|| {
        h.window.current_toast_overlay() != h.window.imp().toast_overlay.get()
    });
    let text = long("Over Preferences");
    say(Notice::new(text.as_str()), &text, POLITE);
}
