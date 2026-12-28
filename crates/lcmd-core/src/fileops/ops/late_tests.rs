//! What another program does at the target while a copy or move runs: a name
//! that was free is taken when the item is to get it, or the target folder is
//! gone or another one. Nothing is replaced unasked and nothing lands elsewhere.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tempfile::{TempDir, tempdir};

use super::CopyOptions;
use super::copy::Copy;
use super::fault_tests::tree;
use super::move_op::Move;
use crate::fileops::fault::{Action, Armed, Point, arm};
use crate::jobs::{
    Answer, ConflictPolicy, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome,
};
use crate::undo::UndoRecorder;
use crate::{Location, Mask};

const EXDEV: i32 = 18;
const EINVAL: i32 = 22;

/// The ways an item gets its name.
#[derive(Clone, std::marker::Copy, Debug, PartialEq, Eq)]
enum How {
    Copy,
    /// Renamed.
    Move,
    /// Copied, as to another file system.
    MoveAcross,
}

const WAYS: [How; 3] = [How::Copy, How::Move, How::MoveAcross];

/// What comes to be at the target.
#[derive(Clone, std::marker::Copy, Debug, PartialEq, Eq)]
pub(super) enum Late {
    File,
    Folder,
    Link,
}

impl Late {
    pub(super) fn make(self, at: &Path) {
        match self {
            Self::File => fs::write(at, "of someone else").unwrap(),
            Self::Folder => {
                fs::create_dir(at).unwrap();
                fs::write(at.join("inside"), "of someone else").unwrap();
            }
            Self::Link => symlink("somewhere", at).unwrap(),
        }
    }

    pub(super) fn is_at(self, path: &Path) -> bool {
        match self {
            Self::File => fs::read(path).is_ok_and(|content| content == b"of someone else"),
            Self::Folder => fs::read(path.join("inside")).is_ok(),
            Self::Link => fs::read_link(path).is_ok_and(|to| to == Path::new("somewhere")),
        }
    }
}

struct Case {
    root: TempDir,
    how: How,
    masked: bool,
    follow: bool,
    policy: ConflictPolicy,
    recorder: UndoRecorder,
    armed: Vec<Armed>,
    /// Called at each question, before it is answered.
    asking: Option<Box<dyn Fn()>>,
}

impl Case {
    fn new(how: How) -> Self {
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("from/top/sub")).unwrap();
        fs::create_dir(root.path().join("to")).unwrap();
        for (name, content) in [
            ("one", "1"),
            ("two", "2"),
            ("top/a", "a"),
            ("top/sub/b", "b"),
        ] {
            fs::write(root.path().join("from").join(name), content).unwrap();
        }
        symlink("one", root.path().join("from/link")).unwrap();
        let mut armed = Vec::new();
        if how == How::MoveAcross {
            let from = root.path().join("from");
            armed.extend((1..=8).map(|nth| arm(&from, Point::Rename, nth, Action::Fail(EXDEV))));
        }
        Self {
            root,
            how,
            masked: false,
            follow: false,
            policy: ConflictPolicy::Ask,
            recorder: UndoRecorder::new(),
            armed,
            asking: None,
        }
    }

    fn from(&self, name: &str) -> PathBuf {
        self.root.path().join("from").join(name)
    }

    fn to(&self, name: &str) -> PathBuf {
        self.root.path().join("to").join(name)
    }

    fn at(
        &mut self,
        root: &Path,
        point: Point,
        nth: usize,
        call: impl Fn() + Send + Sync + 'static,
    ) {
        self.armed.push(arm(
            root,
            point,
            nth,
            Action::Call(Arc::new(move |_| call())),
        ));
    }

    /// `late` is made at the target `name` right before the item gets it.
    fn late(&mut self, name: &str, late: Late) {
        let at = self.to(name);
        let (root, point) = match self.how {
            How::Move => (self.from(name), Point::Rename),
            _ if name == "link" || self.from(name).is_dir() => (at.clone(), Point::Create),
            _ => (self.to(""), Point::Rename),
        };
        self.at(&root, point, 1, move || late.make(&at));
    }

    fn options(&self) -> CopyOptions {
        CopyOptions {
            conflict_policy: self.policy,
            follow_symlinks: self.follow,
            mask: self.masked.then(|| Mask::parse("*").unwrap()),
            ..CopyOptions::default()
        }
    }

    /// The outcome and the names asked about.
    fn run(&self, names: &[&str], answers: &[Answer]) -> (Outcome, Vec<Location>) {
        let sources = names
            .iter()
            .map(|name| Location::local(self.from(name)))
            .collect();
        let to = Location::local(self.root.path().join("to"));
        if self.how == How::Copy {
            let mut operation = Copy::new(sources, to);
            operation.set_undo(self.recorder.clone());
            operation.options = self.options();
            answered(operation, answers, self.asking.as_deref())
        } else {
            let mut operation = Move::new(sources, to);
            operation.set_undo(self.recorder.clone());
            operation.options.copy_options = self.options();
            answered(operation, answers, self.asking.as_deref())
        }
    }

    /// Whether the source of `name` is as it was, or gone after a move.
    #[track_caller]
    fn assert_source(&self, name: &str, kept: bool) {
        let there = fs::symlink_metadata(self.from(name)).is_ok();
        assert_eq!(
            there,
            kept || self.how == How::Copy,
            "{:?}: source {name}",
            self.how
        );
    }

    #[track_caller]
    fn assert_no_leftovers(&self) {
        for path in tree(self.root.path()).keys() {
            let name = path.to_string_lossy();
            assert!(
                !name.contains(".lcmd-"),
                "{:?}: left behind: {name}",
                self.how
            );
        }
    }
}

