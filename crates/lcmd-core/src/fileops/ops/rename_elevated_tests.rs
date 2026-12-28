//! Administrator mode: a rename or a copy never replaces what nobody was asked
//! about, also when it appears after the job looked.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;

use tempfile::{TempDir, tempdir};

use super::copy::Copy;
use super::move_op::Move;
use super::rename::Rename;
use super::same_elevated_tests::probe;
use super::tests::{RemoteTestVfs, test_remote};
use super::{CopyOptions, new_image};
use crate::file_id::FileId;
use crate::jobs::{Answer, ConflictPolicy, JobQuestion, Outcome};
use crate::platform::elevate::helper::routing_tests::{Session, run_answering};
use crate::rename::{RenameItem, RenameLog, RenamePlan};
use crate::split::SplitFile;
use crate::sync::{SyncAction, SyncOptions, SyncRun, compare, plan_sync_with};
use crate::vfs::CaseSensitivity;
use crate::{CancelToken, VfsCaps};

/// A session over a folder with `files`, each with its name as text.
fn session(files: &[&str]) -> (TempDir, Session) {
    let real = tempdir().unwrap();
    for name in files {
        let path = real.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, name).unwrap();
    }
    let session = Session::elevated(real.path());
    (real, session)
}

/// Another program makes `name` right before it is given to something else.
fn appears(session: &Session, name: &str) {
    let at = session.real_path(name);
    session.accounts().appears.push((at, "new"));
}

fn read(real: &TempDir, name: &str) -> String {
    fs::read_to_string(real.path().join(name)).unwrap()
}

fn rename(session: &Session, from: &str, to: &str) -> Outcome {
    session.run(Rename::new(session.at(from), session.at(to)))
}

fn assert_taken(outcome: &Outcome) {
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(errors.len(), 1, "{errors:?}");
    let message = errors[0].message.to_string().to_lowercase();
    assert!(message.contains("exists"), "{message}");
}

#[test]
fn a_rename_keeps_what_has_the_name() {
    let (real, session) = session(&["a", "b"]);
    assert_taken(&rename(&session, "a", "b"));
    assert_eq!([read(&real, "a"), read(&real, "b")], ["a", "b"]);
    // An empty folder, which a plain rename of a folder replaces.
    for name in ["full", "empty"] {
        fs::create_dir(real.path().join(name)).unwrap();
    }
    fs::write(real.path().join("full/in"), "in").unwrap();
    assert_taken(&rename(&session, "full", "empty"));
    assert_eq!(read(&real, "full/in"), "in");
}

#[test]
fn a_rename_keeps_what_appears_under_the_name() {
    let (real, session) = session(&["a"]);
    appears(&session, "b");
    assert_taken(&rename(&session, "a", "b"));
    assert_eq!([read(&real, "a"), read(&real, "b")], ["a", "new"]);
}

#[test]
fn an_ordinary_rename_works() {
    let (real, session) = session(&["a", "d/in"]);
    assert_eq!(rename(&session, "a", "b"), Outcome::Ok);
    assert_eq!(rename(&session, "d", "e"), Outcome::Ok);
    assert_eq!([read(&real, "b"), read(&real, "e/in")], ["a", "d/in"]);
    assert!(!real.path().join("a").exists() && !real.path().join("d").exists());
}

/// Where case does not matter the new name is found taken, by the item itself;
/// so is another name of the same file.
#[test]
fn a_rename_onto_itself_is_not_refused() {
    let (real, session) = session(&["a", "one"]);
    fs::hard_link(real.path().join("one"), real.path().join("two")).unwrap();
    for (from, to) in [("a", "A"), ("one", "two")] {
        let operation = Rename::new(session.at(from), session.at(to));
        let renamed = probe(&session, move |ctx| {
            let vfs = ctx.registry.resolve(&operation.from);
            let mut info = vfs.info(&operation.from);
            info.traits.case = CaseSensitivity::Insensitive;
            operation.rename(ctx, vfs.as_ref(), &info)
        });
        renamed.unwrap();
    }
    assert_eq!(read(&real, "A"), "a");
    assert_eq!(read(&real, "two"), "one");
    let counts = session.counts();
    assert_eq!(counts.get("rename"), Some(&2), "{counts:?}");
    assert_eq!(counts.get("rename_new"), None, "{counts:?}");
}

#[test]
fn an_old_file_is_not_renamed_over_one_that_appears() {
    let (real, session) = session(&["src/a", "dst/a"]);
    appears(&session, "dst/a (2)");
    let options = CopyOptions {
        conflict_policy: ConflictPolicy::RenameExisting,
        ..CopyOptions::default()
    };
    let copy = Copy::with_options(vec![session.at("src/a")], session.at("dst"), options);
    assert_eq!(session.run(copy), Outcome::Ok);
    let names = ["dst/a", "dst/a (2)", "dst/a (3)"];
    assert_eq!(
        names.map(|name| read(&real, name)),
        ["src/a", "new", "dst/a"]
    );
}

