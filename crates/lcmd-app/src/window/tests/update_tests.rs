//! GUI tests of the check for new releases. No server is asked: the requests
//! wait in `window::updates::seam` for the answer the test gives, and no
//! browser is started (`window::help::seam`). The check exists on Windows;
//! a test switch offers it here. Ignored: each must run in its own process
//! on an isolated X11 display.
#![allow(clippy::unused_self)]

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::updates::CheckError;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::tests::patience::PATIENCE;
use crate::window::updates::{self, seam};
use crate::window::{LcmdWindow, WindowOptions};

const STABLE: &str = "https://api.github.com/repos/mrgryzon/lcmd/releases/latest";
const PREVIEW: &str = "https://api.github.com/repos/mrgryzon/lcmd/releases?per_page=10";
const PAGE: &str = "https://github.com/mrgryzon/lcmd/releases/tag/v9.9.9";

struct Harness {
    window: LcmdWindow,
    app: adw::Application,
    root: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Harness {
    fn new(id: &str, offered: bool) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        if offered {
            lcmd_app::command_surfaces::offer_update_check_for_test();
        }
        updates::reset_for_test();
        // For the screenshots.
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
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let files = root.join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("a.txt"), "a").unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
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
        let harness = Self { window, app, root };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        Self::pump(Duration::from_millis(500));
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
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            Self::pump(Duration::from_millis(10));
        }
    }

    /// The texts in the toasts of the window.
    fn toasts(&self) -> Vec<String> {
        let mut found = Vec::new();
        for widget in descendants(self.window.upcast_ref()) {
            if let Some(label) = widget.downcast_ref::<gtk::Label>()
                && widget.ancestor(adw::ToastOverlay::static_type()).is_some()
                && std::iter::successors(widget.parent(), WidgetExt::parent)
                    .any(|parent| parent.css_name() == "toast")
            {
                found.push(label.text().to_string());
            }
        }
        found
    }

    fn has_toast(&self, text: &str) -> bool {
        self.toasts().iter().any(|shown| shown == text)
    }

    fn click_toast_button(&self, label: &str) {
        let button = descendants(self.window.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("the button {label}"));
        button.emit_clicked();
    }

    fn dialog(&self) -> Option<QuestionDialog> {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&self.window)
            .and_downcast::<QuestionDialog>()
            .filter(|dialog| dialog.widget_name() == updates::DIALOG_NAME)
    }

    fn run_command(&self) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, "check-updates", None);
    }

    /// Runs the command, answers its request and returns what the dialog says.
    fn check(&self, answer: &Result<Vec<u8>, CheckError>) -> QuestionDialog {
        self.run_command();
        seam::answer(answer);
        self.wait("the answer", &|| self.dialog().is_some());
        self.dialog().unwrap()
    }

    fn close_dialog(&self, dialog: &QuestionDialog, response: &str) {
        dialog.respond(response);
        self.wait("the dialog closed", &|| self.dialog().is_none());
    }

    fn set<T: serde::Serialize>(&self, key: &str, value: T) {
        self.window.save_config_setting(key, &value).unwrap();
    }

    /// Saves the window as it is when `LCMD_SHOT_DIR` is set.
    fn shot(&self, name: &str) {
        let (Some(folder), Some(display)) = (
            std::env::var_os("LCMD_SHOT_DIR"),
            std::env::var_os("DISPLAY"),
        ) else {
            return;
        };
        for (scheme, suffix) in [
            (adw::ColorScheme::ForceLight, "light"),
            (adw::ColorScheme::ForceDark, "dark"),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            Self::pump(Duration::from_millis(800));
            let status = std::process::Command::new("import")
                .arg("-display")
                .arg(&display)
                .args(["-window", "root"])
                .arg(std::path::Path::new(&folder).join(format!("{name}-{suffix}.png")))
                .status()
                .expect("import");
            assert!(status.success(), "screenshot failed");
        }
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    }
}

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = vec![root.clone()];
    let mut at = 0;
    while at < found.len() {
        let mut child = found[at].first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            found.push(widget);
        }
        at += 1;
    }
    found
}

