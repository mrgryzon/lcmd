//! GUI tests of the job list and of "Show last problems": where each job takes
//! its items from and to, and the reports of the last failed jobs.
//! `LCMD_SHOT_DIR=DIR` also saves screenshots.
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

const ITEMS: u32 = 120;
/// The first item by name.
const FIRST: &str = "a-very-long-name-of-the-annual-report-final.txt";

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
}

impl Harness {
    fn new(id: &str, width: i32, dark: bool) -> Self {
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
        let left = root.join("left");
        let left = left.join("Documents").join("Projects").join("2026");
        let right = root
            .join("right")
            .join("Documents")
            .join("Archive")
            .join("backup");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        for number in 0..ITEMS {
            let name = if number == 0 {
                FIRST.to_owned()
            } else {
                format!("report-{number:03}.txt")
            };
            std::fs::write(left.join(name), "text").unwrap();
        }
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(width, 640);
        window.present();
        // After the window, which applies the configured theme.
        if dark {
            adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        }
        let harness = Self {
            window,
            root,
            left,
            right,
        };
        assert!(pump(PATIENCE_SECS, &|| harness.window.is_mapped()));
        assert!(pump(PATIENCE_SECS, &|| {
            harness.window.panel(Side::Left).selection().n_items() == ITEMS
        }));
        settle();
        harness
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    /// The lines of the routes in the job list as shown, and their tooltips.
    fn routes(&self) -> Vec<(String, String)> {
        let list = self.window.operation_widgets().3;
        descendants(list.upcast_ref())
            .into_iter()
            .filter(|widget| widget.widget_name() == "job-route")
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| {
                assert!(!label.layout().is_ellipsized(), "{}", label.text());
                (
                    label.text().to_string(),
                    label.tooltip_text().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A copy of two files held at its start, and the job list open over it.
fn route_case(id: &str, width: i32, dark: bool) {
    let h = Harness::new(id, width, dark);
    let operations = h.window.operations();
    // With a report kept, the list offers it too.
    fail(&h, 1);
    operations.test_hold_jobs();
    h.activate("mark-all");
    h.activate("copy");
    assert!(pump(PATIENCE_SECS, &|| operations.test_has_form()));
    operations.test_submit_copy();
    assert!(pump(PATIENCE_SECS, &|| operations
        .test_progress_window()
        .is_some()));
    operations.hide_progress();
    assert!(
        pump(PATIENCE_SECS, &|| h.routes().len() == 2),
        "{:?}",
        h.routes()
    );
    h.window.operation_widgets().1.popup();
    settle();
    let separator = std::path::MAIN_SEPARATOR;
    let routes = h.routes();
    let (source, destination) = (&routes[0].0, &routes[1].0);
    assert!(
        source.starts_with("From a-very-long-na") && source.contains("port-final.txt"),
        "{source}"
    );
    assert!(
        source.contains(&format!(" and 119 more in \u{2026}{separator}")),
        "{source}"
    );
    assert!(
        source.ends_with(&format!("{separator}Projects{separator}2026")),
        "{source}"
    );
    assert!(
        destination.starts_with(&format!("To \u{2026}{separator}"))
            && destination.ends_with(&format!("{separator}backup")),
        "{destination}"
    );
    let full = format!(
        "From {} and 119 more to {}",
        h.left.join(FIRST).display(),
        h.right.display()
    );
    assert!(
        routes.iter().all(|(_, tooltip)| *tooltip == full),
        "{routes:?}"
    );
    let popover = h.window.operation_widgets().1.popover().unwrap();
    // The list and the 8 px of padding around it, not the popover: its
    // shadow, part of its width, depends on the platform (362 px on Windows).
    let content = popover.child().unwrap();
    let (_, natural, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
    assert!(natural <= 360 - 16, "the job list is {natural} px wide");
    let list = h.window.operation_widgets().3;
    assert!(
        descendants(list.upcast_ref())
            .iter()
            .any(|widget| widget.widget_name() == "jobs-problems")
    );
    let mode = if dark { "dark" } else { "light" };
    screenshot(&format!("job-list-{width}-{mode}"));
    operations.test_release_jobs();
    assert!(pump(PATIENCE_SECS, &|| operations.test_jobs_idle()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_job_list_says_where_a_job_takes_its_items_from_and_to() {
    route_case("jobroute", 1100, false);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_dark_narrow_job_list_shows_the_route() {
    route_case("jobroutenarrow", 360, true);
}

fn named(window: &LcmdWindow, name: &str) -> Option<gtk::Widget> {
    let dialog = window.visible_dialog()?;
    descendants(dialog.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
}

fn list_text(window: &LcmdWindow) -> String {
    let view = named(window, "failure-list")
        .and_downcast::<gtk::TextView>()
        .expect("list");
    let buffer = view.buffer();
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string()
}

/// Ends made-up job `number`, which failed on the file of the same number.
fn fail(h: &Harness, number: u64) {
    let operations = h.window.operations();
    operations.test_insert_job(900 + number, "Copy", Side::Left);
    operations.test_finish_job(
        900 + number,
        Outcome::Partial {
            errors: vec![JobError {
                location: Location::local(format!("/data/file{number}")),
                message: "permission denied".to_owned().into(),
            }],
            skipped: Vec::new(),
            links: lcmd_core::LeftOutLinks::default(),
        },
    );
}

fn click(window: &LcmdWindow, name: &str) {
    named(window, name)
        .and_downcast::<gtk::Button>()
        .expect("button")
        .emit_clicked();
    settle();
}

/// The last problems open again, five at most, and can be stepped through.
fn problems_case(id: &str, width: i32, dark: bool) {
    let h = Harness::new(id, width, dark);
    h.activate("show-problems");
    settle();
    assert!(h.window.visible_dialog().is_none(), "nothing to show yet");
    for number in 1..=7 {
        fail(&h, number);
    }
    h.activate("show-problems");
    assert!(pump(PATIENCE_SECS, &|| named(&h.window, "failure-list")
        .is_some()));
    settle();
    let position = || {
        named(&h.window, "failure-position")
            .and_downcast::<gtk::Label>()
            .unwrap()
            .text()
            .to_string()
    };
    assert_eq!(position(), "Report 5 of 5");
    assert!(list_text(&h.window).contains("/data/file7"));
    assert!(!named(&h.window, "failure-newer").unwrap().is_sensitive());
    let mode = if dark { "dark" } else { "light" };
    screenshot(&format!("last-problems-{width}-{mode}"));
    for _ in 0..4 {
        click(&h.window, "failure-older");
    }
    assert_eq!(position(), "Report 1 of 5");
    assert!(list_text(&h.window).contains("/data/file3"));
    assert!(!named(&h.window, "failure-older").unwrap().is_sensitive());
    click(&h.window, "failure-newer");
    assert!(list_text(&h.window).contains("/data/file4"));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_last_problems_are_shown_again() {
    problems_case("problems", 1100, false);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_dark_narrow_window_shows_the_last_problems() {
    problems_case("problemsnarrow", 360, true);
}
