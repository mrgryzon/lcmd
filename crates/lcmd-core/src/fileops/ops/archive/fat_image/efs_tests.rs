//! Unpack and Test of NTFS files encrypted with EFS (`ntfs-efs.img`): the
//! job asks for a certificate through its question channel
//! (`JobQuestion::Certificate`); the user loads one and retries, skips such
//! files (reported as skipped) or cancels.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sha2::Digest as _;

use crate::jobs::{Operation, Outcome};
use crate::vfs::archive::vdisk::test_fixtures as fixtures;
use crate::{
    Answer, BasicPlatform, CancelToken, JobEvent, JobManager, JobQuestion, JobState, Location,
    TestArchive, Unpack, VfsRegistry,
};

/// What the test does at the next certificate question.
#[derive(Clone, Copy)]
enum Reply {
    /// Loads the fixture's certificate `name` (`user`, `recovery`,
    /// `stranger`), then retries.
    Load(&'static str),
    /// Retries without loading anything.
    Retry,
    Skip,
    Abort,
}

/// A certificate question: for which member, which users, whether again.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    member: PathBuf,
    users: Vec<String>,
    again: bool,
}

/// Runs `operation`, answering its certificate questions with `replies` in
/// turn (`Abort` once they run out).
fn run(operation: impl Operation + 'static, replies: &[Reply]) -> (Outcome, Vec<Asked>) {
    let registry = Arc::new(VfsRegistry::default());
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    let mut replies = replies.iter();
    let mut asked = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(left) {
            Ok(JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            }) if event == id => return (outcome, asked),
            Ok(JobEvent::Question {
                id: event,
                question: JobQuestion::Certificate { file, users, again },
                reply,
            }) if event == id => {
                let Location::Archive { inner, .. } = &file else {
                    panic!("not a member: {file}");
                };
                asked.push(Asked {
                    member: inner.0.clone(),
                    users,
                    again,
                });
                let answer = match replies.next() {
                    Some(Reply::Load(name)) => {
                        let password = match *name {
                            "user" => "Zażółć user",
                            "recovery" => "recovery password",
                            _ => "stranger password",
                        };
                        let bytes = fixtures::vdisk(&format!("efs-{name}.pfx"));
                        registry
                            .archives()
                            .load_certificate(&bytes, password, &CancelToken::default())
                            .unwrap();
                        Answer::Retry
                    }
                    Some(Reply::Retry) => Answer::Retry,
                    Some(Reply::Skip) => Answer::Skip,
                    Some(Reply::Abort) | None => Answer::Abort,
                };
                reply.send(answer).unwrap();
            }
            Ok(JobEvent::Question { question, .. }) => panic!("unexpected question {question:?}"),
            Ok(_) => {}
            Err(_) => {
                manager.cancel(id);
                panic!("the job did not finish");
            }
        }
    }
}

fn image(root: &Path) -> PathBuf {
    let image = root.join("efs.img");
    fs::write(&image, fixtures::vdisk("ntfs-efs.img")).unwrap();
    image
}

fn digest(path: &str) -> String {
    include_str!("../../../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-efs.sha256")
        .lines()
        .filter_map(|line| line.split_once("  "))
        .find(|(_, file)| *file == path)
        .map(|(digest, _)| digest.to_owned())
        .unwrap()
}

fn sha256(data: &[u8]) -> String {
    sha2::Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The members `outcome` reports as skipped (no errors).
fn skipped(outcome: &Outcome) -> Vec<PathBuf> {
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("expected skipped members, got {outcome:?}");
    };
    assert!(errors.is_empty(), "{errors:?}");
    let mut members: Vec<PathBuf> = skipped
        .iter()
        .map(|location| match location {
            Location::Archive { inner, .. } => inner.0.clone(),
            other => panic!("not a member: {other}"),
        })
        .collect();
    members.sort();
    members
}

