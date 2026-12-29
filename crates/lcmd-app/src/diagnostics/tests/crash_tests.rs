//! GUI tests of the message and the dialog after a crash. Ignored: each must
//! run in its own process (GTK starts once).

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::diagnostics::run::Evidence;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;

use crate::diagnostics::crash::{self, seam};
use crate::window::{LcmdWindow, WindowOptions};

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

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: adw::Application,
}

fn harness(id: &str) -> Harness {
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
    let (files, config_dir) = (directory.join("files"), directory.join("config"));
    for dir in [&files, &config_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(files.join("a.txt"), "x").unwrap();
    crate::diagnostics::configure(Some(&config_dir), false, false);
    let store = ConfigStore::open(Some(&config_dir)).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 800);
    window.present();
    wait("window mapped", &|| window.is_mapped());
    pump(Duration::from_millis(400));
    Harness {
        window,
        directory,
        _app: app,
    }
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

fn widgets(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut all = Vec::new();
    collect(root.upcast_ref(), &mut all);
    all
}

fn labels(root: &impl IsA<gtk::Widget>) -> Vec<String> {
    widgets(root)
        .iter()
        .filter(|widget| widget.is_mapped())
        .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
        .map(|label| label.text().to_string())
        .collect()
}

fn button(root: &impl IsA<gtk::Widget>, label: &str) -> Option<gtk::Button> {
    widgets(root)
        .into_iter()
        .filter(gtk::Widget::is_mapped)
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.label().is_some_and(|text| text == label))
}

fn dialog(window: &LcmdWindow) -> Option<adw::Dialog> {
    adw::prelude::AdwApplicationWindowExt::visible_dialog(window)
}

fn open_dialog(window: &LcmdWindow) -> adw::Dialog {
    wait("the message", &|| button(window, "Details…").is_some());
    button(window, "Details…").unwrap().emit_clicked();
    wait("the dialog", &|| {
        dialog(window).is_some_and(|dialog| button(&dialog, "Save report…").is_some())
    });
    pump(Duration::from_millis(400));
    dialog(window).unwrap()
}

fn screenshot(window: &LcmdWindow, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    pump(Duration::from_millis(600));
    crate::devtools::window_texture(window)
        .expect("window texture")
        .save_to_png(std::path::Path::new(&dir).join(format!("{name}.png")))
        .expect("PNG");
}

