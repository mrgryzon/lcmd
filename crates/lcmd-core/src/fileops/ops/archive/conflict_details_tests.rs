//! What the "already exists" question of Unpack says about both sides, and "if
//! newer" for a member without a time.
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::Unpack;
use super::conflicts::tests::Item::{Dir, File};
use super::conflicts::tests::{Format, make};
use crate::jobs::{Answer, ConflictPolicy, JobEvent, JobQuestion, JobState, Outcome};
use crate::location::ArchivePath;
use crate::{JobManager, Location};

struct Asked {
    src: Location,
    dst: Location,
    src_meta: Option<String>,
    dst_meta: Option<String>,
}

fn run(operation: Unpack, answer: &Answer) -> (Outcome, Vec<Asked>) {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(operation);
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question:
                    JobQuestion::Conflict {
                        src,
                        dst,
                        src_meta,
                        dst_meta,
                        ..
                    },
                reply,
                ..
            } => {
                asked.push(Asked {
                    src,
                    dst,
                    src_meta,
                    dst_meta,
                });
                reply.send(answer.clone()).unwrap();
            }
            JobEvent::Question { question, .. } => panic!("{question:?}"),
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return (outcome, asked),
            _ => {}
        }
    }
}

/// Writes "mine" to `folder/file`, last changed in 2017.
fn mine(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "mine").unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_mins(25_000_000))
        .unwrap();
}

#[test]
fn the_question_describes_the_member_and_the_file_that_is_there() {
    for format in [
        Format::Zip,
        Format::Tar,
        Format::SevenZip,
        Format::Rar,
        Format::Iso,
        Format::RawCd,
    ] {
        let root = tempfile::tempdir().unwrap();
        let items = [Dir("dir"), File("dir/a.txt", "from the archive")];
        let Some(archive) = make(root.path(), format, &items) else {
            continue;
        };
        let out = root.path().join("out");
        let there = out.join("dir/a.txt");
        mine(&there);
        let (_, asked) = run(Unpack::new(&archive, &out), &Answer::Skip);
        assert_eq!(asked.len(), 1, "{format:?}");
        let asked = &asked[0];
        assert_eq!(
            asked.src,
            Location::Archive {
                container: Box::new(Location::local(&archive)),
                inner: ArchivePath(PathBuf::from("dir/a.txt")),
            },
            "{format:?}"
        );
        assert_eq!(asked.dst, Location::local(&there));
        let member = asked.src_meta.as_deref().unwrap();
        assert!(member.starts_with("16 bytes · Modified "), "{member}");
        match format {
            Format::Tar => assert!(member.ends_with(" 1000000000 (Unix time)"), "{member}"),
            // The test archive has none.
            Format::Rar => assert!(member.ends_with(" unknown"), "{member}"),
            _ => {}
        }
        assert_eq!(
            asked.dst_meta.as_deref(),
            Some("4 bytes · Modified 1500000000 (Unix time)")
        );
        assert_eq!(fs::read(&there).unwrap(), b"mine");
    }
}

#[cfg(unix)]
#[test]
fn the_question_about_a_link_has_no_size() {
    use super::conflicts::tests::Item::Link;
    for format in [Format::Zip, Format::Tar, Format::SevenZip] {
        let root = tempfile::tempdir().unwrap();
        let items = [File("a", "a"), Link("link", "a")];
        let Some(archive) = make(root.path(), format, &items) else {
            continue;
        };
        let out = root.path().join("out");
        mine(&out.join("link"));
        let (_, asked) = run(Unpack::new(&archive, &out), &Answer::Skip);
        assert_eq!(asked.len(), 1, "{format:?}");
        let member = asked[0].src_meta.as_deref().unwrap();
        assert!(member.starts_with("— · Modified "), "{member}");
        assert!(asked[0].dst_meta.is_some());
    }
}

/// A ZIP archive whose member `a.txt` has a date of zeros.
fn undated_zip(path: &Path) {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("a.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"new").unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    for (signature, date) in [(b"PK\x03\x04", 10), (b"PK\x01\x02", 12)] {
        let at = bytes
            .windows(4)
            .position(|found| found == signature)
            .unwrap();
        bytes[at + date..at + date + 4].fill(0);
    }
    fs::write(path, bytes).unwrap();
}

/// Not known to be newer: the file stays and the member is reported.
#[test]
fn a_member_without_a_time_does_not_overwrite_if_newer() {
    let root = tempfile::tempdir().unwrap();
    let mut archives = vec![root.path().join("undated.zip")];
    undated_zip(&archives[0]);
    archives.extend(make(root.path(), Format::Rar, &[File("a.txt", "new")]));
    for archive in archives {
        for policy in [ConflictPolicy::OverwriteOlder, ConflictPolicy::Ask] {
            let out = root.path().join("out");
            let there = out.join("a.txt");
            mine(&there);
            let (outcome, asked) = run(
                Unpack::new(&archive, &out).with_conflict_policy(policy),
                &Answer::OverwriteOlder,
            );
            let Outcome::Partial { skipped, .. } = outcome else {
                panic!("{outcome:?} for {}", archive.display());
            };
            assert_eq!(skipped, [Location::local(&there)]);
            assert_eq!(fs::read(&there).unwrap(), b"mine");
            for asked in asked {
                let member = asked.src_meta.unwrap();
                assert_eq!(member, "3 bytes · Modified unknown");
            }
        }
    }
    assert!(!super::extract::source_is_newer_than_target(
        &root.path().join("undated.zip"),
        None::<SystemTime>
    ));
}
