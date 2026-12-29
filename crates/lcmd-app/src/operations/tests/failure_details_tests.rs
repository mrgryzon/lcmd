//! GUI tests of what a failed or incomplete job says: the toast (reason first,
//! names instead of paths) and the dialog behind its "Details" button, by
//! keyboard. `LCMD_SHOT_DIR=DIR` also saves screenshots.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::jobs::JobError;
use lcmd_core::{AppState, Location, Outcome, Side};
use libadwaita as adw;

use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !done() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

fn settle() {
    let start = Instant::now();
    pump(2, &|| start.elapsed() > Duration::from_millis(400));
}

/// Every widget at and under `widget`.
fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        found.extend(descendants(&current));
    }
    found
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
}

impl Harness {
    fn new(id: &str, width: i32) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let application = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("left")).unwrap();
        std::fs::create_dir_all(root.join("right")).unwrap();
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            AppState::new(
                Location::local(root.join("left")),
                Location::local(root.join("right")),
            ),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(width, 640);
        window.present();
        let harness = Self { window, root };
        assert!(pump(PATIENCE_SECS, &|| harness.window.is_mapped()));
        settle();
        harness
    }

    /// Ends a made-up job called `title` with `outcome`.
    fn finish(&self, title: &str, outcome: Outcome) {
        let operations = self.window.operations();
        operations.test_insert_job(900, title, Side::Left);
        operations.test_finish_job(900, outcome);
    }

    fn toast_widgets(&self) -> Vec<gtk::Widget> {
        descendants(self.window.upcast_ref())
            .into_iter()
            .filter(|widget| widget.css_name() == "toast")
            .flat_map(|toast| descendants(&toast))
            .collect()
    }

    fn toast_texts(&self) -> Vec<String> {
        self.toast_widgets()
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
            .map(|label| label.text().to_string())
            .collect()
    }

    /// Clicks the toast's "Details" button and returns the dialog.
    fn details(&self) -> adw::Dialog {
        let has_button = || {
            self.toast_widgets().into_iter().find(|widget| {
                widget
                    .downcast_ref::<gtk::Button>()
                    .is_some_and(|button| button.label().as_deref() == Some("Details"))
            })
        };
        assert!(
            pump(PATIENCE_SECS, &|| has_button().is_some()),
            "no Details button"
        );
        has_button()
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        assert!(pump(PATIENCE_SECS, &|| self
            .window
            .visible_dialog()
            .is_some()));
        settle();
        self.window.visible_dialog().unwrap()
    }

    /// Real XTEST keys.
    #[allow(clippy::unused_self)]
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        settle();
    }

    fn focused_name(&self) -> String {
        gtk::prelude::GtkWindowExt::focus(&self.window)
            .map(|widget| widget.widget_name().to_string())
            .unwrap_or_default()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn named(dialog: &adw::Dialog, name: &str) -> gtk::Widget {
    descendants(dialog.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

fn list_text(dialog: &adw::Dialog) -> String {
    let view = named(dialog, "failure-list")
        .downcast::<gtk::TextView>()
        .unwrap();
    let buffer = view.buffer();
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string()
}

fn long_path(name: &str) -> String {
    format!(
        "/home/somebody/Documents/{}/{name}",
        ["a folder with a long name"; 5].join("/")
    )
}

fn denied(name: &str) -> JobError {
    JobError {
        location: Location::local(long_path(name)),
        message: format!("permission denied: {}", long_path(name)).into(),
    }
}

/// The toast at a phone-sized and at a usual width: reason and name, no path;
/// the dialog has the paths and works by keyboard.
fn long_path_case(id: &str, width: i32, dark: bool) {
    let h = Harness::new(id, width);
    if dark {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    }
    let suffix = format!("{width}-{}", if dark { "dark" } else { "light" });
    crate::a11y::take_announcements();
    h.finish(
        "Copy",
        Outcome::Partial {
            errors: vec![denied("report.txt"), denied("notes.txt")],
            skipped: vec![Location::local(long_path("kept.txt"))],
            links: lcmd_core::LeftOutLinks::default(),
        },
    );
    let message = "Copy incomplete: permission denied: report.txt; 1 more error; \
                   1 skipped (kept.txt)";
    assert!(
        pump(PATIENCE_SECS, &|| h
            .toast_texts()
            .iter()
            .any(|text| text == message)),
        "{:?}",
        h.toast_texts()
    );
    assert!(
        crate::a11y::take_announcements()
            .iter()
            .any(|said| said == message),
        "said with its reason"
    );
    screenshot(&format!("toast-{suffix}"));
    let dialog = h.details();
    let list = list_text(&dialog);
    for name in ["report.txt", "notes.txt", "kept.txt"] {
        assert!(list.contains(&long_path(name)), "{list}");
    }
    assert!(list.contains("\npermission denied\n"), "{list}");
    assert!(list.contains("\nSkipped\n"), "{list}");
    screenshot(&format!("details-{suffix}"));

    // Close has the focus; Tab reaches the list and Copy; Escape closes.
    assert_eq!(h.focused_name(), "failure-close");
    let mut reached = Vec::new();
    for _ in 0..4 {
        h.press(&["Tab"]);
        reached.push(h.focused_name());
    }
    for name in ["failure-list", "failure-copy", "failure-close"] {
        assert!(reached.iter().any(|at| at == name), "{reached:?}");
    }
    h.press(&["Escape"]);
    assert!(pump(PATIENCE_SECS, &|| h.window.visible_dialog().is_none()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_long_path_shows_reason_first_and_details_by_keyboard() {
    long_path_case("failurelong", 1100, false);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_narrow_window_shows_details_by_keyboard() {
    long_path_case("failurenarrow", 360, false);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_dark_window_shows_the_details() {
    long_path_case("failuredark", 1100, true);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_dark_narrow_window_shows_the_details() {
    long_path_case("failuredarknarrow", 360, true);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn twenty_thousand_errors_open_quickly_and_copy_gives_all_of_them() {
    let h = Harness::new("failuremany", 900);
    let errors = (0..20_000)
        .map(|index| denied(&format!("file-{index}.txt")))
        .collect();
    let start = Instant::now();
    h.finish(
        "Delete",
        Outcome::Partial {
            errors,
            skipped: Vec::new(),
            links: lcmd_core::LeftOutLinks::default(),
        },
    );
    let dialog = h.details();
    // Includes the settling waits; a list built in full would take far longer.
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "{:?}",
        start.elapsed()
    );
    let list = list_text(&dialog);
    assert!(list.ends_with("and 19000 more\n"));
    assert!(list.contains("/file-999.txt\n"));
    assert!(!list.contains("/file-1000.txt\n"));
    screenshot("details-many-900-light");

    h.press(&["Shift_L+Tab"]);
    assert_eq!(h.focused_name(), "failure-copy");
    h.press(&["Return"]);
    let copied = Rc::new(RefCell::new(None::<String>));
    let into = copied.clone();
    h.window
        .clipboard()
        .read_text_async(gio::Cancellable::NONE, move |text| {
            *into.borrow_mut() = text.ok().flatten().map(|text| text.to_string());
        });
    assert!(pump(PATIENCE_SECS, &|| copied.borrow().is_some()));
    let copied = copied.borrow().clone().unwrap();
    assert!(copied.contains("/file-19999.txt\n"));
    assert_eq!(copied.lines().count(), 40_000);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_job_that_fails_as_a_whole_has_its_full_error_in_the_details() {
    let h = Harness::new("failurewhole", 900);
    let error = format!("permission denied: {}", long_path("disk.img"));
    h.finish("Unpack", Outcome::Failed(error.clone().into()));
    assert!(
        pump(PATIENCE_SECS, &|| h.toast_texts().iter().any(
            |text| text == "Unpack failed: permission denied: disk.img"
        )),
        "{:?}",
        h.toast_texts()
    );
    let dialog = h.details();
    assert_eq!(list_text(&dialog), format!("{error}\n"));
    assert_eq!(dialog.title(), "Unpack failed");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_system_notification_is_short_and_offers_the_details() {
    let h = Harness::new("failuresystem", 900);
    h.window.set_system_notifications_for_test(Some(true));
    h.window
        .save_config_setting("general.notifications", &"system")
        .unwrap();
    h.window.apply_settings_update("general.notifications");
    h.finish(
        "Move",
        Outcome::Partial {
            errors: vec![denied("report.txt")],
            skipped: Vec::new(),
            links: lcmd_core::LeftOutLinks::default(),
        },
    );
    let sent = h.window.imp_sent_notifications();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].body,
        "Move incomplete: permission denied: report.txt"
    );
    assert_eq!(sent[0].button.as_deref(), Some("Details"));
    assert!(sent[0].high);
    h.window.run_notice_action(1);
    assert!(pump(PATIENCE_SECS, &|| h.window.visible_dialog().is_some()));
    let dialog = h.window.visible_dialog().unwrap();
    assert!(list_text(&dialog).contains(&long_path("report.txt")));
}

/// Unpacks a real archive with links that lead outside: the toast counts them,
/// the details give each with its target, and everything else is there.
#[cfg(unix)]
fn unsafe_links_case(id: &str, width: i32, dark: bool) {
    use crate::operations::JobName;

    let h = Harness::new(id, width);
    if dark {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    }
    let suffix = format!("{width}-{}", if dark { "dark" } else { "light" });
    let source = h.root.join("source");
    std::fs::create_dir_all(source.join("etc")).unwrap();
    std::fs::write(source.join("etc/hosts"), "hosts").unwrap();
    for (link, target) in [
        ("etc/mtab", "/proc/self/mounts"),
        ("etc/shadow", "../../secret"),
        ("etc/localhosts", "hosts"),
    ] {
        std::os::unix::fs::symlink(target, source.join(link)).unwrap();
    }
    let archive = h.root.join("left/system.tar");
    let made = std::process::Command::new("tar")
        .arg("-cf")
        .arg(&archive)
        .arg("-C")
        .arg(&source)
        .arg("etc")
        .status()
        .unwrap();
    assert!(made.success());
    let target = h.root.join("right");
    let unpacked = target.join("etc");
    h.window.operations().submit(
        lcmd_core::Unpack::new(&archive, &target),
        JobName::new("Unpack".into(), "Unpacked archive".into()),
        Side::Left,
        Vec::new(),
        None,
        false,
    );
    let said = |text: &String| {
        text.starts_with("Unpack incomplete: 2 unsafe links left out (")
            && text.contains("mtab")
            && text.contains("shadow")
    };
    assert!(
        pump(PATIENCE_SECS, &|| h.toast_texts().iter().any(said)),
        "{:?}",
        h.toast_texts()
    );
    screenshot(&format!("links-toast-{suffix}"));
    let dialog = h.details();
    assert_eq!(dialog.title(), "Unpack incomplete");
    let summary = descendants(dialog.upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .any(|label| label.text() == "2 unsafe links left out");
    assert!(summary, "the dialog counts the links");
    let list = list_text(&dialog);
    for (link, target) in [("mtab", "/proc/self/mounts"), ("shadow", "../../secret")] {
        let line = format!(
            "{}!etc/{link}\nthe link leads outside the destination folder: {target}\n",
            archive.display()
        );
        assert!(list.contains(&line), "{list}");
        assert!(std::fs::symlink_metadata(unpacked.join(link)).is_err());
    }
    screenshot(&format!("links-details-{suffix}"));
    assert_eq!(
        std::fs::read(unpacked.join("localhosts")).unwrap(),
        b"hosts"
    );
    h.press(&["Escape"]);
    assert!(pump(PATIENCE_SECS, &|| h.window.visible_dialog().is_none()));
}

#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn unsafe_links_of_an_archive_are_counted_and_listed() {
    unsafe_links_case("failurelinks", 1100, false);
}

#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn unsafe_links_of_an_archive_are_listed_in_a_narrow_window() {
    unsafe_links_case("failurelinksnarrow", 360, false);
}

#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn unsafe_links_of_an_archive_are_listed_in_the_dark() {
    unsafe_links_case("failurelinksdark", 1100, true);
}

#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn unsafe_links_of_an_archive_are_listed_in_a_dark_narrow_window() {
    unsafe_links_case("failurelinksdarknarrow", 360, true);
}