fn asked_once(asked: &[JobQuestion]) {
    assert!(matches!(asked, [JobQuestion::Conflict { .. }]), "{asked:?}");
}

fn ask() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Ask,
        ..CopyOptions::default()
    }
}

#[test]
fn a_move_asks_about_what_appears() {
    let (real, session) = session(&["src/a", "dst/other"]);
    appears(&session, "dst/a");
    let mut operation = Move::new(vec![session.at("src/a")], session.at("dst"));
    operation.options.copy_options = ask();
    let (_, asked, _) = run_answering(&session, operation, &Answer::Skip);
    asked_once(&asked);
    assert_eq!(
        [read(&real, "src/a"), read(&real, "dst/a")],
        ["src/a", "new"]
    );
}

#[test]
fn a_download_asks_about_what_appears() {
    let (real, session) = session(&["server/a", "dst/other"]);
    let server = Arc::new(RemoteTestVfs {
        root: real.path().to_path_buf(),
        slow_writes: false,
        slow_close: false,
        fail_writes: false,
        corrupt_reads: false,
    });
    for name in ["server", "server/a"] {
        session.registry.register(test_remote(name), server.clone());
    }
    appears(&session, "dst/a");
    let copy = Copy::with_options(vec![test_remote("server/a")], session.at("dst"), ask());
    let (_, asked, _) = run_answering(&session, copy, &Answer::Skip);
    asked_once(&asked);
    assert_eq!(read(&real, "dst/a"), "new");
    assert_eq!(fs::read_dir(real.path().join("dst")).unwrap().count(), 2);
}

/// What a folder has, by name.
fn listed(folder: &Path) -> Vec<(String, String)> {
    let mut found: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let text = fs::read_to_string(entry.path()).unwrap();
            (entry.file_name().into_string().unwrap(), text)
        })
        .collect();
    found.sort();
    found
}

/// Another file system as `other`, so that a move there copies; `None` when
/// there is none.
fn other_file_system(real: &TempDir) -> Option<TempDir> {
    let other = tempfile::tempdir_in("/dev/shm").ok()?;
    let device = |path: &Path| FileId::of_path(path).unwrap().device();
    if device(real.path()) == device(other.path()) {
        eprintln!("skipped: /dev/shm is on the same file system");
        return None;
    }
    symlink(other.path(), real.path().join("other")).unwrap();
    Some(other)
}

/// Copies or moves `source` to `other`.
fn transfer(
    session: &Session,
    moving: bool,
    source: &str,
    answer: &Answer,
) -> (Outcome, Vec<JobQuestion>) {
    let (sources, target) = (vec![session.at(source)], session.at("other"));
    let (outcome, asked, _) = if moving {
        let mut operation = Move::new(sources, target);
        operation.options.copy_options = ask();
        run_answering(session, operation, answer)
    } else {
        run_answering(session, Copy::with_options(sources, target, ask()), answer)
    };
    (outcome, asked)
}

#[test]
fn a_copy_asks_about_what_appears() {
    let cases: [(Answer, &[(&str, &str)]); 4] = [
        (Answer::Skip, &[("a", "new")]),
        (Answer::Overwrite, &[("a", "src/a")]),
        (
            Answer::Rename(String::new()),
            &[("a", "new"), ("a (1)", "src/a")],
        ),
        (
            Answer::RenameExisting(String::new()),
            &[("a", "src/a"), ("a (2)", "new")],
        ),
    ];
    for moving in [false, true] {
        for (answer, expected) in &cases {
            let case = format!("move {moving} {answer:?}");
            let (real, session) = session(&["src/a"]);
            let Some(other) = other_file_system(&real) else {
                return;
            };
            appears(&session, "other/a");
            let (outcome, asked) = transfer(&session, moving, "src/a", answer);
            asked_once(&asked);
            let found = listed(other.path());
            let found: Vec<_> = found
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            assert_eq!(found, *expected, "{case}");
            let kept = !moving || *answer == Answer::Skip;
            assert_eq!(real.path().join("src/a").exists(), kept, "{case}");
            if *answer != Answer::Skip {
                assert_eq!(outcome, Outcome::Ok, "{case}");
            }
        }
    }
}

