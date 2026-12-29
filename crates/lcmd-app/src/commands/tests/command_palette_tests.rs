//! GUI tests of the command palette. Each test is ignored and must run in its
//! own process on an isolated X11 display; keys are real XTEST events.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};

use crate::commands::command_palette::{self, View};
use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
    directory: std::path::PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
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
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            std::fs::write(directory.join("work").join(name), name).unwrap();
        }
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
        harness.press(&[]);
        harness
            .window
            .panel(harness.window.active())
            .view()
            .grab_focus();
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
        Self::pump(Duration::from_millis(250));
    }

    fn type_text(&self, text: &str) {
        for character in text.chars() {
            let name = match character {
                ' ' => "space".to_owned(),
                other => other.to_string(),
            };
            self.press(&[&name]);
        }
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window)
    }

    /// The widget that has focus in the active panel (a row of the list).
    fn panel_focus(&self) -> gtk::Widget {
        let focus = self.focus().expect("a widget has focus");
        assert!(
            focus.is_ancestor(&self.window.panel(self.window.active()).view()),
            "focus is in the active panel: {focus:?}"
        );
        focus
    }

    fn open_palette(&self) -> View {
        self.press(&["Control_L+Shift_L+p"]);
        self.wait("palette visible", &|| {
            command_palette::view().is_some_and(|view| view.visible)
        });
        Self::pump(Duration::from_millis(300));
        let view = command_palette::view().expect("palette is open");
        assert!(
            view.entry_has_focus,
            "the filter entry has focus: {:?}",
            self.focus()
        );
        view
    }

    fn closed(&self) -> bool {
        command_palette::view().is_none()
    }

    fn toolbar_shown(&self) -> bool {
        self.window
            .action_state("show-toolbar")
            .and_then(|state| state.get::<bool>())
            .expect("show-toolbar state")
    }

    fn row_ids() -> Vec<String> {
        command_palette::view()
            .map(|view| view.rows.into_iter().map(|row| row.0).collect())
            .unwrap_or_default()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn palette_filters_navigates_and_runs_a_stateful_command() {
    let harness = Harness::new("palette-run");
    let panel_focus = harness.panel_focus();
    assert!(harness.toolbar_shown());
    let view = harness.open_palette();
    assert_eq!(view.text, "");
    assert!(view.rows.len() > 50, "all commands are listed");
    assert!(
        view.rows.iter().all(|row| row.0 != "app.command-palette"),
        "the palette does not list itself"
    );

    harness.type_text("toolbar");
    let view = command_palette::view().unwrap();
    assert_eq!(view.text, "toolbar");
    assert_eq!(view.rows[0].0, "show.toolbar", "best match first");
    assert_eq!(view.rows[0].2, Some(true), "toggle shows it is on");
    assert_eq!(view.selected, Some(0));
    assert_eq!(view.rows.len(), 1, "only matching commands remain");

    // Down/Up move the selection while focus stays in the entry.
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("tab");
    let view = command_palette::view().unwrap();
    assert!(view.rows.len() >= 3, "{:?}", view.rows);
    assert_eq!(view.selected, Some(0));
    harness.press(&["Down"]);
    assert_eq!(command_palette::view().unwrap().selected, Some(1));
    harness.press(&["Down", "Down"]);
    assert_eq!(
        command_palette::view().unwrap().selected,
        Some(3.min(view.rows.len() - 1))
    );
    harness.press(&["Up"]);
    assert!(command_palette::view().unwrap().entry_has_focus);
    harness.press(&["Page_Up"]);
    assert_eq!(command_palette::view().unwrap().selected, Some(0));
    harness.press(&["Control_L+End"]);
    assert_eq!(
        command_palette::view().unwrap().selected,
        Some(view.rows.len() - 1)
    );
    harness.press(&["Control_L+Home"]);
    assert_eq!(command_palette::view().unwrap().selected, Some(0));

    // Run the toolbar toggle with Enter.
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("toolbar");
    harness.press(&["Return"]);
    harness.wait("palette closed", &|| harness.closed());
    harness.wait("toolbar hidden", &|| !harness.toolbar_shown());
    assert_eq!(
        harness.focus().as_ref(),
        Some(&panel_focus),
        "focus returns to the panel"
    );

    // It is now the most recent command, listed first with an empty filter,
    // and persisted in the configuration.
    let view = harness.open_palette();
    assert_eq!(view.rows[0].0, "show.toolbar");
    assert_eq!(view.rows[0].2, Some(false), "toggle shows it is off");
    assert!(
        harness
            .window
            .config_snapshot()
            .extra
            .contains_key("command_palette_recent")
    );
    harness.press(&["Return"]);
    harness.wait("toolbar shown again", &|| harness.toolbar_shown());
    assert!(harness.closed());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn palette_escape_restores_focus_and_runs_nothing() {
    let harness = Harness::new("palette-escape");
    let panel_focus = harness.panel_focus();
    harness.open_palette();
    harness.type_text("toolbar");
    harness.press(&["Escape"]);
    harness.wait("palette closed", &|| harness.closed());
    Harness::pump(Duration::from_millis(200));
    assert!(harness.toolbar_shown(), "Escape runs nothing");
    assert_eq!(harness.focus().as_ref(), Some(&panel_focus));
    // It can be opened again and closed again.
    harness.open_palette();
    harness.press(&["Escape"]);
    harness.wait("palette closed again", &|| harness.closed());
    assert_eq!(harness.focus().as_ref(), Some(&panel_focus));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn palette_does_not_run_an_unavailable_command() {
    let harness = Harness::new("palette-disabled");
    let view = harness.open_palette();
    // A fresh tab has no history, so "Forward" cannot run.
    let forward = view
        .rows
        .iter()
        .find(|row| row.0 == "nav.forward")
        .expect("Forward is listed");
    assert!(!forward.1, "Forward is marked unavailable");
    harness.type_text("forward");
    let view = command_palette::view().unwrap();
    assert_eq!(view.rows[0].0, "nav.forward");
    assert_eq!(view.selected, Some(0));
    harness.press(&["Return"]);
    Harness::pump(Duration::from_millis(300));
    let view = command_palette::view().expect("palette stays open");
    assert!(view.visible);
    assert!(
        !harness
            .window
            .config_snapshot()
            .extra
            .contains_key("command_palette_recent"),
        "an unavailable command is not recorded"
    );
    harness.press(&["Escape"]);
    harness.wait("palette closed", &|| harness.closed());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn palette_screenshots() {
    let harness = Harness::new("palette-shots");
    harness
        .window
        .save_config_setting(
            "command_palette_recent",
            &["file.mkdir", "panel.refresh", "show.toolbar", "nav.forward"],
        )
        .unwrap();
    let view = harness.open_palette();
    let recent: Vec<_> = view.rows.iter().take(4).map(|row| row.0.as_str()).collect();
    assert_eq!(
        recent,
        ["file.mkdir", "panel.refresh", "show.toolbar", "nav.forward"]
    );
    screenshot("palette-empty");
    harness.type_text("sel");
    screenshot("palette-filtered");
    assert!(Harness::row_ids().len() > 3);
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("settings");
    assert_eq!(Harness::row_ids()[0], "help.preferences");
    screenshot("palette-synonym");
    harness.press(&["Escape"]);
    harness.wait("palette closed", &|| harness.closed());
}

fn position(ids: &[String], id: &str) -> Option<usize> {
    ids.iter().position(|known| known == id)
}

fn hint_of(id: &str) -> Option<String> {
    let view = command_palette::view()?;
    let index = position(&Harness::row_ids(), id)?;
    view.hints.get(index).cloned().flatten()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn palette_finds_commands_by_similar_terms_and_the_setting_turns_it_off() {
    let harness = Harness::new("palette-similar");
    assert!(
        harness
            .window
            .config_snapshot()
            .command_palette
            .similar_terms,
        "on by default"
    );
    harness.open_palette();
    for query in ["settings", "config", "options"] {
        harness.press(&["Control_L+a", "BackSpace"]);
        harness.type_text(query);
        let ids = Harness::row_ids();
        assert_eq!(
            ids.first().map(String::as_str),
            Some("help.preferences"),
            "{query}: {ids:?}"
        );
        assert!(
            hint_of("help.preferences").is_some(),
            "{query} shows the matched term"
        );
    }
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("mkdir");
    assert_eq!(
        Harness::row_ids().first().map(String::as_str),
        Some("file.mkdir")
    );
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("rm");
    assert!(position(&Harness::row_ids(), "file.delete").is_some());
    assert_eq!(hint_of("file.delete").as_deref(), Some("rm"));
    // The exact title comes first and needs no hint.
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("preferences");
    assert_eq!(
        Harness::row_ids().first().map(String::as_str),
        Some("help.preferences")
    );
    assert_eq!(hint_of("help.preferences"), None);
    harness.press(&["Escape"]);
    harness.wait("palette closed", &|| harness.closed());

    // Off: today's behaviour, no synonyms.
    harness
        .window
        .save_config_setting("command_palette.similar_terms", &false)
        .unwrap();
    harness.open_palette();
    harness.type_text("mkdir");
    assert!(Harness::row_ids().is_empty(), "{:?}", Harness::row_ids());
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("settings");
    assert!(position(&Harness::row_ids(), "help.preferences").is_none());
    assert!(
        command_palette::view()
            .unwrap()
            .hints
            .iter()
            .all(Option::is_none),
        "no hints when off"
    );
    harness.press(&["Escape"]);
    harness.wait("palette closed again", &|| harness.closed());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn palette_in_another_language_also_matches_english_terms_and_titles() {
    // A stand-in for a Polish catalog (the harness does not load catalogs).
    lcmd_core::i18n::set_translator(lcmd_core::i18n::Translator {
        gettext: |msgid| {
            match msgid {
                "Preferences" => "Ustawienia",
                "Copy" => "Kopiuj",
                other => other,
            }
            .to_owned()
        },
        pgettext: |context, msgid| {
            if context == "command search terms" && msgid.starts_with("settings;options") {
                "opcje;konfiguracja;ustawienia".to_owned()
            } else {
                msgid.to_owned()
            }
        },
        ngettext: |one, _, _| one.to_owned(),
        npgettext: |_, one, _, _| one.to_owned(),
    });
    let harness = Harness::new("palette-similar-pl");
    harness.open_palette();
    harness.type_text("ustawienia");
    let ids = Harness::row_ids();
    assert_eq!(ids.first().map(String::as_str), Some("help.preferences"));
    assert_eq!(
        hint_of("help.preferences"),
        None,
        "the translated title is exact"
    );
    for (query, hint) in [
        ("preferences", "Preferences"),
        ("config", "config"),
        ("konfig", "konfiguracja"),
    ] {
        harness.press(&["Control_L+a", "BackSpace"]);
        harness.type_text(query);
        let ids = Harness::row_ids();
        assert_eq!(
            ids.first().map(String::as_str),
            Some("help.preferences"),
            "{query}: {ids:?}"
        );
        assert_eq!(
            hint_of("help.preferences").as_deref(),
            Some(hint),
            "{query}"
        );
    }
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("Copy");
    assert_eq!(hint_of("file.copy").as_deref(), Some("Copy"));
    harness.press(&["Control_L+a", "BackSpace"]);
    harness.type_text("kopiuj");
    assert_eq!(
        Harness::row_ids().first().map(String::as_str),
        Some("file.copy")
    );
    harness.press(&["Escape"]);
    harness.wait("palette closed", &|| harness.closed());
}
