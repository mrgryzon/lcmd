//! Adding files to a ZIP or TAR archive that has members of those names: the
//! conflict question, each of its answers, folders, and what the rewritten
//! archive holds.
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::jobs::{Answer, ConflictOffers, ConflictPolicy, JobQuestion, Outcome};
use crate::location::ArchivePath;
use crate::vfs::ArchiveVfs;
use crate::vfs::archive::Codec;
use crate::{CancelToken, Location, Vfs};

use super::AddToArchive;
use super::tar_replace_tests::compress;
use super::tests::{manager, tar_entry_bytes, tar_with};

/// When the members were written.
const THEN: u64 = 1_700_000_000;

const ARCHIVES: [&str; 3] = ["t.zip", "t.tar", "t.tar.gz"];

/// Files (folders end in `/`).
type Items<'a> = &'a [(&'a str, &'a str)];

fn all(answer: Answer) -> Answer {
    Answer::ApplyToAll(Box::new(answer))
}

fn rename(name: &str) -> Answer {
    Answer::Rename(name.to_owned())
}

struct Asked {
    source: Location,
    target: Location,
    source_meta: Option<String>,
    target_meta: Option<String>,
    offers: ConflictOffers,
}

struct Case {
    root: tempfile::TempDir,
    archive: PathBuf,
    before: Vec<u8>,
}

impl Case {
    fn new(name: &str, members: Items<'_>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join(name);
        let before = if name == "t.zip" {
            zip_of(members)
        } else {
            let tar = tar_with(|builder| {
                for (name, data) in members {
                    let (kind, mode) = if name.ends_with('/') {
                        (tar::EntryType::Directory, 0o755)
                    } else {
                        (tar::EntryType::Regular, 0o644)
                    };
                    tar_entry_bytes(builder, name, kind, mode, None, data.as_bytes());
                }
            });
            let gzip = name == "t.tar.gz";
            compress(if gzip { Codec::Gzip } else { Codec::None }, &tar)
        };
        fs::write(&archive, &before).unwrap();
        Self {
            root,
            archive,
            before,
        }
    }

