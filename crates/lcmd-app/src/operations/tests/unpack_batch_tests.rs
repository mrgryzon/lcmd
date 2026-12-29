//! GUI tests of the end of an unpack of several archives: one notice, and one
//! list of what went wrong, by archive name. Ignored: each runs in its own
//! process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    right: PathBuf,
    directory: PathBuf,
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

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone()];
    let mut index = 0;
    while index < all.len() {
        let mut child = all[index].first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            all.push(current);
        }
        index += 1;
    }
    all
}

fn part<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, name: &str) -> Option<T> {
    descendants(root.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<T>().ok())
}

fn zip(path: &Path, member: &str) {
    crate::tests::test_input::write_zip(path, &[(member, member)]);
}

impl Harness {
    fn new(id: &str, names: &[&str], fill: impl FnOnce(&Path)) -> Self {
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
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("source");
        let right = directory.join("target");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        fill(&left);
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 750);
        window.present();
        let harness = Self {
            window,
            left,
            right,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("left listing", &|| {
            let entries = harness.window.panel(Side::Left).entries();
            names
                .iter()
                .all(|name| entries.iter().any(|entry| entry.name == *name))
        });
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
        harness
    }

    #[allow(clippy::unused_self)]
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

    /// Notices go to the system, where each one sent is recorded.
    fn system_notifications(&self) {
        self.window.set_system_notifications_for_test(Some(true));
        self.window
            .save_config_setting("general.notifications", &"system")
            .unwrap();
        self.window.apply_settings_update("general.notifications");
    }

    /// Marks everything and opens the Unpack dialog.
    fn open(&self) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, "mark-all", None);
        pump(Duration::from_millis(200));
        self.window.operations().unpack();
        self.wait("unpack dialog", &|| {
            self.window.operations().test_has_form()
        });
        pump(Duration::from_millis(300));
    }

    fn submit(&self) {
        self.window.operations().test_submit_form("Unpack");
        self.wait("dialog closed", &|| {
            !self.window.operations().test_has_form()
        });
    }

    fn password_dialog(&self) -> Option<libadwaita::Dialog> {
        self.window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == "archive-password-dialog")
    }

    fn finish(&self) {
        self.wait("jobs done", &|| self.window.operations().test_jobs_idle());
        pump(Duration::from_millis(300));
    }

    /// What the "Show" of the only notice sent lists.
    fn show_list(&self) -> String {
        self.window.run_notice_action(1);
        self.wait("the list", &|| self.window.visible_dialog().is_some());
        pump(Duration::from_millis(300));
        let view: gtk::TextView =
            part(&self.window.visible_dialog().unwrap(), "failure-list").expect("list");
        let buffer = view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    fn toast_texts(&self) -> Vec<String> {
        descendants(self.window.upcast_ref())
            .into_iter()
            .filter(|widget| widget.css_name() == "toast")
            .flat_map(|toast| descendants(&toast))
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| label.text().to_string())
            .collect()
    }

    /// Light and dark screenshots, when `LCMD_SHOT_DIR` is set.
    fn shoot(&self, name: &str) {
        let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
            return;
        };
        for (scheme_name, scheme) in [
            ("light", libadwaita::ColorScheme::ForceLight),
            ("dark", libadwaita::ColorScheme::ForceDark),
        ] {
            libadwaita::StyleManager::default().set_color_scheme(scheme);
            pump(Duration::from_millis(900));
            crate::devtools::window_texture(&self.window)
                .expect("window texture")
                .save_to_png(dir.join(format!("{name}-{scheme_name}.png")))
                .unwrap();
        }
        libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// Good, broken and locked archives; the password of the locked one is not
/// given.
fn mixed(id: &str) -> Harness {
    Harness::new(id, &["broken.zip", "good.zip", "locked.zip"], |left| {
        zip(&left.join("good.zip"), "from-good");
        std::fs::write(left.join("broken.zip"), "no archive at all").unwrap();
        std::fs::write(left.join("secret.txt"), "secret").unwrap();
        let made = std::process::Command::new("7z")
            .current_dir(left)
            .args(["a", "-psesame", "-tzip", "locked.zip", "secret.txt"])
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        assert!(made, "7z is in the test image");
        std::fs::remove_file(left.join("secret.txt")).unwrap();
    })
}

fn unpack_mixed(h: &Harness) {
    h.open();
    part::<gtk::CheckButton>(
        &h.window.operations().test_form().unwrap(),
        "unpack-own-folder",
    )
    .unwrap()
    .set_active(true);
    h.submit();
    h.wait("password dialog", &|| h.password_dialog().is_some());
    part::<gtk::Button>(&h.password_dialog().unwrap(), "archive-password-skip")
        .unwrap()
        .emit_clicked();
    h.finish();
}

