//! A read or write that the other end never answers, stood in for by a named
//! pipe.
//! Cancelling must end the wait without it.
#![cfg(unix)]

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{self, Command};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use lcmd_core::{CancelToken, Location, Vfs, VfsError, job_scope};
use lcmd_gio::GioVfs;

const LIMIT: Duration = Duration::from_secs(10);

/// A named pipe in a new folder under the temporary folder.
fn pipe(name: &str) -> PathBuf {
    let directory = env::temp_dir().join(format!("lcmd-gio-stalled-{name}-{}", process::id()));
    fs::create_dir(&directory).unwrap();
    let path = directory.join("pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    path
}

#[test]
fn cancelling_ends_a_read_that_gets_no_answer() {
    let path = pipe("read");
    let (release, held) = mpsc::channel::<()>();
    let writer_path = path.clone();
    let writer = thread::spawn(move || {
        let mut pipe = OpenOptions::new().write(true).open(writer_path).unwrap();
        pipe.write_all(b"abc").unwrap();
        // Keeps the pipe open and silent: no more data and no end of file.
        let _ = held.recv();
    });
    let cancel = CancelToken::default();
    let mut input = GioVfs
        .open_read_with_cancel(&Location::Local(path.clone()), &cancel)
        .unwrap();
    let mut first = [0; 3];
    input.read_exact(&mut first).unwrap();

    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let outcome = input.read(&mut [0; 16]).map_err(|error| error.kind());
        // Dropping the stream must not wait for the other end either.
        drop(input);
        done.send(outcome).unwrap();
    });
    thread::sleep(Duration::from_millis(200));
    cancel.cancel();
    let outcome = result.recv_timeout(LIMIT);
    release.send(()).unwrap();
    writer.join().unwrap();
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
    assert!(outcome.expect("the cancelled read did not return").is_err());
}

#[test]
fn cancelling_ends_an_open_that_gets_no_answer() {
    let path = pipe("open");
    let cancel = CancelToken::default();
    let (done, result) = mpsc::channel();
    let location = Location::Local(path.clone());
    let token = cancel.clone();
    thread::spawn(move || {
        let outcome = GioVfs.open_read_with_cancel(&location, &token).map(drop);
        done.send(outcome).unwrap();
    });
    thread::sleep(Duration::from_millis(200));
    cancel.cancel();
    let outcome = result.recv_timeout(LIMIT);
    // Lets the abandoned open return.
    drop(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap(),
    );
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
    assert!(matches!(
        outcome.expect("the cancelled open did not return"),
        Err(VfsError::Cancelled)
    ));
}

#[test]
fn cancelling_ends_a_write_that_gets_no_answer() {
    let path = pipe("write");
    let location = Location::Local(path.clone());
    let reader_path = path.clone();
    let (release, held) = mpsc::channel::<()>();
    // Opens the pipe and never reads: a write fills it and waits.
    let reader = thread::spawn(move || {
        let pipe = OpenOptions::new().read(true).open(reader_path).unwrap();
        let _ = held.recv();
        drop(pipe);
    });
    let cancel = CancelToken::default();
    let (done, result) = mpsc::channel();
    let token = cancel.clone();
    let target = location.clone();
    thread::spawn(move || {
        let job = job_scope::enter(token.clone());
        let mut output = GioVfs.open_append_with_cancel(&target, 0, &token).unwrap();
        let outcome = output
            .write_all(&vec![0; 4 * 1024 * 1024])
            .map_err(|error| error.kind());
        // Dropping the stream must not wait for the other end either.
        drop(output);
        done.send((outcome, job.scope().take_unfinished())).unwrap();
    });
    thread::sleep(Duration::from_millis(200));
    cancel.cancel();
    let outcome = result.recv_timeout(LIMIT);
    release.send(()).unwrap();
    reader.join().unwrap();
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
    let (outcome, unfinished) = outcome.expect("the cancelled write did not return");
    assert!(outcome.is_err());
    assert_eq!(unfinished.len(), 1);
    assert_eq!(unfinished[0].location, location);
}
