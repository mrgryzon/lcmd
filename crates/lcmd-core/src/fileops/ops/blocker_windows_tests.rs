//! Windows: a PowerShell child holds a file open with `FileShare.None`; the
//! Restart Manager names it, in `blockers::find` and in the error question and
//! the error list of a permanent delete (of the file and of its folder).

use super::{Copy, Delete, Move, Rename};
use crate::jobs::{JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use crate::platform::blockers;
use crate::{Answer, ConflictPolicy, Location, VfsRegistry};
use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::platform::blockers::TEST_SERIAL as SERIAL;

fn turn() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A PowerShell process holding `file` exclusively until it is killed.
struct Holder(std::process::Child);

impl Holder {
    fn start(file: &Path) -> Self {
        let script = format!(
            "$f=[IO.File]::Open('{}','OpenOrCreate','ReadWrite','None'); Write-Host ready; Start-Sleep 300",
            file.display().to_string().replace('\'', "''")
        );
        let mut child = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start powershell");
        let stdout = child.stdout.take().expect("stdout");
        let mut line = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read");
        assert_eq!(line.trim(), "ready", "powershell did not open the file");
        Self(child)
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        // Only the process this test started.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Deletes `target` permanently, answers Skip to the error question and
/// returns the question's text and the job's error message.
fn delete_and_skip(target: &Path) -> (String, String) {
    run_and_skip(Delete::permanent(vec![Location::local(target)]))
}

/// The same for any job; a move to the Recycle Bin and a rename ask nothing.
fn run_and_skip(job: impl Operation + 'static) -> (String, String) {
    let manager = JobManager::with_services(
        1,
        Arc::new(VfsRegistry::default()),
        Arc::new(crate::BasicPlatform),
    );
    let events = manager.subscribe();
    let id = manager.submit(job);
    let mut question = String::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { err, .. },
                reply,
            } if event_id == id => {
                question = err;
                reply.send(Answer::Skip).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(Outcome::Partial { errors, .. }),
            } if event_id == id => return (question, errors[0].message.to_string()),
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => panic!("unexpected outcome {outcome:?}, question {question:?}"),
            _ => {}
        }
    }
}

fn names_powershell(text: &str, pid: u32) -> bool {
    let lower = text.to_lowercase();
    lower.contains("powershell") && text.contains(&format!("{pid}"))
}

#[test]
fn find_names_the_process_that_holds_a_file() {
    let _turn = turn();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("held.txt");
    let holder = Holder::start(&file);
    let found = blockers::find(std::slice::from_ref(&file));
    let pid = holder.0.id();
    let hit = found.iter().find(|blocker| blocker.pid == pid);
    let hit = hit.unwrap_or_else(|| panic!("pid {pid} not in {found:?}"));
    assert!(
        hit.name.to_lowercase().contains("powershell")
            || hit
                .path
                .as_ref()
                .is_some_and(|p| p.to_string_lossy().to_lowercase().contains("powershell")),
        "{hit:?}"
    );
}

#[test]
fn deleting_a_held_file_names_the_process() {
    let _turn = turn();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("held.txt");
    let holder = Holder::start(&file);
    let (question, message) = delete_and_skip(&file);
    let pid = holder.0.id();
    assert!(names_powershell(&question, pid), "{question}");
    assert!(names_powershell(&message, pid), "{message}");
}

#[test]
fn deleting_a_folder_with_a_held_file_names_the_process() {
    let _turn = turn();
    let folder = tempfile::tempdir().unwrap();
    let inner = folder.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    let holder = Holder::start(&inner.join("held.txt"));
    let (question, message) = delete_and_skip(&inner);
    let pid = holder.0.id();
    assert!(names_powershell(&question, pid), "{question}");
    assert!(names_powershell(&message, pid), "{message}");
}

#[test]
fn moving_a_held_file_to_the_recycle_bin_names_the_process() {
    let _turn = turn();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("held.txt");
    let holder = Holder::start(&file);
    // Nothing reaches the Recycle Bin: the file cannot be moved.
    let (_, message) = run_and_skip(Delete::trash(vec![Location::local(&file)]));
    assert!(names_powershell(&message, holder.0.id()), "{message}");
    assert!(!message.contains("Os {"), "{message}");
    assert!(file.exists());
}

/// What a job says of something `holder` has open: that it is in use and by
/// whom, and nothing about a permission.
fn assert_in_use(text: &str, holder: &Holder) {
    assert!(names_powershell(text, holder.0.id()), "{text}");
    assert!(text.to_lowercase().contains("in use"), "{text}");
    assert!(!text.to_lowercase().contains("permission"), "{text}");
}

#[test]
fn copying_or_moving_over_a_held_file_says_that_it_is_in_use() {
    let _turn = turn();
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("a.txt");
    std::fs::write(&source, b"new").unwrap();
    let out = folder.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let held = out.join("a.txt");
    let holder = Holder::start(&held);
    let sources = vec![Location::local(&source)];
    let mut copy = Copy::new(sources.clone(), Location::local(&out));
    copy.options.conflict_policy = ConflictPolicy::Overwrite;
    let mut moved = Move::new(sources, Location::local(&out));
    moved.options.copy_options.conflict_policy = ConflictPolicy::Overwrite;
    for (question, message) in [run_and_skip(copy), run_and_skip(moved)] {
        assert_in_use(&question, &holder);
        assert_in_use(&message, &holder);
        // The one that is open, not the one the question is about.
        let named = format!("“{}”", held.display());
        assert!(question.starts_with(&named), "{question}");
    }
    assert_eq!(std::fs::read(&source).unwrap(), b"new");
}

#[test]
fn renaming_a_held_file_or_its_folder_says_that_it_is_in_use() {
    let _turn = turn();
    let folder = tempfile::tempdir().unwrap();
    let inner = folder.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    let file = inner.join("held.txt");
    let holder = Holder::start(&file);
    for (from, to) in [
        (file.clone(), inner.join("new.txt")),
        (inner.clone(), folder.path().join("new")),
    ] {
        let (_, message) = run_and_skip(Rename::new(Location::local(&from), Location::local(&to)));
        assert_in_use(&message, &holder);
        assert!(from.exists() && !to.exists());
    }
}