const MIXED: &str = "Unpacked 1 archive · 1 failed · 1 left out";

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn several_archives_end_in_one_notice_that_lists_them_by_name() {
    let h = mixed("unpackbatch");
    h.system_notifications();
    unpack_mixed(&h);
    let sent = h.window.imp_sent_notifications();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].body, MIXED);
    assert_eq!(sent[0].button.as_deref(), Some("Show"));
    assert!(sent[0].high);
    let list = h.show_list();
    assert!(list.starts_with("broken.zip\n"), "{list}");
    assert!(list.contains("\nlocked.zip\n"), "{list}");
    assert!(!list.contains("good.zip"), "{list}");
    // The same list is what "Show last problems" opens, as one report.
    h.window.visible_dialog().unwrap().force_close();
    pump(Duration::from_millis(300));
    h.window.operations().show_last_problems();
    h.wait("the report", &|| h.window.visible_dialog().is_some());
    let dialog = h.window.visible_dialog().unwrap();
    let navigation: gtk::Label = part(&dialog, "failure-position").unwrap();
    assert!(!navigation.is_mapped(), "one report");
    assert_eq!(dialog.title(), "Unpack incomplete");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_toast_of_a_batch_and_its_list() {
    let h = mixed("unpackbatchtoast");
    unpack_mixed(&h);
    h.wait("the toast", &|| h.toast_texts().iter().any(|t| t == MIXED));
    h.shoot("batch-toast");
    let show = descendants(h.window.upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.label().as_deref() == Some("Show") && button.is_mapped())
        .expect("Show");
    show.emit_clicked();
    h.wait("the list", &|| h.window.visible_dialog().is_some());
    pump(Duration::from_millis(500));
    h.shoot("batch-list");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn one_cancelled_and_another_job_in_between_still_give_one_summary() {
    let names = ["a.zip", "b.zip", "c.zip"];
    let h = Harness::new("unpackbatchcancel", &names, |left| {
        for name in names {
            zip(&left.join(name), &format!("from-{name}"));
        }
    });
    h.system_notifications();
    let operations = h.window.operations();
    operations.test_hold_jobs();
    h.open();
    h.submit();
    let ids = operations.test_job_ids();
    assert_eq!(ids.len(), 3);
    operations.test_shared().manager.cancel(ids[1]);
    // A job of its own that ends while the batch is running.
    operations.test_insert_job(900, "Copy", Side::Left);
    operations.test_finish_job(900, lcmd_core::Outcome::Ok);
    operations.test_release_jobs();
    h.finish();
    let bodies: Vec<String> = h
        .window
        .imp_sent_notifications()
        .into_iter()
        .map(|sent| sent.body)
        .collect();
    assert_eq!(
        bodies,
        ["Copy · 1 item", "Unpacked 2 archives · 1 cancelled"]
    );
    assert!(h.right.join("from-a.zip").exists());
    assert!(!h.right.join("from-b.zip").exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn several_good_archives_say_how_many_and_show_the_folder() {
    let h = Harness::new("unpackbatchgood", &["a.zip", "b.zip"], |left| {
        zip(&left.join("a.zip"), "one");
        zip(&left.join("b.zip"), "two");
    });
    h.system_notifications();
    h.open();
    h.submit();
    h.finish();
    let sent = h.window.imp_sent_notifications();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].body, "Unpacked 2 archives");
    assert!(!sent[0].high);
    h.window.run_notice_action(1);
    h.wait("the destination", &|| {
        h.window.location(h.window.active()) == Location::local(&h.right)
    });
    let _ = &h.left;
}

/// The archives are unpacked one after the other. The window of the one that
/// waits was shown over the question of the one that runs, and Enter paused
/// the waiting job instead of answering.
#[test]
#[ignore = "GTK is initialised once per process: run in its own process"]
fn a_waiting_archive_does_not_cover_the_question_of_the_running_one() {
    let harness = Harness::new("waiting-question", &["a.zip", "b.zip"], |left| {
        zip(&left.join("a.zip"), "first");
        zip(&left.join("b.zip"), "second");
    });
    std::fs::write(harness.right.join("first"), "old").unwrap();
    std::fs::write(harness.right.join("second"), "old").unwrap();
    harness.open();
    harness.submit();
    for _ in 0..2 {
        harness.wait("the question", &|| {
            harness.window.operations().test_question().is_some()
        });
        pump(Duration::from_millis(600));
        let progress = harness.window.operations().test_progress_window();
        assert!(progress.is_none_or(|window| !window.is_visible()));
        let question = harness.window.operations().test_question().unwrap();
        question.emit_by_name::<()>("response", &[&"skip"]);
        question.close();
        harness.wait("the question closed", &|| {
            harness
                .window
                .operations()
                .test_question()
                .is_none_or(|next| next != question)
        });
    }
    harness.finish();
}
