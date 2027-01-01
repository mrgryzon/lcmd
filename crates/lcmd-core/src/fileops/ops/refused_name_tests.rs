//! Names the destination cannot hold, during copy, move and unpack: the
//! question, "do this for all", and that nothing is overwritten or merged.

use super::tests::{RemoteTestVfs, RulesVfs, fat_rules};
use super::{Copy, Move, Unpack};
use crate::jobs::{JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use crate::{Answer, BasicPlatform, Location, VfsRegistry};
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::{TempDir, tempdir};

/// A source folder and a target folder with the rules of a FAT volume.
struct Fixture {
    root: TempDir,
    registry: Arc<VfsRegistry>,
}

impl Fixture {
    fn new(files: &[&str]) -> Self {
        let root = tempdir().unwrap();
        for file in files {
            write(&root.path().join("from"), file, file);
        }
        let target = root.path().join("to");
        fs::create_dir(&target).unwrap();
        let registry = Arc::new(VfsRegistry::default());
        RulesVfs::register(&registry, &target, fat_rules(u64::MAX));
        Self { root, registry }
    }

    /// The source folder as a server's, so that a move copies (a move on one
    /// file system keeps the names it has).
    fn remote_from(&self, name: &str) -> Location {
        let location = Location::Remote {
            uri: format!("test://host/{name}"),
        };
        self.registry.register(
            location.clone(),
            Arc::new(RemoteTestVfs {
                root: self.root.path().join("from"),
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            }),
        );
        location
    }

    fn from(&self, name: &str) -> Location {
        Location::local(self.root.path().join("from").join(name))
    }

    fn target(&self) -> Location {
        Location::local(self.root.path().join("to"))
    }

    /// The files below the target with their contents.
    fn written(&self) -> Vec<(String, String)> {
        let target = self.root.path().join("to");
        let mut found: Vec<(String, String)> = super::archive::tests::files_below(&target)
            .into_iter()
            .map(|path| {
                let text = fs::read_to_string(target.join(&path)).unwrap();
                (path.display().to_string(), text)
            })
            .collect();
        found.sort();
        found
    }

    /// Runs `operation`; `answer` replies to every question about a refused
    /// name and sees the reason and the proposal.
    fn run(
        &self,
        operation: impl Operation + 'static,
        mut answer: impl FnMut(&str, &str) -> Answer,
    ) -> (Outcome, u64) {
        let manager = JobManager::with_services(1, self.registry.clone(), Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let id = manager.submit(operation);
        let mut renamed = 0;
        loop {
            match events.recv_timeout(Duration::from_secs(60)).unwrap() {
                JobEvent::Question {
                    question:
                        JobQuestion::InvalidName {
                            reason, proposal, ..
                        },
                    reply,
                    ..
                } => reply.send(answer(&reason, &proposal)).unwrap(),
                // A folder that is there already is merged, as asked for.
                JobEvent::Question {
                    question: JobQuestion::Conflict { offers, .. },
                    reply,
                    ..
                } if offers.folders => reply.send(Answer::Overwrite).unwrap(),
                JobEvent::Question { question, .. } => panic!("unexpected {question:?}"),
                JobEvent::Progress { progress, .. } => renamed = progress.renamed,
                JobEvent::State {
                    id: event_id,
                    state: JobState::Finished(outcome),
                } if event_id == id => return (outcome, renamed),
                JobEvent::State { .. } => {}
            }
        }
    }
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

fn all(answer: Answer) -> Answer {
    Answer::ApplyToAll(Box::new(answer))
}

#[test]
fn rename_takes_the_typed_name_and_asks_again_for_a_bad_one() {
    let fixture = Fixture::new(&["a:b", "taken"]);
    write(&fixture.root.path().join("to"), "taken", "old");
    let mut answers = ["still:bad", "taken", "good"].into_iter();
    let mut reasons = Vec::new();
    let (outcome, renamed) = fixture.run(
        Copy::new(vec![fixture.from("a:b")], fixture.target()),
        |reason, _| {
            reasons.push(reason.to_owned());
            Answer::Rename(answers.next().unwrap().to_owned())
        },
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(renamed, 1);
    assert_eq!(reasons.len(), 3, "{reasons:?}");
    assert!(reasons[2].contains("taken"), "{reasons:?}");
    assert_eq!(
        fixture.written(),
        pairs(&[("good", "a:b"), ("taken", "old")])
    );
}

#[test]
fn skip_all_asks_once_and_leaves_the_refused_ones_out() {
    for moving in [false, true] {
        let fixture = Fixture::new(&["a:b", "c*d", "ok"]);
        let sources = ["a:b", "c*d", "ok"]
            .iter()
            .map(|name| {
                if moving {
                    fixture.remote_from(name)
                } else {
                    fixture.from(name)
                }
            })
            .collect::<Vec<_>>();
        let mut asked = 0;
        let answer = |_: &str, _: &str| {
            asked += 1;
            all(Answer::Skip)
        };
        let (outcome, renamed) = if moving {
            fixture.run(Move::new(sources, fixture.target()), answer)
        } else {
            fixture.run(Copy::new(sources, fixture.target()), answer)
        };
        assert_eq!((asked, renamed), (1, 0), "move {moving}");
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        assert_eq!(fixture.written(), pairs(&[("ok", "ok")]));
        // A move keeps what it did not copy.
        assert!(fixture.root.path().join("from/a:b").exists());
        assert!(fixture.root.path().join("from/c*d").exists());
    }
}

#[test]
fn rename_all_never_overwrites_and_never_merges_two_sources() {
    // Three names that become "a_b", one of them already in the target's
    // way and one the natural "a_b" of the sources.
    let files = ["dir/a:b", "dir/a?b", "dir/a_b", "dir/A*B"];
    let fixture = Fixture::new(&files);
    write(&fixture.root.path().join("to"), "dir2/keep", "keep");
    write(&fixture.root.path().join("to"), "dir/a_b (2)", "old");
    let mut asked = 0;
    let (outcome, renamed) = fixture.run(
        Copy::new(vec![fixture.from("dir")], fixture.target()),
        |_, proposal| {
            asked += 1;
            all(Answer::Rename(proposal.to_owned()))
        },
    );
    assert_eq!(asked, 1);
    assert_eq!(renamed, 3, "{outcome:?}");
    let written = fixture.written();
    assert_eq!(written.len(), 6, "{written:?}");
    assert!(
        written.contains(&("dir/a_b".to_owned(), "dir/a_b".to_owned())),
        "{written:?}"
    );
    assert!(
        written.contains(&("dir/a_b (2)".to_owned(), "old".to_owned())),
        "{written:?}"
    );
    let mut contents: Vec<_> = written.iter().map(|(_, text)| text.as_str()).collect();
    contents.sort_unstable();
    assert_eq!(
        contents,
        ["dir/A*B", "dir/a:b", "dir/a?b", "dir/a_b", "keep", "old"]
    );
}

/// On a target that ignores case, `A*B` does not take the name of `a_b`,
/// whichever of them comes first.
#[test]
fn a_good_name_is_kept_in_any_order() {
    let names = ["A*B", "a_b", "a:b"];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        for moving in [false, true] {
            let fixture = Fixture::new(&names);
            let sources = order.map(|index| {
                if moving {
                    fixture.remote_from(names[index])
                } else {
                    fixture.from(names[index])
                }
            });
            let answer = |_: &str, proposal: &str| all(Answer::Rename(proposal.to_owned()));
            let (outcome, renamed) = if moving {
                fixture.run(Move::new(sources.to_vec(), fixture.target()), answer)
            } else {
                fixture.run(Copy::new(sources.to_vec(), fixture.target()), answer)
            };
            let written = fixture.written();
            assert_eq!(outcome, Outcome::Ok);
            assert_eq!(renamed, 2, "{order:?}: {written:?}");
            assert_eq!(written.len(), 3, "{order:?}: {written:?}");
            assert!(
                written.contains(&("a_b".to_owned(), "a_b".to_owned())),
                "{order:?}: {written:?}"
            );
        }
    }
}

#[test]
fn a_renamed_folder_keeps_its_contents() {
    for moving in [false, true] {
        let fixture = Fixture::new(&["d:1/x", "d:1/sub/y"]);
        let sources = vec![if moving {
            fixture.remote_from("d:1")
        } else {
            fixture.from("d:1")
        }];
        let answer = |_: &str, proposal: &str| Answer::Rename(proposal.to_owned());
        let (outcome, renamed) = if moving {
            fixture.run(Move::new(sources, fixture.target()), answer)
        } else {
            fixture.run(Copy::new(sources, fixture.target()), answer)
        };
        assert_eq!((outcome, renamed), (Outcome::Ok, 1), "move {moving}");
        assert_eq!(
            fixture.written(),
            pairs(&[("d_1/sub/y", "d:1/sub/y"), ("d_1/x", "d:1/x")])
        );
    }
}

fn zip_of(path: &Path, members: &[&str]) {
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for name in members {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(name.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn unpacking_renames_refused_names_without_leaving_the_target() {
    let fixture = Fixture::new(&[]);
    let archive = fixture.root.path().join("names.zip");
    zip_of(&archive, &["d:1/x?", "d:1/x_", "ok", "../escape:1"]);
    let mut asked = 0;
    let (_, renamed) = fixture.run(
        Unpack::new(&archive, fixture.root.path().join("to")),
        |_, proposal| {
            asked += 1;
            all(Answer::Rename(proposal.to_owned()))
        },
    );
    assert_eq!(asked, 1);
    assert!(renamed >= 2, "{renamed}");
    let written = fixture.written();
    let mut contents: Vec<_> = written.iter().map(|(_, text)| text.as_str()).collect();
    contents.sort_unstable();
    assert_eq!(
        contents,
        ["../escape:1", "d:1/x?", "d:1/x_", "ok"],
        "{written:?}"
    );
    // The member that would leave the folder stays inside it.
    assert!(!fixture.root.path().join("escape_1").exists());
    assert!(!fixture.root.path().join("escape:1").exists());
}