/// Every file but the damaged one.
fn readable() -> Vec<PathBuf> {
    [
        "Secret/aes.txt",
        "Secret/3des.bin",
        "Secret/desx.txt",
        "Secret/streams.txt",
        "Secret/empty.txt",
        "Secret/recovery only.txt",
        "Secret/stranger.txt",
        "plain.txt",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

#[test]
fn unpack_asks_for_certificates_and_skips_what_the_user_skips() {
    let root = tempfile::tempdir().unwrap();
    let image = image(root.path());
    let target = root.path().join("out");
    // The user's certificate; for the files of the stranger, the recovery
    // agent's (which reads "recovery only.txt"), then skipped.
    let (outcome, asked) = run(
        Unpack::new(&image, &target).selected(readable()),
        &[Reply::Load("user"), Reply::Load("recovery"), Reply::Skip],
    );
    let mut expected = vec![PathBuf::from("Secret/stranger.txt")];
    if !cfg!(windows) {
        expected.push(PathBuf::from("Secret/streams.txt:note"));
    }
    expected.sort();
    assert_eq!(skipped(&outcome), expected);
    let asked: Vec<(&str, &str, bool)> = asked
        .iter()
        .map(|asked| {
            (
                asked.member.to_str().unwrap(),
                asked.users[0].as_str(),
                asked.again,
            )
        })
        .collect();
    let first = asked[0].0;
    assert_eq!(asked[0], (first, "lcmd user", false));
    assert_eq!(asked.len(), 3, "{asked:?}");
    // The stranger's files, in the order of the scan.
    let mut strangers = [asked[1].0, asked[2].0];
    strangers.sort_unstable();
    let native = |path: &str| path.replace('/', std::path::MAIN_SEPARATOR_STR);
    assert_eq!(
        strangers,
        [
            native("Secret/recovery only.txt").as_str(),
            native("Secret/stranger.txt").as_str()
        ]
    );
    assert_eq!(asked[1].1, "lcmd stranger");
    assert!(!asked[1].2 && !asked[2].2);
    for path in [
        "Secret/aes.txt",
        "Secret/3des.bin",
        "Secret/desx.txt",
        "Secret/streams.txt",
        "Secret/empty.txt",
        "Secret/recovery only.txt",
    ] {
        let data = fs::read(target.join(path)).unwrap();
        assert_eq!(sha256(&data), digest(path), "{path}");
    }
    assert!(!target.join("Secret/stranger.txt").exists());
    assert_eq!(
        fs::read(target.join("plain.txt")).unwrap(),
        b"not encrypted\n"
    );
}

#[test]
fn skipping_skips_every_encrypted_file_of_the_job() {
    let root = tempfile::tempdir().unwrap();
    let image = image(root.path());
    let (outcome, asked) = run(TestArchive::new(&image), &[Reply::Skip]);
    // Test reads every file: the damaged key list fails it, named.
    let Outcome::Failed(message) = outcome else {
        panic!("expected a failure, got {outcome:?}");
    };
    assert!(message.contains("damaged.txt"), "{message}");
    assert!(asked.len() <= 1, "{asked:?}");
    let target = root.path().join("out");
    let (outcome, asked) = run(
        Unpack::new(&image, &target).selected(readable()),
        &[Reply::Retry, Reply::Skip],
    );
    assert_eq!(asked.len(), 2);
    assert!(asked[1].again);
    let mut members = skipped(&outcome);
    members.retain(|member| {
        member
            .extension()
            .is_none_or(|extension| extension != "txt:note")
    });
    let mut expected: Vec<PathBuf> = readable()
        .into_iter()
        .filter(|member| !member.ends_with("empty.txt") && member.starts_with("Secret"))
        .collect();
    if !cfg!(windows) {
        expected.retain(|member| !member.ends_with("streams.txt:note"));
    }
    expected.sort();
    assert_eq!(members, expected);
    assert_eq!(
        fs::read(target.join("plain.txt")).unwrap(),
        b"not encrypted\n"
    );
    assert_eq!(fs::read(target.join("Secret/empty.txt")).unwrap(), b"");
}

#[test]
fn cancelling_the_question_cancels_the_job() {
    let root = tempfile::tempdir().unwrap();
    let image = image(root.path());
    let (outcome, asked) = run(
        Unpack::new(&image, root.path().join("out")).selected(readable()),
        &[Reply::Abort],
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(asked.len(), 1);
}
