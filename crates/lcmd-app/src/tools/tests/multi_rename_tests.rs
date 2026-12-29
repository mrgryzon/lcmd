//! GUI tests of the multi-rename tool: steps, regular expressions, scripts,
//! presets, ordering, subfolders, undo and validation.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    io::Write as _,
    path::PathBuf,
    rc::Rc,
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::tests::gate_vfs::GateVfs;
use crate::tools::multi_rename::{self, Tool, tests_hook};
use crate::window::{LcmdWindow, WindowOptions};
use lcmd_core::script::TokenKind;

#[path = "../../../../lcmd-core/tests/support/media_files.rs"]
mod media_files;

/// 2020-06-15 12:00 UTC: the year is 2020 in every time zone.
const MTIME_2020: u64 = 1_592_222_400;

struct Harness {
    window: LcmdWindow,
    dir: PathBuf,
    left: PathBuf,
    config: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A window whose left folder holds `files` (each contains its name).
    fn new(id: &str, files: &[&str]) -> Self {
        let files: Vec<(&str, Vec<u8>)> = files
            .iter()
            .map(|name| (*name, name.as_bytes().to_vec()))
            .collect();
        Self::with_contents(id, &files)
    }

    /// A window whose left folder holds `files` (name, contents).
    fn with_contents(id: &str, files: &[(&str, Vec<u8>)]) -> Self {
        Self::configured(id, files, &[])
    }

    /// [`Self::with_contents`] whose config sets each `(key, value)` first.
    fn configured(id: &str, files: &[(&str, Vec<u8>)], settings: &[(&str, &str)]) -> Self {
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
        let dir = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = dir.join("left");
        let right = dir.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(right.join("other.txt"), "z").unwrap();
        for (name, contents) in files {
            let path = left.join(name);
            std::fs::write(&path, contents).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(MTIME_2020))
                .unwrap();
        }
        let config = dir.join("config");
        std::fs::create_dir_all(&config).unwrap();
        let mut store = ConfigStore::open(Some(&config)).unwrap();
        for (key, value) in settings {
            store.set(key, *value).unwrap();
        }
        let initial = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
        let window = LcmdWindow::new(
            &app,
            state,
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: initial,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            dir,
            left,
            config,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| {
            harness.window.panel(Side::Left).entries().len() >= files.len()
        });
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

    /// Marks every file and opens the tool.
    fn open_tool(&self) -> Rc<Tool> {
        let state = self.window.state_snapshot();
        for entry in &state.panel(Side::Left).active_tab().listing.entries {
            self.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
        }
        self.window.operations().multi_rename();
        Self::pump(Duration::from_millis(300));
        multi_rename::current().expect("the tool is open")
    }

