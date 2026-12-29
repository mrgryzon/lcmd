//! GUI test of the answers of the "already exists" question of Copy: the
//! actions of its drop-down, each picked in a real window (Overwrite if
//! smaller, Overwrite if larger, Rename existing with Undo, Resume, and the
//! refusal of a Resume that does not continue the source), and the answer
//! every action gives.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display,
//! with `XDG_DATA_HOME` isolated (the trash is never the user's).

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Answer, AppState, Blocked, ConflictOffers, JobQuestion, Location, Msg, Side};
use libadwaita as adw;

use crate::operations::QuestionDialog;
use crate::operations::conflict_choice::{choices_of, choose};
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
    right: PathBuf,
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
        Self {
            window,
            root,
            left,
            right,
        }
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

    /// F5 on `name` with the dialog's defaults; returns the question that the
    /// existing file in the right folder raises.
    fn copy_and_wait_for_question(&self, name: &str) -> QuestionDialog {
        self.select(name);
        self.activate("copy");
        assert!(self.wait(&|| self.window.operations().test_has_form()));
        self.window.operations().test_submit_form("Copy");
        assert!(self.wait(&|| self.window.operations().test_question().is_some()));
        self.window.operations().test_question().unwrap()
    }

    /// Gives `response` and waits until the job is done and the question is gone.
    fn answer(&self, question: &QuestionDialog, response: &str) {
        assert!(question.has_response(response), "{response} is offered");
        question.emit_by_name::<()>("response", &[&response]);
        question.close();
        assert!(self.wait(&|| self.idle() && self.window.operations().test_question().is_none()));
    }

    /// Picks `response` in the drop-down, clicks the button that is then named
    /// after it and waits for the job.
    fn pick(&self, question: &QuestionDialog, response: &str) {
        choose(question, response);
        action_button(question).emit_clicked();
        assert!(self.wait(&|| self.idle() && self.window.operations().test_question().is_none()));
    }

    /// Shows `question` and returns the dialog and the answer's channel.
    fn ask(&self, question: &JobQuestion) -> (QuestionDialog, std::sync::mpsc::Receiver<Answer>) {
        let answer = self.window.operations().test_ask(1, question);
        assert!(self.wait(&|| self.window.operations().test_question().is_some()));
        (self.window.operations().test_question().unwrap(), answer)
    }

    /// Closes an answered question; the next one is then the only one.
    fn gone(&self, question: QuestionDialog) {
        question.close();
        drop(question);
        assert!(self.wait(&|| self.window.operations().test_question().is_none()));
    }

    fn write(&self, folder: &Path, name: &str, bytes: &[u8]) {
        std::fs::write(folder.join(name), bytes).unwrap();
        // Let the panels see the new files before a copy is started.
        let left = self.window.panel(Side::Left);
        left.focus_list();
        self.activate("refresh");
        pump(1, &|| false);
    }

    #[allow(clippy::unused_self)]
    fn read(&self, folder: &Path, name: &str) -> Vec<u8> {
        std::fs::read(folder.join(name)).unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The third button of the question, after Abort and Skip.
fn action_button(question: &QuestionDialog) -> gtk::Button {
    let mut found = Vec::new();
    descendants(question.upcast_ref(), &mut found, &|widget| {
        widget
            .downcast_ref::<gtk::Button>()
            .is_some_and(|button| button.child().is_some_and(|child| child.is::<gtk::Stack>()))
    });
    assert_eq!(found.len(), 1);
    found.pop().and_downcast().unwrap()
}

/// What the button that carries out the action reads.
fn action_label(question: &QuestionDialog) -> String {
    action_button(question)
        .child()
        .and_downcast::<gtk::Stack>()
        .and_then(|labels| labels.visible_child())
        .and_downcast::<gtk::Label>()
        .unwrap()
        .text()
        .into()
}

fn part<W: IsA<gtk::Widget>>(question: &QuestionDialog, name: &str) -> W {
    let mut found = Vec::new();
    descendants(question.upcast_ref(), &mut found, &|widget| {
        widget.widget_name() == name
    });
    found.pop().and_downcast().unwrap()
}

/// `len` bytes that differ along the file.
fn data(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from(index % 241).unwrap())
        .collect()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn each_new_answer_of_the_already_exists_question_works_in_the_window() {
    let h = Harness::new("conflictanswers");
    let (left, right) = (h.left.clone(), h.right.clone());

    // The buttons: the safe answer is the default, the new ones are offered;
    // Resume only for a smaller file that is the beginning of the source.
    h.write(&left, "smaller.txt", b"0123456789");
    h.write(&right, "smaller.txt", b"01");
    let question = h.copy_and_wait_for_question("smaller.txt");
    assert_eq!(question.heading().as_deref(), Some("File already exists"));
    assert_eq!(
        choices_of(&question),
        [
            "overwrite",
            "newer",
            "smaller",
            "larger",
            "same",
            "resume",
            "rename",
            "rename_existing"
        ]
    );
    assert!(question.has_response("abort") && question.has_response("skip"));
    // A partial copy: Resume is preselected; Enter still skips.
    assert_eq!(action_label(&question), "Resume");
    assert_eq!(question.default_response().as_deref(), Some("skip"));
    // Overwrite if smaller: the target (2 bytes) is smaller than the source.
    h.pick(&question, "smaller");
    assert_eq!(h.read(&right, "smaller.txt"), b"0123456789");

    // Overwrite if larger on a target that is larger; no Resume then.
    h.write(&left, "larger.txt", b"abc");
    h.write(&right, "larger.txt", b"abcdefgh");
    let question = h.copy_and_wait_for_question("larger.txt");
    assert!(!choices_of(&question).contains(&"resume".to_owned()));
    assert_eq!(action_label(&question), "Overwrite");
    h.pick(&question, "larger");
    assert_eq!(h.read(&right, "larger.txt"), b"abc");

    // The same size: both size rules skip.
    h.write(&left, "same.txt", b"new");
    h.write(&right, "same.txt", b"old");
    for rule in ["smaller", "larger"] {
        let question = h.copy_and_wait_for_question("same.txt");
        h.pick(&question, rule);
        assert_eq!(h.read(&right, "same.txt"), b"old", "{rule}");
    }

    // Rename existing: both files are kept; Undo puts both back.
    h.write(&left, "both.txt", b"new content");
    h.write(&right, "both.txt", b"old");
    let question = h.copy_and_wait_for_question("both.txt");
    h.pick(&question, "rename_existing");
    assert_eq!(h.read(&right, "both.txt"), b"new content");
    assert_eq!(h.read(&right, "both (2).txt"), b"old");
    h.activate("undo");
    assert!(h.wait(&|| {
        h.idle() && !right.join("both (2).txt").exists() && right.join("both.txt").exists()
    }));
    assert_eq!(h.read(&right, "both.txt"), b"old");

    // Resume: the rest of the source is appended to the partial copy.
    let full = data(300_000);
    h.write(&left, "resume.bin", &full);
    h.write(&right, "resume.bin", &full[..120_000]);
    let question = h.copy_and_wait_for_question("resume.bin");
    // Preselected.
    action_button(&question).emit_clicked();
    assert!(h.wait(&|| h.idle() && h.window.operations().test_question().is_none()));
    assert_eq!(h.read(&right, "resume.bin"), full);

    // A smaller file that is not the beginning of the source is refused, with
    // Overwrite as the way out.
    h.write(&left, "wrong.bin", &full);
    h.write(&right, "wrong.bin", &vec![9u8; 100_000]);
    let question = h.copy_and_wait_for_question("wrong.bin");
    assert_eq!(action_label(&question), "Resume");
    action_button(&question).emit_clicked();
    assert!(h.wait(&|| {
        h.window
            .operations()
            .test_question()
            .is_some_and(|other| other.heading().as_deref() == Some("Not a partial copy"))
    }));
    let refusal = h.window.operations().test_question().unwrap();
    assert!(refusal.has_response("skip") && refusal.has_response("overwrite"));
    assert_eq!(h.read(&right, "wrong.bin"), vec![9u8; 100_000]);
    h.answer(&refusal, "overwrite");
    assert_eq!(h.read(&right, "wrong.bin"), full);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn overwrite_if_newer_is_decided_for_each_file_of_a_folder() {
    let h = Harness::new("conflictfolders");
    let (left, right) = (h.left.clone(), h.right.clone());
    let dated = |path: PathBuf, seconds: u64| {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    };
    std::fs::create_dir_all(left.join("m/deep")).unwrap();
    std::fs::create_dir_all(right.join("m/deep")).unwrap();
    h.write(&left.join("m/deep"), "x", b"OLD");
    h.write(&left.join("m"), "one", b"new");
    h.write(&right.join("m/deep"), "x", b"newer");
    h.write(&right.join("m"), "one", b"older");
    dated(left.join("m/deep/x"), 1_550_000_000);
    dated(left.join("m/one"), 1_610_000_000);
    dated(right.join("m/deep/x"), 1_610_000_000);
    dated(right.join("m/one"), 1_550_000_000);
    // The date of the folders does not matter.
    dated(right.join("m"), 1_500_000_000);
    let question = h.copy_and_wait_for_question("m");
    assert_eq!(question.heading().as_deref(), Some("Folder already exists"));
    assert!(
        question.body().contains("for each file inside"),
        "{}",
        question.body()
    );
    assert!(!choices_of(&question).contains(&"resume".to_owned()));
    assert_eq!(action_label(&question), "Merge and overwrite");
    // A folder has a time and no size; nothing else reads like one.
    for side in rows_of(&question) {
        let info = side.subtitle().unwrap();
        let info = info.lines().nth(1).unwrap();
        assert!(info.starts_with("Modified "), "{info}");
    }
    h.pick(&question, "newer");
    assert_eq!(h.read(&right.join("m"), "one"), b"new");
    assert_eq!(h.read(&right.join("m/deep"), "x"), b"newer");
}

/// Whether the new name is taken is looked up off the main thread: the job
/// waits for the answer, and the window goes on.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_new_name_is_looked_up_off_the_main_thread_before_the_job_goes_on() {
    use std::sync::atomic::Ordering;

    use crate::operations::destination::HOLD;

    let h = Harness::new("conflictslow");
    let (left, right) = (h.left.clone(), h.right.clone());
    h.write(&left, "file.txt", b"new content");
    h.write(&right, "file.txt", b"old");
    let question = h.copy_and_wait_for_question("file.txt");
    choose(&question, "rename");
    let mut entries = Vec::new();
    descendants(question.upcast_ref(), &mut entries, &|widget| {
        widget.is::<gtk::Entry>()
    });
    let entry: gtk::Entry = entries.pop().and_downcast().unwrap();
    entry.set_text("free.txt");
    pump(1, &|| false);
    HOLD.store(true, Ordering::Relaxed);
    action_button(&question).emit_clicked();
    pump(2, &|| false);
    let waiting = !right.join("free.txt").exists() && !h.idle();
    HOLD.store(false, Ordering::Relaxed);
    assert!(waiting, "the job went on without the answer");
    assert!(h.wait(&|| h.idle() && right.join("free.txt").exists()));
    assert_eq!(h.read(&right, "free.txt"), b"new content");
}

/// The widgets below `widget` that match, in order.
fn descendants(
    widget: &gtk::Widget,
    found: &mut Vec<gtk::Widget>,
    wanted: &dyn Fn(&gtk::Widget) -> bool,
) {
    if wanted(widget) {
        found.push(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        descendants(&current, found, wanted);
        child = current.next_sibling();
    }
}

fn rows_of(question: &QuestionDialog) -> Vec<adw::ActionRow> {
    let mut rows = Vec::new();
    descendants(question.upcast_ref(), &mut rows, &|widget| {
        widget.is::<adw::ActionRow>()
    });
    rows.into_iter()
        .map(|row| row.downcast().unwrap())
        .collect()
}

fn press(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    pump(1, &|| false);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_file_row_of_the_conflict_question_is_one_tab_stop_and_its_path_can_be_copied() {
    let h = Harness::new("conflicttabs");
    let (left, right) = (h.left.clone(), h.right.clone());
    h.write(&left, "file.txt", b"new content");
    h.write(&right, "file.txt", b"old");
    let question = h.copy_and_wait_for_question("file.txt");
    pump(1, &|| false);
    let mut rows = Vec::new();
    descendants(question.upcast_ref(), &mut rows, &|widget| {
        widget.is::<adw::ActionRow>()
    });
    assert_eq!(rows.len(), 2);
    let source = left.join("file.txt").display().to_string();
    let target = right.join("file.txt").display().to_string();
    // Tab goes round the dialog, both ways, with one stop in each row.
    let root = question.root().expect("the question is shown");
    let focus = || gtk::prelude::RootExt::focus(&root).expect("the focus is not lost");
    let start = focus();
    for key in ["Tab", "Shift_L+Tab"] {
        let mut stops = Vec::new();
        for _ in 0..20 {
            press(&[key]);
            stops.push(focus());
            if stops.last() == Some(&start) {
                break;
            }
        }
        assert_eq!(stops.last(), Some(&start), "{key} comes round");
        for row in &rows {
            let inside: Vec<_> = stops
                .iter()
                .filter(|stop| *stop == row || stop.is_ancestor(row))
                .collect();
            assert_eq!(inside, [row], "{key}: stops in a row");
        }
    }

    for (row, path) in rows.iter().zip([&source, &target]) {
        assert_eq!(row.tooltip_text().as_deref(), Some(path.as_str()));
    }

    // The path is still selectable with the mouse, and Ctrl+C on the row
    // copies it.
    let mut labels = Vec::new();
    descendants(&rows[1], &mut labels, &|widget| {
        widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(gtk::Label::is_selectable)
    });
    assert_eq!(labels.len(), 1);
    assert!(!labels[0].can_focus());
    assert!(rows[1].grab_focus());
    pump(1, &|| false);
    press(&["Control_L+c"]);
    let copied = Rc::new(RefCell::new(None));
    let result = copied.clone();
    h.window
        .clipboard()
        .read_text_async(None::<&gio::Cancellable>, move |text| {
            result.replace(Some(text.ok().flatten().map(|text| text.to_string())));
        });
    assert!(h.wait(&|| copied.borrow().is_some()));
    assert_eq!(copied.borrow().clone().flatten(), Some(target));
    h.answer(&question, "skip");
}

/// F6 proposes the other folder and the item's name; when that name is taken
/// by a folder, the proposed move asks as any other, instead of moving the
/// folder inside the one that is there.
#[test]
#[ignore = "needs a display; run in its own process"]
fn f6_on_a_folder_that_exists_on_the_other_side_asks() {
    let harness = Harness::new("MoveOntoFolder");
    for (side, content) in [(&harness.left, "new"), (&harness.right, "old")] {
        std::fs::create_dir(side.join("m")).unwrap();
        std::fs::write(side.join("m/one"), content).unwrap();
    }
    harness.select("m");
    harness.activate("move");
    assert!(harness.wait(&|| harness.window.operations().test_has_form()));
    harness.window.operations().test_submit_form("Move");
    assert!(
        harness.wait(&|| harness.window.operations().test_question().is_some()
            || (harness.idle() && !harness.left.join("m").exists()))
    );
    let question = harness
        .window
        .operations()
        .test_question()
        .expect("asks about the folder that is there");
    harness.answer(&question, "skip");
    assert!(!harness.right.join("m/m").exists());
    assert_eq!(harness.read(&harness.right, "m/one"), b"old");
    assert_eq!(harness.read(&harness.left, "m/one"), b"new");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn moving_a_branch_view_with_a_folder_and_its_files_marked_moves_each_once() {
    let harness = Harness::new("MoveBranchNested");
    std::fs::create_dir(harness.left.join("sub")).unwrap();
    std::fs::write(harness.left.join("sub/deep"), "1").unwrap();
    std::fs::write(harness.left.join("top"), "2").unwrap();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::Refresh);
    harness.activate("branch-view");
    let listed = |count: usize| {
        let entries = harness.window.panel(Side::Left).entries();
        entries.len() == count
    };
    assert!(harness.wait(&|| matches!(
        harness.window.location(Side::Left),
        Location::Virtual { .. }
    ) && listed(3)));
    harness.activate("mark-all");
    harness.activate("move");
    assert!(harness.wait(&|| harness.window.operations().test_has_form()));
    harness.window.operations().test_submit_form("Move");
    assert!(
        harness.wait(&|| harness.window.operations().test_question().is_some()
            || (harness.idle() && !harness.left.join("top").exists()))
    );
    assert!(
        harness.window.operations().test_question().is_none(),
        "no file is reported as missing"
    );
    assert_eq!(harness.read(&harness.right, "sub/deep"), b"1");
    assert_eq!(harness.read(&harness.right, "top"), b"2");
}

const EVERYTHING: ConflictOffers = ConflictOffers {
    folders: false,
    sizes: true,
    rename_existing: true,
    resume: true,
    same: Some(false),
};

fn conflict(offers: ConflictOffers) -> JobQuestion {
    let meta = Some("5 bytes · Modified 1600000000 (Unix time)".to_owned());
    JobQuestion::Conflict {
        src: Location::local("/nowhere/source/a"),
        dst: Location::local("/nowhere/target/a"),
        src_meta: meta.clone(),
        dst_meta: meta,
        offers,
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn every_action_gives_its_answer_with_and_without_apply_to_all() {
    let h = Harness::new("conflictchoices");
    let taken = JobQuestion::NameTaken {
        src: Location::local("/nowhere/source/a"),
        dst: Location::local("/nowhere/target/a"),
        src_meta: None,
        dst_meta: None,
        why: Blocked::FileOverFolder,
    };
    let ask = |question: &JobQuestion| h.ask(question);
    let gone = |question: QuestionDialog| h.gone(question);
    let everything = EVERYTHING;
    let expected = [
        ("overwrite", "Overwrite", Answer::Overwrite),
        ("newer", "Overwrite if newer", Answer::OverwriteOlder),
        ("smaller", "Overwrite if smaller", Answer::OverwriteSmaller),
        ("larger", "Overwrite if larger", Answer::OverwriteLarger),
        ("same", "Skip if same size and date", Answer::SkipSame),
        ("resume", "Resume", Answer::Resume),
        ("rename", "Rename", Answer::Rename(String::new())),
        (
            "rename_existing",
            "Rename existing",
            Answer::RenameExisting(String::new()),
        ),
    ];
    for all in [false, true] {
        let wrap = |answer: Answer| {
            if all {
                Answer::ApplyToAll(Box::new(answer))
            } else {
                answer
            }
        };
        for (response, label, answer) in &expected {
            let (question, received) = ask(&conflict(everything));
            choose(&question, response);
            assert_eq!(action_label(&question), *label);
            assert_eq!(question.default_response().as_deref(), Some("skip"));
            let name: gtk::Entry = part(&question, "conflict-name");
            assert_eq!(name.is_sensitive(), response.starts_with("rename"));
            part::<gtk::CheckButton>(&question, "conflict-all").set_active(all);
            action_button(&question).emit_clicked();
            assert_eq!(received.try_recv().unwrap(), wrap(answer.clone()));
            gone(question);
        }
        let (question, received) = ask(&conflict(everything));
        part::<gtk::CheckButton>(&question, "conflict-all").set_active(all);
        question.emit_by_name::<()>("response", &[&"skip"]);
        assert_eq!(received.try_recv().unwrap(), wrap(Answer::Skip));
        gone(question);
        for (response, label, answer) in &expected[6..] {
            let (question, received) = ask(&taken);
            assert_eq!(choices_of(&question), ["rename", "rename_existing"]);
            choose(&question, response);
            assert_eq!(action_label(&question), *label);
            part::<gtk::CheckButton>(&question, "conflict-all").set_active(all);
            action_button(&question).emit_clicked();
            assert_eq!(received.try_recv().unwrap(), wrap(answer.clone()));
            gone(question);
        }
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_typed_name_counts_only_while_a_rename_is_chosen() {
    let h = Harness::new("conflictnames");
    let ask = |question: &JobQuestion| h.ask(question);
    let gone = |question: QuestionDialog| h.gone(question);
    let everything = EVERYTHING;

    // Only what the job can carry out is offered.
    let (question, _received) = ask(&conflict(ConflictOffers::default()));
    assert_eq!(choices_of(&question), ["overwrite", "newer", "rename"]);
    question.emit_by_name::<()>("response", &[&"abort"]);
    gone(question);

    // A typed name makes Enter rename, only as long as a rename is chosen, and
    // a name that cannot be used blocks the rename alone.
    let (question, received) = ask(&conflict(everything));
    let name: gtk::Entry = part(&question, "conflict-name");
    let button = action_button(&question);
    choose(&question, "rename_existing");
    name.set_text("other");
    assert_eq!(
        question.default_response().as_deref(),
        Some("rename_existing")
    );
    name.set_text("no/slash");
    assert!(!button.is_sensitive());
    choose(&question, "overwrite");
    assert!(
        button.is_sensitive(),
        "the name does not concern overwriting"
    );
    assert_eq!(question.default_response().as_deref(), Some("skip"));
    choose(&question, "rename");
    assert!(!button.is_sensitive());
    name.set_text("other");
    assert!(button.is_sensitive());
    assert_eq!(question.default_response().as_deref(), Some("rename"));
    part::<gtk::CheckButton>(&question, "conflict-all").set_active(true);
    button.emit_clicked();
    // A typed name is for this file only.
    assert_eq!(received.try_recv().unwrap(), Answer::Rename("other".into()));
    gone(question);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn overwrite_if_newer_is_chosen_and_given_with_the_keyboard() {
    let h = Harness::new("conflictkeys");
    let answer = h.window.operations().test_ask(
        1,
        &conflict(ConflictOffers {
            sizes: true,
            rename_existing: true,
            ..ConflictOffers::default()
        }),
    );
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    pump(1, &|| false);
    let root = question.root().expect("the question is shown");
    let focus = || gtk::prelude::RootExt::focus(&root).expect("the focus is not lost");
    let button = action_button(&question);
    let action: gtk::DropDown = part(&question, "conflict-action");
    // Skip has the focus at first.
    assert_eq!(focus().widget_name(), "skip");
    let tab_to = |wanted: &gtk::Widget| {
        for _ in 0..12 {
            if focus() == *wanted || focus().is_ancestor(wanted) {
                return;
            }
            press(&["Tab"]);
        }
        panic!("Tab does not reach {wanted:?}");
    };
    tab_to(action.upcast_ref());
    press(&["space"]);
    press(&["Down"]);
    press(&["Return"]);
    assert_eq!(action_label(&question), "Overwrite if newer");
    assert!(answer.try_recv().is_err(), "choosing answers nothing");
    tab_to(button.upcast_ref());
    press(&["Return"]);
    assert_eq!(answer.try_recv().unwrap(), Answer::OverwriteOlder);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn an_item_onto_itself_offers_a_new_name_only() {
    let h = Harness::new("conflictitself");
    for (why, expected) in [
        (Blocked::Itself, &["rename"][..]),
        (Blocked::FileOverFolder, &["rename", "rename_existing"][..]),
    ] {
        let (question, received) = h.ask(&JobQuestion::NameTaken {
            src: Location::local("/nowhere/source/a"),
            dst: Location::local("/nowhere/target/a"),
            src_meta: None,
            dst_meta: None,
            why,
        });
        assert_eq!(choices_of(&question), expected, "{why:?}");
        assert_eq!(question.default_response().as_deref(), Some("skip"));
        question.emit_by_name::<()>("response", &[&"skip"]);
        assert_eq!(received.try_recv().unwrap(), Answer::Skip);
        h.gone(question);
    }
}

fn find(widget: &gtk::Widget, wanted: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
    if wanted(widget) {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, wanted) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

/// Whether a label of `window` reads `text`.
fn shows(window: &LcmdWindow, text: &str) -> bool {
    find(window.upcast_ref(), &|widget| {
        widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == text)
    })
    .is_some()
}

/// What the user skipped is no failure: the message says what was done (nothing,
/// when everything was skipped), its Details is headed so, and a move's message still offers Undo.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn what_the_user_skips_does_not_make_a_job_incomplete() {
    let h = Harness::new("SkippedByAnswer");
    let shown = |text: &str| shows(&h.window, text);
    h.write(&h.left, "a", b"new");
    h.write(&h.left, "b", b"new");
    h.write(&h.right, "a", b"old");
    let question = h.copy_and_wait_for_question("a");
    h.answer(&question, "skip");
    assert!(h.wait(&|| shown("Nothing copied · 1 skipped (a)")));

    // Both marked and moved: one stays, the other goes and can come back.
    h.select("a");
    for name in ["a", "b"] {
        let entry = h
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .cloned()
            .unwrap();
        h.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
    }
    h.activate("move");
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.window.operations().test_submit_form("Move");
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    h.answer(&question, "skip");
    assert!(h.wait(&|| shown("Moved items · 1 skipped (a)")));
    let undo = find(h.window.upcast_ref(), &|widget| {
        widget
            .downcast_ref::<gtk::Button>()
            .is_some_and(|button| button.label().as_deref() == Some("Undo") && button.is_mapped())
    });
    assert!(undo.is_some(), "Undo is offered");
    assert_eq!(h.read(&h.left, "a"), b"new");
    assert!(h.right.join("b").exists());
}

/// "When files conflict" set to skip the same ones: a move asks about the file
/// that differs only, keeps the source of the skipped one and counts it.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_same_files_are_skipped_and_counted_as_preferences_say() {
    let h = Harness::new("SkipSameSetting");
    h.window
        .save_config_setting("file_ops.conflict_policy", &"skip_same")
        .unwrap();
    for (name, new, old) in [("a", "new", "old"), ("b", "newer", "old")] {
        h.write(&h.left, name, new.as_bytes());
        h.write(&h.right, name, old.as_bytes());
    }
    let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_hours(473_352);
    for file in [h.left.join("a"), h.right.join("a")] {
        std::fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
    h.select("a");
    for name in ["a", "b"] {
        let entry = h
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .cloned()
            .unwrap();
        h.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
    }
    h.activate("move");
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.window.operations().test_submit_form("Move");
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    // Chosen already: the question of the file that differs does not offer it.
    assert!(!choices_of(&question).contains(&"same".to_owned()));
    choose(&question, "overwrite");
    action_button(&question).emit_clicked();
    assert!(h.wait(&|| h.idle() && h.window.operations().test_question().is_none()));
    assert_eq!(h.read(&h.right, "a"), b"old");
    assert_eq!(h.read(&h.left, "a"), b"new");
    assert_eq!(h.read(&h.right, "b"), b"newer");
    assert!(!h.left.join("b").exists());
    assert!(h.wait(&|| shows(&h.window, "Moved items · 1 skipped (a)")));
}