fn releases(tag: &str) -> Vec<u8> {
    format!(
        r#"[{{"tag_name":"{tag}","published_at":"2027-02-03T04:05:06Z","html_url":"https://example.org/"}}]"#
    )
    .into_bytes()
}

fn current_tag() -> String {
    format!("v{}", lcmd_core::VERSION)
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_command_says_what_it_found_and_opens_the_release_page() {
    let h = Harness::new("updatecommand", true);
    h.set("updates.check_automatically", false);
    h.set("updates.channel", "stable");

    h.run_command();
    h.wait("the progress", &|| h.has_toast("Checking for updates…"));
    // A second run while the first waits asks nothing more.
    h.run_command();
    assert_eq!(seam::asked(), [STABLE]);
    seam::answer(&Ok(releases(&current_tag())));
    h.wait("the answer", &|| h.dialog().is_some());
    let dialog = h.dialog().unwrap();
    assert_eq!(
        dialog.heading().unwrap(),
        format!("lcmd {} is the newest version", lcmd_core::VERSION)
    );
    assert_eq!(dialog.body(), "Update channel: Stable");
    assert!(!dialog.has_response("open"));
    h.wait("the progress gone", &|| {
        !h.has_toast("Checking for updates…")
    });
    h.close_dialog(&dialog, "close");

    let dialog = h.check(&Ok(releases("v9.9.9")));
    assert_eq!(dialog.heading().unwrap(), "lcmd 9.9.9 is available");
    assert_eq!(
        dialog.body(),
        format!(
            "Released on 2027-02-03. You have version {}.",
            lcmd_core::VERSION
        )
    );
    assert_eq!(dialog.default_response().as_deref(), Some("open"));
    h.shot("update-result");
    assert_eq!(crate::window::help::seam::take(), Vec::<String>::new());
    h.close_dialog(&dialog, "open");
    assert_eq!(crate::window::help::seam::take(), [PAGE]);

    let dialog = h.check(&Err(CheckError::RateLimited));
    assert_eq!(dialog.heading().unwrap(), "Could not check for updates");
    assert_eq!(dialog.body(), CheckError::RateLimited.to_string());
    h.shot("update-failed");
    h.close_dialog(&dialog, "close");

    // The channel of the settings is asked.
    h.set("updates.channel", "preview");
    seam::asked();
    let dialog = h.check(&Ok(releases(&current_tag())));
    assert_eq!(seam::asked(), [PREVIEW]);
    assert_eq!(dialog.body(), "Update channel: Preview (beta)");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_automatic_check_tells_of_a_new_version_once_and_runs_once_a_day() {
    let h = Harness::new("updateauto", true);
    h.set("updates.channel", "stable");
    let start = || {
        updates::reset_for_test();
        updates::schedule_after(
            &h.app,
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
    };
    let asked = RefCell::new(Vec::new());
    let collect = || asked.borrow_mut().extend(seam::asked());

    start();
    h.wait("the request", &|| {
        collect();
        !asked.borrow().is_empty()
    });
    // Later looks of the timer find that no check is due.
    Harness::pump(Duration::from_millis(500));
    collect();
    assert_eq!(asked.take(), [STABLE]);
    assert!(h.window.config_snapshot().updates.last_check > 0);
    seam::answer(&Ok(releases("v9.9.9")));
    h.wait("the notice", &|| h.has_toast("lcmd 9.9.9 is available"));
    assert!(h.dialog().is_none());
    assert_eq!(h.window.config_snapshot().updates.announced, "9.9.9");
    h.shot("update-notice");
    h.click_toast_button("Download…");
    assert_eq!(crate::window::help::seam::take(), [PAGE]);
    h.wait("the notice gone", &|| {
        !h.has_toast("lcmd 9.9.9 is available")
    });

    // A day later the same version is not announced again.
    h.set("updates.last_check", 1_u64);
    start();
    h.wait("the next request", &|| {
        collect();
        !asked.borrow().is_empty()
    });
    seam::answer(&Ok(releases("v9.9.9")));
    Harness::pump(Duration::from_millis(500));
    assert!(!h.has_toast("lcmd 9.9.9 is available"), "{:?}", h.toasts());

    // Nothing is said of a failure or of no new version.
    for answer in [Err(CheckError::TimedOut), Ok(releases(&current_tag()))] {
        h.set("updates.last_check", 1_u64);
        asked.take();
        start();
        h.wait("a request", &|| {
            collect();
            !asked.borrow().is_empty()
        });
        seam::answer(&answer);
        Harness::pump(Duration::from_millis(500));
        assert!(h.toasts().is_empty(), "{:?}", h.toasts());
        assert!(h.dialog().is_none());
    }

    // Turned off, nothing is asked, however long ago the last check was.
    h.set("updates.check_automatically", false);
    h.set("updates.last_check", 1_u64);
    asked.take();
    start();
    Harness::pump(Duration::from_secs(1));
    collect();
    assert!(asked.borrow().is_empty(), "{asked:?}");
    assert_eq!(h.window.config_snapshot().updates.last_check, 1);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn preferences_switch_the_check_off_and_choose_the_channel() {
    let h = Harness::new("updateprefs", true);
    let (close, root) = crate::settings::test_open_general(&h.window);
    let widgets = || descendants(&root);
    h.wait("the rows", &|| {
        widgets().iter().any(|widget| {
            widget
                .downcast_ref::<adw::ComboRow>()
                .is_some_and(|row| row.title() == "Update channel")
        })
    });
    let automatic = widgets()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::SwitchRow>().ok())
        .find(|row| row.title() == "Check for updates automatically")
        .expect("the switch");
    let channel = widgets()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::ComboRow>().ok())
        .find(|row| row.title() == "Update channel")
        .expect("the channel");
    assert!(automatic.is_active());
    assert!(automatic.subtitle().unwrap().contains("GitHub"));
    // Nothing chosen: stable, but preview in a build that is a preview.
    let preview = lcmd_core::VERSION.contains('-');
    assert_eq!(channel.selected(), u32::from(preview));
    channel.set_selected(u32::from(!preview));
    automatic.set_active(false);
    let updates = h.window.config_snapshot().updates;
    assert!(!updates.check_automatically);
    assert_eq!(
        updates.channel.as_str(),
        if preview { "stable" } else { "preview" }
    );
    // Into view for the screenshot.
    Harness::pump(Duration::from_millis(500));
    if let Some(scrolled) = root.downcast_ref::<gtk::ScrolledWindow>()
        && let Some(point) = channel.compute_point(scrolled, &gtk::graphene::Point::new(0.0, 0.0))
    {
        let adjustment = scrolled.vadjustment();
        adjustment.set_value(adjustment.value() + f64::from(point.y()) - 250.0);
    }
    h.shot("update-settings");
    close();
}

#[cfg(not(windows))]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn without_the_check_nothing_of_it_is_shown_or_sent() {
    let h = Harness::new("updatenone", false);
    assert!(h.window.lookup_action("check-updates").is_none());
    assert!(
        lcmd_app::command_surfaces::registry()
            .iter()
            .all(|command| command.id.as_str() != "help.check-updates")
    );
    updates::schedule_after(
        &h.app,
        Duration::from_millis(50),
        Duration::from_millis(100),
    );
    Harness::pump(Duration::from_secs(1));
    assert_eq!(seam::asked(), Vec::<String>::new());
    assert_eq!(h.window.config_snapshot().updates.last_check, 0);

    let (close, root) = crate::settings::test_open_general(&h.window);
    Harness::pump(Duration::from_millis(500));
    let titles: Vec<String> = descendants(&root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::PreferencesRow>().ok())
        .map(|row| row.title().to_string())
        .collect();
    assert!(titles.iter().any(|title| title == "Notifications"));
    assert!(
        titles.iter().all(|title| !title.contains("pdate")),
        "{titles:?}"
    );
    assert!(
        descendants(&root)
            .into_iter()
            .filter_map(|widget| widget.downcast::<adw::PreferencesGroup>().ok())
            .all(|group| group.title() != "Updates")
    );
    close();
}