    fn names(&self) -> Vec<String> {
        fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
            let mut items = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect::<Vec<_>>();
            items.sort();
            for path in items {
                let relative = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
                if path.is_dir() {
                    out.push(format!("{relative}/"));
                    walk(&path, base, out);
                } else {
                    out.push(relative);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.left, &self.left, &mut out);
        out
    }

    fn config_text(&self) -> String {
        crate::tests::test_input::config_files_text(&self.config)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn set_text(tool: &Tool, id: &str, text: &str) {
    tool.widget::<gtk::Entry>(id).set_text(text);
}

/// Clicks a button and waits for the rename or undo it starts.
fn click(tool: &Tool, id: &str) {
    tool.widget::<gtk::Button>(id).emit_clicked();
    wait_idle(tool);
}

/// Asks for the rename and waits for it.
fn apply(tool: &Rc<Tool>) {
    tool.apply();
    wait_idle(tool);
}

fn wait_idle(tool: &Tool) {
    let deadline = Instant::now() + PATIENCE;
    while tool.is_busy() {
        assert!(Instant::now() < deadline, "the rename does not end");
        Harness::pump(Duration::from_millis(10));
    }
}

/// The "Add step" button of the tool.
fn add_step(tool: &Tool) {
    tool.widget::<adw::SplitButton>("add_step")
        .emit_by_name::<()>("clicked", &[]);
}

/// Chooses a preset in the menu (`""`: the default).
fn choose_preset(tool: &Tool, name: &str) {
    tool.content()
        .activate_action("rename.preset", Some(&name.to_variant()))
        .unwrap();
}

/// The labels of the preset menu's list of presets.
fn preset_labels(tool: &Tool) -> Vec<String> {
    let menu = tool
        .widget::<gtk::MenuButton>("presets")
        .menu_model()
        .expect("a preset menu");
    let list = menu.item_link(0, "section").expect("the list");
    (0..list.n_items())
        .filter_map(|index| {
            list.item_attribute_value(index, "label", None)
                .and_then(|label| label.str().map(str::to_owned))
        })
        .collect()
}

fn preset_deletable(tool: &Tool) -> bool {
    tool.action_enabled("delete-preset")
}

fn new_names(tool: &Rc<Tool>) -> Vec<String> {
    tool.flush();
    // The preview shows the platform's separator; the tests compare with `/`.
    tool.preview()
        .into_iter()
        .map(|row| row.1.replace(std::path::MAIN_SEPARATOR, "/"))
        .collect()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn two_step_pipeline_previews_and_applies() {
    let h = Harness::new("mrtwostep", &["a.txt", "b.txt", "c.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "photo_[C]");
    tool.widget::<adw::SpinRow>("counter_digits").set_value(2.0);
    // The second step works on what the first one made.
    add_step(&tool);
    set_text(&tool, "search", "photo");
    set_text(&tool, "replace", "img");
    assert_eq!(new_names(&tool), ["img_01.txt", "img_02.txt", "img_03.txt"]);
    assert_eq!(tool.current_pipeline().steps.len(), 2);
    assert!(tool.can_rename());
    // Switching the second step off falls back to the first.
    tool.widget::<gtk::ListBox>("steps_list")
        .row_at_index(1)
        .and_then(|row| find_check(row.upcast_ref()))
        .expect("a check button")
        .set_active(false);
    assert_eq!(
        new_names(&tool),
        ["photo_01.txt", "photo_02.txt", "photo_03.txt"]
    );
    tool.widget::<gtk::ListBox>("steps_list")
        .row_at_index(1)
        .and_then(|row| find_check(row.upcast_ref()))
        .expect("a check button")
        .set_active(true);
    assert_eq!(new_names(&tool)[0], "img_01.txt");

    click(&tool, "rename");
    assert_eq!(h.names(), ["img_01.txt", "img_02.txt", "img_03.txt"]);
    assert!(
        tool.widget::<gtk::Label>("status")
            .text()
            .starts_with("Renamed 3 items")
    );
    assert!(tool.widget::<gtk::Button>("undo").is_sensitive());
    click(&tool, "undo");
    assert_eq!(h.names(), ["a.txt", "b.txt", "c.txt"]);
    // Editing works again after the undo.
    assert_eq!(new_names(&tool)[0], "img_01.txt");
}

fn find_check(widget: &gtk::Widget) -> Option<gtk::CheckButton> {
    if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
        return Some(check.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find_check(&current) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn regular_expression_search_and_replace() {
    let h = Harness::new("mrregex", &["img 2024-01-02.jpg", "img 2023-12-31.jpg"]);
    let tool = h.open_tool();
    set_text(&tool, "search", r"(\d+)-(\d+)-(\d+)");
    set_text(&tool, "replace", "$3.$2.$1");
    // Wildcards first: the text is literal there.
    assert_eq!(
        new_names(&tool),
        ["img 2023-12-31.jpg", "img 2024-01-02.jpg"]
    );
    tool.widget::<gtk::ToggleButton>("regex").set_active(true);
    assert_eq!(
        new_names(&tool),
        ["img 31.12.2023.jpg", "img 02.01.2024.jpg"]
    );
    // An invalid expression is shown under the field and blocks Rename.
    set_text(&tool, "search", "(");
    tool.flush();
    assert!(tool.widget::<gtk::Label>("search_error").is_visible());
    assert!(!tool.can_rename());
    set_text(&tool, "search", r"(\d+)-(\d+)-(\d+)");
    tool.flush();
    assert!(!tool.widget::<gtk::Label>("search_error").is_visible());
    assert!(tool.can_rename());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn script_changes_the_names() {
    let h = Harness::new("mrscript", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    tool.widget::<gtk::TextView>("script_text")
        .buffer()
        .set_text("name.to_upper()");
    assert_eq!(new_names(&tool), ["A.TXT", "B.TXT"]);
    click(&tool, "rename");
    assert_eq!(h.names(), ["A.TXT", "B.TXT"]);
    click(&tool, "undo");
    // A script that does not compile is reported on the Script page.
    tool.widget::<gtk::TextView>("script_text")
        .buffer()
        .set_text("name.to_upper(");
    tool.flush();
    assert!(tool.widget::<gtk::Label>("script_error").is_visible());
    assert!(!tool.can_rename());
    assert!(
        tool.widget::<adw::ViewStackPage>("script_page")
            .needs_attention()
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn presets_round_trip_through_the_config_file() {
    let h = Harness::new("mrpreset", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "pre_[N]");
    add_step(&tool);
    set_text(&tool, "name_mask", "[N]_[C]");
    tool.flush();
    let saved = tool.current_pipeline();
    tool.save_preset_named("Mine").unwrap();
    assert!(h.config_text().contains("Mine"), "{}", h.config_text());
    // The default, the sample presets of a new installation and this one.
    let others = 1 + lcmd_core::rename::sample_presets().len();
    assert_eq!(preset_labels(&tool).len(), others + 1);
    assert!(preset_deletable(&tool));
    assert_eq!(
        tool.widget::<gtk::MenuButton>("presets").label().as_deref(),
        Some("Preset: Mine")
    );

    // Back to the default, then load the preset again from the menu.
    choose_preset(&tool, "");
    assert_eq!(tool.current_pipeline().steps.len(), 1);
    assert_eq!(new_names(&tool), ["a.txt", "b.txt"]);
    assert!(!preset_deletable(&tool));
    choose_preset(&tool, "Mine");
    assert_eq!(tool.current_pipeline(), saved);
    assert_eq!(new_names(&tool), ["pre_a_001.txt", "pre_b_002.txt"]);

    tool.delete_preset_named("Mine").unwrap();
    assert!(!h.config_text().contains("Mine"));
    assert!(!preset_deletable(&tool));
    assert_eq!(preset_labels(&tool).len(), others);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn deleting_a_script_used_by_presets_names_them() {
    let h = Harness::new("mrscriptdelete", &["a.txt"]);
    let tool = h.open_tool();
    tool.widget::<gtk::TextView>("script_text")
        .buffer()
        .set_text("name + \"x\"");
    tool.save_script_named("Suffix").unwrap();
    assert!(h.config_text().contains("Suffix"));
    assert_eq!(
        tool.widget::<gtk::DropDown>("saved_scripts").selected(),
        1 + u32::try_from(lcmd_core::rename::sample_scripts().len()).unwrap(),
        "the saved script is selected, after the samples"
    );
    assert_eq!(
        tool.delete_script_message("Suffix"),
        None,
        "no preset uses it yet"
    );
    tool.save_preset_named("Pre").unwrap();
    assert!(h.config_text().contains("script_name"));
    let message = tool.delete_script_message("Suffix").unwrap();
    assert!(message.contains("\"Pre\""), "{message}");
    let saved = || h.config_text().contains("\nname = \"Suffix\"");
    assert!(saved());
    // The button deletes at once, without a question; Undo gives it back.
    click(&tool, "delete_script");
    Harness::pump(Duration::from_millis(300));
    assert!(!saved());
    let said = h.window.removal_title().expect("a toast offers Undo");
    assert!(said.contains("Suffix"), "{said}");
    assert!(h.window.undo_removal());
    assert!(saved());
    assert_eq!(
        tool.script_name().as_deref(),
        Some("Suffix"),
        "the script is selected again"
    );
    tool.delete_script_named("Suffix").unwrap();
    assert!(!saved());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn sample_scripts_are_listed_load_and_stay_deleted() {
    let h = Harness::new("mrsamples", &["my photo.JPG", "b.txt"]);
    let tool = h.open_tool();
    let samples = lcmd_core::rename::sample_scripts();
    let scripts = tool.widget::<gtk::DropDown>("saved_scripts");
    let model = scripts.model().unwrap();
    assert_eq!(model.n_items() as usize, samples.len() + 1);
    let item = |index: u32| {
        model
            .item(index)
            .and_downcast::<gtk::StringObject>()
            .unwrap()
            .string()
            .to_string()
    };
    assert_eq!(item(1), samples[0].name);

    // Loading the "lower case" sample fills the editor and the preview.
    let lower = samples
        .iter()
        .position(|script| script.name.contains("lower case"))
        .unwrap();
    scripts.set_selected(u32::try_from(lower).unwrap() + 1);
    tool.flush();
    assert_eq!(tool.script_text(), samples[lower].source);
    assert_eq!(new_names(&tool), ["b.txt", "my_photo.jpg"]);

    // Delete them all; none returns when the configuration is opened again.
    for script in &samples {
        tool.delete_script_named(&script.name).unwrap();
    }
    assert_eq!(scripts.model().unwrap().n_items(), 1);
    for preset in lcmd_core::rename::sample_presets() {
        tool.delete_preset_named(&preset.name).unwrap();
    }
    assert!(!h.config_text().contains("Sample: "));
    let reopened = ConfigStore::open(Some(&h.config)).unwrap();
    assert!(matches!(reopened.config().rename.scripts.as_slice(), []));
    assert!(matches!(reopened.config().rename.presets.as_slice(), []));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn sorting_and_moving_items_changes_the_counter_order() {
    let h = Harness::new("mrorder", &["a.txt", "b.txt", "c.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "[C]");
    let numbered = |tool: &Rc<Tool>| {
        tool.flush();
        tool.preview()
            .into_iter()
            .map(|row| format!("{}>{}", row.0, row.1))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        numbered(&tool),
        ["a.txt>001.txt", "b.txt>002.txt", "c.txt>003.txt"]
    );
    // Name, descending.
    tool.widget::<gtk::DropDown>("sort_key").set_selected(1);
    tool.widget::<gtk::ToggleButton>("sort_descending")
        .set_active(true);
    assert_eq!(
        numbered(&tool),
        ["c.txt>001.txt", "b.txt>002.txt", "a.txt>003.txt"]
    );
    // Move the last item up.
    tool.select_item(2);
    tool.move_item(true);
    assert_eq!(
        numbered(&tool),
        ["c.txt>001.txt", "a.txt>002.txt", "b.txt>003.txt"]
    );
    click(&tool, "item_up");
    assert_eq!(
        numbered(&tool),
        ["a.txt>001.txt", "c.txt>002.txt", "b.txt>003.txt"]
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn items_move_into_subfolders_and_undo_after_closing_removes_them() {
    let h = Harness::new("mrfolders", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "[YYYY]/[N]");
    assert_eq!(new_names(&tool), ["2020/a.txt", "2020/b.txt"]);
    click(&tool, "rename");
    assert_eq!(h.names(), ["2020/", "2020/a.txt", "2020/b.txt"]);

    // Close the tool, then undo from the command.
    crate::window::inline_host::close(&h.window, multi_rename::PAGE_ID);
    Harness::pump(Duration::from_millis(300));
    assert!(crate::window::inline_host::top_id(&h.window).is_none());
    h.window.operations().undo_multi_rename();
    h.wait("the undo", &|| h.window.operations().job_count() == 0);
    assert_eq!(h.names(), ["a.txt", "b.txt"]);
    // Nothing left to undo: the command only says so.
    h.window.operations().undo_multi_rename();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_invalid_mask_disables_rename() {
    let h = Harness::new("mrinvalid", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[C]");
    tool.flush();
    assert!(tool.can_rename());
    set_text(&tool, "name_mask", "x_[N5]");
    tool.flush();
    assert!(!tool.can_rename());
    assert!(tool.widget::<gtk::Label>("mask_error").is_visible());
    assert!(tool.widget::<gtk::Label>("pipeline_error").is_visible());
    click(&tool, "rename");
    assert_eq!(h.names(), ["a.txt", "b.txt"]);
    set_text(&tool, "name_mask", "x_[C]");
    tool.flush();
    assert!(tool.can_rename());
    assert!(!tool.widget::<gtk::Label>("mask_error").is_visible());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_insert_menu_adds_placeholders_at_the_cursor() {
    let h = Harness::new("mrinsert", &["a.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x");
    // Typing leaves the cursor after the text.
    tool.widget::<gtk::Entry>("name_mask").set_position(-1);
    let content = tool.content();
    content
        .activate_action("rename.insert-name", Some(&"[=|]".to_variant()))
        .unwrap();
    assert_eq!(
        tool.widget::<gtk::Entry>("name_mask").text().as_str(),
        "x[=]"
    );
    assert_eq!(tool.widget::<gtk::Entry>("name_mask").position(), 3);
    content
        .activate_action("rename.insert-ext", Some(&"[E]".to_variant()))
        .unwrap();
    assert_eq!(tool.widget::<gtk::Entry>("ext_mask").text().as_str(), "[E]");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn only_first_replaces_one_match() {
    let h = Harness::new("mrfirst", &["banana.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "search", "a");
    set_text(&tool, "replace", "-");
    assert_eq!(new_names(&tool), ["b-n-n-.txt"]);
    tool.widget::<adw::SwitchRow>("first_only").set_active(true);
    assert_eq!(new_names(&tool), ["b-nana.txt"]);
    assert!(tool.current_pipeline().steps[0].first_only);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn undo_by_the_command_updates_the_open_tool() {
    let h = Harness::new("mrcmdundo", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[N]");
    click(&tool, "rename");
    assert_eq!(h.names(), ["x_a.txt", "x_b.txt"]);
    assert!(!tool.can_rename());
    assert!(tool.widget::<gtk::Button>("undo").is_sensitive());
    h.window.operations().undo_multi_rename();
    h.wait("the undo", &|| h.window.operations().job_count() == 0);
    assert_eq!(h.names(), ["a.txt", "b.txt"]);
    assert!(!tool.widget::<gtk::Button>("undo").is_sensitive());
    assert!(!tool.widget::<gtk::Button>("results").is_sensitive());
    assert!(tool.widget::<gtk::Widget>("stack").is_sensitive());
    assert!(tool.can_rename(), "editing and renaming work again");
}

// ----- Rhai editors: highlighting and completion -----

impl Harness {
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }
}

/// Shows the Script page and focuses its editor.
fn focus_script(tool: &Rc<Tool>) -> gtk::TextView {
    tool.widget::<adw::ViewStack>("stack")
        .set_visible_child_name("script");
    let view = tool.widget::<gtk::TextView>("script_text");
    view.grab_focus();
    Harness::pump(Duration::from_millis(200));
    assert!(view.is_focus(), "the script editor has the focus");
    view
}

fn script_of(view: &gtk::TextView) -> String {
    let buffer = view.buffer();
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn script_editor_completes_with_enter() {
    let h = Harness::new("mrcomplete", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    let view = focus_script(&tool);
    let editor = tool.editor("script_text");
    h.press(&["n", "a"]);
    h.wait("the popup", &|| editor.popup_open());
    assert_eq!(editor.labels()[0], "name");
    h.press(&["Return"]);
    assert_eq!(script_of(&view), "name", "Enter inserts the first item");
    assert!(!editor.popup_open());
    // A dot opens the methods; Down moves; Tab inserts.
    h.press(&["period"]);
    h.wait("the methods", &|| editor.popup_open());
    assert_eq!(editor.labels()[0], "len");
    h.press(&["Down", "Tab"]);
    assert_eq!(script_of(&view), "name.is_empty(");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn script_editor_escape_closes_only_the_popup() {
    let h = Harness::new("mrescape", &["a.txt"]);
    let tool = h.open_tool();
    let view = focus_script(&tool);
    let editor = tool.editor("script_text");
    h.press(&["s", "i"]);
    h.wait("the popup", &|| editor.popup_open());
    h.press(&["Escape"]);
    assert!(!editor.popup_open());
    assert!(
        multi_rename::current().is_some() && crate::window::inline_host::any_active(&h.window),
        "the tool stays open"
    );
    assert_eq!(script_of(&view), "si");
    // Ctrl+Space opens the list again, Escape closes it again.
    h.press(&["Control_L+space"]);
    assert!(editor.popup_open());
    assert!(editor.labels().iter().any(|label| label == "size"));
    h.press(&["Escape"]);
    assert!(!editor.popup_open());
    assert!(crate::window::inline_host::any_active(&h.window));
    // Without a popup Escape closes the tool as before.
    h.press(&["Escape"]);
    h.wait("the tool closes", &|| {
        !crate::window::inline_host::any_active(&h.window)
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn mask_expression_editor_completes_with_ctrl_space() {
    let h = Harness::new("mrmask", &["a.txt"]);
    let tool = h.open_tool();
    let row = tool.widget::<gtk::Entry>("name_mask");
    row.set_text("[N]_[=pad_left(ind");
    row.grab_focus();
    row.set_position(-1);
    Harness::pump(Duration::from_millis(200));
    let editor = tool.editor("name_mask");
    h.press(&["Control_L+space"]);
    assert!(editor.popup_open());
    assert_eq!(editor.labels()[0], "index");
    h.press(&["Return"]);
    assert_eq!(row.text(), "[N]_[=pad_left(index");
    assert!(row.selection_bounds().is_none(), "typing goes on after it");
    // The properties of files, with the values of the selected item.
    row.set_text("[=entry[\"nam");
    row.set_position(-1);
    Harness::pump(Duration::from_millis(100));
    h.press(&["Control_L+space"]);
    assert_eq!(editor.value("name").as_deref(), Some("= a.txt"));
    h.press(&["Escape"]);
    // Outside an expression there is nothing to complete.
    row.set_text("[N]_na");
    row.set_position(-1);
    Harness::pump(Duration::from_millis(100));
    h.press(&["Control_L+space"]);
    assert!(!editor.popup_open());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn script_editor_highlights_and_follows_the_style() {
    let h = Harness::new("mrhighlight", &["a.txt"]);
    let tool = h.open_tool();
    let view = focus_script(&tool);
    let buffer = view.buffer();
    buffer.set_text("let x = size + 1; // note\nfmt_size(x) + \"s\"");
    let table = buffer.tag_table();
    let has = |offset: i32, name: &str| {
        let tag = table.lookup(name).unwrap_or_else(|| panic!("tag {name}"));
        buffer.iter_at_offset(offset).has_tag(&tag)
    };
    assert!(has(0, "rhai-keyword"));
    assert!(!has(4, "rhai-keyword"));
    assert!(has(8, "rhai-property"), "size is an app property");
    assert!(has(15, "rhai-number"));
    assert!(has(19, "rhai-comment"));
    assert!(has(27, "rhai-function"));
    assert!(has(40, "rhai-string"));
    // The tags follow the light and dark style, whenever Adwaita has switched.
    let style = adw::StyleManager::default();
    let tag_colours = || {
        ["rhai-keyword", "rhai-string", "rhai-property"].map(|name| {
            table
                .lookup(name)
                .and_then(|tag| tag.foreground_rgba())
                .expect("colour")
        })
    };
    let expected = || {
        [
            TokenKind::Keyword,
            TokenKind::String,
            TokenKind::AppProperty,
        ]
        .map(|kind| crate::dialogs::script_editor::current_color(kind).expect("palette"))
    };
    let mut seen = Vec::new();
    for scheme in [
        adw::ColorScheme::ForceLight,
        adw::ColorScheme::ForceDark,
        adw::ColorScheme::ForceLight,
    ] {
        style.set_color_scheme(scheme);
        let before = seen.last().copied();
        h.wait("the tags to take the new colours", &|| {
            let now = tag_colours();
            now == expected() && before.as_ref().is_none_or(|old| *old != now)
        });
        seen.push(tag_colours());
    }
    assert_ne!(seen[0], seen[1], "light and dark differ");
    for index in 0..3 {
        assert_ne!(seen[0][index], seen[1][index], "colour {index} differs");
    }
    assert_eq!(seen[0], seen[2], "back to light gives the light colours");
    style.set_color_scheme(adw::ColorScheme::Default);
    // The mask entries carry Pango attributes inside `[=…]` only.
    let row = tool.widget::<gtk::Entry>("name_mask");
    row.set_text("[N][=name]");
    let text = row
        .delegate()
        .and_then(|d| d.downcast::<gtk::Text>().ok())
        .expect("text");
    let attributes = text.attributes().expect("attributes");
    assert!(attributes.attributes().iter().all(|a| a.start_index() >= 5));
    assert_eq!(attributes.attributes().len(), 1);
}

/// Writes light and dark screenshots of the script editor with its popup to the
/// folder in `LCMD_SHOTS_DIR` (does nothing without it).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn script_editor_screenshots() {
    let Some(dir) = std::env::var_os("LCMD_SHOTS_DIR").map(PathBuf::from) else {
        return;
    };
    let h = Harness::new("mrshots", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    let view = focus_script(&tool);
    view.buffer().set_text(
        "// number the files\nlet base = stem(name);\nlet suffix = if ext == () { \"\" } else { \".\" + ext.to_upper() };\nbase + \"_\" + pad_left(index + 1, 3, '0') + suffix + si",
    );
    let buffer = view.buffer();
    buffer.place_cursor(&buffer.end_iter());
    let editor = tool.editor("script_text");
    h.press(&["z"]);
    h.press(&["BackSpace"]);
    h.wait("the popup", &|| editor.popup_open());
    for (name, scheme) in [
        ("light", adw::ColorScheme::ForceLight),
        ("dark", adw::ColorScheme::ForceDark),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        Harness::pump(Duration::from_millis(500));
        let texture = crate::devtools::window_texture(&h.window).expect("window texture");
        texture
            .save_to_png(dir.join(format!("script-editor-{name}.png")))
            .expect("save");
        let popover = editor.popover();
        if let Some(child) = popover.child() {
            let renderer = h
                .window
                .native()
                .and_then(|n| n.renderer())
                .expect("renderer");
            let snapshot = gtk::Snapshot::new();
            // An opaque stand-in for the popover's own background.
            let shade = if name == "dark" { 0.22 } else { 1.0 };
            snapshot.append_color(
                &gtk::gdk::RGBA::new(shade, shade, shade, 1.0),
                &gtk::graphene::Rect::new(
                    0.0,
                    0.0,
                    f32::from(i16::try_from(child.width()).unwrap_or(i16::MAX)),
                    f32::from(i16::try_from(child.height()).unwrap_or(i16::MAX)),
                ),
            );
            gtk::WidgetPaintable::new(Some(&child)).snapshot(
                &snapshot,
                f64::from(child.width()),
                f64::from(child.height()),
            );
            if let Some(node) = snapshot.to_node() {
                renderer
                    .render_texture(&node, None)
                    .save_to_png(dir.join(format!("script-editor-{name}-popup.png")))
                    .expect("save popup");
            }
        }
    }
}

// ----- The divider between the items and the settings -----

fn divider(tool: &Tool) -> (gtk::Paned, f64) {
    // The divider is that of the Script page.
    let stack = tool.widget::<adw::ViewStack>("stack");
    if stack.visible_child_name().as_deref() != Some("script") {
        stack.set_visible_child_name("script");
        Harness::pump(Duration::from_millis(300));
    }
    let paned = tool.widget::<gtk::Paned>("paned");
    let ratio = f64::from(paned.position()) / f64::from(paned.height());
    (paned, ratio)
}

impl Harness {
    /// Closes the tool and opens it again.
    fn reopen_tool(&self) -> Rc<Tool> {
        crate::window::inline_host::close(&self.window, multi_rename::PAGE_ID);
        Self::pump(Duration::from_millis(300));
        assert!(!crate::window::inline_host::any_active(&self.window));
        self.window.operations().multi_rename();
        Self::pump(Duration::from_millis(500));
        multi_rename::current().expect("the tool is open")
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_divider_position_is_remembered_as_a_ratio() {
    use crate::tools::multi_rename_split as split;
    split::set_ratio(lcmd_core::DEFAULT_SPLIT_RATIO);
    let h = Harness::new("mrsplit", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    Harness::pump(Duration::from_millis(300));
    let (paned, ratio) = divider(&tool);
    assert!(paned.height() > 0);
    assert!(
        (ratio - lcmd_core::DEFAULT_SPLIT_RATIO).abs() < 0.01,
        "the default ratio is applied: {ratio} at height {}",
        paned.height()
    );

    // The user moves the divider with the keyboard (the divider has the focus).
    paned.grab_focus();
    Harness::pump(Duration::from_millis(200));
    assert!(paned.has_focus(), "the divider has the focus");
    for _ in 0..40 {
        if divider(&tool).1 < 0.4 {
            break;
        }
        h.press(&["Up"]);
    }
    let (_, moved) = divider(&tool);
    assert!(moved < 0.45, "moved to {moved}");
    assert!(
        (split::ratio() - moved).abs() < 0.01,
        "stored {}",
        split::ratio()
    );

    // Closing and reopening restores it.
    let tool = h.reopen_tool();
    let (paned, ratio) = divider(&tool);
    assert!((ratio - moved).abs() < 0.02, "restored {ratio}");

    // A window of another height keeps the ratio, and resizing is not a user
    // move: the stored ratio stays.
    let height = paned.height();
    paned.grab_focus();
    crate::tests::test_input::resize_shown_window(&h.window, 1100, 700);
    h.wait("the window shrinks", &|| paned.height() < height - 50);
    Harness::pump(Duration::from_millis(300));
    let (_, ratio) = divider(&tool);
    assert!((ratio - moved).abs() < 0.02, "after shrinking {ratio}");
    assert!(
        (split::ratio() - moved).abs() < 0.01,
        "stored {}",
        split::ratio()
    );
    // Too small for the ratio: the settings keep their minimum height, the
    // stored ratio is untouched and comes back with the size.
    crate::tests::test_input::resize_shown_window(&h.window, 1100, 560);
    h.wait("the window shrinks more", &|| paned.height() < height - 200);
    Harness::pump(Duration::from_millis(300));
    assert!(paned.end_child().is_some_and(|c| c.is_visible()));
    assert!(
        (split::ratio() - moved).abs() < 0.01,
        "stored {}",
        split::ratio()
    );
    crate::tests::test_input::resize_shown_window(&h.window, 1100, 900);
    h.wait("the window grows", &|| paned.height() > height + 50);
    Harness::pump(Duration::from_millis(300));
    let (_, ratio) = divider(&tool);
    assert!((ratio - moved).abs() < 0.02, "after growing {ratio}");

    // A session save and restore cycle.
    let mut session = lcmd_core::SessionMultiRename::default();
    split::dump(&mut session);
    let text = toml::to_string(&session).unwrap();
    split::set_ratio(0.2);
    split::load(&toml::from_str(&text).unwrap());
    let tool = h.reopen_tool();
    let (_, ratio) = divider(&tool);
    assert!(
        (ratio - moved).abs() < 0.02,
        "after the session cycle {ratio}"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_divider_moves_with_the_keyboard_and_is_clamped() {
    use crate::tools::multi_rename_split as split;
    split::set_ratio(5.0);
    assert!(
        (split::ratio() - 0.9).abs() < 1e-9,
        "an out-of-range ratio is clamped"
    );
    split::set_ratio(f64::NAN);
    assert!((split::ratio() - lcmd_core::DEFAULT_SPLIT_RATIO).abs() < 1e-9);
    let h = Harness::new("mrsplitkey", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    Harness::pump(Duration::from_millis(300));
    let (paned, _) = divider(&tool);
    paned.grab_focus();
    let before = paned.position();
    h.press(&["Up"]);
    assert!(paned.position() < before, "the handle moved");
    let (_, ratio) = divider(&tool);
    assert!((split::ratio() - ratio).abs() < 0.01, "the move was stored");
    assert!(paned.start_child().is_some_and(|c| c.is_visible()));
    assert!(paned.end_child().is_some_and(|c| c.is_visible()));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_idle_multi_rename_window_keeps_the_frame_clock_idle() {
    let h = Harness::new("mrclock", &["a.txt", "b.txt"]);
    // A window of its own has a frame clock of its own: the main window's
    // layout controller keeps the shared one running.
    let mut windows = h.window.config_snapshot().tool_windows;
    windows.multi_rename = lcmd_core::ViewerOpenIn::SeparateWindow;
    h.window
        .save_config_setting("tool_windows", &windows)
        .unwrap();
    let tool = h.open_tool();
    Harness::pump(Duration::from_millis(1500));
    let paned = tool.widget::<gtk::Paned>("paned");
    assert!(
        !crate::window::inline_host::any_active(&h.window),
        "a window of its own"
    );
    let clock = paned.frame_clock().expect("a frame clock");
    let frames = Rc::new(std::cell::Cell::new(0_u32));
    let counter = Rc::clone(&frames);
    let id = clock.connect_update(move |_| counter.set(counter.get() + 1));
    Harness::pump(Duration::from_millis(1000));
    clock.disconnect(id);
    // A blinking text cursor may cost a few frames; a permanent tick callback
    // would cost about 60.
    assert!(
        frames.get() <= 5,
        "{} frames in an idle second",
        frames.get()
    );
}

// ----- The layout and the keyboard -----

impl Harness {
    fn focused(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window)
    }

    /// Whether the focus is in the widget of the tool with this id.
    fn focus_in(&self, tool: &Tool, id: &str) -> bool {
        let widget = tool.widget::<gtk::Widget>(id);
        self.focused()
            .is_some_and(|focus| focus == widget || focus.is_ancestor(&widget))
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_common_rename_is_done_with_the_keyboard() {
    let h = Harness::new("mrkeys", &["a.txt", "b.txt", "c.txt"]);
    let tool = h.open_tool();
    assert!(
        h.focus_in(&tool, "name_mask"),
        "the name mask starts focused"
    );
    // The mask is selected: typing replaces it.
    h.press(&[
        "x",
        "Shift_L+underscore",
        "bracketleft",
        "Shift_L+C",
        "bracketright",
    ]);
    assert_eq!(new_names(&tool)[0], "x_001.txt");
    // Enter moves on and never renames: extension, search, replace, list.
    for next in ["ext_mask", "search", "replace"] {
        h.press(&["Return"]);
        assert!(h.focus_in(&tool, next), "{next}");
    }
    h.press(&["Return"]);
    assert!(h.focus_in(&tool, "preview"));
    h.press(&["Return"]);
    assert_eq!(h.names(), ["a.txt", "b.txt", "c.txt"], "nothing renamed");

    // Jump keys.
    h.press(&["Alt_L+s"]);
    assert!(h.focus_in(&tool, "search"));
    h.press(&["x"]);
    h.press(&["Alt_L+w"]);
    assert!(h.focus_in(&tool, "replace"));
    h.press(&["y"]);
    assert_eq!(new_names(&tool)[0], "y_001.txt");
    h.press(&["Alt_L+x"]);
    assert!(h.focus_in(&tool, "ext_mask"));
    h.press(&["Alt_L+n"]);
    assert!(h.focus_in(&tool, "name_mask"));
    // Down enters the list.
    h.press(&["Down"]);
    assert!(h.focus_in(&tool, "preview"));
    // Alt+Down moves the item; the counter follows.
    h.press(&["Alt_L+Down"]);
    tool.flush();
    assert_eq!(tool.preview()[0].0, "b.txt");
    assert_eq!(tool.selected_name_of_item().as_deref(), Some("a.txt"));
    assert!(h.focus_in(&tool, "preview"));
    h.press(&["Alt_L+Up"]);

    // Ctrl+Enter renames, Alt+R shows the results, Alt+Z undoes.
    h.press(&["Control_L+Return"]);
    h.wait("renamed", &|| {
        h.names().first().is_some_and(|n| n == "y_001.txt")
    });
    Harness::pump(Duration::from_millis(500));
    // No dialog by itself; the banner keeps Undo. Editing is paused.
    assert!(h.window.visible_dialog().is_none());
    let banner = tool.widget::<adw::Banner>("banner");
    assert!(banner.is_revealed());
    assert_eq!(banner.button_label().as_deref(), Some("Undo"));
    assert!(
        crate::a11y::take_announcements()
            .iter()
            .any(|said| said.starts_with("Renamed "))
    );
    crate::dialogs::gui_tests::question_tests::shoot_question(&h.window, "rename-banner");
    h.press(&["Alt_L+r"]);
    h.wait("the list", &|| h.window.visible_dialog().is_some());
    Harness::pump(Duration::from_millis(400));
    crate::dialogs::gui_tests::question_tests::shoot_question(&h.window, "rename-list");
    h.press(&["Escape"]);
    h.wait("closed", &|| h.window.visible_dialog().is_none());
    assert!(h.focus_in(&tool, "preview"), "the focus stays in the tool");
    h.press(&["Alt_L+z"]);
    h.wait("undone", &|| {
        h.names().first().is_some_and(|n| n == "a.txt")
    });
    assert!(!tool.widget::<adw::Banner>("banner").is_revealed());
    assert!(h.focus_in(&tool, "name_mask"));
}

/// The list "Results…" opens after a rename.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a11y_audit_the_rename_list() {
    let h = Harness::new("mra11ylist", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[N]");
    click(&tool, "rename");
    tool.widget::<gtk::Button>("results").emit_clicked();
    h.wait("the list", &|| h.window.visible_dialog().is_some());
    Harness::pump(Duration::from_millis(400));
    let list = h.window.visible_dialog().unwrap();
    crate::dialogs::gui_tests::question_tests::assert_accessible(&list);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn problems_can_be_listed_alone_and_escape_goes_back_one_step() {
    let h = Harness::new("mrfilter", &["a.txt", "b.txt", "c.log"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "same");
    tool.flush();
    let filter = tool.widget::<gtk::DropDown>("filter");
    assert_eq!(tool.shown_count(), 3);
    filter.set_selected(2);
    assert_eq!(tool.shown_count(), 2, "a.txt and b.txt collide");
    // Items cannot be moved in a filtered list.
    assert!(!tool.widget::<gtk::Button>("item_up").is_sensitive());
    // The rows follow edits.
    set_text(&tool, "name_mask", "[N]");
    tool.flush();
    assert_eq!(tool.shown_count(), 0);
    assert_eq!(
        tool.widget::<gtk::Stack>("list_stack")
            .visible_child_name()
            .as_deref(),
        Some("empty")
    );
    // Escape clears the filter first, then leaves.
    h.press(&["Escape"]);
    assert_eq!(filter.selected(), 0);
    assert_eq!(tool.shown_count(), 3);
    assert!(crate::window::inline_host::any_active(&h.window));
    h.press(&["Escape"]);
    h.wait("the tool closes", &|| {
        !crate::window::inline_host::any_active(&h.window)
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn options_show_as_chips_and_the_counter_on_its_button() {
    let h = Harness::new("mrchips", &["a.txt"]);
    let tool = h.open_tool();
    let button = tool.widget::<gtk::MenuButton>("counter_button");
    assert_eq!(button.label().as_deref(), Some("Counter: 001, 002…"));
    tool.widget::<adw::SpinRow>("counter_start").set_value(10.0);
    tool.widget::<adw::SpinRow>("counter_step").set_value(5.0);
    tool.widget::<adw::SpinRow>("counter_digits").set_value(2.0);
    assert_eq!(button.label().as_deref(), Some("Counter: 10, 15…"));
    let tools = tool.widget::<adw::WrapBox>("tools");
    let chips = || {
        let mut found = Vec::new();
        let mut child = tools.first_child();
        while let Some(widget) = child {
            if widget.has_css_class("search-chip") {
                found.push(widget.clone());
            }
            child = widget.next_sibling();
        }
        found
    };
    assert_eq!(chips().len(), 0);
    tool.widget::<adw::ComboRow>("case_mode").set_selected(2);
    tool.widget::<adw::SwitchRow>("first_only").set_active(true);
    assert_eq!(chips().len(), 2);
    // Removing a chip resets its option and keeps the focus in the window.
    let remove = chips()[0]
        .last_child()
        .and_downcast::<gtk::Button>()
        .unwrap();
    remove.grab_focus();
    remove.emit_clicked();
    assert_eq!(chips().len(), 1);
    assert!(!tool.widget::<adw::SwitchRow>("first_only").is_active());
    assert!(h.focus_in(&tool, "options_button"));
    // Space toggles a switch row of the popover, like Enter.
    tool.widget::<gtk::MenuButton>("options_button").popup();
    Harness::pump(Duration::from_millis(500));
    let row = tool.widget::<adw::SwitchRow>("first_only");
    row.grab_focus();
    Harness::pump(Duration::from_millis(100));
    h.press(&["space"]);
    assert!(row.is_active());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_step_list_appears_with_a_second_step() {
    let h = Harness::new("mrstrip", &["a.txt"]);
    let tool = h.open_tool();
    let strip = tool.widget::<gtk::Box>("steps_strip");
    assert!(!strip.is_visible());
    h.press(&["Alt_L+a"]);
    assert!(strip.is_visible());
    assert_eq!(tool.current_pipeline().steps.len(), 2);
    set_text(&tool, "name_mask", "two");
    h.press(&["Control_L+Page_Up"]);
    assert_eq!(tool.widget::<gtk::Entry>("name_mask").text(), "[N]");
    h.press(&["Control_L+Page_Down"]);
    assert_eq!(tool.widget::<gtk::Entry>("name_mask").text(), "two");
    tool.widget::<gtk::Button>("remove_step").grab_focus();
    h.press(&["Alt_L+Delete"]);
    assert!(!strip.is_visible());
    assert!(h.focus_in(&tool, "name_mask"), "the focus is not lost");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_old_name_header_sorts_and_follows_the_order() {
    let h = Harness::new("mrheader", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    let view = tool.widget::<gtk::ColumnView>("preview");
    let column = view
        .columns()
        .item(0)
        .and_downcast::<gtk::ColumnViewColumn>()
        .unwrap();
    view.sort_by_column(Some(&column), gtk::SortType::Descending);
    tool.flush();
    assert_eq!(tool.widget::<gtk::DropDown>("sort_key").selected(), 1);
    assert!(
        tool.widget::<gtk::ToggleButton>("sort_descending")
            .is_active()
    );
    assert_eq!(tool.preview()[0].0, "b.txt");
    // The drop-down moves the arrow of the header.
    tool.widget::<gtk::DropDown>("sort_key").set_selected(4);
    let sorter = view
        .sorter()
        .and_downcast::<gtk::ColumnViewSorter>()
        .unwrap();
    assert!(sorter.primary_sort_column().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_large_list_previews_on_a_worker_and_recycles_its_rows() {
    let names: Vec<String> = (0..2100).map(|n| format!("f{n:04}.txt")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let h = Harness::new("mrlarge", &refs);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[C]");
    h.wait("the preview", &|| {
        tool.preview()[0].1 == "x_001.txt" && tool.can_rename()
    });
    // Edits while one is being built end with the last one.
    for mask in ["y_[C]", "z_[C]"] {
        set_text(&tool, "name_mask", mask);
        Harness::pump(Duration::from_millis(130));
    }
    h.wait("the last mask", &|| tool.preview()[0].1 == "z_001.txt");
    let cells = tool.cell_count();
    assert!(cells > 0 && cells < 900, "{cells}");
    let view = tool.widget::<gtk::ColumnView>("preview");
    for row in [500, 1500, 2099, 0] {
        view.scroll_to(row, None, gtk::ListScrollFlags::NONE, None);
        Harness::pump(Duration::from_millis(200));
    }
    assert!(tool.cell_count() < 900, "{}", tool.cell_count());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_menu_key_opens_the_list_menu() {
    let h = Harness::new("mrmenu", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    h.press(&["Down"]);
    assert!(h.focus_in(&tool, "preview"));
    h.press(&["Shift_L+F10"]);
    let view = tool.widget::<gtk::ColumnView>("preview");
    let menu = || list_menu(&view).is_some();
    h.wait("the menu", &menu);
    h.press(&["Escape"]);
    h.wait("the menu closes", &|| !menu());
    assert!(crate::window::inline_host::any_active(&h.window));
}

/// The context menu of the list, when it is open: a child of the box around
/// the list.
fn list_menu(view: &gtk::ColumnView) -> Option<gtk::Widget> {
    let mut child = view.ancestor(gtk::Box::static_type())?.first_child();
    while let Some(widget) = child {
        if widget.is::<gtk::PopoverMenu>() {
            return Some(widget);
        }
        child = widget.next_sibling();
    }
    None
}

/// The lowest edge of the items and the lowest edge of what shows them, in
/// the coordinates of the menu.
fn menu_bottoms(menu: &gtk::Widget) -> (f32, f32) {
    let (mut items, mut shown) = (0.0_f32, f32::MAX);
    let mut widgets = vec![menu.clone()];
    while let Some(widget) = widgets.pop() {
        if let Some(bounds) = widget.compute_bounds(menu) {
            let bottom = bounds.y() + bounds.height();
            if widget.type_().name() == "GtkModelButton" {
                items = items.max(bottom);
            } else if widget.is::<gtk::ScrolledWindow>() {
                shown = shown.min(bottom);
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            widgets.push(current);
        }
    }
    (items, shown)
}

/// Whether each item of the menu shown under `widget` can be chosen.
fn menu_items(widget: &gtk::Widget, found: &mut Vec<bool>) {
    if widget.type_().name() == "GtkModelButton" {
        found.push(widget.is_sensitive());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        menu_items(&current, found);
        child = current.next_sibling();
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_list_menu_works_in_a_window_of_its_own() {
    let h = Harness::configured(
        "mrownmenu",
        &[("a.txt", b"a".to_vec()), ("b.txt", b"b".to_vec())],
        &[("tool_windows.multi_rename", "separate_window")],
    );
    let tool = h.open_tool();
    // The presets: only "Delete preset…" has nothing to act on.
    let presets = tool.widget::<gtk::MenuButton>("presets");
    presets.popup();
    Harness::pump(Duration::from_millis(500));
    let mut found = Vec::new();
    menu_items(presets.upcast_ref(), &mut found);
    assert_eq!(found.pop(), Some(false), "{found:?}");
    assert!(!found.is_empty() && found.iter().all(|on| *on), "{found:?}");
    presets.popdown();
    // The menu of the list.
    tool.focus_list();
    tool.popup_menu();
    Harness::pump(Duration::from_millis(500));
    let mut found = Vec::new();
    let menu = list_menu(&tool.widget::<gtk::ColumnView>("preview")).expect("the menu");
    menu_items(&menu, &mut found);
    assert_eq!(found, [true; 4]);
    let (items, shown) = menu_bottoms(&menu);
    assert!(
        items <= shown,
        "the menu is cut off: items down to {items}, shown to {shown}"
    );
}

/// With `LCMD_SHOT_DIR` set, saves each state in light and dark.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::too_many_lines)]
fn multi_rename_screenshots() {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
        return;
    };
    let names: Vec<String> = (1..=30)
        .map(|n| format!("IMG_{:04}.png", 4200 + n))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let h = Harness::new("mrshot", &refs);
    crate::tests::test_input::resize_shown_window(&h.window, 1270, 790);
    Harness::pump(Duration::from_millis(500));
    let tool = h.open_tool();
    let shot_of = |window: &gtk::Window, name: &str| {
        for (mode, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            Harness::pump(Duration::from_millis(500));
            // A new window has nothing to paint until its next frame.
            let texture = (0..10).find_map(|_| {
                window.queue_draw();
                Harness::pump(Duration::from_millis(200));
                crate::devtools::window_texture(window)
            });
            texture
                .unwrap_or_else(|| {
                    panic!(
                        "no texture of {name}: {}x{} mapped {}",
                        window.width(),
                        window.height(),
                        window.is_mapped()
                    )
                })
                .save_to_png(dir.join(format!("{name}-{mode}.png")))
                .expect("save");
        }
    };
    let shot = |name: &str| shot_of(h.window.upcast_ref(), name);
    shot("default");
    set_text(&tool, "name_mask", "Alps-[C]");
    tool.widget::<adw::ComboRow>("case_mode").set_selected(1);
    tool.flush();
    shot("filled-with-chip");
    add_step(&tool);
    set_text(&tool, "search", "Alps");
    set_text(&tool, "replace", "Tatra");
    tool.flush();
    shot("two-steps");
    set_text(&tool, "name_mask", "same");
    set_text(&tool, "search", "(");
    tool.widget::<gtk::ToggleButton>("regex").set_active(true);
    tool.flush();
    shot("mask-error");
    set_text(&tool, "search", "");
    tool.widget::<gtk::ToggleButton>("regex").set_active(false);
    set_text(&tool, "name_mask", "same");
    tool.widget::<gtk::DropDown>("filter").set_selected(2);
    tool.flush();
    shot("problems");
    tool.widget::<gtk::DropDown>("filter").set_selected(0);
    tool.widget::<adw::ViewStack>("stack")
        .set_visible_child_name("script");
    tool.widget::<gtk::TextView>("script_text")
        .buffer()
        .set_text("name.to_upper()");
    set_text(&tool, "name_mask", "[N]");
    tool.flush();
    shot("script");
    tool.widget::<gtk::TextView>("script_text")
        .buffer()
        .set_text("");
    tool.widget::<adw::ViewStack>("stack")
        .set_visible_child_name("steps");
    for button in ["counter_button", "options_button"] {
        tool.widget::<gtk::MenuButton>(button).popup();
        Harness::pump(Duration::from_millis(500));
        // Popovers are surfaces of their own: shoot the screen.
        for (mode, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            Harness::pump(Duration::from_millis(500));
            let status = std::process::Command::new("import")
                .args(["-window", "root"])
                .arg(dir.join(format!("popover-{button}-{mode}.png")))
                .status()
                .expect("import");
            assert!(status.success(), "screenshot failed");
        }
        tool.widget::<gtk::MenuButton>(button).popdown();
    }
    click(&tool, "rename");
    Harness::pump(Duration::from_millis(500));
    shot("applied");
    tool.widget::<gtk::Button>("results").emit_clicked();
    Harness::pump(Duration::from_millis(500));
    shot("results-dialog");
    h.press(&["Escape"]);
    click(&tool, "undo");
    Harness::pump(Duration::from_millis(500));
    shot("undone");
    // Under way, with its progress window, and cancelled.
    let gate = GateVfs::install(&h.window.registry(), &h.left);
    gate.allow(4);
    tool.flush();
    tool.apply();
    h.wait("the fifth rename", &|| gate.waiting() == 5);
    shot("renaming");
    let operations = h.window.operations();
    h.wait("the progress window", &|| {
        operations.test_progress_window().is_some()
    });
    shot_of(&operations.test_progress_window().unwrap(), "progress");
    operations.test_click_progress_cancel();
    gate.allow(100);
    wait_idle(&tool);
    Harness::pump(Duration::from_millis(500));
    shot("cancelled");
    click(&tool, "undo");
    h.window.registry().unregister(&Location::local(&h.left));
    crate::tests::test_input::resize_shown_window(&h.window, 480, 700);
    Harness::pump(Duration::from_millis(700));
    shot("narrow");
    add_step(&tool);
    tool.widget::<adw::ComboRow>("case_mode").set_selected(3);
    tool.widget::<adw::SwitchRow>("search_extension")
        .set_active(true);
    Harness::pump(Duration::from_millis(500));
    shot("narrow-full");
    // A window of its own, with compact density.
    crate::window::inline_host::close(&h.window, multi_rename::PAGE_ID);
    Harness::pump(Duration::from_millis(300));
    let mut windows = h.window.config_snapshot().tool_windows;
    windows.multi_rename = lcmd_core::ViewerOpenIn::SeparateWindow;
    h.window
        .save_config_setting("tool_windows", &windows)
        .unwrap();
    h.window.add_css_class("compact");
    drop(tool);
    let tool = h.open_tool();
    let window = tool
        .content()
        .root()
        .and_downcast::<gtk::Window>()
        .expect("a window");
    window.add_css_class("compact");
    set_text(&tool, "name_mask", "Alps-[C]");
    tool.flush();
    shot_of(&window, "own-window-compact");
}

/// A list so large that its preview is built on a worker thread, renamed
/// once with `x_[C]` in the preview.
fn large_previewed(name: &str) -> (Harness, Rc<Tool>) {
    let names: Vec<String> = (0..2100).map(|n| format!("f{n:04}.txt")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let h = Harness::new(name, &refs);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[C]");
    h.wait("the preview", &|| {
        tool.preview()[0].1 == "x_001.txt" && tool.can_rename()
    });
    (h, tool)
}

/// Rename asked for while there is no preview of the current rules renames
/// nothing and says why.
fn assert_rename_waits(h: &Harness, tool: &Rc<Tool>) {
    apply(tool);
    assert!(
        h.names().contains(&"f0000.txt".to_owned()),
        "renamed too early"
    );
    assert!(!tool.can_rename());
    let status = tool.widget::<gtk::Label>("status").text();
    assert_eq!(status, "Updating the preview…");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_large_list_is_not_renamed_by_the_preview_before_an_edit() {
    let (h, tool) = large_previewed("mredit");
    set_text(&tool, "name_mask", "y_[C]");
    assert_rename_waits(&h, &tool);
    // The request is not kept for later.
    h.wait("the new preview", &|| {
        tool.preview()[0].1 == "y_001.txt" && tool.can_rename()
    });
    assert!(h.names().contains(&"f0000.txt".to_owned()));
    apply(&tool);
    let names = h.names();
    assert!(names.contains(&"y_001.txt".to_owned()));
    assert!(
        !names
            .iter()
            .any(|name| name.starts_with("x_") || name.starts_with('f'))
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_large_list_is_not_renamed_in_the_order_before_a_move() {
    let (h, tool) = large_previewed("mrorder");
    tool.select_item(1);
    tool.move_item(true);
    assert_rename_waits(&h, &tool);
    h.wait("the new order", &|| {
        tool.preview()[0].0 == "f0001.txt" && tool.can_rename()
    });
    std::fs::write(h.left.join("f0001.txt"), "second").unwrap();
    apply(&tool);
    let first = std::fs::read_to_string(h.left.join("x_001.txt")).unwrap();
    assert_eq!(first, "second");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_large_list_is_not_renamed_while_a_later_edit_is_being_built() {
    let (h, tool) = large_previewed("mrstale");
    // One build is on its way when the mask changes again.
    set_text(&tool, "name_mask", "y_[C]");
    tool.flush();
    set_text(&tool, "name_mask", "z_[C]");
    assert_rename_waits(&h, &tool);
    h.wait("the last preview", &|| {
        tool.preview()[0].1 == "z_001.txt" && tool.can_rename()
    });
    apply(&tool);
    let names = h.names();
    assert!(names.contains(&"z_001.txt".to_owned()));
    assert!(!names.iter().any(|name| name.starts_with("y_")));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_preview_that_failed_to_build_says_so_and_the_next_edit_retries() {
    let (h, tool) = large_previewed("mrfailed");
    set_text(&tool, "name_mask", "y_[C]");
    tool.fail_build();
    let status = tool.widget::<gtk::Label>("status");
    assert_eq!(status.text(), "The preview could not be built");
    apply(&tool);
    assert!(h.names().contains(&"f0000.txt".to_owned()));
    assert!(!tool.can_rename());
    set_text(&tool, "name_mask", "z_[C]");
    h.wait("the retried preview", &|| {
        tool.preview()[0].1 == "z_001.txt" && tool.can_rename()
    });
}

// ----- photo, music and video details -----

fn photo() -> Vec<u8> {
    media_files::jpeg(Some("2024:05:06 07:08:09"), "Lcmd Optics", "Test Cam 1")
}

fn song(title: &str, track: u32) -> Vec<u8> {
    media_files::flac(&[
        &format!("TITLE={title}"),
        "ARTIST=AC/DC",
        &format!("TRACKNUMBER={track}"),
    ])
}

fn reads() -> usize {
    tests_hook::READS.load(Ordering::SeqCst)
}

fn status(tool: &Tool) -> String {
    tool.widget::<gtk::Label>("status").text().to_string()
}

/// Waits until the preview of the current rules is on screen and can be
/// applied.
fn wait_names(h: &Harness, tool: &Rc<Tool>, expected: &[&str]) {
    h.wait("the preview with details", &|| {
        tool.can_rename() && new_names(tool) == expected
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_photo_is_renamed_to_its_date_taken() {
    let h = Harness::with_contents(
        "mrphoto",
        &[("IMG_0001.jpg", photo()), ("notes.txt", b"text".to_vec())],
    );
    let tool = h.open_tool();
    assert_eq!(reads(), 0, "nothing is read before a rule needs it");
    choose_preset(&tool, "Sample: photos by date taken");
    wait_names(&h, &tool, &["2024-05-06 07.08.09.jpg", "notes.txt"]);
    assert_eq!(tool.preview()[1].2, "This file has no date taken");
    assert!(
        status(&tool).contains("1 keeps its name for lack of a value"),
        "{}",
        status(&tool)
    );
    assert_eq!(reads(), 2);
    // Each file is read once while the tool is open.
    set_text(&tool, "name_mask", "[=media.camera_model ?? \"x\"]-[N]");
    tool.flush();
    wait_names(&h, &tool, &["Test Cam 1-IMG_0001.jpg", "x-notes.txt"]);
    set_text(&tool, "name_mask", "[=media.date_taken:Y-M-D]");
    tool.flush();
    wait_names(&h, &tool, &["2024-05-06.jpg", "notes.txt"]);
    assert_eq!(reads(), 2);
    click(&tool, "rename");
    assert_eq!(h.names(), ["2024-05-06.jpg", "notes.txt"]);
    assert_eq!(reads(), 2);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_song_is_renamed_to_track_and_title() {
    let h = Harness::with_contents(
        "mrsong",
        &[
            ("a.flac", song("Morning", 3)),
            ("b.flac", song("../Night", 4)),
        ],
    );
    let tool = h.open_tool();
    choose_preset(&tool, "Sample: music as track - title");
    // The tag cannot move the file elsewhere.
    wait_names(&h, &tool, &["03 - Morning.flac", "04 - -Night.flac"]);
    set_text(&tool, "name_mask", "[=media.artist]");
    tool.flush();
    h.wait("the artist", &|| new_names(&tool)[0] == "AC-DC.flac");
    set_text(&tool, "name_mask", "[=media.track:2] - [=media.title]");
    tool.flush();
    wait_names(&h, &tool, &["03 - Morning.flac", "04 - -Night.flac"]);
    click(&tool, "rename");
    assert_eq!(h.names(), ["03 - Morning.flac", "04 - -Night.flac"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn rules_without_media_read_nothing() {
    let h = Harness::with_contents("mrnoread", &[("a.flac", song("Morning", 3))]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "[N]-[C]");
    tool.flush();
    wait_names(&h, &tool, &["a-001.flac"]);
    set_text(&tool, "name_mask", "[media]");
    tool.flush();
    Harness::pump(Duration::from_millis(300));
    assert_eq!(reads(), 0);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn rename_waits_for_the_details_and_applies_the_latest_rules() {
    let h = Harness::with_contents(
        "mrwait",
        &[("a.flac", song("Morning", 3)), ("b.flac", song("Night", 4))],
    );
    let tool = h.open_tool();
    tests_hook::DELAY_MS.store(1500, Ordering::SeqCst);
    set_text(&tool, "name_mask", "x-[N]");
    tool.flush();
    assert!(tool.can_rename());
    set_text(&tool, "name_mask", "[=media.title]");
    let waits = |tool: &Rc<Tool>| {
        apply(tool);
        assert_eq!(h.names(), ["a.flac", "b.flac"], "renamed too early");
        assert!(!tool.can_rename());
    };
    // Before the preview is rebuilt, and while the files are read.
    waits(&tool);
    assert!(
        status(&tool).starts_with("Reading file details: 0 of 2"),
        "{}",
        status(&tool)
    );
    set_text(&tool, "name_mask", "y-[=media.title]");
    waits(&tool);
    wait_names(&h, &tool, &["y-Morning.flac", "y-Night.flac"]);
    assert_eq!(reads(), 2, "one read, not one per edit");
    apply(&tool);
    assert_eq!(h.names(), ["y-Morning.flac", "y-Night.flac"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn reading_stops_when_no_rule_needs_it_or_the_tool_closes() {
    let h = Harness::with_contents("mrcancel", &[("a.flac", song("Morning", 3))]);
    let tool = h.open_tool();
    tests_hook::DELAY_MS.store(60_000, Ordering::SeqCst);
    set_text(&tool, "name_mask", "[=media.title]");
    tool.flush();
    assert!(status(&tool).starts_with("Reading file details"));
    assert!(tool.is_reading());
    // A mask being typed does not stop it.
    set_text(&tool, "name_mask", "[=media.title");
    tool.flush();
    assert!(tool.is_reading());
    assert!(!status(&tool).starts_with("Reading"), "{}", status(&tool));
    set_text(&tool, "name_mask", "x-[N]");
    tool.flush();
    assert!(!tool.is_reading());
    wait_names(&h, &tool, &["x-a.flac"]);
    Harness::pump(Duration::from_millis(300));
    assert_eq!(reads(), 0);
    set_text(&tool, "name_mask", "[=media.title]");
    tool.flush();
    let cancel = tool.reading_token().expect("reading");
    crate::window::inline_host::close(&h.window, multi_rename::PAGE_ID);
    drop(tool);
    h.wait("the read to be stopped", &|| cancel.is_cancelled());
    assert_eq!(reads(), 0);
}

/// Reads 2000 files while the main loop keeps running, and reports the times.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn two_thousand_files_are_read_while_the_window_stays_usable() {
    let photo = photo();
    let song = song("Morning", 3);
    let names: Vec<String> = (0..2000)
        .map(|n| format!("f{n:04}.{}", if n % 2 == 0 { "jpg" } else { "flac" }))
        .collect();
    let files: Vec<(&str, Vec<u8>)> = names
        .iter()
        .enumerate()
        .map(|(n, name)| {
            let contents = if n % 2 == 0 { &photo } else { &song };
            (name.as_str(), contents.clone())
        })
        .collect();
    let h = Harness::with_contents("mrmany", &files);
    let tool = h.open_tool();
    let longest = Rc::new(std::cell::Cell::new(Duration::ZERO));
    let last = Rc::new(std::cell::Cell::new(Instant::now()));
    let beat = {
        let (longest, last) = (Rc::clone(&longest), Rc::clone(&last));
        glib::timeout_add_local(Duration::from_millis(5), move || {
            let now = Instant::now();
            longest.set(longest.get().max(now - last.replace(now)));
            glib::ControlFlow::Continue
        })
    };
    let start = Instant::now();
    last.set(start);
    set_text(
        &tool,
        "name_mask",
        "[C:4]-[=media.title ?? media.camera_model]",
    );
    h.wait("2000 files", &|| tool.can_rename());
    let read = start.elapsed();
    let gap = longest.get();
    let start = Instant::now();
    last.set(start);
    longest.set(Duration::ZERO);
    set_text(&tool, "name_mask", "[C:4]_[=media.width ?? 0]");
    h.wait("the cached preview", &|| {
        tool.can_rename() && new_names(&tool)[0] == "0001_3.jpg"
    });
    // Written directly: the harness captures `eprintln!`.
    let _ = writeln!(
        std::io::stderr(),
        "2000 files: read and previewed in {read:?} (longest main loop gap {gap:?}); \
         preview from the cache in {:?} (gap {:?})",
        start.elapsed(),
        longest.get()
    );
    beat.remove();
    assert_eq!(reads(), 2000);
    assert!(gap < Duration::from_secs(1), "{gap:?}");
}

/// With `LCMD_SHOT_DIR` set, saves the preview and the insert menu, normal
/// and narrow, in light and dark.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn multi_rename_media_screenshots() {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
        return;
    };
    let h = Harness::with_contents(
        "mrmediashot",
        &[
            ("IMG_0412.jpg", photo()),
            ("track1.flac", song("Morning", 3)),
            ("track2.flac", song("Night", 4)),
            ("notes.txt", b"text".to_vec()),
        ],
    );
    let tool = h.open_tool();
    for (width, height, size) in [(1100, 760, "normal"), (360, 720, "narrow")] {
        crate::tests::test_input::resize_shown_window(&h.window, width, height);
        set_text(&tool, "name_mask", "[=media.track:2] - [=media.title]");
        tool.flush();
        h.wait("the preview", &|| tool.can_rename());
        for (mode, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            Harness::pump(Duration::from_millis(600));
            shoot_screen(&dir.join(format!("preview-{size}-{mode}.png")));
            tool.widget::<gtk::MenuButton>("name_insert").popup();
            Harness::pump(Duration::from_millis(500));
            // The fourth group: "Photo, music and video".
            h.press(&["Down", "Down", "Down", "Return"]);
            Harness::pump(Duration::from_millis(600));
            shoot_screen(&dir.join(format!("menu-{size}-{mode}.png")));
            tool.widget::<gtk::MenuButton>("name_insert").popdown();
            Harness::pump(Duration::from_millis(300));
        }
        let _ = writeln!(
            std::io::stderr(),
            "{size}: window {}x{}",
            h.window.width(),
            h.window.height()
        );
    }
}

fn shoot_screen(path: &std::path::Path) {
    let status = std::process::Command::new("import")
        .args(["-window", "root"])
        .arg(path)
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// Every entry of the "+" menu is a valid mask, and the photo, music and video
/// group offers every value.
#[test]
fn the_insert_menu_offers_valid_placeholders() {
    let engine = lcmd_core::script::ScriptEngine::new();
    for (_, tokens) in multi_rename::PLACEHOLDERS {
        for (_, token) in *tokens {
            // `|` marks the cursor: the expression there is still to be typed.
            if !token.contains('|') {
                lcmd_core::rename::Mask::compile(&engine, token).expect(token);
            }
        }
    }
    let (_, media) = multi_rename::PLACEHOLDERS
        .iter()
        .find(|(title, _)| *title == "Photo, music and video")
        .expect("the group");
    for field in lcmd_core::metadata::MediaField::ALL {
        let name = format!("[=media.{}", field.key());
        assert!(
            media.iter().any(|(_, token)| token.starts_with(&name)),
            "{name}"
        );
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_replacement_naming_a_missing_group_is_warned_about() {
    let h = Harness::new("mrgroups", &["a.txt"]);
    let tool = h.open_tool();
    tool.widget::<gtk::ToggleButton>("regex").set_active(true);
    set_text(&tool, "search", "(a)");
    set_text(&tool, "replace", "$1_old");
    tool.flush();
    let warning = tool.widget::<gtk::Label>("search_warning");
    assert!(warning.is_visible());
    assert!(warning.text().contains("${1}_old"), "{}", warning.text());
    let replace = tool.widget::<gtk::Entry>("replace");
    assert!(replace.has_css_class("warning"));
    // The text is the user's: it stays.
    assert_eq!(replace.text(), "$1_old");
    if let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) {
        for (mode, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            Harness::pump(Duration::from_millis(700));
            crate::devtools::window_texture(h.window.upcast_ref::<gtk::Window>())
                .expect("a texture of the window")
                .save_to_png(dir.join(format!("missing-group-{mode}.png")))
                .expect("save");
        }
    }

    set_text(&tool, "replace", "${1}_old");
    tool.flush();
    assert!(!warning.is_visible(), "{}", warning.text());
    assert!(!replace.has_css_class("warning"));
    assert_eq!(new_names(&tool), ["a_old.txt"]);

    // A step that is not shown is named.
    set_text(&tool, "replace", "$2");
    add_step(&tool);
    tool.flush();
    assert!(warning.is_visible());
    assert!(warning.text().starts_with("Step 1,"), "{}", warning.text());
    assert!(!replace.has_css_class("warning"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn multi_rename_on_the_parent_row_says_why_it_does_not_open() {
    let h = Harness::new("mrparent", &["a.txt"]);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    let panel = h.window.panel(Side::Left);
    panel.selection().set_selected(0);
    Harness::pump(Duration::from_millis(200));
    assert!(panel.selected_entry().is_none(), "the cursor is on ..");
    h.window.operations().multi_rename();
    Harness::pump(Duration::from_millis(300));
    assert!(multi_rename::current().is_none());
    h.wait("the reason", &|| {
        find_label(h.window.upcast_ref(), "parent folder")
    });
}

fn find_label(widget: &gtk::Widget, part: &str) -> bool {
    if widget
        .downcast_ref::<gtk::Label>()
        .is_some_and(|label| label.text().contains(part))
    {
        return true;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if find_label(&current, part) {
            return true;
        }
        child = current.next_sibling();
    }
    false
}

// ----- a disk or server that does not answer -----

impl Harness {
    /// The menu text of Undo.
    fn undo_items(&self) -> Option<usize> {
        self.window.operations().test_undo_items()
    }

    fn undo(&self) {
        gtk::prelude::ActionGroupExt::activate_action(&self.window, "undo", None);
    }
}

/// Whether the main loop has turns while it is pumped for a moment.
fn window_responds() -> bool {
    let turns = Rc::new(std::cell::Cell::new(0));
    let count = turns.clone();
    let source = glib::timeout_add_local(Duration::from_millis(10), move || {
        count.set(count.get() + 1);
        glib::ControlFlow::Continue
    });
    let start = Instant::now();
    Harness::pump(Duration::from_millis(200));
    source.remove();
    turns.get() >= 3 && start.elapsed() < Duration::from_secs(5)
}

/// The window works while a rename waits for the disk; after a second there is
/// the progress window, and what was renamed before Cancel can be undone.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_rename_that_hangs_leaves_the_window_working_and_can_be_cancelled() {
    let h = Harness::new("mrhang", &["a.txt", "b.txt", "c.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[N]");
    assert_eq!(new_names(&tool)[0], "x_a.txt");
    let gate = GateVfs::install(&h.window.registry(), &h.left);
    let operations = h.window.operations();
    tool.apply();
    h.wait("the first rename", &|| gate.waiting() == 1);
    assert!(window_responds());
    assert_eq!(status(&tool), "Renaming…");
    assert!(!tool.can_rename());
    for id in ["undo", "results", "stack", "tools"] {
        assert!(!tool.widget::<gtk::Widget>(id).is_sensitive(), "{id}");
    }
    // Neither a second rename nor an undo starts.
    tool.apply();
    tool.undo();
    operations.undo_multi_rename();
    assert_eq!(operations.job_count(), 1);

    h.wait("the progress window", &|| {
        operations.test_progress_window().is_some()
    });
    gate.allow(1);
    h.wait("the second rename", &|| gate.waiting() == 2);
    operations.test_click_progress_cancel();
    gate.allow(1);
    wait_idle(&tool);
    assert_eq!(h.names(), ["c.txt", "x_a.txt", "x_b.txt"]);
    assert_eq!(
        tool.widget::<adw::Banner>("banner").title(),
        "Renamed 2 of 3 items."
    );
    let states: Vec<String> = tool.preview().into_iter().map(|row| row.2).collect();
    assert_eq!(states, ["Renamed", "Renamed", "Not renamed"]);
    assert_eq!(h.undo_items(), Some(2));
    h.wait("the new listing", &|| {
        h.window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == "x_b.txt")
    });

    // The undo waits for the disk in the same way, and is cancelled as well.
    tool.undo();
    h.wait("the first way back", &|| gate.waiting() == 3);
    assert!(window_responds());
    assert_eq!(status(&tool), "Undoing the rename…");
    h.undo();
    assert_eq!(operations.job_count(), 1, "one undo at a time");
    h.wait("the progress of the undo", &|| {
        operations.test_progress_window().is_some()
    });
    operations.test_click_progress_cancel();
    gate.allow(1);
    wait_idle(&tool);
    assert_eq!(h.names().len(), 3);
    assert_eq!(h.undo_items(), Some(1));
    assert_eq!(
        status(&tool),
        "The undo was cancelled: 1 item is still renamed"
    );
    // Undo in the panels finishes it, and the tool can be used again.
    gate.allow(10);
    h.undo();
    h.wait("the rest of the undo", &|| operations.job_count() == 0);
    assert_eq!(h.names(), ["a.txt", "b.txt", "c.txt"]);
    assert_eq!(h.undo_items(), None);
    assert!(tool.can_rename());
}

/// Closing the tool leaves its rename running; quitting asks first.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_rename_goes_on_when_the_tool_is_closed() {
    let h = Harness::new("mrclose", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    set_text(
        &tool,
        "name_mask",
        "[=if index == 0 { \"b\" } else { \"a\" }]",
    );
    assert_eq!(new_names(&tool), ["b.txt", "a.txt"]);
    let gate = GateVfs::install(&h.window.registry(), &h.left);
    let operations = h.window.operations();
    tool.apply();
    h.wait("the rename", &|| gate.waiting() == 1);
    drop(tool);
    crate::window::inline_host::close(&h.window, multi_rename::PAGE_ID);
    Harness::pump(Duration::from_millis(300));
    assert!(multi_rename::current().is_none());
    assert_eq!(operations.job_count(), 1);
    // The harness has one window: closing it would quit.
    assert!(!crate::window::quit::may_close(&h.window), "it asks");
    let question = h.window.visible_dialog().expect("the question");
    question.force_close();
    Harness::pump(Duration::from_millis(300));
    gate.allow(10);
    h.wait("the end", &|| operations.job_count() == 0);
    let text = |name: &str| std::fs::read_to_string(h.left.join(name)).unwrap();
    assert_eq!(
        (text("a.txt").as_str(), text("b.txt").as_str()),
        ("b.txt", "a.txt")
    );
    assert_eq!(h.undo_items(), Some(2));
    h.undo();
    h.wait("the undo", &|| operations.job_count() == 0);
    assert_eq!(
        (text("a.txt").as_str(), text("b.txt").as_str()),
        ("a.txt", "b.txt")
    );
}

/// A rename that fails is taken back, says so once and can be tried again.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_rename_that_fails_is_taken_back_and_editing_goes_on() {
    let h = Harness::new("mrfails", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[N]");
    assert!(new_names(&tool).len() == 2 && tool.can_rename());
    let gate = GateVfs::install(&h.window.registry(), &h.left);
    gate.allow(1);
    tool.apply();
    h.wait("the second rename", &|| gate.waiting() == 2);
    std::fs::remove_file(h.left.join("b.txt")).unwrap();
    gate.allow(10);
    wait_idle(&tool);
    assert_eq!(h.names(), ["a.txt"]);
    assert_eq!(h.undo_items(), None);
    assert!(status(&tool).contains("b.txt"), "{}", status(&tool));
    assert!(tool.widget::<gtk::Widget>("stack").is_sensitive());
    assert!(!tool.widget::<gtk::Button>("undo").is_sensitive());
}

/// The preview asks the disk, too: one that does not answer holds nothing up.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_preview_that_hangs_leaves_the_window_working() {
    let h = Harness::new("mrpreviewhang", &["a.txt", "b.txt"]);
    let tool = h.open_tool();
    tests_hook::GRACE_MS.store(50, Ordering::SeqCst);
    let gate = GateVfs::install(&h.window.registry(), &h.left);
    gate.hold_info(true);
    set_text(&tool, "name_mask", "x_[N]");
    tool.flush();
    assert!(window_responds());
    assert_eq!(status(&tool), "Updating the preview…");
    assert!(!tool.can_rename());
    // An edit meanwhile is shown in the end.
    set_text(&tool, "name_mask", "y_[N]");
    tool.flush();
    assert!(window_responds());
    gate.hold_info(false);
    h.wait("the preview", &|| {
        tool.can_rename() && tool.preview()[0].1 == "y_a.txt"
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn ctrl_z_takes_the_newer_of_a_rename_and_a_removed_preset() {
    let h = Harness::new("mrundoorder", &["a.txt"]);
    let tool = h.open_tool();
    set_text(&tool, "name_mask", "x_[N]");
    let kept = || {
        let rename = h.window.config_snapshot().rename;
        rename.preset_names().contains(&"Pre")
    };
    let press = || {
        tool.focus_list();
        Harness::pump(Duration::from_millis(200));
        let status = crate::tests::test_input::command("send_keys")
            .arg("Control_L+z")
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Harness::pump(Duration::from_millis(300));
        wait_idle(&tool);
    };

    // The preset goes first, then the rename: the rename is undone first.
    tool.save_preset_named("Pre").unwrap();
    tool.delete_preset_named("Pre").unwrap();
    click(&tool, "rename");
    assert_eq!(h.names(), ["x_a.txt"]);
    press();
    h.wait("the rename undone", &|| h.names() == ["a.txt"]);
    assert!(!kept(), "the preset is older than the rename");
    press();
    h.wait("the preset back", &kept);

    // The other way round: the preset first, the files stay renamed.
    click(&tool, "rename");
    assert_eq!(h.names(), ["x_a.txt"]);
    tool.delete_preset_named("Pre").unwrap();
    press();
    h.wait("the preset back", &kept);
    assert_eq!(h.names(), ["x_a.txt"]);
}
