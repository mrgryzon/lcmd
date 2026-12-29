//! GUI tests of refused names: the reason at the field while a name is typed
//! (New folder, inline rename) and the question about a name the destination
//! cannot hold.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display,
//! with `XDG_DATA_HOME` isolated.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::platform::cannot_recycle::CannotRecycle;
use lcmd_core::{Answer, AppState, JobQuestion, Location, Msg, NameRules, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while !done() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        lcmd_gio::trash::prefer_system_trash();
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let application = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let data_home =
            PathBuf::from(std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME required"));
        assert!(
            !data_home.as_os_str().is_empty() && !data_home.ends_with(".local/share"),
            "XDG_DATA_HOME must be isolated"
        );
        let root = data_home.join(format!("{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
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
        window.set_default_size(1100, 700);
        window.present();
        Self { window, root, left }
    }

    #[allow(clippy::unused_self)]
    fn wait(&self, done: &dyn Fn() -> bool) -> bool {
        pump(PATIENCE_SECS, done)
    }

    fn select(&self, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        let panel = self.window.panel(Side::Left);
        let selection = panel.selection();
        let object_name = |index: u32| {
            selection
                .item(index)
                .and_downcast::<crate::panel::entry_object::EntryObject>()
                .and_then(|object| object.entry())
                .map(|entry| entry.name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        assert!(
            pump(PATIENCE_SECS, &|| (0..selection.n_items())
                .any(|index| object_name(index) == name)),
            "{name} is not listed"
        );
        let index = (0..selection.n_items())
            .find(|index| object_name(*index) == name)
            .unwrap();
        selection.set_selected(index);
        panel.focus_list();
        pump(1, &|| false);
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn idle(&self) -> bool {
        self.window.operations().test_jobs_idle()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The widget named `name` below `root`.
fn named<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, name: &str) -> Option<T> {
    let mut pending = vec![root.as_ref().clone()];
    while let Some(widget) = pending.pop() {
        if widget.widget_name() == name {
            return widget.downcast().ok();
        }
        pending.extend(std::iter::successors(
            widget.first_child(),
            gtk::Widget::next_sibling,
        ));
    }
    None
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_new_folder_name_is_refused_with_its_reason() {
    let h = Harness::new("namefield");
    std::fs::write(h.left.join("taken"), "x").unwrap();
    h.activate("refresh");
    h.select("taken");
    h.activate("mkdir");
    assert!(h.wait(&|| h.window.operations().test_form().is_some()));
    let form = h.window.operations().test_form().unwrap();
    let entry: gtk::Entry = named(&form, "mkdir-name").unwrap();
    let error: gtk::Label = named(&form, "mkdir-error").unwrap();
    let create: gtk::Button = named(&form, "mkdir-submit").unwrap();
    // Nothing typed yet: not scolded, but not confirmable.
    assert!(!error.get_visible() && !create.is_sensitive());
    for refused in ["taken", "a/..", ".."] {
        entry.set_text(refused);
        assert!(error.get_visible() && !create.is_sensitive(), "{refused}");
        assert!(!error.label().is_empty(), "{refused}");
    }
    entry.set_text(&"x".repeat(300));
    assert!(error.get_visible() && !create.is_sensitive());
    entry.set_text("fine");
    assert!(!error.get_visible() && create.is_sensitive());
    entry.set_text("");
    assert!(error.get_visible() && !create.is_sensitive());
    form.force_close();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_inline_editor_says_why_and_stays_open() {
    let h = Harness::new("nameinline");
    for name in ["a.txt", "b.txt"] {
        std::fs::write(h.left.join(name), name).unwrap();
    }
    h.activate("refresh");
    h.select("b.txt");
    h.activate("rename");
    let panel = h.window.panel(Side::Left);
    assert!(h.wait(&|| panel.editing_name_cell().is_some()));
    let editor = panel.editing_name_cell().unwrap();
    let line = panel.active_content().name_error();
    let problem = || line.is_mapped().then(|| line.label());
    editor.set_text("a.txt");
    assert!(h.wait(&|| problem().is_some()));
    editor.emit_activate();
    assert!(
        panel.editing_name_cell().is_some(),
        "Enter keeps the editor"
    );
    assert!(h.left.join("b.txt").exists());
    // A change of case only is a rename.
    editor.set_text("B.txt");
    assert!(h.wait(&|| problem().is_none()));
    editor.emit_activate();
    assert!(h.wait(&|| h.left.join("B.txt").exists() && h.idle()));
    // And again for the next edit.
    h.activate("refresh");
    h.select("B.txt");
    h.select("a.txt");
    h.activate("rename");
    assert!(h.wait(&|| panel.editing_name_cell().is_some()));
    let editor = panel.editing_name_cell().unwrap();
    editor.set_text("B.txt");
    assert!(h.wait(&|| problem().is_some()));
    assert!(panel.handle_editor_key(gtk::gdk::Key::Escape, gtk::gdk::ModifierType::empty()));
    assert!(h.wait(&|| panel.editing_name_cell().is_none() && problem().is_none()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn an_error_of_the_system_comes_back_to_the_new_folder_field() {
    let h = Harness::new("namesystem");
    h.activate("refresh");
    pump(1, &|| false);
    h.activate("mkdir");
    assert!(h.wait(&|| h.window.operations().test_form().is_some()));
    let form = h.window.operations().test_form().unwrap();
    let entry: gtk::Entry = named(&form, "mkdir-name").unwrap();
    entry.set_text("late/sub");
    // A file appears under the name after it was checked.
    std::fs::write(h.left.join("late"), "x").unwrap();
    named::<gtk::Button>(&form, "mkdir-submit")
        .unwrap()
        .emit_clicked();
    let again = || {
        let form = h.window.operations().test_form()?;
        let entry: gtk::Entry = named(&form, "mkdir-name")?;
        let error: gtk::Label = named(&form, "mkdir-error")?;
        (entry.text() == "late/sub" && error.get_visible()).then(|| error.label())
    };
    assert!(h.wait(&|| h.idle() && again().is_some()));
    assert!(!again().unwrap().is_empty());
}

fn refused_name(proposal: &str) -> JobQuestion {
    JobQuestion::InvalidName {
        src: Location::local("/src/a:b"),
        dst: Location::local("/dst/a:b"),
        reason: "“:” is not allowed".into(),
        proposal: proposal.into(),
        rules: NameRules::windows(),
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_question_about_a_refused_name_checks_and_applies_to_all() {
    let h = Harness::new("namequestion");
    let ask = || {
        let answer = h.window.operations().test_ask(1, &refused_name("a_b"));
        assert!(h.wait(&|| h.window.operations().test_question().is_some()));
        (h.window.operations().test_question().unwrap(), answer)
    };
    let respond = |question: crate::operations::QuestionDialog, response: &str| {
        question.emit_by_name::<()>("response", &[&response]);
        question.close();
        // The hook finds the dialog as long as anything holds it.
        drop(question);
        assert!(h.wait(&|| h.window.operations().test_question().is_none()));
    };

    let (question, answer) = ask();
    assert_eq!(question.default_response().as_deref(), Some("skip"));
    let entry: gtk::Entry = named(&question, "invalid-name-entry").unwrap();
    assert_eq!(entry.text(), "a_b");
    assert!(question.is_response_enabled("rename"));
    entry.set_text("still:bad");
    assert!(!question.is_response_enabled("rename"));
    entry.set_text("good");
    assert!(question.is_response_enabled("rename"));
    assert_eq!(question.default_response().as_deref(), Some("rename"));
    respond(question, "rename");
    assert_eq!(answer.try_recv().unwrap(), Answer::Rename("good".into()));

    for (response, expected) in [
        ("skip", Answer::Skip),
        ("rename", Answer::Rename("a_b".into())),
    ] {
        let (question, answer) = ask();
        let all: gtk::CheckButton = named(&question, "invalid-name-all").unwrap();
        all.set_active(true);
        respond(question, response);
        assert_eq!(
            answer.try_recv().unwrap(),
            Answer::ApplyToAll(Box::new(expected))
        );
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn what_the_recycle_bin_refuses_is_deleted_only_when_the_user_says_so() {
    let h = Harness::new("notrecyclable");
    let question = JobQuestion::NotRecyclable {
        files: vec![Location::local("/share/a.txt"), Location::local("/share/b")],
        count: 7,
        reason: CannotRecycle::NoBin,
    };
    for (response, expected) in [
        ("skip", Answer::Skip),
        ("delete", Answer::Delete),
        ("abort", Answer::Abort),
    ] {
        let answer = h.window.operations().test_ask(1, &question);
        assert!(h.wait(&|| h.window.operations().test_question().is_some()));
        let dialog = h.window.operations().test_question().unwrap();
        assert_eq!(dialog.default_response().as_deref(), Some("skip"));
        assert_eq!(
            dialog.response_appearance("delete"),
            adw::ResponseAppearance::Destructive
        );
        let body = dialog.body();
        for part in [
            "7 items",
            "no trash for this location",
            "a.txt",
            "and 5 more",
        ] {
            assert!(body.contains(part), "{part}: {body}");
        }
        crate::places::gui_tests::places_tests::screenshot("not-recyclable");
        dialog.emit_by_name::<()>("response", &[&response]);
        dialog.close();
        drop(dialog);
        assert!(h.wait(&|| h.window.operations().test_question().is_none()));
        assert_eq!(answer.try_recv().unwrap(), expected);
    }
}