fn answered(
    operation: impl Operation + 'static,
    answers: &[Answer],
    asking: Option<&dyn Fn()>,
) -> (Outcome, Vec<Location>) {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(operation);
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                asked.push(match &question {
                    JobQuestion::Conflict { dst, .. } | JobQuestion::NameTaken { dst, .. } => {
                        dst.clone()
                    }
                    JobQuestion::Error { loc, .. } => loc.clone(),
                    other => panic!("{other:?}"),
                });
                if let Some(asking) = asking {
                    asking();
                }
                let answer = answers
                    .get(asked.len() - 1)
                    .unwrap_or_else(|| panic!("asked again: {question:?}"));
                reply.send(answer.clone()).unwrap();
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return (outcome, asked),
            _ => {}
        }
    }
}

fn skipped(outcome: &Outcome) -> Vec<Location> {
    match outcome {
        Outcome::Partial {
            errors, skipped, ..
        } if errors.is_empty() => skipped.clone(),
        other => panic!("{other:?}"),
    }
}

fn all(answer: Answer) -> Answer {
    Answer::ApplyToAll(Box::new(answer))
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Every way, with and without a file mask, and with and without a rename of the
/// system that never replaces.
fn each_way(name: &str, test: impl Fn(Case, &str)) {
    for how in WAYS {
        for masked in [false, true] {
            // With a mask a folder is only made for its files.
            if masked && name != "one" {
                continue;
            }
            for plain_rename in [false, true] {
                let mut case = Case::new(how);
                case.masked = masked;
                if plain_rename {
                    for nth in 1..=8 {
                        let to = case.to("");
                        case.armed
                            .push(arm(&to, Point::NoReplace, nth, Action::Fail(EINVAL)));
                    }
                }
                test(
                    case,
                    &format!("{how:?} {name}, mask {masked}, plain {plain_rename}"),
                );
            }
        }
    }
}

#[test]
fn what_appears_at_the_target_is_not_replaced() {
    for late in [Late::File, Late::Folder, Late::Link] {
        for name in ["one", "link", "top"] {
            each_way(name, |mut case, what| {
                case.late(name, late);
                let (outcome, asked) = case.run(&[name], &[Answer::Skip]);
                assert_eq!(asked, [Location::local(case.to(name))], "{what} {late:?}");
                assert_eq!(
                    skipped(&outcome),
                    [Location::local(case.from(name))],
                    "{what} {late:?}"
                );
                assert!(late.is_at(&case.to(name)), "{what} {late:?}: replaced");
                case.assert_source(name, true);
                case.assert_no_leftovers();
            });
        }
    }
}

#[test]
fn what_appears_is_replaced_only_when_the_user_says_so() {
    each_way("one", |mut case, what| {
        case.late("one", Late::File);
        let (outcome, asked) = case.run(&["one"], &[Answer::Overwrite]);
        assert_eq!(outcome, Outcome::Ok, "{what}");
        assert_eq!(asked.len(), 1, "{what}");
        assert_eq!(read(&case.to("one")), "1", "{what}");
        case.assert_source("one", false);
        case.assert_no_leftovers();
        // The undo cannot bring back what was there, so it takes nothing away.
        if case.how == How::Copy {
            assert!(case.recorder.take().is_none(), "{what}");
        }
    });
}

#[test]
fn both_are_kept_and_an_undo_leaves_the_other_file() {
    each_way("one", |mut case, what| {
        case.late("one", Late::File);
        let (outcome, asked) = case.run(&["one"], &[Answer::Rename(String::new())]);
        assert_eq!(outcome, Outcome::Ok, "{what}");
        assert_eq!(asked.len(), 1, "{what}");
        assert!(Late::File.is_at(&case.to("one")), "{what}");
        assert_eq!(fs::read_dir(case.to("")).unwrap().count(), 2, "{what}");
        case.assert_source("one", false);

        let recorded = case.recorder.take();
        if case.masked {
            // Such a job cannot be undone.
            assert!(recorded.is_none(), "{what}");
            return;
        }
        let (_, steps) = recorded.expect(what);
        if case.how == How::Copy {
            // The one thing an undo takes away.
            let [crate::undo::Step::Created { location, .. }] = steps.as_slice() else {
                panic!("{what}: {steps:?}");
            };
            assert_ne!(*location, Location::local(case.to("one")), "{what}");
            return;
        }
        case.armed.clear();
        let (undone, _) = crate::undo::Undo::new(steps);
        let (outcome, _) = answered(undone, &[], None);
        assert_eq!(outcome, Outcome::Ok, "{what}");
        assert!(Late::File.is_at(&case.to("one")), "{what}: undone");
        assert_eq!(fs::read_dir(case.to("")).unwrap().count(), 1, "{what}");
        assert_eq!(read(&case.from("one")), "1", "{what}");
    });
}

#[test]
fn what_appears_can_be_renamed() {
    each_way("one", |mut case, what| {
        case.late("one", Late::File);
        let answer = Answer::RenameExisting("theirs".to_owned());
        let (outcome, _) = case.run(&["one"], &[answer]);
        assert_eq!(outcome, Outcome::Ok, "{what}");
        assert_eq!(read(&case.to("one")), "1", "{what}");
        assert!(Late::File.is_at(&case.to("theirs")), "{what}");
        case.assert_source("one", false);
    });
}

#[test]
fn a_rule_and_the_answer_for_all_hold_for_what_appears() {
    each_way("one", |mut case, what| {
        // Of the rest too, and what was found at the start counts for it.
        fs::write(case.to("two"), "old").unwrap();
        case.late("one", Late::File);
        let (outcome, asked) = case.run(&["one", "two"], &[all(Answer::Skip)]);
        assert_eq!(asked.len(), 1, "{what}");
        assert_eq!(skipped(&outcome).len(), 2, "{what}");
        assert_eq!(read(&case.to("two")), "old", "{what}");
        assert!(Late::File.is_at(&case.to("one")), "{what}");
    });
    each_way("one", |mut case, what| {
        case.policy = ConflictPolicy::Skip;
        case.late("one", Late::File);
        let (outcome, asked) = case.run(&["one"], &[]);
        assert!(asked.is_empty(), "{what}");
        assert_eq!(skipped(&outcome).len(), 1, "{what}");
        assert!(Late::File.is_at(&case.to("one")), "{what}");
        case.assert_source("one", true);
    });
    each_way("one", |mut case, what| {
        case.policy = ConflictPolicy::Overwrite;
        case.late("one", Late::File);
        assert_eq!(case.run(&["one"], &[]).0, Outcome::Ok, "{what}");
        assert_eq!(read(&case.to("one")), "1", "{what}");
    });
}

/// In a folder that the job made, too.
#[test]
fn what_appears_inside_a_new_folder_is_not_replaced() {
    for how in [How::Copy, How::MoveAcross] {
        for late in [Late::File, Late::Link] {
            let mut case = Case::new(how);
            let (theirs, folder) = (case.to("top/a"), case.to(""));
            // `top/a` and `top/sub/b`, in either order.
            for nth in 1..=2 {
                let theirs = theirs.clone();
                case.at(&folder, Point::Rename, nth, move || {
                    if fs::symlink_metadata(&theirs).is_err() {
                        late.make(&theirs);
                    }
                });
            }
            let (outcome, asked) = case.run(&["top"], &[Answer::Skip]);
            assert_eq!(asked, [Location::local(&theirs)], "{how:?} {late:?}");
            // A move also says why the folder is still there.
            let Outcome::Partial {
                errors, skipped, ..
            } = &outcome
            else {
                panic!("{how:?} {late:?}: {outcome:?}");
            };
            assert_eq!(*skipped, [Location::local(case.from("top/a"))]);
            assert_eq!(errors.is_empty(), how == How::Copy, "{errors:?}");
            assert!(late.is_at(&theirs), "{how:?} {late:?}");
            assert_eq!(read(&case.to("top/sub/b")), "b");
            case.assert_source("top/a", true);
            // One item left out keeps the whole folder at the source.
            case.assert_source("top/sub/b", true);
            // An undo would take away what is not of this job.
            if how == How::Copy {
                assert!(case.recorder.take().is_none());
            }
            case.assert_no_leftovers();
        }
    }
}

/// A folder that appears for a folder: merged as asked, file by file.
#[test]
fn a_folder_that_appears_is_merged_only_when_the_user_says_so() {
    for how in WAYS {
        let mut case = Case::new(how);
        case.late("top", Late::Folder);
        let (outcome, asked) = case.run(&["top"], &[Answer::Overwrite]);
        assert_eq!(outcome, Outcome::Ok, "{how:?}");
        assert_eq!(asked.len(), 1, "{how:?}");
        assert!(Late::Folder.is_at(&case.to("top")), "{how:?}");
        assert_eq!(read(&case.to("top/a")), "a", "{how:?}");
        assert_eq!(read(&case.to("top/sub/b")), "b", "{how:?}");
        case.assert_source("top", false);
    }
}

/// Behind a followed link too: what it leads to stays when the link is moved.
#[test]
fn a_folder_that_appears_is_merged_with_what_a_followed_link_leads_to() {
    for how in [How::Copy, How::MoveAcross] {
        for answer in [Answer::Overwrite, Answer::OverwriteLarger, Answer::Skip] {
            let what = format!("{how:?} {answer:?}");
            let mut case = Case::new(how);
            case.follow = true;
            fs::rename(case.from("top"), case.root.path().join("real")).unwrap();
            symlink("../real", case.from("top")).unwrap();
            case.late("top", Late::Folder);
            let (_, asked) = case.run(&["top"], std::slice::from_ref(&answer));
            assert_eq!(asked.len(), 1, "{what}");
            assert!(Late::Folder.is_at(&case.to("top")), "{what}");
            assert_eq!(case.to("top/a").exists(), answer != Answer::Skip, "{what}");
            assert_eq!(read(&case.root.path().join("real/a")), "a", "{what}");
            assert_eq!(read(&case.root.path().join("real/sub/b")), "b", "{what}");
            let link = fs::symlink_metadata(case.from("top")).is_ok();
            assert!(link || how != How::Copy, "{what}");
            assert!(link || answer != Answer::Skip, "{what}");
        }
    }
}

/// What the job wrote itself is not asked about when it is written again.
#[test]
fn a_copy_repeated_after_an_error_asks_nothing_about_its_own_files() {
    let mut case = Case::new(How::Copy);
    let to = case.to("");
    case.armed.push(arm(&to, Point::Rename, 2, Action::Fail(5)));
    let (outcome, asked) = case.run(&["top"], &[Answer::Retry]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 1);
    assert_eq!(read(&case.to("top/a")), "a");
    assert_eq!(read(&case.to("top/sub/b")), "b");
}

#[test]
fn the_rename_that_never_replaces_says_that_the_name_is_taken() {
    let root = tempdir().unwrap();
    let (from, to) = (root.path().join("from"), root.path().join("to"));
    for plain in [false, true] {
        for late in [Late::File, Late::Folder, Late::Link] {
            let _plain = plain.then(|| arm(root.path(), Point::NoReplace, 1, Action::Fail(EINVAL)));
            fs::write(&from, "ours").unwrap();
            late.make(&to);
            let error = super::in_place::rename_new(&from, &to).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
            assert!(late.is_at(&to));
            if late == Late::Folder {
                fs::remove_dir_all(&to).unwrap();
            } else {
                fs::remove_file(&to).unwrap();
            }
            super::in_place::rename_new(&from, &to).unwrap();
            assert_eq!(read(&to), "ours");
            fs::remove_file(&to).unwrap();
        }
    }
}

#[test]
fn what_appears_is_not_replaced_by_a_member_of_an_archive() {
    let root = tempdir().unwrap();
    let (archive, to) = (root.path().join("a.zip"), root.path().join("to"));
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    zip.start_file("one", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut zip, b"1").unwrap();
    zip.finish().unwrap();
    fs::create_dir(&to).unwrap();
    let theirs = to.join("one");
    let late = theirs.clone();
    let make = Action::Call(Arc::new(move |_: &Path| Late::File.make(&late)));
    let _armed = arm(&to, Point::Rename, 1, make);
    let member = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: crate::location::ArchivePath("one".into()),
    };
    let operation = Copy::new(vec![member.clone()], Location::local(&to));
    let (outcome, asked) = answered(operation, &[Answer::Skip], None);
    assert_eq!(asked, [Location::local(&theirs)]);
    assert_eq!(skipped(&outcome), [member]);
    assert!(Late::File.is_at(&theirs));
    assert_eq!(fs::read_dir(&to).unwrap().count(), 1);
}