    /// Writes the source `path` in the folder `src`, `age` seconds after (or
    /// before) the members.
    fn source(&self, path: &str, data: &str, age: i64) -> Location {
        let file = self.root.path().join("src").join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, data).unwrap();
        // Archives keep whole seconds: the rest does not make it newer.
        let time = UNIX_EPOCH
            + Duration::from_secs(THEN.checked_add_signed(age).unwrap())
            + Duration::from_millis(500);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(time)
            .unwrap();
        Location::local(file)
    }

    fn folder(&self, path: &str) -> Location {
        Location::local(self.root.path().join("src").join(path))
    }

    fn add(&self, sources: &[Location]) -> AddToArchive {
        AddToArchive::new(&self.archive, sources.to_vec(), PathBuf::new())
    }

    /// Runs `operation`, which must ask exactly the questions `answers` are for.
    fn run(&self, operation: AddToArchive, answers: &[Answer]) -> (Outcome, Vec<Asked>) {
        self.run_with(operation, answers, || {})
    }

    /// [`Self::run`]; `meanwhile` happens while each question is open.
    fn run_with(
        &self,
        operation: AddToArchive,
        answers: &[Answer],
        meanwhile: impl Fn(),
    ) -> (Outcome, Vec<Asked>) {
        let manager = manager();
        let events = manager.subscribe();
        let id = manager.submit(operation);
        let mut answers = answers.iter();
        let mut asked = Vec::new();
        let outcome = loop {
            match events.recv_timeout(Duration::from_secs(60)).unwrap() {
                crate::JobEvent::Question {
                    question:
                        JobQuestion::Conflict {
                            src,
                            dst,
                            src_meta,
                            dst_meta,
                            offers,
                        },
                    reply,
                    ..
                } => {
                    assert_eq!(
                        fs::read(&self.archive).unwrap(),
                        self.before,
                        "asked after the archive was written"
                    );
                    meanwhile();
                    asked.push(Asked {
                        source: src,
                        target: dst,
                        source_meta: src_meta,
                        target_meta: dst_meta,
                        offers,
                    });
                    let answer = answers.next().expect("one question more than expected");
                    reply.send(answer.clone()).unwrap();
                }
                crate::JobEvent::Question { question, .. } => panic!("{question:?}"),
                crate::JobEvent::State {
                    id: event_id,
                    state: crate::JobState::Finished(outcome),
                } if event_id == id => break outcome,
                _ => {}
            }
        };
        assert_eq!(answers.count(), 0, "questions not asked");
        // Nothing is left next to the archive.
        for entry in fs::read_dir(self.root.path()).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                name == "src" || name == self.archive.file_name().unwrap(),
                "{name:?}"
            );
        }
        (outcome, asked)
    }

    fn member(&self, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(&self.archive)),
            inner: ArchivePath(inner.into()),
        }
    }

    /// The files the archive browser shows, with their contents.
    fn files(&self) -> BTreeMap<String, String> {
        fn walk(vfs: &ArchiveVfs, folder: &Location, files: &mut BTreeMap<String, String>) {
            let mut entries = Vec::new();
            vfs.read_dir(folder, &CancelToken::default(), &mut |found| {
                entries.extend(found);
            })
            .unwrap();
            for entry in entries {
                if entry.is_dir() {
                    walk(vfs, &entry.location, files);
                    continue;
                }
                let Location::Archive { inner, .. } = &entry.location else {
                    unreachable!()
                };
                let mut data = String::new();
                vfs.open_read(&entry.location)
                    .unwrap()
                    .read_to_string(&mut data)
                    .unwrap();
                files.insert(inner.0.to_string_lossy().replace('\\', "/"), data);
            }
        }
        let mut files = BTreeMap::new();
        walk(&ArchiveVfs::default(), &self.member(""), &mut files);
        files
    }

    #[track_caller]
    fn assert_files(&self, expected: Items<'_>) {
        let expected = expected
            .iter()
            .map(|(name, data)| ((*name).to_owned(), (*data).to_owned()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(self.files(), expected, "{}", self.archive.display());
    }

    /// The archive is the same file as before, not one with the same members.
    #[track_caller]
    fn assert_untouched(&self) {
        assert_eq!(fs::read(&self.archive).unwrap(), self.before);
    }
}

fn zip_of(members: Items<'_>) -> Vec<u8> {
    let options = super::zip_extract::with_utc_mtime(
        zip::write::SimpleFileOptions::default(),
        UNIX_EPOCH + Duration::from_secs(THEN),
    )
    .unwrap();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in members {
        if name.ends_with('/') {
            zip.add_directory(*name, options.clone()).unwrap();
        } else {
            zip.start_file(*name, options.clone()).unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

fn partial(skipped: &[&Location]) -> Outcome {
    Outcome::Partial {
        errors: Vec::new(),
        skipped: skipped.iter().map(|location| (*location).clone()).collect(),
        links: crate::jobs::LeftOutLinks::default(),
    }
}

#[track_caller]
fn assert_failed(outcome: &Outcome, source: &Location, message: &str) {
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(&errors[0].location, source);
    assert!(errors[0].message.contains(message), "{errors:?}");
}

const MEMBERS: Items<'_> = &[("a.txt", "12345"), ("sub/b.txt", "b"), ("other", "other")];

#[test]
fn every_answer_is_carried_out() {
    // The answer, the source's content and age, and whether it is written.
    let cases = [
        (Answer::Overwrite, "new", -5, true),
        (Answer::Skip, "new", 5, false),
        (Answer::OverwriteOlder, "new", 5, true),
        (Answer::OverwriteOlder, "new", -5, false),
        // Not changed since it was added.
        (Answer::OverwriteOlder, "12345", 0, false),
        (Answer::OverwriteSmaller, "longer", 0, true),
        (Answer::OverwriteSmaller, "equal", 0, false),
        (Answer::OverwriteSmaller, "new", 0, false),
        (Answer::OverwriteLarger, "new", 0, true),
        (Answer::OverwriteLarger, "equal", 0, false),
        (Answer::OverwriteLarger, "longer", 0, false),
    ];
    for name in ARCHIVES {
        for (answer, data, age, written) in &cases {
            // Asked, and as the policy chosen before.
            for policy in [false, true] {
                let what = format!("{name} {answer:?} {data} {age} {policy}");
                let case = Case::new(name, MEMBERS);
                let source = case.source("a.txt", data, *age);
                let job = case.add(std::slice::from_ref(&source));
                let (outcome, asked) = if policy {
                    let policy = match answer {
                        Answer::Overwrite => ConflictPolicy::Overwrite,
                        Answer::Skip => ConflictPolicy::Skip,
                        Answer::OverwriteOlder => ConflictPolicy::OverwriteOlder,
                        Answer::OverwriteSmaller => ConflictPolicy::OverwriteSmaller,
                        _ => ConflictPolicy::OverwriteLarger,
                    };
                    case.run(job.with_conflict_policy(policy), &[])
                } else {
                    case.run(job, std::slice::from_ref(answer))
                };
                assert_eq!(asked.len(), usize::from(!policy), "{what}");
                if *written {
                    assert_eq!(outcome, Outcome::Ok, "{what}");
                    case.assert_files(&[("a.txt", data), MEMBERS[1], MEMBERS[2]]);
                } else {
                    assert_eq!(outcome, partial(&[&source]), "{what}");
                    case.assert_untouched();
                }
            }
        }
    }
}

#[test]
fn the_question_shows_both_sides_and_is_asked_only_for_a_taken_name() {
    for name in ARCHIVES {
        let case = Case::new(name, MEMBERS);
        let free = case.source("free.txt", "free", 0);
        let taken = case.source("b.txt", "new b", 60);
        let mut job = case.add(&[free, taken.clone()]);
        job.directory = "sub".into();
        let (outcome, asked) = case.run(job, &[Answer::Overwrite]);
        assert_eq!(outcome, Outcome::Ok);
        let [asked] = asked.as_slice() else {
            panic!("{} questions", asked.len());
        };
        assert_eq!(asked.source, taken);
        assert_eq!(asked.target, case.member("sub/b.txt"));
        assert_eq!(
            asked.source_meta.as_deref(),
            Some(&*format!("5 bytes · Modified {} (Unix time)", THEN + 60))
        );
        assert_eq!(
            asked.target_meta.as_deref(),
            Some(&*format!("1 bytes · Modified {THEN} (Unix time)"))
        );
        assert_eq!(
            asked.offers,
            ConflictOffers {
                sizes: true,
                rename_existing: false,
                resume: false,
                folders: false,
                same: Some(false),
            }
        );
        case.assert_files(&[
            MEMBERS[0],
            ("sub/b.txt", "new b"),
            ("sub/free.txt", "free"),
            MEMBERS[2],
        ]);
    }
}

#[test]
fn a_new_name_is_free_or_asked_about_again() {
    let members: Items<'_> = &[("a.txt", "12345"), ("a (1).txt", "one")];
    for name in ARCHIVES {
        let with = |added: (&'static str, &'static str)| [members[0], members[1], added];
        // Automatic, by the answer and by the policies.
        for policy in [
            ConflictPolicy::Ask,
            ConflictPolicy::AutoRename,
            ConflictPolicy::RenameExisting,
        ] {
            let case = Case::new(name, members);
            let source = case.source("a.txt", "new", 0);
            let answers: &[Answer] = if policy == ConflictPolicy::Ask {
                &[rename("")]
            } else {
                &[]
            };
            let job = case.add(&[source]).with_conflict_policy(policy);
            assert_eq!(case.run(job, answers).0, Outcome::Ok);
            case.assert_files(&with(("a (2).txt", "new")));
        }

        // Typed; a taken one asks again, about that member.
        let case = Case::new(name, members);
        let source = case.source("a.txt", "new", 0);
        let (outcome, asked) = case.run(
            case.add(&[source]),
            &[rename("a (1).txt"), rename("mine.txt")],
        );
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(asked[1].target, case.member("a (1).txt"));
        case.assert_files(&with(("mine.txt", "new")));

        // A name that is a path never gets into the archive.
        for bad in ["../x", "x/y", "x\\y", "..", ".", "/x"] {
            let case = Case::new(name, members);
            let source = case.source("a.txt", "new", 0);
            let (outcome, _) = case.run(case.add(std::slice::from_ref(&source)), &[rename(bad)]);
            assert_failed(&outcome, &source, "Invalid conflict rename");
            case.assert_untouched();
        }
    }
}

#[test]
fn apply_to_all_holds_for_the_rest_and_abort_leaves_the_archive() {
    let members: Items<'_> = &[("a", "a"), ("b", "b"), ("c", "c")];
    for name in ARCHIVES {
        let make = || {
            let case = Case::new(name, members);
            let sources = ["a", "b", "c", "d"].map(|name| case.source(name, "new", 0));
            (case, sources)
        };
        let (case, sources) = make();
        let (outcome, _) = case.run(case.add(&sources), &[Answer::Skip, all(Answer::Overwrite)]);
        assert_eq!(outcome, partial(&[&sources[0]]));
        case.assert_files(&[("a", "a"), ("b", "new"), ("c", "new"), ("d", "new")]);

        let (case, sources) = make();
        let (outcome, _) = case.run(case.add(&sources), &[all(rename(""))]);
        assert_eq!(outcome, Outcome::Ok);
        let added = [("a (1)", "new"), ("b (1)", "new"), ("c (1)", "new")];
        case.assert_files(&[members, &added, &[("d", "new")]].concat());

        // A typed name is for one file.
        let (case, sources) = make();
        let (outcome, _) = case.run(
            case.add(&sources),
            &[all(rename("x")), Answer::Overwrite, Answer::Overwrite],
        );
        assert_eq!(outcome, Outcome::Ok);
        case.assert_files(&[
            ("a", "a"),
            ("b", "new"),
            ("c", "new"),
            ("d", "new"),
            ("x", "new"),
        ]);

        let (case, sources) = make();
        let (outcome, _) = case.run(case.add(&sources), &[Answer::Overwrite, Answer::Abort]);
        assert_eq!(outcome, Outcome::Cancelled);
        case.assert_untouched();
    }
}

#[test]
fn folders_merge_and_their_files_are_asked_about() {
    let members: Items<'_> = &[
        ("d/", ""),
        ("d/a", "a"),
        ("d/deep/b", "b"),
        ("d/keep", "keep"),
    ];
    for name in ARCHIVES {
        let case = Case::new(name, members);
        case.source("d/a", "new a", 0);
        case.source("d/deep/b", "new b", 0);
        case.source("d/deep/c", "new c", 0);
        let (outcome, asked) = case.run(case.add(&[case.folder("d")]), &[all(Answer::Overwrite)]);
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(asked.len(), 1);
        case.assert_files(&[
            ("d/a", "new a"),
            ("d/deep/b", "new b"),
            ("d/deep/c", "new c"),
            ("d/keep", "keep"),
        ]);

        // Folders that are there with nothing new in them: not rewritten.
        let case = Case::new(name, members);
        fs::create_dir_all(case.root.path().join("src/d/deep")).unwrap();
        let (outcome, _) = case.run(case.add(&[case.folder("d")]), &[]);
        assert_eq!(outcome, Outcome::Ok);
        case.assert_untouched();
    }
}

#[test]
fn a_file_and_a_folder_of_one_name_do_not_replace_each_other() {
    let members: Items<'_> = &[("d/x", "x"), ("f", "f")];
    for name in ARCHIVES {
        // A file where the archive has a folder.
        let file = |answer: Answer| {
            let case = Case::new(name, members);
            let source = case.source("d", "file", 0);
            let (outcome, _) = case.run(case.add(std::slice::from_ref(&source)), &[answer]);
            (case, source, outcome)
        };
        let (case, source, outcome) = file(Answer::Overwrite);
        assert_failed(&outcome, &source, "has a folder with this name");
        case.assert_untouched();
        let (case, source, outcome) = file(Answer::Skip);
        assert_eq!(outcome, partial(&[&source]));
        case.assert_untouched();
        let (case, _, outcome) = file(rename(""));
        assert_eq!(outcome, Outcome::Ok);
        case.assert_files(&[members[0], members[1], ("d (1)", "file")]);

        // A folder where the archive has a file: one answer for all of it.
        let folder = |answers: &[Answer]| {
            let case = Case::new(name, members);
            case.source("f/one", "1", 0);
            case.source("f/in/two", "2", 0);
            let last = case.source("z", "z", 0);
            let source = case.folder("f");
            let (outcome, _) = case.run(case.add(&[source.clone(), last]), answers);
            (case, source, outcome)
        };
        let (case, source, outcome) = folder(&[Answer::Overwrite]);
        assert_failed(&outcome, &source, "has a file with this name");
        case.assert_files(&[members[0], members[1], ("z", "z")]);
        let (case, source, outcome) = folder(&[Answer::Skip]);
        assert_eq!(outcome, partial(&[&source]));
        case.assert_files(&[members[0], members[1], ("z", "z")]);
        let (case, _, outcome) = folder(&[rename("g")]);
        assert_eq!(outcome, Outcome::Ok);
        case.assert_files(&[
            members[0],
            members[1],
            ("g/in/two", "2"),
            ("g/one", "1"),
            ("z", "z"),
        ]);
        // Renamed to a folder that is there: merged into it.
        let (case, _, outcome) = folder(&[rename("d")]);
        assert_eq!(outcome, Outcome::Ok);
        case.assert_files(&[
            ("d/in/two", "2"),
            ("d/one", "1"),
            members[0],
            members[1],
            ("z", "z"),
        ]);
    }
}

#[test]
fn two_sources_of_one_name_meet_each_other() {
    for name in ARCHIVES {
        for (answer, expected) in [
            (Answer::Overwrite, &[("same", "two!")][..]),
            (Answer::Skip, &[("same", "one")]),
            (rename(""), &[("same", "one"), ("same (1)", "two!")]),
        ] {
            let case = Case::new(name, &[("old", "old")]);
            let sources = [
                case.source("1/same", "one", 0),
                case.source("2/same", "two!", 0),
            ];
            let (_, asked) = case.run(case.add(&sources), &[answer]);
            assert_eq!(asked[0].source, sources[1]);
            assert_eq!(
                asked[0].target_meta.as_deref(),
                Some(&*format!("3 bytes · Modified {THEN} (Unix time)"))
            );
            case.assert_files(&[&[("old", "old")], expected].concat());
        }
    }
}

#[test]
fn a_tar_member_is_compared_by_its_last_copy() {
    let case = Case::new("t.tar", &[("a", "12345"), ("a", "1"), ("./b", "b")]);
    let sources = [case.source("a", "new", 0), case.source("b", "new", 0)];
    let (outcome, asked) = case.run(
        case.add(&sources),
        &[Answer::OverwriteSmaller, Answer::Skip],
    );
    assert_eq!(outcome, partial(&[&sources[1]]));
    assert!(
        asked[0]
            .target_meta
            .as_deref()
            .unwrap()
            .starts_with("1 bytes")
    );
    case.assert_files(&[("a", "new"), ("b", "b")]);
}

/// The TAR stores `../x`, shown in a folder of its own; a member appended under
/// the shown name would be listed next to it, not in its place.
#[test]
fn a_tar_member_shown_under_another_name_is_not_replaced() {
    let mut tar = tar_with(|builder| {
        tar_entry_bytes(
            builder,
            "aa/x",
            tar::EntryType::Regular,
            0o644,
            None,
            b"outside",
        );
    });
    // The builder refuses `..`.
    tar[..2].copy_from_slice(b"..");
    let sum: u32 = tar[..512]
        .iter()
        .enumerate()
        .map(|(at, byte)| {
            if (148..156).contains(&at) {
                32
            } else {
                u32::from(*byte)
            }
        })
        .sum();
    tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut case = Case::new("t.tar", &[]);
    fs::write(&case.archive, &tar).unwrap();
    case.before = tar;
    let shown = case.files().into_keys().next().unwrap();
    let source = case.source("x", "new", 0);
    let folder = Path::new(&shown).parent().unwrap().to_path_buf();
    let run = |answer: Answer| {
        let mut job = case.add(std::slice::from_ref(&source));
        job.directory.clone_from(&folder);
        case.run(job, &[answer])
    };
    let (outcome, asked) = run(Answer::Overwrite);
    assert_eq!(asked[0].target, case.member(&shown));
    assert_failed(&outcome, &source, "under another name");
    case.assert_untouched();
    assert_eq!(run(rename("y")).0, Outcome::Ok);
    let added = folder.join("y").to_string_lossy().replace('\\', "/");
    case.assert_files(&[(&shown, "outside"), (&added, "new")]);
}

#[test]
fn what_changes_while_the_question_is_open_does_no_harm() {
    for name in ARCHIVES {
        // Another program writes the archive: the answer was about another one.
        let case = Case::new(name, MEMBERS);
        let source = case.source("a.txt", "new", 0);
        let other = Case::new(name, &[("a.txt", "written by another program")]);
        let (outcome, _) = case.run_with(case.add(&[source]), &[Answer::Overwrite], || {
            fs::write(&case.archive, &other.before).unwrap();
        });
        let Outcome::Failed(message) = &outcome else {
            panic!("{outcome:?}");
        };
        assert!(message.contains("changed by another program"), "{message}");
        assert_eq!(fs::read(&case.archive).unwrap(), other.before);

        // The source grows: a TAR gives the size before the data.
        let case = Case::new(name, MEMBERS);
        let source = case.source("a.txt", "new", 0);
        let last = case.source("last", "last", 0);
        let long = "long ".repeat(1000);
        let (outcome, _) = case.run_with(case.add(&[source, last]), &[Answer::Overwrite], || {
            case.source("a.txt", &long, 0);
        });
        assert_eq!(outcome, Outcome::Ok);
        case.assert_files(&[("a.txt", &long), MEMBERS[1], MEMBERS[2], ("last", "last")]);
    }
}

/// The names of an encrypted ZIP are not encrypted: no password is needed to
/// ask, and the members that stay are still encrypted with theirs.
#[test]
fn members_of_an_encrypted_zip_are_asked_about_without_the_password() {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for name in ["a", "secret"] {
        let options = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, "pass");
        zip.start_file(name, options).unwrap();
        zip.write_all(b"hidden").unwrap();
    }
    let mut case = Case::new("t.zip", &[]);
    case.before = zip.finish().unwrap().into_inner();
    fs::write(&case.archive, &case.before).unwrap();
    let source = case.source("a", "new", 0);
    let (outcome, asked) = case.run(case.add(&[source]), &[Answer::Overwrite]);
    assert_eq!(outcome, Outcome::Ok);
    assert!(
        asked[0]
            .target_meta
            .as_deref()
            .unwrap()
            .starts_with("6 bytes")
    );
    let mut zip = zip::ZipArchive::new(fs::File::open(&case.archive).unwrap()).unwrap();
    assert_eq!(zip.len(), 2);
    let mut data = String::new();
    zip.by_name("a").unwrap().read_to_string(&mut data).unwrap();
    zip.by_name_decrypt("secret", b"pass")
        .unwrap()
        .read_to_string(&mut data)
        .unwrap();
    assert_eq!(data, "newhidden");
}

#[test]
fn what_is_packed_already_is_skipped_as_the_same() {
    for name in ARCHIVES {
        let case = Case::new(name, &[("a.txt", "12345"), ("b.txt", "12345")]);
        // Archives keep whole seconds, so the same second is the same time.
        let sources = [
            case.source("a.txt", "newer", 0),
            case.source("b.txt", "newer", 10),
        ];
        let job = case
            .add(&sources)
            .with_conflict_policy(ConflictPolicy::SkipSame);
        let (_, asked) = case.run(job, &[Answer::Overwrite]);
        assert_eq!(asked[0].source, sources[1], "{name}");
        case.assert_files(&[("a.txt", "12345"), ("b.txt", "newer")]);
    }
}
