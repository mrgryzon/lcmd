//! Restoring onto what can be neither replaced nor merged into: the question
//! offers only what works.

use super::*;
use crate::Blocked;

/// Like the Recycle Bin: it says what its items are, but shows no files.
struct ClosedTrash(Arc<FakeTrash>);

impl TrashBackend for ClosedTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        self.0.list()
    }

    fn content(&self, _item: &TrashItem) -> Option<Location> {
        None
    }

    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        self.0.own_entry(item)
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        self.0.restore(item, destination)
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        self.0.purge(item)
    }
}

struct Case {
    dir: tempfile::TempDir,
    backend: Arc<FakeTrash>,
}

impl Case {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let backend = FakeTrash::new(&dir.path().join("bin"));
        fs::create_dir(dir.path().join("home")).unwrap();
        Self { dir, backend }
    }

    fn home(&self, name: &str) -> PathBuf {
        self.dir.path().join("home").join(name)
    }

    /// Trashes `name`, a folder with the file `f` or a file, and puts another
    /// one there again.
    fn put(&self, name: &str, trashed_folder: bool, folder_there: bool) {
        let original = self.home(name);
        let inner = if trashed_folder { "f" } else { "" };
        self.backend.put(
            name,
            original.to_str().unwrap(),
            &[(inner, "trashed")],
            trashed_folder,
        );
        if folder_there {
            fs::create_dir(&original).unwrap();
            fs::write(original.join("f"), "mine").unwrap();
        } else {
            fs::write(&original, "mine").unwrap();
        }
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.home(name)).unwrap_or_default()
    }

    /// Restores `names`; `answers` are given one after the other.
    fn restore(
        &self,
        closed: bool,
        names: &[&str],
        answers: Vec<Answer>,
    ) -> (Outcome, Vec<JobQuestion>) {
        let registry = Arc::new(VfsRegistry::default());
        let backend: Arc<dyn TrashBackend> = if closed {
            Arc::new(ClosedTrash(self.backend.clone()))
        } else {
            self.backend.clone()
        };
        registry.register_scheme(SCHEME, Arc::new(TrashVfs::new(backend)));
        let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let sources = names.iter().map(|name| item_location(name, &[])).collect();
        let job = manager.submit(crate::ops::Restore::new(sources));
        let mut answers = answers.into_iter();
        let mut questions = Vec::new();
        loop {
            match events.recv_timeout(Duration::from_secs(10)).unwrap() {
                JobEvent::Question {
                    question, reply, ..
                } => {
                    questions.push(question);
                    reply.send(answers.next().unwrap_or(Answer::Abort)).unwrap();
                }
                JobEvent::State {
                    id,
                    state: JobState::Finished(outcome),
                } if id == job => return (outcome, questions),
                _ => {}
            }
        }
    }
}

fn for_all(answer: Answer) -> Answer {
    Answer::ApplyToAll(Box::new(answer))
}

fn both_folders(question: &JobQuestion) -> Option<bool> {
    match question {
        JobQuestion::NameTaken { why, .. } => Some(*why == Blocked::TrashedFolder),
        _ => None,
    }
}

#[test]
fn overwriting_is_offered_only_where_it_works() {
    // Trashed folder, folder there, trash without its files; what is asked.
    for (trashed, there, closed, expected) in [
        (true, true, true, Some(true)),
        (true, true, false, None),
        (true, false, true, Some(false)),
        (true, false, false, Some(false)),
        (false, true, true, Some(false)),
        (false, true, false, Some(false)),
        (false, false, true, None),
        (false, false, false, None),
    ] {
        let case = Case::new();
        case.put("x", trashed, there);
        let (outcome, questions) = case.restore(closed, &["x"], vec![Answer::Skip]);
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        assert_eq!(questions.len(), 1);
        let what = format!("{trashed} {there} {closed}");
        assert_eq!(both_folders(&questions[0]), expected, "{what}");
        if expected.is_none() {
            assert!(matches!(questions[0], JobQuestion::Conflict { .. }));
        }
        assert_eq!(case.backend.ids(), ["x"], "{what}");
        assert_eq!(case.read(if there { "x/f" } else { "x" }), "mine");
    }
}