#[test]
fn a_rename_that_asks_nothing_fails_when_the_name_is_taken() {
    let root = tempdir().unwrap();
    let (from, to) = (root.path().join("from"), root.path().join("to"));
    fs::write(&from, "ours").unwrap();
    Late::File.make(&to);
    let operation = super::Rename::new(Location::local(&from), Location::local(&to));
    let (outcome, _) = answered(operation, &[], None);
    assert!(!outcome.is_success(), "{outcome:?}");
    assert!(Late::File.is_at(&to));
    assert_eq!(read(&from), "ours");
}

// ---- The target folder ----

/// What becomes of the target folder.
#[derive(Clone, std::marker::Copy, Debug, PartialEq, Eq)]
enum Change {
    Gone,
    /// As when a stick is unmounted: its empty mount folder stays.
    Another,
    /// A link to somewhere else.
    Linked,
}

impl Change {
    fn make(self, folder: &Path, root: &Path) {
        fs::rename(folder, root.join("away")).unwrap();
        match self {
            Self::Gone => {}
            Self::Another => fs::create_dir(folder).unwrap(),
            Self::Linked => symlink("elsewhere", folder).unwrap(),
        }
    }
}

/// The change comes while the user is asked about `one`, or as it is written.
#[test]
fn nothing_is_written_into_another_folder_than_the_target() {
    for how in WAYS {
        for (masked, asking) in [(false, true), (true, true), (false, false), (true, false)] {
            if how == How::Move && !asking {
                continue;
            }
            for change in [Change::Gone, Change::Another, Change::Linked] {
                let what = format!("{how:?} {change:?}, mask {masked}, asking {asking}");
                let mut case = Case::new(how);
                case.masked = masked;
                let root = case.root.path().to_path_buf();
                fs::create_dir(root.join("elsewhere")).unwrap();
                let (folder, base) = (root.join("to"), root.clone());
                let act = move || change.make(&folder, &base);
                let answers: &[Answer] = if asking {
                    fs::write(case.to("one"), "old").unwrap();
                    let once = std::cell::Cell::new(false);
                    case.asking = Some(Box::new(move || {
                        if !once.replace(true) {
                            act();
                        }
                    }));
                    &[Answer::Overwrite, Answer::Skip]
                } else {
                    let to = case.to("");
                    case.at(&to, Point::Write, 1, act);
                    &[Answer::Skip]
                };
                let before = tree(&root.join("from"));
                let (outcome, asked) = case.run(&["one", "two", "top"], answers);
                // Once, not for each of the others.
                assert_eq!(asked.len(), answers.len(), "{what}: {outcome:?}");
                let Outcome::Partial { errors, .. } = &outcome else {
                    panic!("{what}: {outcome:?}");
                };
                let text = format!("{errors:?}");
                assert!(text.contains("is gone or another one"), "{what}: {text}");
                assert_eq!(tree(&root.join("elsewhere")).len(), 0, "{what}");
                assert_eq!(tree(&root.join("to")).len(), 0, "{what}");
                assert_eq!(root.join("to").exists(), change != Change::Gone, "{what}");
                assert_eq!(tree(&root.join("from")), before, "{what}: sources");
            }
        }
    }
}

