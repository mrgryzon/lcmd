//! Administrator mode: folders that this process may not look into are copied and
//! moved, and the source reached through the destination is as safe there as
//! without it.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tempfile::{TempDir, tempdir};

use super::CopyOptions;
use super::copy::Copy;
use super::helper_look::HelperLook;
use super::move_op::Move;
use super::same::Sources;
use super::same_tests::{
    CONTENTS, LAYOUTS, Layout, POLICIES, assert_nothing_lost, file, fixture, lay,
};
use crate::file_id::FileId;
use crate::jobs::{Answer, ConflictPolicy, JobCtx, JobKind, JobQuestion, Operation, Outcome, Plan};
use crate::platform::elevate::helper::routing_tests::{Session, run_answering, snapshot};
use crate::{Location, Mask, VfsError};

/// The path under which the jobs see the files: a folder closed to this process.
struct Closed {
    _parent: TempDir,
    path: PathBuf,
}

impl Closed {
    fn new() -> Self {
        let parent = tempdir().unwrap();
        let path = parent.path().join("closed");
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        Self {
            _parent: parent,
            path,
        }
    }

    fn session(&self, real: &Path) -> Session {
        Session::closed(&self.path, real)
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o700));
    }
}

fn overwrite() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    }
}

/// Copies or moves `src/m`; a question ends the job.
fn transfer(
    session: &Session,
    moving: bool,
    to: &str,
    options: CopyOptions,
) -> (Outcome, Vec<JobQuestion>) {
    let (sources, target) = (vec![session.at("src/m")], session.at(to));
    let (outcome, asked, _) = if moving {
        let mut operation = Move::new(sources, target);
        operation.options.copy_options = options;
        run_answering(session, operation, &Answer::Abort)
    } else {
        let operation = Copy::with_options(sources, target, options);
        run_answering(session, operation, &Answer::Abort)
    };
    (outcome, asked)
}

/// `text` without the folder of the test and the times in questions, to compare
/// two runs.
fn neutral(text: &str, folders: &[&Path]) -> String {
    let text = folders.iter().fold(text.to_owned(), |text, folder| {
        text.replace(&folder.display().to_string(), "ROOT")
    });
    text.split(" (Unix time)")
        .map(|part| part.trim_end_matches(|c: char| c.is_ascii_digit()))
        .collect::<Vec<_>>()
        .join("TIME")
}

#[test]
fn a_closed_folder_is_as_safe_as_an_open_one() {
    for layout in LAYOUTS {
        for policy in POLICIES {
            for moving in [false, true] {
                for (masked, follow) in [(false, false), (true, false), (false, true)] {
                    if follow && policy != ConflictPolicy::Overwrite {
                        continue;
                    }
                    let case =
                        format!("{layout:?} {policy:?} move {moving} masked {masked} {follow}");
                    let run = |elevated: bool| {
                        let root = fixture();
                        lay(root.path(), layout);
                        let closed = Closed::new();
                        let session = if elevated {
                            closed.session(root.path())
                        } else {
                            Session::native(root.path())
                        };
                        let options = CopyOptions {
                            conflict_policy: policy,
                            follow_symlinks: follow,
                            mask: masked.then(|| Mask::parse("*").unwrap()),
                            ..CopyOptions::default()
                        };
                        let outcome = transfer(&session, moving, "dst", options);
                        assert_nothing_lost(root.path(), &CONTENTS, &case);
                        let folders = [closed.path.as_path(), root.path()];
                        (
                            neutral(&format!("{outcome:?}"), &folders),
                            neutral(&format!("{:#?}", snapshot(root.path())), &folders),
                        )
                    };
                    let (native, elevated) = (run(false), run(true));
                    if !native.0.starts_with("(Failed") {
                        assert_eq!(native.0, elevated.0, "{case}");
                    } else if policy == ConflictPolicy::RenameExisting {
                        // Refused before it starts, as the target leads into the source;
                        // in administrator mode that link is renamed.
                        continue;
                    } else {
                        // The same, but each item that is itself is asked about or
                        // reported.
                        let told = ["why: Itself", "are the same"];
                        let told = told.iter().any(|text| elevated.0.contains(text));
                        assert!(told, "{case}: {}", elevated.0);
                    }
                    assert_eq!(native.1, elevated.1, "{case}");
                }
            }
        }
    }
}

