//! Whom the copies of an administrator job belong to: the question, when it
//! comes and when not, and what the helper is asked to do.

use std::path::{Path, PathBuf};

use super::protocol::{Given, Owner};
use super::routing_tests::{Session, run_answering};
use crate::jobs::{Answer, JobQuestion, Outcome};
use crate::{AdminCopyOwner, Copy, CopyOptions, Location, Move, Pack, PackOptions, Unpack};

/// Users no system of the tests has a name for.
const ALICE: Owner = Owner {
    uid: 71_001,
    gid: 72_001,
};
const BOB: Owner = Owner {
    uid: 71_002,
    gid: 72_002,
};
const ROOT: Owner = Owner { uid: 0, gid: 0 };

/// `source` of Bob's with a folder, files and a link, and Alice's `target`.
fn session(real: &Path) -> Session {
    std::fs::create_dir_all(real.join("source/folder")).unwrap();
    std::fs::write(real.join("source/file"), "file").unwrap();
    std::fs::write(real.join("source/folder/in"), "in").unwrap();
    std::os::unix::fs::symlink("file", real.join("source/link")).unwrap();
    std::fs::create_dir(real.join("target")).unwrap();
    let session = Session::elevated(real);
    set(&session, AdminCopyOwner::Ask);
    own(&session, "target", ALICE);
    for name in [
        "source",
        "source/file",
        "source/folder",
        "source/folder/in",
        "source/link",
    ] {
        own(&session, name, BOB);
    }
    session
}

fn own(session: &Session, name: &str, owner: Owner) {
    let path = session.path(name);
    session.accounts().of.insert(path, owner);
}

fn set(session: &Session, owner: AdminCopyOwner) {
    session.registry.elevation().unwrap().set_copy_owner(owner);
}

fn copy(session: &Session, sources: &[&str], target: &str) -> Copy {
    let sources = sources.iter().map(|name| session.at(name)).collect();
    let options = CopyOptions {
        preserve_permissions: true,
        preserve_times: true,
        ..CopyOptions::default()
    };
    Copy::with_options(sources, session.at(target), options)
}

/// What was given away so far, sorted by path; an item given twice is there
/// twice.
fn given(session: &Session) -> Vec<(PathBuf, Given)> {
    let root = session.path("");
    let mut given: Vec<_> = std::mem::take(&mut session.accounts().given)
        .into_iter()
        .map(|(path, owner, _)| (path.strip_prefix(&root).unwrap().to_owned(), owner))
        .collect();
    given.sort_by(|a, b| a.0.cmp(&b.0));
    given
}

fn everything(names: &[&str], owner: Owner) -> Vec<(PathBuf, Given)> {
    names
        .iter()
        .map(|name| (PathBuf::from(name), Given::Owner(owner)))
        .collect()
}

const COPIED: [&str; 5] = [
    "target/source",
    "target/source/file",
    "target/source/folder",
    "target/source/folder/in",
    "target/source/link",
];

#[test]
fn a_copy_asks_once_whom_it_belongs_to_and_names_both_owners() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    let (outcome, asked, _) = run_answering(
        &session,
        copy(&session, &["source"], "target"),
        &Answer::TargetOwner,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        asked,
        [JobQuestion::CopyOwner {
            folder: session.at("target"),
            folder_owner: "user number 71001".to_owned(),
            original_owner: Some("user number 71002".to_owned()),
        }]
    );
    assert_eq!(given(&session), everything(&COPIED, ALICE));

    // Again into the folders that are there now: they are not given away.
    let mut again = copy(&session, &["source"], "target");
    again.options.conflict_policy = crate::ConflictPolicy::Overwrite;
    let (outcome, asked, _) = run_answering(&session, again, &Answer::OriginalOwner);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        given(&session),
        [
            (PathBuf::from("target/source/file"), Given::OfSource),
            (PathBuf::from("target/source/folder/in"), Given::OfSource),
            (PathBuf::from("target/source/link"), Given::Owner(BOB)),
        ]
    );
}