#[test]
fn one_answer_is_for_all_that_appears() {
    for moving in [false, true] {
        let (real, session) = session(&["d/a", "d/b", "d/c"]);
        let Some(other) = other_file_system(&real) else {
            return;
        };
        appears(&session, "other/d/a");
        appears(&session, "other/d/b");
        let answer = Answer::ApplyToAll(Box::new(Answer::Skip));
        let (_, asked) = transfer(&session, moving, "d", &answer);
        asked_once(&asked);
        let expected = [("a", "new"), ("b", "new"), ("c", "d/c")]
            .map(|(name, text)| (name.to_owned(), text.to_owned()));
        assert_eq!(listed(&other.path().join("d")), expected);
        // One item left out keeps the whole folder at the source.
        for name in ["d/a", "d/b", "d/c"] {
            assert_eq!(read(&real, name), name);
        }
    }
}

/// Whatever is there by the end of the copy: the user agreed to replace it.
#[test]
fn an_agreed_replacement_is_asked_about_once() {
    for moving in [false, true] {
        let (real, session) = session(&["src/a"]);
        let Some(other) = other_file_system(&real) else {
            return;
        };
        fs::write(other.path().join("a"), "old").unwrap();
        appears(&session, "other/a");
        let (outcome, asked) = transfer(&session, moving, "src/a", &Answer::Overwrite);
        assert_eq!(outcome, Outcome::Ok);
        asked_once(&asked);
        assert_eq!(listed(other.path()), [("a".to_owned(), "src/a".to_owned())]);
        assert_eq!(session.counts().get("copy_file"), Some(&1));
        assert_eq!(real.path().join("src/a").exists(), !moving);
    }
}

#[test]
fn a_part_of_a_split_file_replaces_nothing_that_appears() {
    let (real, session) = session(&["file", "parts/other"]);
    appears(&session, "parts/file.001");
    let split = SplitFile::new(session.at("file"), session.at("parts"), 2, false);
    let _ = run_answering(&session, split, &Answer::Skip);
    assert_eq!(read(&real, "parts/file.001"), "new");
    assert_eq!(read(&real, "file"), "file");
}

#[test]
fn a_new_image_replaces_nothing_that_appears() {
    let (real, session) = session(&["d/other"]);
    let (folder, image) = (session.at("d"), session.at("d/image"));
    let caps = session.registry.info(&folder).caps;
    assert!(caps.contains(VfsCaps::RENAME) && !caps.contains(VfsCaps::ATOMIC_REPLACE));
    appears(&session, "d/image");
    let cancel = CancelToken::default();
    let made =
        new_image::create_with_content(&session.registry, &folder, &image, b"image", &cancel);
    assert!(made.unwrap_err().is_already_exists());
    assert_eq!(read(&real, "d/image"), "new");
    assert_eq!(fs::read_dir(real.path().join("d")).unwrap().count(), 2);
}

#[test]
fn a_multi_rename_and_its_undo_replace_nothing_that_appears() {
    let (real, session) = session(&["a"]);
    let plan = RenamePlan {
        items: vec![RenameItem {
            from: session.path("a"),
            to: session.path("b"),
            error: None,
            skipped: None,
        }],
    };
    let local = session.registry.local();
    let mut log = RenameLog::default();
    appears(&session, "b");
    log.apply_with(&plan, local.as_ref()).unwrap_err();
    assert_eq!([read(&real, "a"), read(&real, "b")], ["a", "new"]);
    fs::remove_file(real.path().join("b")).unwrap();
    log.apply_with(&plan, local.as_ref()).unwrap();
    appears(&session, "a");
    log.undo_last_with(local.as_ref()).unwrap_err();
    assert_eq!([read(&real, "a"), read(&real, "b")], ["new", "a"]);
}

/// The old item is set aside under a free name first.
#[test]
fn a_synchronization_replaces_nothing_that_appears() {
    let (real, session) = session(&["left/x", "right/x/in"]);
    appears(&session, "right/x.lcmd-old");
    let roots = (session.at("left"), session.at("right"));
    let options = SyncOptions::default();
    let cancel = CancelToken::default();
    let mut items = compare(&session.registry, &roots.0, &roots.1, &options, &cancel).unwrap();
    for item in &mut items {
        let whole = item.rel_path == Path::new("x");
        item.action = if whole {
            SyncAction::CopyToRight
        } else {
            SyncAction::Skip
        };
    }
    let local = session.registry.local();
    let steps = plan_sync_with(local.as_ref(), &items, &roots.0, &roots.1, &options).unwrap();
    let run = SyncRun::new(steps, roots, items.len() as u64, 0);
    let (outcome, ..) = run_answering(&session, run, &Answer::Abort);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(read(&real, "right/x"), "left/x");
    assert_eq!(read(&real, "right/x.lcmd-old"), "new");
}