/// The fixture with another file system as `other`, `None` when there is none.
fn with_other_file_system() -> Option<(TempDir, TempDir)> {
    let root = fixture();
    let other = tempfile::tempdir_in("/dev/shm").ok()?;
    let device = |path: &Path| FileId::of_path(path).unwrap().device();
    if device(root.path()) == device(other.path()) {
        eprintln!("skipped: /dev/shm is on the same file system");
        return None;
    }
    symlink(other.path(), root.path().join("other")).unwrap();
    Some((root, other))
}

#[test]
fn a_closed_folder_is_copied_and_moved() {
    for moving in [false, true] {
        for target in ["dst", "other", "new"] {
            // Whether the folder is there already, with an older file in it.
            for merged in [false, true] {
                let case = format!("move {moving} to {target} merged {merged}");
                let Some((root, _other)) = with_other_file_system() else {
                    return;
                };
                let there = root.path().join(target).join("m");
                fs::create_dir_all(root.path().join(target)).unwrap();
                let _ = fs::remove_dir(&there);
                if merged {
                    file(&there.join("d/f"), "older");
                }
                let closed = Closed::new();
                let session = closed.session(root.path());
                let outcome = transfer(&session, moving, target, overwrite());
                assert_eq!(outcome, (Outcome::Ok, Vec::new()), "{case}");
                for (name, content) in [("d/f", 0), ("other/f", 1), ("top", 2)] {
                    let content = CONTENTS[content];
                    assert_eq!(fs::read_to_string(there.join(name)).unwrap(), content);
                }
                assert_eq!(root.path().join("src/m").exists(), !moving, "{case}");
            }
        }
    }
}

#[test]
fn another_file_in_a_closed_folder_gives_the_ordinary_question() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        file(&root.path().join("src/a"), "new");
        file(&root.path().join("dst/a"), "old");
        let closed = Closed::new();
        let session = closed.session(root.path());
        let (sources, target) = (vec![session.at("src/a")], session.at("dst"));
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::Ask,
            ask_blocked: true,
            ..CopyOptions::default()
        };
        let answer = Answer::Overwrite;
        let (outcome, asked, _) = if moving {
            let mut operation = Move::new(sources, target);
            operation.options.copy_options = options;
            run_answering(&session, operation, &answer)
        } else {
            let operation = Copy::with_options(sources, target, options);
            run_answering(&session, operation, &answer)
        };
        assert_eq!(outcome, Outcome::Ok);
        assert!(
            matches!(asked.as_slice(), [JobQuestion::Conflict { .. }]),
            "{asked:?}"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("dst/a")).unwrap(),
            "new"
        );
    }
}

/// The target is a link into the source, where nothing has the name yet.
#[test]
fn a_closed_folder_is_not_put_into_itself() {
    for moving in [false, true] {
        for inside in ["src/m", "src/m/d"] {
            let root = fixture();
            symlink(root.path().join(inside), root.path().join("back")).unwrap();
            let before = snapshot(root.path());
            let closed = Closed::new();
            let session = closed.session(root.path());
            let outcome = transfer(&session, moving, "back", overwrite());
            let case = format!("move {moving} into {inside}: {outcome:?}");
            assert!(!matches!(outcome.0, Outcome::Ok), "{case}");
            assert_eq!(snapshot(root.path()), before, "{case}");
        }
    }
}

type Look = Box<dyn FnOnce(&JobCtx) + Send>;

/// Runs something with the context of a job.
struct Probe(Option<Look>);

impl Operation for Probe {
    fn kind(&self) -> JobKind {
        JobKind::Copy
    }
    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }
    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        self.0.take().unwrap()(ctx);
        Outcome::Ok
    }
}

pub(super) fn probe<T: Send + 'static>(
    session: &Session,
    look: impl FnOnce(&JobCtx) -> T + Send + 'static,
) -> T {
    let found = Arc::new(Mutex::new(None));
    let told = Arc::clone(&found);
    let outcome = session.run(Probe(Some(Box::new(move |ctx| {
        *told.lock().unwrap() = Some(look(ctx));
    }))));
    assert_eq!(outcome, Outcome::Ok);
    found.lock().unwrap().take().unwrap()
}