/// A folder that the job made is watched like the target.
#[test]
fn nothing_is_written_into_another_folder_than_the_one_made() {
    for how in [How::Copy, How::MoveAcross] {
        for change in [Change::Gone, Change::Another, Change::Linked] {
            let what = format!("{how:?} {change:?}");
            let mut case = Case::new(how);
            let root = case.root.path().to_path_buf();
            fs::create_dir(root.join("elsewhere")).unwrap();
            fs::rename(root.join("elsewhere"), case.to("elsewhere")).unwrap();
            let (folder, base, to) = (case.to("top"), root.clone(), case.to(""));
            case.at(&to, Point::Write, 1, move || change.make(&folder, &base));
            let before = tree(&root.join("from"));
            let (outcome, _) = case.run(&["top"], &[Answer::Skip]);
            assert!(
                format!("{outcome:?}").contains("is gone or another one"),
                "{what}: {outcome:?}"
            );
            assert_eq!(tree(&case.to("elsewhere")).len(), 0, "{what}");
            assert_eq!(tree(&case.to("top")).len(), 0, "{what}");
            assert_eq!(tree(&root.join("from")), before, "{what}: sources");
        }
    }
}

/// A folder that comes back is taken again.
#[test]
fn a_target_folder_that_is_back_is_used_after_a_retry() {
    for how in WAYS {
        let mut case = Case::new(how);
        fs::write(case.to("one"), "old").unwrap();
        let root = case.root.path().to_path_buf();
        let asked = AtomicUsize::new(0);
        case.asking = Some(Box::new(move || {
            let (to, away) = (root.join("to"), root.join("away"));
            match asked.fetch_add(1, Ordering::SeqCst) {
                0 => fs::rename(to, away).unwrap(),
                1 => fs::rename(away, to).unwrap(),
                _ => {}
            }
        }));
        // The old file is there again as well.
        let answers = [Answer::Overwrite, Answer::Retry, Answer::Overwrite];
        let (outcome, asked) = case.run(&["one", "two"], &answers);
        assert_eq!(asked.len(), 3, "{how:?}: {outcome:?}");
        assert_eq!(outcome, Outcome::Ok, "{how:?}");
        assert_eq!(read(&case.to("one")), "1", "{how:?}");
        assert_eq!(read(&case.to("two")), "2", "{how:?}");
    }
}

#[test]
fn a_target_that_is_a_link_to_a_folder_is_used() {
    for how in WAYS {
        for masked in [false, true] {
            let mut case = Case::new(how);
            case.masked = masked;
            let root = case.root.path();
            fs::rename(root.join("to"), root.join("real")).unwrap();
            symlink("real", root.join("to")).unwrap();
            let (outcome, _) = case.run(&["one", "top"], &[]);
            assert_eq!(outcome, Outcome::Ok, "{how:?} {masked}");
            assert_eq!(read(&root.join("real/one")), "1");
            assert_eq!(read(&root.join("real/top/sub/b")), "b");
        }
    }
}