#[test]
fn the_question_comes_before_anything_is_written_and_can_cancel() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    let (outcome, asked, _) = run_answering(
        &session,
        copy(&session, &["source"], "target"),
        &Answer::Abort,
    );
    assert_eq!((outcome, asked.len()), (Outcome::Cancelled, 1));
    assert_eq!(
        std::fs::read_dir(real.path().join("target"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn no_question_where_it_makes_no_difference() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    own(&session, "target", BOB);
    let run = |sources: &[&str]| {
        run_answering(&session, copy(&session, sources, "target"), &Answer::Abort)
    };
    let (outcome, asked, _) = run(&["source"]);
    assert_eq!((outcome, asked), (Outcome::Ok, Vec::new()));
    assert_eq!(given(&session).len(), COPIED.len());

    // One file of root's deep inside does.
    own(&session, "source/folder/in", ROOT);
    let (_, asked, _) = run(&["source"]);
    // The first is about the folder that is there now.
    assert!(
        matches!(asked[0], JobQuestion::Conflict { .. }),
        "{asked:?}"
    );
    std::fs::remove_dir_all(real.path().join("target/source")).unwrap();
    let (outcome, asked, _) = run(&["source"]);
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(
        matches!(&asked[..], [JobQuestion::CopyOwner { original_owner: Some(owner), .. }]
            if owner == "the administrator (root)"),
        "{asked:?}"
    );
}

#[test]
fn the_setting_answers_the_question() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    set(&session, AdminCopyOwner::TargetFolder);
    let run = || {
        run_answering(
            &session,
            copy(&session, &["source"], "target"),
            &Answer::Abort,
        )
    };
    let (outcome, asked, _) = run();
    assert_eq!((outcome, asked), (Outcome::Ok, Vec::new()));
    assert_eq!(given(&session), everything(&COPIED, ALICE));

    std::fs::remove_dir_all(real.path().join("target/source")).unwrap();
    set(&session, AdminCopyOwner::Original);
    let (outcome, asked, _) = run();
    assert_eq!((outcome, asked), (Outcome::Ok, Vec::new()));
    let given = given(&session);
    let folders = everything(
        &[
            "target/source",
            "target/source/folder",
            "target/source/link",
        ],
        BOB,
    );
    for folder in &folders {
        assert!(given.contains(folder), "{given:?}");
    }
    assert_eq!(
        given
            .iter()
            .filter(|(_, owner)| *owner == Given::OfSource)
            .count(),
        2
    );
}

#[test]
fn a_copy_with_a_mask_gives_away_the_folders_it_makes() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    let mut masked = copy(&session, &["source"], "target");
    masked.options.mask = Some(crate::Mask::parse("in").unwrap());
    let (outcome, asked, _) = run_answering(&session, masked, &Answer::TargetOwner);
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 1));
    assert_eq!(
        given(&session),
        everything(
            &[
                "target/source",
                "target/source/folder",
                "target/source/folder/in"
            ],
            ALICE
        )
    );
}

#[test]
fn a_refusal_of_the_file_system_is_told_once_and_the_copy_stays() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    set(&session, AdminCopyOwner::TargetFolder);
    session.accounts().refuse = true;
    let (outcome, _, _) = run_answering(
        &session,
        copy(&session, &["source"], "target"),
        &Answer::Abort,
    );
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!((errors.len(), skipped.len()), (1, 0), "{errors:?}");
    assert_eq!(
        std::fs::read_to_string(real.path().join("target/source/folder/in")).unwrap(),
        "in"
    );
}

/// `/dev/shm` is another file system than the temporary folder.
#[test]
fn a_move_keeps_the_owner_without_a_question() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    let other = tempfile::tempdir_in("/dev/shm").unwrap();
    let moved = Move::new(vec![session.at("source")], Location::local(other.path()));
    let (outcome, asked, _) = run_answering(&session, moved, &Answer::Abort);
    assert_eq!((outcome, asked), (Outcome::Ok, Vec::new()));
    let accounts = session.accounts();
    let owner_of = |name: &str| {
        let path = other.path().join("source").join(name);
        let found = accounts.given.iter().find(|(at, ..)| *at == path);
        found.map(|(_, owner, _)| *owner)
    };
    assert_eq!(
        owner_of("file"),
        Some(Given::OfSource),
        "{:?}",
        accounts.given
    );
    assert_eq!(owner_of("link"), Some(Given::Owner(BOB)));
    assert_eq!(owner_of("folder"), Some(Given::Owner(BOB)));
}

#[test]
fn packing_asks_nothing_about_the_owner() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    let pack = Pack::new(
        vec![session.at("source")],
        session.path("target/a.zip"),
        PackOptions::default(),
    );
    let (outcome, asked, _) = run_answering(&session, pack, &Answer::Abort);
    assert_eq!((outcome, asked), (Outcome::Ok, Vec::new()));
    assert_eq!(given(&session), []);
}

