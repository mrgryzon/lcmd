//! A folder onto a folder under "Overwrite if newer / smaller / larger": the
//! rule decides for each file inside, a move takes away only what it copied.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use tempfile::{TempDir, tempdir};

use super::CopyOptions;
use super::copy::Copy;
use super::move_op::Move;
use crate::Location;
use crate::jobs::{
    Answer, ConflictPolicy, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome,
};
use crate::location::ArchivePath;

/// 2019, 2020 and 2021.
const OLD: u64 = 1_550_000_000;
const MIDDLE: u64 = 1_580_000_000;
const NEW: u64 = 1_610_000_000;

fn run(
    operation: impl Operation + 'static,
    mut answer: impl FnMut(&JobQuestion) -> Answer,
) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(10)).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            JobEvent::Question {
                question, reply, ..
            } => {
                let _ = reply.send(answer(&question));
            }
            _ => {}
        }
    }
}

fn no_question(question: &JobQuestion) -> Answer {
    panic!("unexpected question {question:?}");
}

fn dated(path: &Path, seconds: u64) {
    let mut options = fs::File::options();
    options.read(true);
    // Windows sets a time only through a handle that may write, and hands one
    // out for a folder only with `FILE_FLAG_BACKUP_SEMANTICS`.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.write(true).custom_flags(0x0200_0000);
    }
    options
        .open(path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

fn file(path: &Path, content: &str, seconds: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    dated(path, seconds);
}

/// Every file (its content) and folder (`/`) under `root`, links as `-> x`.
fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            // Spelled with `/` on every platform, as the expected trees are.
            let name = path.strip_prefix(root).unwrap().display().to_string();
            let name = name.replace(std::path::MAIN_SEPARATOR, "/");
            let kind = fs::symlink_metadata(&path).unwrap();
            if kind.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                found.insert(name, format!("-> {}", target.display()));
            } else if kind.is_dir() {
                found.insert(name, "/".to_owned());
                walk(root, &path, found);
            } else {
                found.insert(name, fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

fn expected(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(name, content)| ((*name).to_owned(), (*content).to_owned()))
        .collect()
}

/// `src/m` with old and new files at two depths, `dst/m` with others, and the
/// folder `dst/m` dated older than `src/m` (or newer, with `folder_newer`):
/// the date of the folders must not matter.
fn fixture(folder_newer: bool) -> TempDir {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    file(&src.join("m/one"), "new one", NEW);
    file(&src.join("m/deep/x"), "OLD", OLD);
    file(&src.join("m/deep/fresh"), "fresh", OLD);
    file(&src.join("m/deep/more/y"), "a long new y", NEW);
    file(&dst.join("m/one"), "old one!", OLD);
    file(&dst.join("m/deep/x"), "newer x", MIDDLE);
    file(&dst.join("m/deep/more/y"), "y", OLD);
    file(&dst.join("m/deep/own"), "own", OLD);
    dated(&src.join("m"), MIDDLE);
    dated(&dst.join("m"), if folder_newer { NEW } else { OLD });
    root
}

fn options(policy: ConflictPolicy) -> CopyOptions {
    CopyOptions {
        conflict_policy: policy,
        ..CopyOptions::default()
    }
}

fn copy(root: &Path, options: CopyOptions) -> Copy {
    Copy::with_options(
        vec![Location::local(root.join("src/m"))],
        Location::local(root.join("dst")),
        options,
    )
}

fn moving(root: &Path, options: CopyOptions) -> Move {
    let mut operation = Move::new(
        vec![Location::local(root.join("src/m"))],
        Location::local(root.join("dst")),
    );
    operation.options.copy_options = options;
    operation
}

fn skipped(root: &Path, names: &[&str]) -> Outcome {
    let mut skipped: Vec<_> = names
        .iter()
        .map(|name| Location::local(root.join(name)))
        .collect();
    skipped.sort_by_key(ToString::to_string);
    Outcome::Partial {
        errors: Vec::new(),
        skipped,
        links: crate::jobs::LeftOutLinks::default(),
    }
}

fn sorted(mut outcome: Outcome) -> Outcome {
    if let Outcome::Partial { skipped, .. } = &mut outcome {
        skipped.sort_by_key(ToString::to_string);
    }
    outcome
}

/// What each rule keeps of the fixture: (rule, kept source files).
const RULES: [(ConflictPolicy, Answer, &[&str]); 3] = [
    (
        ConflictPolicy::OverwriteOlder,
        Answer::OverwriteOlder,
        &["src/m/deep/x"],
    ),
    // Smaller at the destination: "y" only; "one" and "x" are larger there.
    (
        ConflictPolicy::OverwriteSmaller,
        Answer::OverwriteSmaller,
        &["src/m/deep/x", "src/m/one"],
    ),
    (
        ConflictPolicy::OverwriteLarger,
        Answer::OverwriteLarger,
        &["src/m/deep/more/y"],
    ),
];

/// The destination after a merge that kept `kept`.
fn merged(kept: &[&str]) -> BTreeMap<String, String> {
    let pick = |name: &str, new: &'static str, old: &'static str| {
        if kept.contains(&name) { old } else { new }
    };
    expected(&[
        ("m", "/"),
        ("m/one", pick("src/m/one", "new one", "old one!")),
        ("m/deep", "/"),
        ("m/deep/x", pick("src/m/deep/x", "OLD", "newer x")),
        ("m/deep/fresh", "fresh"),
        ("m/deep/own", "own"),
        ("m/deep/more", "/"),
        (
            "m/deep/more/y",
            pick("src/m/deep/more/y", "a long new y", "y"),
        ),
    ])
}

#[test]
fn a_rule_decides_for_each_file_inside_a_folder() {
    for (policy, answer, kept) in RULES {
        for (folder_newer, asked) in [(false, false), (true, false), (false, true), (true, true)] {
            let case = format!("{policy:?}, folder newer {folder_newer}, asked {asked}");
            let root = fixture(folder_newer);
            let before = tree(&root.path().join("src"));
            let outcome = if asked {
                let mut questions = 0;
                let outcome = run(copy(root.path(), CopyOptions::default()), |question| {
                    let JobQuestion::Conflict { offers, .. } = question else {
                        panic!("unexpected question {question:?}");
                    };
                    assert!(offers.folders, "{case}");
                    questions += 1;
                    answer.clone()
                });
                assert_eq!(questions, 1, "{case}");
                outcome
            } else {
                run(copy(root.path(), options(policy)), no_question)
            };
            assert_eq!(sorted(outcome), skipped(root.path(), kept), "{case}");
            assert_eq!(tree(&root.path().join("dst")), merged(kept), "{case}");
            assert_eq!(tree(&root.path().join("src")), before, "{case}");
        }
    }
}

#[test]
fn a_move_leaves_what_the_rule_keeps_and_its_folders() {
    for (policy, _, kept) in RULES {
        for verify in [false, true] {
            let case = format!("{policy:?}, verify {verify}");
            let root = fixture(false);
            // A folder with nothing kept in it goes.
            file(&root.path().join("src/m/all/z"), "z", NEW);
            let options = CopyOptions {
                verify,
                ..options(policy)
            };
            let outcome = run(moving(root.path(), options), no_question);
            assert_eq!(sorted(outcome), skipped(root.path(), kept), "{case}");
            let mut there = merged(kept);
            there.insert("m/all".into(), "/".into());
            there.insert("m/all/z".into(), "z".into());
            assert_eq!(tree(&root.path().join("dst")), there, "{case}");
            let mut left = BTreeMap::from([("m".to_owned(), "/".to_owned())]);
            for name in kept {
                let name = name.strip_prefix("src/").unwrap();
                let content = match name {
                    "m/one" => "new one",
                    "m/deep/x" => "OLD",
                    _ => "a long new y",
                };
                left.insert(name.to_owned(), content.to_owned());
                let mut folder = Path::new(name).parent().unwrap();
                while folder != Path::new("") {
                    left.insert(folder.display().to_string(), "/".to_owned());
                    folder = folder.parent().unwrap();
                }
            }
            assert_eq!(tree(&root.path().join("src")), left, "{case}");
        }
    }
}

#[test]
fn a_move_with_nothing_kept_takes_the_folder_away() {
    let root = tempdir().unwrap();
    file(&root.path().join("src/m/a"), "new", NEW);
    file(&root.path().join("dst/m/a"), "old", OLD);
    let outcome = run(
        moving(root.path(), options(ConflictPolicy::OverwriteOlder)),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(tree(&root.path().join("src")), expected(&[]));
    assert_eq!(
        tree(&root.path().join("dst")),
        expected(&[("m", "/"), ("m/a", "new")])
    );
}

#[cfg(unix)]
#[test]
fn an_empty_folder_that_is_there_is_not_renamed_over() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    file(&root.path().join("src/m/a"), "new", NEW);
    let there = root.path().join("dst/m");
    fs::create_dir_all(&there).unwrap();
    fs::set_permissions(&there, fs::Permissions::from_mode(0o700)).unwrap();
    let outcome = run(
        moving(root.path(), options(ConflictPolicy::OverwriteOlder)),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    let mode = fs::metadata(&there).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn apply_to_all_merges_every_later_folder() {
    let root = tempdir().unwrap();
    for folder in ["a", "b"] {
        file(&root.path().join(format!("src/{folder}/f")), "old", OLD);
        file(&root.path().join(format!("dst/{folder}/f")), "new", NEW);
    }
    let sources = vec![
        Location::local(root.path().join("src/a")),
        Location::local(root.path().join("src/b")),
    ];
    let mut operation = Move::new(sources, Location::local(root.path().join("dst")));
    operation.options.copy_options = CopyOptions::default();
    let mut questions = 0;
    let outcome = run(operation, |_| {
        questions += 1;
        Answer::ApplyToAll(Box::new(Answer::OverwriteOlder))
    });
    assert_eq!(questions, 1);
    assert_eq!(
        sorted(outcome),
        skipped(root.path(), &["src/a/f", "src/b/f"])
    );
    assert_eq!(fs::read(root.path().join("dst/b/f")).unwrap(), b"new");
    assert_eq!(fs::read(root.path().join("src/b/f")).unwrap(), b"old");
}

/// File onto folder, folder onto file, a link onto a file, onto a folder and
/// onto a link, and a file onto a link: all newer than what is there, all kept.
#[cfg(unix)]
#[test]
fn what_is_of_another_kind_is_kept() {
    for is_move in [false, true] {
        let root = tempdir().unwrap();
        let (src, dst) = (root.path().join("src/m"), root.path().join("dst/m"));
        file(&src.join("file_on_folder"), "file", NEW);
        file(&dst.join("file_on_folder/in"), "in", OLD);
        file(&src.join("folder_on_file/in"), "in", NEW);
        file(&dst.join("folder_on_file"), "was a file", OLD);
        for name in ["link_on_file", "link_on_folder", "link_on_link"] {
            std::os::unix::fs::symlink("nowhere", src.join(name)).unwrap();
        }
        file(&dst.join("link_on_file"), "file", OLD);
        file(&dst.join("link_on_folder/in"), "in", OLD);
        std::os::unix::fs::symlink("elsewhere", dst.join("link_on_link")).unwrap();
        file(&src.join("file_on_link"), "file", NEW);
        std::os::unix::fs::symlink("elsewhere", dst.join("file_on_link")).unwrap();
        let (before_src, before_dst) = (tree(&src), tree(&dst));
        for policy in [
            ConflictPolicy::OverwriteOlder,
            ConflictPolicy::OverwriteSmaller,
            ConflictPolicy::OverwriteLarger,
        ] {
            let outcome = if is_move {
                run(moving(root.path(), options(policy)), no_question)
            } else {
                run(copy(root.path(), options(policy)), no_question)
            };
            let kept = [
                "src/m/file_on_folder",
                "src/m/folder_on_file",
                "src/m/link_on_file",
                "src/m/link_on_folder",
                "src/m/link_on_link",
                "src/m/file_on_link",
            ];
            assert_eq!(sorted(outcome), skipped(root.path(), &kept), "{policy:?}");
            assert_eq!(tree(&src), before_src, "{policy:?}");
            assert_eq!(tree(&dst), before_dst, "{policy:?}");
        }
    }
}

/// The same kinds as the items the job names itself, where a folder is one of
/// the two.
#[test]
fn a_named_item_never_replaces_a_folder_or_the_reverse() {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    file(&src.join("a"), "file", NEW);
    file(&dst.join("a/in"), "in", OLD);
    file(&src.join("b/in"), "in", NEW);
    file(&dst.join("b"), "was a file", OLD);
    let before = tree(&dst);
    for policy in [
        ConflictPolicy::OverwriteOlder,
        ConflictPolicy::OverwriteSmaller,
        ConflictPolicy::OverwriteLarger,
    ] {
        let operation = Copy::with_options(
            vec![
                Location::local(src.join("a")),
                Location::local(src.join("b")),
            ],
            Location::local(&dst),
            options(policy),
        );
        let outcome = run(operation, no_question);
        assert_eq!(sorted(outcome), skipped(root.path(), &["src/a", "src/b"]));
        assert_eq!(tree(&dst), before);
    }
}

/// A link to a folder at the destination is merged through, as plain
/// "Overwrite" does.
#[cfg(unix)]
#[test]
fn a_link_to_a_folder_at_the_destination_is_merged_as_by_overwrite() {
    for (policy, content) in [
        (ConflictPolicy::Overwrite, "source"),
        (ConflictPolicy::OverwriteOlder, "newer"),
    ] {
        for depth in ["m", "m/sub"] {
            let root = tempdir().unwrap();
            let (src, dst) = (root.path().join("src"), root.path().join("dst"));
            file(&src.join(depth).join("f"), "source", MIDDLE);
            file(&src.join(depth).join("added"), "added", OLD);
            let elsewhere = root.path().join("elsewhere");
            file(&elsewhere.join("f"), "newer", NEW);
            fs::create_dir_all(dst.join(depth).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&elsewhere, dst.join(depth)).unwrap();
            let outcome = run(copy(root.path(), options(policy)), no_question);
            assert!(
                matches!(&outcome, Outcome::Ok | Outcome::Partial { .. }),
                "{policy:?} {depth}: {outcome:?}"
            );
            assert_eq!(
                tree(&elsewhere),
                expected(&[("added", "added"), ("f", content)]),
                "{policy:?} {depth}"
            );
            assert!(fs::symlink_metadata(dst.join(depth)).unwrap().is_symlink());
        }
    }
}

/// A followed link is compared by what it leads to, and a move removes the
/// link only when all of it was copied, never what it leads to.
#[cfg(unix)]
#[test]
fn a_move_that_follows_links_keeps_what_is_behind_them() {
    for target_newer in [false, true] {
        let root = tempdir().unwrap();
        let (src, dst) = (root.path().join("src"), root.path().join("dst"));
        let elsewhere = root.path().join("elsewhere");
        file(&elsewhere.join("f"), "behind", MIDDLE);
        fs::create_dir_all(src.join("m")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, src.join("m/link")).unwrap();
        let there = if target_newer { NEW } else { OLD };
        file(&dst.join("m/link/f"), "there", there);
        let options = CopyOptions {
            follow_symlinks: true,
            ..options(ConflictPolicy::OverwriteOlder)
        };
        let outcome = run(moving(root.path(), options), no_question);
        assert_eq!(tree(&elsewhere), expected(&[("f", "behind")]));
        if target_newer {
            assert!(matches!(&outcome, Outcome::Partial { errors, skipped, .. }
                    if errors.is_empty() && skipped.len() == 1));
            assert!(
                fs::symlink_metadata(src.join("m/link"))
                    .unwrap()
                    .is_symlink()
            );
            assert_eq!(fs::read(dst.join("m/link/f")).unwrap(), b"there");
        } else {
            assert_eq!(outcome, Outcome::Ok);
            assert!(!src.join("m").exists());
            assert_eq!(fs::read(dst.join("m/link/f")).unwrap(), b"behind");
        }
    }
}

/// A masked copy asks about each file: a file never replaces a folder there
/// either.
#[test]
fn a_masked_copy_keeps_a_folder_where_a_file_would_go() {
    let root = tempdir().unwrap();
    file(&root.path().join("src/m/a.txt"), "file", NEW);
    file(&root.path().join("dst/m/a.txt/in"), "in", OLD);
    let options = CopyOptions {
        mask: Some(crate::Mask::parse("*.txt").unwrap()),
        ..options(ConflictPolicy::OverwriteLarger)
    };
    let outcome = run(copy(root.path(), options), no_question);
    assert_eq!(outcome, skipped(root.path(), &["src/m/a.txt"]));
}

#[test]
fn comments_go_with_the_files_that_were_copied() {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    file(&src.join("m/a"), "a", NEW);
    file(&src.join("m/b"), "old b", OLD);
    file(
        &src.join("m/descript.ion"),
        "a from the source\nb not this\n",
        OLD,
    );
    file(&dst.join("m/b"), "new b", NEW);
    file(&dst.join("m/descript.ion"), "b of the destination\n", NEW);
    let mut operation = moving(root.path(), options(ConflictPolicy::OverwriteOlder));
    operation.set_comment_sync(crate::comments::CommentSync::new(
        crate::config::CommentStorage::DescriptIon,
        crate::code_page::CodePage::Cp1252,
    ));
    run(operation, no_question);
    let comments = fs::read_to_string(dst.join("m/descript.ion")).unwrap();
    assert!(comments.contains("a from the source"), "{comments}");
    assert!(comments.contains("b of the destination"), "{comments}");
    assert!(!comments.contains("not this"), "{comments}");
}

/// Copying out of an archive merges under the rule as well.
#[test]
fn a_folder_of_an_archive_is_ruled_file_by_file() {
    let root = tempdir().unwrap();
    let archive = root.path().join("a.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    let dated = zip::write::SimpleFileOptions::default()
        .last_modified_time(zip::DateTime::from_date_and_time(2020, 1, 1, 0, 0, 0).unwrap());
    for name in ["m/x", "m/y"] {
        zip.start_file(name, dated).unwrap();
        std::io::Write::write_all(&mut zip, b"from the archive").unwrap();
    }
    zip.finish().unwrap();
    file(&root.path().join("dst/m/x"), "newer", NEW);
    file(&root.path().join("dst/m/y"), "older", OLD);
    let member = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: ArchivePath("m".into()),
    };
    let operation = Copy::with_options(
        vec![member],
        Location::local(root.path().join("dst")),
        options(ConflictPolicy::OverwriteOlder),
    );
    let Outcome::Partial {
        errors, skipped, ..
    } = run(operation, no_question)
    else {
        panic!("the newer file is kept");
    };
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(skipped.len(), 1);
    assert_eq!(fs::read(root.path().join("dst/m/x")).unwrap(), b"newer");
    assert_eq!(
        fs::read(root.path().join("dst/m/y")).unwrap(),
        b"from the archive"
    );
}

/// What the job counts as done is what it looked at, and the bytes are those
/// it wrote.
#[test]
fn progress_counts_the_bytes_that_were_copied() {
    let root = fixture(false);
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(copy(root.path(), options(ConflictPolicy::OverwriteOlder)));
    let mut last = None;
    loop {
        match events.recv_timeout(Duration::from_secs(10)).unwrap() {
            JobEvent::Progress { progress, .. } => last = Some(progress),
            JobEvent::State {
                state: JobState::Finished(_),
                ..
            } => break,
            _ => {}
        }
    }
    let progress = last.expect("progress");
    assert_eq!(progress.files_done, progress.files_total);
    // "new one", "fresh" and "a long new y"; "OLD" was kept.
    assert_eq!(progress.bytes_done, 7 + 5 + 12);
}

/// A destination folder that is a link back to the source folder: it is left
/// alone under a rule too, and a move takes nothing of it away.
#[cfg(unix)]
#[test]
fn a_link_back_to_the_source_loses_nothing_under_a_rule() {
    for (policy, _, _) in RULES {
        let root = tempdir().unwrap();
        file(&root.path().join("src/m/d/f"), "only copy", NEW);
        fs::create_dir_all(root.path().join("dst/m")).unwrap();
        std::os::unix::fs::symlink(root.path().join("src/m/d"), root.path().join("dst/m/d"))
            .unwrap();
        let outcome = run(moving(root.path(), options(policy)), no_question);
        let Outcome::Partial {
            errors, skipped, ..
        } = outcome
        else {
            panic!("{policy:?}: {outcome:?}");
        };
        assert!(skipped.is_empty(), "{policy:?}: {skipped:?}");
        assert_eq!(errors.len(), 1, "{policy:?}: {errors:?}");
        assert_eq!(
            errors[0].location,
            Location::local(root.path().join("src/m/d"))
        );
        assert_eq!(
            fs::read(root.path().join("src/m/d/f")).unwrap(),
            b"only copy"
        );
    }
}
