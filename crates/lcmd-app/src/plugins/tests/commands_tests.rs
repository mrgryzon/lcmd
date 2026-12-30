//! GUI tests of the commands of plugins, with the plugin of
//! `crates/lcmd-plugin/tests/python/test_commands.py`: the palette, the context
//! menu, shortcuts, what an answer does, errors, cancelling and turning the
//! plugin off. Ignored: each runs in its own process on an isolated X11 display,
//! with its own data folder.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::plugins::{Origin, find_plugins, standard_folders};
use lcmd_core::{AppState, ConfigStore, Location, Msg, PluginsConfig, Side};
use libadwaita as adw;

use crate::commands::command_palette;
use crate::window::{LcmdWindow, WindowOptions};

const ID: &str = "test.commands";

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

#[track_caller]
fn pump_until(what: &str, predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !predicate() && Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn press(keys: &str) {
    let status = crate::tests::test_input::command("send_keys")
        .arg(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    pump(Duration::from_millis(250));
}

fn install() {
    let folder = standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path
        .join(ID);
    assert!(
        std::env::var_os("XDG_DATA_HOME").is_some(),
        "GUI tests run with their own data folder (tools/test-in-container.sh)"
    );
    std::fs::create_dir_all(&folder).unwrap();
    for (name, text) in [
        (
            "plugin.toml",
            include_str!("../../../../lcmd-plugin/tests/python/commands.toml"),
        ),
        (
            "test_commands.py",
            include_str!("../../../../lcmd-plugin/tests/python/test_commands.py"),
        ),
        (
            "lcmd_plugin.py",
            include_str!("../../../../../plugins/python/lcmd_plugin.py"),
        ),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: adw::Application,
}

impl Harness {
    /// A window on a folder with `a.txt`, `b.log` and `sub`, the plugin on and
    /// these shortcuts configured.
    fn new(name: &str, bindings: &[(&str, &str)]) -> Self {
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
            .application_id(format!("io.github.mrgryzon.lcmd.{name}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::create_dir_all(directory.join("work/sub")).unwrap();
        std::fs::write(directory.join("work/a.txt"), "alpha").unwrap();
        std::fs::write(directory.join("work/b.log"), "beta").unwrap();
        install();
        // Before the window is made, as the app does.
        crate::network::credentials::set_config_dir(Some(directory.join("config")));
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let mut plugins = PluginsConfig::default();
        plugins.turn_on(&find_plugins(&standard_folders())[0]);
        store.set("plugins.trusted", &plugins.trusted).unwrap();
        let bindings: BTreeMap<String, Vec<String>> = bindings
            .iter()
            .map(|(id, keys)| (format!("plugin.{ID}.{id}"), vec![(*keys).to_owned()]))
            .collect();
        store.set("keymap.bindings", &bindings).unwrap();
        store.save().unwrap();
        let config = store.config().clone();
        let work = Location::local(directory.join("work"));
        let window = LcmdWindow::new(
            &app,
            AppState::new(work.clone(), work),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        pump_until("listing", || !window.is_loading());
        pump(Duration::from_millis(400));
        let harness = Self {
            window,
            directory,
            _app: app,
        };
        harness.window.panel(Side::Left).focus_list();
        harness.cursor("a.txt");
        harness
    }

    fn work(&self) -> PathBuf {
        self.directory.join("work")
    }

    fn entry(&self, name: &str) -> std::sync::Arc<lcmd_core::Entry> {
        self.window
            .with_state(|state| {
                state
                    .active_tab()
                    .listing
                    .entries
                    .iter()
                    .find(|entry| entry.name == name)
                    .cloned()
            })
            .expect("the entry")
    }

    fn cursor(&self, name: &str) {
        let entry = self.entry(name);
        self.window.select_entry(self.window.active(), &entry);
        pump(Duration::from_millis(200));
    }

    fn mark(&self, name: &str) {
        let key = self.entry(name).key();
        self.window.dispatch(Msg::ToggleMarkEntry(key));
        pump(Duration::from_millis(100));
    }

    fn run(&self, id: &str) {
        let id = format!("plugin.{ID}.{id}");
        gio::prelude::ActionGroupExt::activate_action(
            &self.window,
            lcmd_app::command_surfaces::DYNAMIC_ACTION,
            Some(&id.to_variant()),
        );
    }

    fn says(&self, part: &str) -> bool {
        widgets::<gtk::Label>(&self.window)
            .iter()
            .any(|label| label.is_mapped() && label.text().contains(part))
    }

    #[track_caller]
    fn wait_for_text(&self, part: &str) {
        pump_until(part, || self.says(part));
    }

    fn jobs(&self) -> usize {
        self.window.operations().job_count()
    }

    fn dialog(&self, name: &str) -> Option<adw::Dialog> {
        let dialogs = self.window.dialogs();
        (0..dialogs.n_items())
            .filter_map(|index| dialogs.item(index).and_downcast::<adw::Dialog>())
            .find(|dialog| {
                dialog.widget_name() == name
                    || widgets::<gtk::Widget>(dialog)
                        .iter()
                        .any(|widget| widget.widget_name() == name)
            })
    }

    /// The commands of the "Plugins" submenu of the open context menu.
    fn menu_commands(&self) -> Vec<String> {
        let popover = self
            .window
            .interactions()
            .context_popover()
            .expect("the menu is open");
        let mut found = Vec::new();
        plugin_items(&popover.menu_model().unwrap(), false, &mut found);
        found
    }

    fn close_menu(&self) {
        if let Some(popover) = self.window.interactions().context_popover() {
            popover.popdown();
        }
        pump(Duration::from_millis(300));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        crate::plugins::shutdown();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn plugin_items(model: &gio::MenuModel, inside: bool, out: &mut Vec<String>) {
    for index in 0..model.n_items() {
        let label = model
            .item_attribute_value(index, "label", None)
            .and_then(|value| value.str().map(str::to_owned));
        if inside && let Some(label) = &label {
            out.push(label.clone());
        }
        for link in ["submenu", "section"] {
            if let Some(child) = model.item_link(index, link) {
                let inside = inside || (link == "submenu" && label.as_deref() == Some("Plugins"));
                plugin_items(&child, inside, out);
            }
        }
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

fn widgets<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<T> {
    let mut all = Vec::new();
    collect(root.upcast_ref(), &mut all);
    all.into_iter()
        .filter_map(|widget| widget.downcast().ok())
        .collect()
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_palette_lists_the_commands_greys_them_with_a_reason_and_runs_one() {
    let harness = Harness::new("plugin-palette", &[]);
    assert!(
        !crate::plugins::test_host().unwrap().status(ID).running,
        "registering starts nothing"
    );
    harness.cursor("sub");
    press("Control_L+Shift_L+p");
    pump_until("the palette", || command_palette::view().is_some());
    pump(Duration::from_millis(300));
    let rows = command_palette::view().unwrap().rows;
    let available = |id: &str| {
        rows.iter()
            .find(|row| row.0 == format!("plugin.{ID}.{id}"))
            .unwrap_or_else(|| panic!("{id} is not listed"))
            .1
    };
    assert!(available("echo") && available("folders") && available("wait"));
    assert!(!available("message") && !available("texts"));
    assert_eq!(
        crate::plugins::commands::denial(&harness.window, &format!("plugin.{ID}.message"))
            .as_deref(),
        Some("This command works on files only")
    );
    press("Escape");

    harness.cursor("a.txt");
    press("Control_L+Shift_L+p");
    pump_until("the palette", || command_palette::view().is_some());
    pump(Duration::from_millis(300));
    for key in ["s", "a", "y", "space", "d", "o", "n", "e"] {
        press(key);
    }
    let view = command_palette::view().unwrap();
    assert_eq!(
        view.rows[0].0,
        format!("plugin.{ID}.message"),
        "{:?}",
        view.rows
    );
    press("Return");
    harness.wait_for_text("Done with 1");
    assert_eq!(harness.jobs(), 0);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_context_menu_offers_what_fits_the_items() {
    let harness = Harness::new("plugin-menu", &[]);
    harness.window.show_context_menu_at_cursor();
    pump(Duration::from_millis(400));
    let on_text = harness.menu_commands();
    assert!(on_text.contains(&"Text files".to_owned()), "{on_text:?}");
    assert!(on_text.contains(&"Say done".to_owned()), "{on_text:?}");
    assert!(!on_text.contains(&"Folders only".to_owned()), "{on_text:?}");
    assert!(!on_text.contains(&"Wait".to_owned()), "{on_text:?}");
    harness.close_menu();

    harness.cursor("b.log");
    harness.window.show_context_menu_at_cursor();
    pump(Duration::from_millis(400));
    assert!(!harness.menu_commands().contains(&"Text files".to_owned()));
    harness.close_menu();

    // A right click on a row that is not marked acts on that row alone.
    harness.mark("b.log");
    harness.mark("sub");
    let entry = harness.entry("a.txt");
    let panel = harness.window.panel(Side::Left);
    let popover = harness
        .window
        .open_context_menu(Side::Left, Some(&entry), panel.upcast_ref(), 20.0, 20.0)
        .unwrap();
    pump(Duration::from_millis(400));
    assert!(harness.menu_commands().contains(&"Text files".to_owned()));
    let id = format!("plugin.{ID}.message");
    popover
        .activate_action("win.run-user-command", Some(&id.to_variant()))
        .unwrap();
    popover.popdown();
    harness.wait_for_text("Done with 1");

    // The folder's own menu has the commands that need nothing.
    let panel = harness.window.panel(Side::Left);
    harness
        .window
        .open_context_menu(Side::Left, None, panel.upcast_ref(), 20.0, 20.0)
        .unwrap();
    pump(Duration::from_millis(400));
    let on_folder = harness.menu_commands();
    assert!(
        on_folder.contains(&"Make a folder".to_owned()),
        "{on_folder:?}"
    );
    assert!(!on_folder.contains(&"Say done".to_owned()), "{on_folder:?}");
    harness.close_menu();

    // The main menu has them too.
    let mut main = Vec::new();
    plugin_items(
        &harness.window.imp_main_menu_model().unwrap(),
        false,
        &mut main,
    );
    assert!(main.contains(&"Echo".to_owned()), "{main:?}");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_proposed_shortcut_is_shown_and_only_an_assigned_one_works() {
    let harness = Harness::new("plugin-keys", &[("message", "<Control><Alt>y")]);
    // What the plugin proposes is not taken.
    press("Control_L+Alt_L+t");
    pump(Duration::from_millis(500));
    assert_eq!(harness.jobs(), 0);
    assert!(!harness.says("Texts:"));
    press("Control_L+Alt_L+y");
    harness.wait_for_text("Done with 1");

    let (close, root) = crate::settings::test_open_page(&harness.window, "keyboard");
    pump(Duration::from_millis(500));
    // The toolbar editor lists the commands too; this is the group of the
    // keyboard editor.
    let row = widgets::<adw::ActionRow>(&root)
        .into_iter()
        .find(|row| {
            row.title() == "Text files"
                && row
                    .ancestor(adw::PreferencesGroup::static_type())
                    .and_downcast::<adw::PreferencesGroup>()
                    .is_some_and(|group| group.title() == "Plugins")
        })
        .expect("the row of the command");
    let subtitle = row.subtitle().unwrap_or_default();
    assert_eq!(
        subtitle,
        "Works on text files.\nSuggested shortcut: Ctrl+Alt+T"
    );
    close();
    pump(Duration::from_millis(300));

    // A shortcut on something it is not for says why.
    harness.window.panel(Side::Left).focus_list();
    harness.cursor("sub");
    press("Control_L+Alt_L+y");
    harness.wait_for_text("This command works on files only");

    // Off and on again: gone, then back with the shortcut.
    let mut config = harness.window.config_snapshot().plugins;
    let found = find_plugins(&standard_folders()).remove(0);
    config.turn_off(ID);
    crate::plugins::apply(&config);
    pump(Duration::from_millis(400));
    let id = format!("plugin.{ID}.message");
    assert!(!lcmd_app::dynamic_commands::contains(&id));
    config.turn_on(&found);
    crate::plugins::apply(&config);
    pump(Duration::from_millis(400));
    assert!(lcmd_app::dynamic_commands::contains(&id));
    harness.window.panel(Side::Left).focus_list();
    harness.cursor("b.log");
    press("Control_L+Alt_L+y");
    harness.wait_for_text("Done with 1");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn an_answer_shows_a_text_and_opens_a_folder() {
    let harness = Harness::new("plugin-answers", &[]);
    harness.run("echo");
    pump_until("the result", || {
        harness.dialog("plugin-command-output").is_some()
    });
    let dialog = harness.dialog("plugin-command-output").unwrap();
    let view = widgets::<gtk::TextView>(&dialog).remove(0);
    let buffer = view.buffer();
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
    assert!(text.contains("a.txt False "), "{text}");
    assert!(text.ends_with("alpha"), "{text}");
    dialog.force_close();
    pump(Duration::from_millis(300));

    harness.run("make");
    let made = Location::local(harness.work().join("made"));
    pump_until("the folder", || harness.window.location(Side::Left) == made);
    pump_until("the cursor", || {
        harness
            .window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| entry.name == "wanted.txt")
    });
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn errors_and_questions_name_the_plugin() {
    let harness = Harness::new("plugin-errors", &[]);
    harness.run("fail");
    harness.wait_for_text("Fail failed: Plugin “Test commands”: The disk is on fire.");
    harness.run("crash");
    harness.wait_for_text("Crash failed: The plugin “Test commands” ended unexpectedly");
    pump(Duration::from_secs(1));

    harness.run("password");
    pump_until("the password", || {
        harness.dialog("plugin-password-question").is_some()
    });
    let dialog = harness.dialog("plugin-password-question").unwrap();
    assert!(
        widgets::<gtk::Label>(&dialog).iter().any(|label| label
            .text()
            .contains("The command “Ask a password” of the plugin “Test commands”")),
        "the dialog says who asks"
    );
    widgets::<gtk::PasswordEntry>(&dialog)[0].set_text("pw");
    dialog
        .downcast_ref::<crate::dialogs::question_dialog::QuestionDialog>()
        .unwrap()
        .respond("log-in");
    harness.wait_for_text("Got pw");

    harness.run("ask");
    pump_until("the question", || {
        harness.dialog("plugin-choice-question").is_some()
    });
    harness
        .dialog("plugin-choice-question")
        .unwrap()
        .downcast::<crate::dialogs::question_dialog::QuestionDialog>()
        .unwrap()
        .respond("choice-0");
    harness.wait_for_text("Chose red");
}

/// The button of the job list with this tooltip.
fn job_button(window: &LcmdWindow, tooltip: &str) -> Option<gtk::Button> {
    let (_, _, _, list) = window.operation_widgets();
    widgets::<gtk::Button>(&list)
        .into_iter()
        .find(|button| button.tooltip_text().as_deref() == Some(tooltip))
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn a_running_command_is_a_job_that_can_be_cancelled() {
    let harness = Harness::new("plugin-cancel", &[]);
    harness.run("wait");
    pump_until("the job", || harness.jobs() == 1);
    let (_, button, _, _) = harness.window.operation_widgets();
    assert!(button.is_visible());
    button.popup();
    pump(Duration::from_millis(500));
    job_button(&harness.window, "Show progress")
        .unwrap()
        .emit_clicked();
    let progress = || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .find(|window| window.title().as_deref() == Some("Wait") && window.is_visible())
    };
    pump_until("the progress window", || progress().is_some());
    let window = progress().unwrap();
    pump_until("the text of the plugin", || {
        widgets::<gtk::Label>(&window)
            .iter()
            .any(|label| label.text().starts_with("Waiting "))
    });
    assert!(
        !widgets::<gtk::Button>(&window)
            .iter()
            .any(|button| button.label().as_deref() == Some("Pause") && button.is_visible()),
        "a plugin cannot be paused"
    );
    widgets::<gtk::Button>(&window)
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Cancel"))
        .unwrap()
        .emit_clicked();
    pump_until("the end", || harness.jobs() == 0);
    harness.wait_for_text("Wait cancelled");
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn turning_the_plugin_off_ends_its_command() {
    let harness = Harness::new("plugin-off", &[]);
    harness.run("wait");
    let host = crate::plugins::test_host().unwrap();
    pump_until("the plugin", || host.status(ID).running);
    pump(Duration::from_millis(500));
    assert_eq!(harness.jobs(), 1);
    let mut config = harness.window.config_snapshot().plugins;
    config.turn_off(ID);
    crate::plugins::apply(&config);
    pump_until("the end", || harness.jobs() == 0);
    pump_until("the process", || !host.status(ID).running);
    harness.wait_for_text("Wait cancelled");
    assert!(!lcmd_app::dynamic_commands::contains(&format!(
        "plugin.{ID}.wait"
    )));
}

/// The longest "More": a folder that can also be opened as administrator and
/// for which a plugin has a command still fits a small screen.
#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_context_menu_of_a_folder_with_a_command_fits_a_small_screen() {
    use crate::panel::gui_tests::context_menu_tests::{
        SMALL_HEIGHT, drop_popover_shadows, page_heights,
    };

    let harness = Harness::new("plugin-menu-fit", &[]);
    drop_popover_shadows();
    harness.window.set_default_size(1280, SMALL_HEIGHT);
    pump(Duration::from_millis(400));
    harness.cursor("sub");
    harness.window.show_context_menu_at_cursor();
    pump(Duration::from_millis(400));
    assert!(
        !harness.menu_commands().is_empty(),
        "a command of the plugin under More"
    );
    let popover = harness
        .window
        .interactions()
        .context_popover()
        .expect("the menu is open");
    let labels: Vec<String> = widgets::<gtk::Label>(&popover)
        .iter()
        .map(|label| label.text().to_string())
        .collect();
    // Windows has no such entry here.
    if cfg!(unix) {
        assert!(
            labels.iter().any(|label| label == "Open as administrator"),
            "{labels:?}"
        );
    }
    let heights = page_heights(&popover);
    {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "menu of a folder with a command: pages {heights:?}"
        );
    }
    assert!(
        heights.iter().all(|height| *height <= SMALL_HEIGHT / 2),
        "{heights:?}"
    );
    harness.close_menu();
}

fn wait<T: 'static>(future: impl std::future::Future<Output = T> + 'static) -> T {
    let result = Rc::new(RefCell::new(None));
    let target = Rc::clone(&result);
    glib::spawn_future_local(async move {
        let value = future.await;
        *target.borrow_mut() = Some(value);
    });
    pump_until("the store", || result.borrow().is_some());
    result.take().unwrap()
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn what_is_saved_for_a_plugin_reaches_the_host_and_can_be_removed() {
    use crate::network::credentials::{self, settings as store};
    use lcmd_core::network::{Backend, Secret};
    use lcmd_core::plugins::PluginSettings as _;
    const PASSWORD: &str = "s3cret of a setting";

    let harness = Harness::new("PluginSettings", &[]);
    let config = harness.directory.join("config");
    credentials::disable_keyring();
    let window = harness.window.clone();
    let texts = || {
        std::fs::read_dir(&config)
            .unwrap()
            .map(|file| std::fs::read(file.unwrap().path()).unwrap())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .collect::<String>()
    };
    // As the host asks, on another thread.
    let host_gets = |plugin: &'static str| {
        let saved = super::super::settings::saved();
        std::thread::spawn(move || {
            saved.password(plugin, "token", &lcmd_core::CancelToken::default())
        })
        .join()
        .unwrap()
    };
    assert!(host_gets(ID).is_err());

    let target = window.clone();
    let backend = wait(async move {
        store::save(&target, ID, "token", "Test: Token", Secret::new(PASSWORD)).await
    });
    assert_eq!(backend, Ok(Backend::EncryptedSettings));
    assert_eq!(host_gets(ID).unwrap().as_bytes(), PASSWORD.as_bytes());
    assert!(host_gets("test.other").is_err());
    assert!(!texts().contains(PASSWORD) && texts().contains("v1:"));
    let target = window.clone();
    assert!(wait(
        async move { store::is_saved(&target, ID, "token").await }
    ));
    let target = window.clone();
    assert!(!wait(
        async move { store::is_saved(&target, ID, "other").await }
    ));

    // The answers of a form are written once a command has ended.
    let answers = super::super::settings::answers();
    let given = [("to".to_owned(), "Ann Example".into())].into();
    answers.keep(ID, "message", "form", &given);
    harness.run("message");
    harness.wait_for_text("Done with 1");
    pump_until("the answers", || texts().contains("Ann Example"));
    assert!(answers.take_changed().is_none());

    let target = window.clone();
    assert_eq!(
        wait(async move { store::forget_all(&target, ID).await }),
        Ok(())
    );
    assert!(host_gets(ID).is_err());
    assert!(window.config_snapshot().saved_for_plugins().is_empty());
    assert!(!texts().contains("Ann Example") && !texts().contains("v1:"));

    // Nothing is saved when the user wants no passwords saved.
    window
        .save_config_setting("network.credential_storage", &"never")
        .unwrap();
    let error = wait(async move {
        store::save(&window, ID, "token", "Test: Token", Secret::new(PASSWORD)).await
    });
    assert!(error.unwrap_err().contains("turned off"));
    assert!(host_gets(ID).is_err());
}