/// What the helper cannot look at either counts as the same.
#[test]
fn what_nobody_can_look_at_is_left_alone() {
    let root = tempdir().unwrap();
    for name in ["a", "b", "hidden"] {
        file(&root.path().join(name), name);
    }
    symlink("b", root.path().join("link")).unwrap();
    symlink("hidden", root.path().join("veiled")).unwrap();
    let closed = Closed::new();
    let session = closed.session(root.path());
    let hidden = session.path("hidden");
    session.accounts().unseen.push(hidden);
    let at = |name: &str| session.at(name);
    let pairs = [
        ("a", "b", false),
        ("a", "missing", false),
        ("missing", "b", false),
        ("b", "link", true),
        ("a", "hidden", true),
        ("hidden", "a", true),
        ("a", "veiled", true),
        ("veiled", "a", true),
        // Links written in the place of links: where they lead does not matter.
        ("link", "veiled", false),
        ("veiled", "veiled", true),
    ];
    for (src, dst, same) in pairs {
        let (from, to) = (at(src), at(dst));
        let found = probe(&session, move |ctx| {
            Sources::new(std::slice::from_ref(&from), false).is_at(ctx, &from, &to)
        });
        assert_eq!(found, same, "{src} at {dst}");
    }
    for (src, dst, same) in [
        ("a", "b", false),
        ("a", "missing", false),
        ("a", "hidden", true),
        ("b", "link", false),
    ] {
        let (from, to) = (at(src), at(dst));
        let found = probe(&session, move |ctx| Sources::is_entry(ctx, &from, &to));
        assert_eq!(found, same, "{src} is {dst}");
    }
}

#[test]
fn the_helper_finds_the_same_folders_and_the_same_tree() {
    let root = fixture();
    lay(root.path(), Layout::FolderLinkToAnotherFolder);
    file(&root.path().join("elsewhere/e"), "elsewhere");
    let m = root.path().join("src/m");
    symlink("../../elsewhere", m.join("away")).unwrap();
    symlink("..", m.join("loop")).unwrap();
    symlink("nothing", m.join("broken")).unwrap();
    symlink("turning", m.join("turning")).unwrap();
    let closed = Closed::new();
    let session = closed.session(root.path());

    let above = |folder: &str| -> Vec<FileId> {
        let real = fs::canonicalize(root.path().join(folder)).unwrap();
        real.ancestors()
            .map(|folder| FileId::of_path(folder).unwrap())
            .collect()
    };
    for (path, folder) in [
        ("dst/m/new", "dst/m"),
        ("dst/m/d/new", "src/m/other"),
        ("dst/m/d/missing/deeper/new", "src/m/other"),
        ("src/m/broken/new", "src/m"),
        ("src/m/loop/new", "src"),
    ] {
        let path = session.path(path);
        let found = probe(&session, move |ctx| {
            HelperLook::of(ctx).unwrap().folders_above(&path).unwrap()
        });
        assert_eq!(found, above(folder), "{folder}");
    }

    let own = |path: &Path| FileId::of(path, &fs::symlink_metadata(path).unwrap()).unwrap();
    let mut expected: BTreeSet<_> = [
        "", "d", "d/f", "other", "other/f", "top", "away", "loop", "broken", "turning",
    ]
    .iter()
    .map(|name| format!("{:?}", own(&m.join(name))))
    .collect();
    for follow in [false, true] {
        if follow {
            for name in ["elsewhere", "elsewhere/e"] {
                expected.insert(format!("{:?}", own(&root.path().join(name))));
            }
        }
        let roots = [Location::Local(session.path("src/m"))];
        let found = probe(&session, move |ctx| {
            HelperLook::of(ctx).unwrap().tree(ctx, &roots, follow)
        });
        let found: BTreeSet<_> = found.iter().map(|id| format!("{id:?}")).collect();
        assert_eq!(found, expected, "follow {follow}");
    }
}