#[test]
fn both_ways_of_renaming_keep_both() {
    for closed in [false, true] {
        for existing in [false, true] {
            let case = Case::new();
            case.put("x", true, false);
            let answer = if existing {
                Answer::RenameExisting("y".into())
            } else {
                Answer::Rename("y".into())
            };
            let (outcome, _) = case.restore(closed, &["x"], vec![answer]);
            assert_eq!(outcome, Outcome::Ok);
            let (trashed, mine) = if existing { ("x/f", "y") } else { ("y/f", "x") };
            assert_eq!(case.read(trashed), "trashed");
            assert_eq!(case.read(mine), "mine");
            assert_eq!(case.backend.ids(), Vec::<String>::new());
        }
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_is_not_merged_into_by_a_trash_without_files() {
    let case = Case::new();
    case.put("x", true, true);
    fs::rename(case.home("x"), case.home("real")).unwrap();
    std::os::unix::fs::symlink(case.home("real"), case.home("x")).unwrap();
    let answers = vec![Answer::RenameExisting(String::new())];
    let (outcome, questions) = case.restore(true, &["x"], answers);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(both_folders(&questions[0]), Some(true));
    assert_eq!(case.read("x/f"), "trashed");
    assert_eq!(case.read("real/f"), "mine");
    assert!(case.home("x (2)").is_symlink());
}

/// "Overwrite" for all is asked about once more, for all that it cannot be
/// done to; any other answer for all is for these too.
#[test]
fn an_answer_for_all_holds_for_all_the_same_cases() {
    let names = ["a", "b", "c", "d", "e"];
    let fill = |case: &Case| {
        for name in names {
            let folder = matches!(name, "b" | "d");
            case.put(name, folder, folder);
        }
    };
    for overwrite in [Answer::Overwrite, Answer::OverwriteSmaller] {
        let case = Case::new();
        fill(&case);
        let answers = vec![for_all(overwrite), for_all(Answer::Skip)];
        let (outcome, questions) = case.restore(true, &names, answers);
        assert_eq!(questions.len(), 2, "{questions:?}");
        assert!(matches!(questions[0], JobQuestion::Conflict { .. }));
        assert_eq!(both_folders(&questions[1]), Some(true));
        assert!(
            matches!(&outcome, Outcome::Partial { errors, skipped, .. }
                if errors.is_empty() && skipped.len() == 2),
            "{outcome:?}"
        );
        assert_eq!(case.backend.ids(), ["b", "d"]);
        for name in ["a", "c", "e"] {
            assert_eq!(case.read(name), "trashed");
        }
        for name in ["b/f", "d/f"] {
            assert_eq!(case.read(name), "mine");
        }
    }

    // Given to a file, and given to a folder: asked once either way.
    for order in [["a", "b", "c", "d", "e"], ["b", "a", "c", "d", "e"]] {
        let case = Case::new();
        fill(&case);
        let answers = vec![for_all(Answer::Rename(String::new()))];
        let (outcome, questions) = case.restore(true, &order, answers);
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(questions.len(), 1);
        assert_eq!(case.backend.ids(), Vec::<String>::new());
        assert_eq!(case.read("a"), "mine");
        assert_eq!(case.read("b/f"), "mine");
    }
}

/// The time of the item is known without its files: "if newer" goes by it.
#[test]
fn if_newer_compares_the_own_time_of_an_item_without_files() {
    for (age, replaced) in [(1000, true), (0, false)] {
        let case = Case::new();
        case.put("x", false, false);
        let date = |path: &Path, seconds: u64| {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_500_000_000 - seconds))
                .unwrap();
        };
        date(&case.dir.path().join("bin/files/x"), 500);
        date(&case.home("x"), age);
        let (_, questions) = case.restore(true, &["x"], vec![Answer::OverwriteOlder]);
        let JobQuestion::Conflict { src_meta, .. } = &questions[0] else {
            panic!("{questions:?}");
        };
        assert!(
            src_meta.as_ref().unwrap().contains("1499999500"),
            "{src_meta:?}"
        );
        assert_eq!(case.read("x") == "trashed", replaced);
        assert_eq!(case.backend.ids().is_empty(), replaced);
    }
}