/// A TAR archive with a folder and a file, both of `owner`.
fn tar_of(owner: Owner, path: &Path) {
    let mut tar = tar::Builder::new(std::fs::File::create(path).unwrap());
    for (name, kind, data) in [
        ("folder/", tar::EntryType::Directory, ""),
        ("folder/in", tar::EntryType::Regular, "in"),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(kind);
        header.set_mode(0o755);
        header.set_mtime(1_700_000_000);
        header.set_uid(u64::from(owner.uid));
        header.set_gid(u64::from(owner.gid));
        header.set_size(data.len() as u64);
        tar.append_data(&mut header, name, data.as_bytes()).unwrap();
    }
    tar.finish().unwrap();
}

const UNPACKED: [&str; 2] = ["target/folder", "target/folder/in"];

#[test]
fn an_unpack_gives_the_files_to_whom_the_archive_or_the_folder_says() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    tar_of(BOB, &real.path().join("a.tar"));
    let unpack = || Unpack::new(session.path("a.tar"), session.path("target"));
    for (answer, owner) in [(Answer::OriginalOwner, BOB), (Answer::TargetOwner, ALICE)] {
        let (outcome, asked, _) = run_answering(&session, unpack(), &answer);
        assert_eq!(outcome, Outcome::Ok);
        assert!(
            matches!(&asked[..], [JobQuestion::CopyOwner { original_owner: Some(owner), .. }]
                if owner == "user number 71002"),
            "{asked:?}"
        );
        assert_eq!(given(&session), everything(&UNPACKED, owner));
        std::fs::remove_dir_all(real.path().join("target/folder")).unwrap();
    }
    // All of it is of the owner of the folder.
    tar_of(ALICE, &real.path().join("a.tar"));
    let (outcome, asked, _) = run_answering(&session, unpack(), &Answer::Abort);
    assert_eq!((outcome, asked), (Outcome::Ok, Vec::new()));
    assert_eq!(given(&session), everything(&UNPACKED, ALICE));
}

#[test]
fn archives_without_owners_say_so_and_a_batch_asks_once() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    let batch = crate::JobBatch::of_archives();
    let mut questions = Vec::new();
    for name in ["a", "b"] {
        let member = format!("{name}/in");
        let bytes = crate::ops::archive::undated_zip(&[&member]);
        std::fs::write(real.path().join(name).with_extension("zip"), bytes).unwrap();
        let unpack = Unpack::new(
            session.path(&format!("{name}.zip")),
            // A folder that is not there is made for the same owner.
            session.path("target/new"),
        );
        let (outcome, asked, _) =
            run_answering(&session, unpack.in_batch(&batch), &Answer::TargetOwner);
        assert_eq!(outcome, Outcome::Ok);
        questions.extend(asked);
        own(&session, "target/new", ALICE);
    }
    assert_eq!(
        questions,
        [JobQuestion::CopyOwner {
            folder: session.at("target/new"),
            folder_owner: "user number 71001".to_owned(),
            original_owner: None,
        }]
    );
    assert_eq!(
        given(&session),
        everything(
            &[
                "target/new",
                "target/new/a",
                "target/new/a/in",
                "target/new/b",
                "target/new/b/in"
            ],
            ALICE
        )
    );
}

#[test]
fn a_synchronization_asks_once_and_gives_each_side_its_copies() {
    let real = tempfile::tempdir().unwrap();
    let session = session(real.path());
    std::fs::create_dir(real.path().join("source/empty")).unwrap();
    std::fs::write(real.path().join("target/back"), "back").unwrap();
    own(&session, "target/back", ALICE);
    let (left, right) = (session.at("source"), session.at("target"));
    let options = crate::SyncOptions::default();
    let cancel = crate::CancelToken::default();
    let rows = crate::compare(&session.registry, &left, &right, &options, &cancel).unwrap();
    let local = session.registry.local();
    let steps = crate::plan_sync_with(local.as_ref(), &rows, &left, &right, &options).unwrap();
    let count = steps.len() as u64;
    let sync = crate::SyncRun::new(steps, (left, right), count, 0);
    let (outcome, asked, _) = run_answering(&session, sync, &Answer::TargetOwner);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 1, "{asked:?}");
    let mut given = given(&session);
    given.dedup();
    let mut expected = everything(&["source/back"], BOB);
    expected.extend(everything(
        &[
            "target/empty",
            "target/file",
            "target/folder",
            "target/folder/in",
            "target/link",
        ],
        ALICE,
    ));
    assert_eq!(given, expected);
}