fn evidence() -> Evidence {
    Evidence {
        panic: true,
        coredump: Some("/var/lib/systemd/coredump/core.lcmd.1000.0f1e.4711.1.zst".into()),
        dump: None,
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_message_opens_the_dialog_that_saves_the_report() {
    let harness = harness("crashdialog");
    let window = &harness.window;
    crash::show(
        window,
        seam::crash(evidence(), "== The run that crashed ==\nbody\n"),
    );
    wait("the message", &|| {
        labels(window)
            .iter()
            .any(|text| text == "lcmd closed unexpectedly last time.")
    });
    screenshot(window, "crash-message-light");

    // A message that stays does not hold up the ones after it.
    window.notify(crate::window::notice::Notice::new("Something else"));
    wait("the later message", &|| {
        labels(window).iter().any(|text| text == "Something else")
    });
    wait("the first one again", &|| {
        button(window, "Details…").is_some()
    });

    let shown = open_dialog(window);
    let text = labels(&shown).join("\n");
    for expected in [
        "lcmd closed unexpectedly",
        "internal error",
        "A memory dump is at /var/lib/systemd/coredump/core.lcmd",
        "Nothing is sent by itself.",
        "may name files, folders and servers",
        "Issues page",
        "https://github.com/mrgryzon/lcmd/issues",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    screenshot(window, "crash-dialog-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot(window, "crash-dialog-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);

    let copy = widgets(&shown)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.widget_name() == "crash-copy-address")
        .unwrap();
    copy.emit_clicked();
    let read = Rc::new(RefCell::new(None));
    let result = read.clone();
    window
        .clipboard()
        .read_text_async(gio::Cancellable::NONE, move |text| {
            *result.borrow_mut() = Some(text.ok().flatten().map(|text| text.to_string()));
        });
    wait("the clipboard", &|| read.borrow().is_some());
    assert_eq!(
        read.borrow().clone().flatten().as_deref(),
        Some("https://github.com/mrgryzon/lcmd/issues")
    );

    // Saving: the file is private, and the dialog comes back.
    let file = harness.directory.join("report.txt");
    seam::CHOSEN.set(Some(file.clone()));
    button(&shown, "Save report…").unwrap().emit_clicked();
    wait("the report", &|| file.exists());
    wait("the dialog again", &|| {
        dialog(window).is_some_and(|dialog| button(&dialog, "Save report…").is_some())
    });
    let report = std::fs::read_to_string(&file).unwrap();
    for expected in [
        "lcmd crash report",
        "== This installation ==",
        "GTK ",
        "== The run that crashed ==\nbody\n",
    ] {
        assert!(
            report.contains(expected),
            "missing {expected:?} in:\n{report}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }

    // Choosing no file brings the dialog back, too.
    pump(Duration::from_millis(400));
    button(&dialog(window).unwrap(), "Save report…")
        .unwrap()
        .emit_clicked();
    wait("the dialog after no choice", &|| {
        dialog(window).is_some_and(|dialog| button(&dialog, "Close").is_some())
    });
    pump(Duration::from_millis(400));
    button(&dialog(window).unwrap(), "Close")
        .unwrap()
        .emit_clicked();
    wait("the dialog gone", &|| dialog(window).is_none());
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_crash_dialog_at_360_pixels() {
    let harness = harness("crashnarrow");
    let window = &harness.window;
    crate::tests::test_input::resize_shown_window(window, 360, 640);
    wait("the narrow window", &|| window.width() <= 400);
    crash::show(window, seam::crash(evidence(), ""));
    // Measured only once it is laid out. Whole, not squeezed: how wide that is
    // depends on the system's font.
    let details = || button(window, "Details…");
    let whole_button = || {
        details().is_some_and(|button| {
            widgets(&button)
                .iter()
                .find_map(|widget| widget.downcast_ref::<gtk::Label>().cloned())
                .is_some_and(|label| {
                    label.width() > 0
                        && !label.layout().is_ellipsized()
                        && label.width() >= label.layout().pixel_size().0
                })
        })
    };
    let deadline = Instant::now() + PATIENCE;
    while !whole_button() {
        assert!(
            Instant::now() < deadline,
            "the button is cut: {:?}",
            details().map(|button| button.width())
        );
        pump(Duration::from_millis(10));
    }
    let whole = widgets(window)
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
        .find(|label| label.is_mapped() && label.text() == "lcmd closed unexpectedly last time.")
        .map(|label| label.layout().is_ellipsized());
    assert_eq!(whole, Some(false), "the message is cut short");
    screenshot(window, "crash-message-360");
    let shown = open_dialog(window);
    screenshot(window, "crash-dialog-360");
    assert!(shown.width() <= window.width(), "{}", shown.width());
    for label in ["Close", "Save report…"] {
        let button = button(&shown, label).unwrap_or_else(|| panic!("{label}"));
        let bounds = button.compute_bounds(window).unwrap();
        assert!(
            bounds.x() >= 0.0
                && f64::from(bounds.x() + bounds.width()) <= f64::from(window.width()),
            "{label}: {bounds:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_of_the_crash_message_and_dialog() {
    use crate::a11y::a11y_audit;
    assert!(a11y_audit::backend_available(), "needs GTK_A11Y=test");
    let harness = harness("crasha11y");
    let window = &harness.window;
    // With the log folder there, so that the dialog has all its buttons.
    std::fs::create_dir_all(harness.directory.join("config/logs")).unwrap();
    crash::show(window, seam::crash(evidence(), ""));
    let shown = open_dialog(window);
    assert!(button(&shown, "Open log folder").is_some());
    screenshot(window, "crash-dialog-with-folder");
    let mut findings = a11y_audit::audit_question_dialog(&shown);
    findings.extend(a11y_audit::audit_tree(shown.upcast_ref()));
    findings.extend(a11y_audit::audit_keyboard_access(shown.upcast_ref()));
    findings.extend(a11y_audit::audit_tab_confinement(
        window.upcast_ref(),
        shown.upcast_ref(),
    ));
    findings.extend(a11y_audit::audit_dialog_title(&shown));
    assert!(findings.is_empty(), "{findings:#?}");

    // The button opens the folder in a tab.
    button(&shown, "Open log folder").unwrap().emit_clicked();
    wait("the folder", &|| {
        window.location(window.active()) == Location::local(harness.directory.join("config/logs"))
    });
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// Windows showed an empty "Save as type" without a type in the chooser.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_report_chooser_names_the_type_of_the_file() {
    gtk::init().unwrap();
    let chooser = crate::diagnostics::crash::report_chooser();
    let filter = chooser.default_filter().expect("a type of file");
    assert_eq!(chooser.filters().unwrap().n_items(), 1);
    let file = gio::FileInfo::new();
    file.set_display_name(&chooser.initial_name().unwrap());
    assert!(filter.match_(&file));
}
