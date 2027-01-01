//! The helper in-process: a server thread on pipes, the client on the other ends.

use std::io::{self, PipeReader, PipeWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::protocol::{self, Request, RequestFrame, Response, ResponseFrame, WireError, WireName};
use super::server::{self, MAX_HANDLES, ServeError, Tuning};
use super::{HelperConnection, HelperError, HelperVfs};
use crate::jobs::{JobEvent, JobManager, JobState, Outcome};
use crate::perms::Recursion;
use crate::{CancelToken, Copy, Location, Vfs, VfsError, VfsRegistry, WriteOpts};

/// Copies what the server reads, to see which requests it got.
struct Tap {
    inner: PipeReader,
    log: Arc<Mutex<Vec<u8>>>,
}

impl Read for Tap {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.log.lock().unwrap().extend_from_slice(&buffer[..count]);
        Ok(count)
    }
}

pub(super) struct Running {
    pub(super) vfs: Arc<HelperVfs>,
    log: Arc<Mutex<Vec<u8>>>,
    server: JoinHandle<Result<(), ServeError>>,
}

impl Running {
    pub(super) fn start(tuning: Tuning) -> Self {
        let (server_in, client_out) = io::pipe().unwrap();
        let (client_in, server_out) = io::pipe().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let tap = Tap {
            inner: server_in,
            log: Arc::clone(&log),
        };
        let server = std::thread::spawn(move || server::serve_with(tap, server_out, tuning));
        let connection = HelperConnection::connect(client_in, client_out).unwrap();
        Self {
            vfs: Arc::new(HelperVfs::new(Arc::new(connection))),
            log,
            server,
        }
    }

    /// The names of the requests the server read so far.
    fn requests(&self) -> Vec<&'static str> {
        let log = self.log.lock().unwrap().clone();
        let mut stream = log.as_slice();
        let mut names = Vec::new();
        while let Ok(Some((header, _))) = protocol::read_frame(&mut stream) {
            let frame: RequestFrame = protocol::decode(&header).unwrap();
            names.push(frame.request.name());
        }
        names
    }

    /// Drops the client and waits for the server to end.
    fn stop(self) -> Result<(), ServeError> {
        drop(self.vfs);
        self.server.join().unwrap()
    }
}

fn write_file(vfs: &dyn Vfs, location: &Location, data: &[u8]) {
    let mut writer = vfs.open_write(location, WriteOpts).unwrap();
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from((index * 31 + index / 251) % 256).unwrap())
        .collect()
}

#[test]
fn copy_jobs_between_elevated_paths_copy_in_the_helper() {
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.bin");
    let target = root.path().join("target");
    std::fs::create_dir(&target).unwrap();
    let data = pattern(3 * 1024 * 1024 + 17);
    std::fs::write(&source, &data).unwrap();

    let registry = Arc::new(VfsRegistry::default());
    let helper: Arc<dyn Vfs> = running.vfs.clone();
    for location in [
        Location::local(&source),
        Location::local(&target),
        Location::local(target.join("source.bin")),
    ] {
        registry.register(location, Arc::clone(&helper));
    }
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(&target),
    ));
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => break outcome,
            _ => {}
        }
    };
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(std::fs::read(target.join("source.bin")).unwrap(), data);

    let requests = running.requests();
    assert!(requests.contains(&"copy_file"), "{requests:?}");
    for streamed in ["open_read", "open_write", "read", "write"] {
        assert!(!requests.contains(&streamed), "{streamed} in {requests:?}");
    }
    // No temporary file is left next to the copy.
    let names: Vec<_> = std::fs::read_dir(&target)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["source.bin"]);
    // The job manager's registry still holds the helper: the server thread ends
    // with the test process.
}

#[cfg(unix)]
#[test]
fn folders_copied_in_the_helper_keep_modes_and_times() {
    use std::os::unix::fs::PermissionsExt;
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    std::fs::create_dir_all(source.join("inner")).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(source.join("inner/key"), b"k").unwrap();
    let time = std::time::UNIX_EPOCH + Duration::from_mins(25_000_000);
    for (folder, mode) in [(source.join("inner"), 0o500), (source.clone(), 0o700)] {
        std::fs::File::open(&folder)
            .unwrap()
            .set_modified(time)
            .unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let registry = Arc::new(VfsRegistry::default());
    let helper: Arc<dyn Vfs> = running.vfs.clone();
    for path in ["", "source", "source/inner", "source/inner/key", "target"]
        .into_iter()
        .chain([
            "target/source",
            "target/source/inner",
            "target/source/inner/key",
        ])
    {
        registry.register(Location::local(root.path().join(path)), Arc::clone(&helper));
    }
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    manager.submit(Copy::with_options(
        vec![Location::local(&source)],
        Location::local(&target),
        crate::CopyOptions {
            preserve_permissions: true,
            ..crate::CopyOptions::default()
        },
    ));
    let outcome = loop {
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(Duration::from_secs(60)).unwrap()
        {
            break outcome;
        }
    };
    assert_eq!(outcome, Outcome::Ok);
    for (folder, mode) in [("source/inner", 0o500), ("source", 0o700)] {
        let metadata = std::fs::metadata(target.join(folder)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o7777, mode, "{folder}");
        assert_eq!(metadata.modified().unwrap(), time, "{folder}");
    }
    let requests = running.requests();
    for used in ["create_new_dir", "set_entry_attributes"] {
        assert!(requests.contains(&used), "{used} not in {requests:?}");
    }
    for folder in [source.join("inner"), target.join("source/inner")] {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn the_helper_does_not_follow_a_link_when_it_sets_attributes() {
    use std::os::unix::fs::PermissionsExt;
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("folder");
    let link = root.path().join("link");
    std::fs::create_dir(&folder).unwrap();
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    let before = std::fs::metadata(&folder).unwrap();
    let time = std::time::UNIX_EPOCH + Duration::from_mins(25_000_000);
    assert!(
        running
            .vfs
            .set_entry_attributes(&Location::local(&link), Some(0o777), Some(time))
            .is_err()
    );
    let after = std::fs::metadata(&folder).unwrap();
    assert_eq!(after.permissions().mode(), before.permissions().mode());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    running.stop().unwrap();
}

#[test]
fn copies_keep_the_time_and_replace_the_destination_with_and_without_native_copy() {
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let source = Location::local(root.path().join("a"));
    let target = Location::local(root.path().join("b"));
    std::fs::write(root.path().join("a"), b"new contents").unwrap();
    let modified = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    running.vfs.set_modified(&source, modified).unwrap();
    for native in [true, false] {
        std::fs::write(root.path().join("b"), b"old").unwrap();
        running.vfs.set_native_copy(native);
        running
            .vfs
            .copy_file(&source, &target, &CancelToken::default())
            .unwrap();
        assert_eq!(
            std::fs::read(root.path().join("b")).unwrap(),
            b"new contents"
        );
        assert_eq!(running.vfs.stat(&target).unwrap().modified, Some(modified));
    }
    // A folder is not a file to copy. (Windows cannot open a folder as a file
    // and says access denied.)
    let folder = Location::local(root.path());
    let error = running
        .vfs
        .copy_file(&folder, &target, &CancelToken::default())
        .unwrap_err();
    if cfg!(windows) {
        assert!(matches!(error, VfsError::PermissionDenied(_)), "{error:?}");
    } else {
        assert!(matches!(error, VfsError::Unsupported), "{error:?}");
    }
    running.stop().unwrap();
}

#[test]
// Off Linux the two fields set here are all that `Tuning` has.
#[cfg_attr(not(target_os = "linux"), allow(clippy::needless_update))]
fn cancelling_stops_a_long_copy_and_leaves_nothing_behind() {
    let running = Running::start(Tuning {
        copy_delay: Some(Duration::from_millis(20)),
        copy_chunk: Some(4096),
        ..Tuning::default()
    });
    // Without the kernel copy the helper copies chunk by chunk: 256 chunks of
    // 20 ms take five seconds.
    running.vfs.set_native_copy(false);
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("big"), pattern(1024 * 1024)).unwrap();
    let cancel = CancelToken::default();
    let copying = {
        let vfs = Arc::clone(&running.vfs);
        let cancel = cancel.clone();
        let source = Location::local(root.path().join("big"));
        let target = Location::local(root.path().join("copy"));
        std::thread::spawn(move || vfs.copy_file(&source, &target, &cancel))
    };
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    cancel.cancel();
    let result = copying.join().unwrap();
    assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    let names: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["big"]);
    // The connection still works.
    assert!(running.vfs.stat(&Location::local(root.path())).is_ok());
    running.stop().unwrap();
}

#[test]
// One field of `Tuning` is there on Linux only.
#[allow(clippy::needless_update)]
fn a_copy_to_a_free_name_keeps_what_appears_while_it_runs() {
    let running = Running::start(Tuning {
        copy_chunk: Some(4096),
        copy_delay: Some(protocol::COPY_PROGRESS_INTERVAL),
        ..Tuning::default()
    });
    running.vfs.set_native_copy(false);
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    std::fs::write(at("source"), pattern(4 * 4096)).unwrap();
    std::fs::write(at("replaced"), "old").unwrap();
    let copy = |to: &str, free: bool, appears: bool| {
        let (from, to) = (Location::local(at("source")), at(to));
        let mut report = |_| {
            if appears {
                std::fs::write(&to, "new").unwrap();
            }
        };
        let (vfs, cancel) = (&running.vfs, CancelToken::default());
        let target = Location::local(&to);
        if free {
            vfs.copy_file_new(&from, &target, None, &cancel, &mut report)
        } else {
            vfs.copy_file_with_mode(&from, &target, None, &cancel, &mut report)
        }
    };
    let error = copy("late", true, true).unwrap_err();
    assert!(error.is_already_exists(), "{error:?}");
    assert!(error.to_string().contains("late"), "{error}");
    copy("free", true, false).unwrap();
    copy("replaced", false, true).unwrap();
    assert_eq!(std::fs::read(at("late")).unwrap(), b"new");
    for name in ["free", "replaced"] {
        assert_eq!(std::fs::read(at(name)).unwrap(), pattern(4 * 4096));
    }
    // No partial file is left.
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 4);
    running.stop().unwrap();
}

#[test]
fn reading_and_seeking_match_local_files() {
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let location = Location::local(root.path().join("data"));
    let data = pattern(700 * 1024);
    write_file(running.vfs.as_ref(), &location, &data);
    assert_eq!(std::fs::read(root.path().join("data")).unwrap(), data);

    let mut reader = running.vfs.open_read(&location).unwrap();
    let mut start = [0u8; 10];
    reader.read_exact(&mut start).unwrap();
    assert_eq!(start, data[..10]);
    // Relative to the position after the bytes read, not to the read-ahead.
    assert_eq!(reader.seek(SeekFrom::Current(-4)).unwrap(), 6);
    assert_eq!(reader.stream_position().unwrap(), 6);
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, data[6..]);
    let len = u64::try_from(data.len()).unwrap();
    assert_eq!(reader.seek(SeekFrom::End(-3)).unwrap(), len - 3);
    let mut tail = Vec::new();
    reader.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, data[data.len() - 3..]);
    let before_start = -i64::try_from(len).unwrap() - 1;
    assert!(reader.seek(SeekFrom::Current(before_start)).is_err());
    drop(reader);
    running.stop().unwrap();
}

/// A helper that answers the handshake with `version`, then reads one more
/// request (if `more`) and ends.
fn fake_helper(version: u32, more: bool) -> (PipeReader, PipeWriter, JoinHandle<()>) {
    let (server_in, client_out) = io::pipe().unwrap();
    let (client_in, server_out) = io::pipe().unwrap();
    let fake = std::thread::spawn(move || {
        let (mut input, mut output) = (server_in, server_out);
        let (header, _) = protocol::read_frame(&mut input).unwrap().unwrap();
        let hello: RequestFrame = protocol::decode(&header).unwrap();
        let answer = ResponseFrame {
            id: hello.id,
            response: Response::Hello { version, caps: 0 },
        };
        protocol::write_frame(&mut output, &protocol::encode(&answer).unwrap(), &[]).unwrap();
        if more {
            let _ = protocol::read_frame(&mut input);
        }
    });
    (client_in, client_out, fake)
}

#[test]
fn a_helper_that_ends_fails_calls_instead_of_hanging() {
    let (input, output, fake) = fake_helper(protocol::PROTOCOL_VERSION, true);
    let connection = Arc::new(HelperConnection::connect(input, output).unwrap());
    assert!(connection.is_alive());
    let vfs = HelperVfs::new(Arc::clone(&connection));
    let started = Instant::now();
    // An absolute path on every platform (`/` is not one on Windows).
    let folder = Location::local(std::env::temp_dir());
    let error = vfs
        .read_dir(&folder, &CancelToken::default(), &mut |_| {})
        .unwrap_err();
    assert!(
        matches!(error, VfsError::Helper(HelperError::Exited)),
        "{error:?}"
    );
    fake.join().unwrap();
    assert!(!connection.is_alive());
    // Later calls fail at once.
    assert!(matches!(
        vfs.stat(&folder),
        Err(VfsError::Helper(HelperError::Exited))
    ));
    assert!(started.elapsed() < Duration::from_secs(5));
    // The info falls back to what this process sees.
    assert_eq!(vfs.info(&folder).kind, crate::FsKind::LOCAL);
}

#[test]
fn the_end_of_the_helper_is_reported_once_also_to_late_listeners() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    let (input, output, fake) = fake_helper(protocol::PROTOCOL_VERSION, true);
    let connection = Arc::new(HelperConnection::connect(input, output).unwrap());
    let early = Arc::new(AtomicUsize::new(0));
    let (sender, receiver) = mpsc::channel();
    let counter = Arc::clone(&early);
    connection.on_closed(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        let _ = sender.send(std::thread::current().name().map(str::to_owned));
    });
    assert_eq!(early.load(Ordering::SeqCst), 0, "alive: not called yet");
    // The fake helper ends on its first request (an absolute path on every platform).
    let vfs = HelperVfs::new(Arc::clone(&connection));
    let _ = vfs.stat(&Location::local(std::env::temp_dir()));
    fake.join().unwrap();
    let thread = receiver.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(thread.as_deref(), Some("lcmd-helper-reader"));
    // Late listeners are told at once, on the calling thread.
    let late = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&late);
    connection.on_closed(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(late.load(Ordering::SeqCst), 1);
    assert_eq!(early.load(Ordering::SeqCst), 1, "exactly once");
}

#[test]
fn a_helper_of_another_version_is_refused() {
    let (input, output, fake) = fake_helper(protocol::PROTOCOL_VERSION + 1, false);
    let error = HelperConnection::connect(input, output).unwrap_err();
    assert!(matches!(error, HelperError::Version { .. }), "{error:?}");
    fake.join().unwrap();
}

#[test]
fn other_locations_are_not_sent_to_the_helper() {
    let running = Running::start(Tuning::default());
    for location in [
        Location::local("relative/path"),
        Location::Remote {
            uri: "sftp://host/x".into(),
        },
        Location::Virtual { id: "x:".into() },
    ] {
        assert!(matches!(
            running.vfs.stat(&location),
            Err(VfsError::Unsupported)
        ));
    }
    assert_eq!(running.requests(), ["hello"]);
    running.stop().unwrap();
}

#[test]
fn open_files_are_limited() {
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let location = Location::local(root.path().join("f"));
    std::fs::write(root.path().join("f"), b"x").unwrap();
    let mut open: Vec<_> = (0..MAX_HANDLES)
        .map(|_| running.vfs.open_read(&location).unwrap())
        .collect();
    assert!(matches!(
        running.vfs.open_read(&location),
        Err(VfsError::Helper(HelperError::Busy))
    ));
    open.pop();
    assert!(running.vfs.open_read(&location).is_ok());
    drop(open);
    running.stop().unwrap();
}

#[cfg(unix)]
#[test]
fn names_that_are_not_unicode_are_listed() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let name = OsStr::from_bytes(b"caf\xe9");
    std::fs::write(root.path().join(name), b"x").unwrap();
    let mut entries = Vec::new();
    running
        .vfs
        .read_dir(
            &Location::local(root.path()),
            &CancelToken::default(),
            &mut |batch| entries.extend(batch),
        )
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, name);
    assert_eq!(entries[0].location, Location::local(root.path().join(name)));
    running.stop().unwrap();
}

#[test]
fn big_folders_arrive_in_batches() {
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    for index in 0..1234 {
        std::fs::write(root.path().join(format!("file-{index}")), b"").unwrap();
    }
    let mut batches = 0;
    let mut count = 0;
    running
        .vfs
        .read_dir(
            &Location::local(root.path()),
            &CancelToken::default(),
            &mut |batch| {
                batches += 1;
                count += batch.len();
            },
        )
        .unwrap();
    assert_eq!(count, 1234);
    assert!(batches >= 1234 / protocol::ENTRIES_PER_MESSAGE);
    running.stop().unwrap();
}

#[cfg(unix)]
#[test]
fn attributes_change_in_the_helper_with_messages_built_here() {
    use crate::perms::{BitChange, NativeChange, PermissionChange};
    use std::os::unix::fs::PermissionsExt;
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("script");
    std::fs::write(&file, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let missing = root.path().join("missing");
    let paths = [file.clone(), missing.clone()];
    let cancel = CancelToken::default();
    assert_eq!(
        running
            .vfs
            .count_attributes(&paths, Recursion::None, &cancel)
            .unwrap(),
        2
    );
    let change = PermissionChange {
        mode: BitChange::set(0o100),
        ..PermissionChange::default()
    };
    let mut done = Vec::new();
    let failures = running
        .vfs
        .change_attributes(
            &paths,
            &NativeChange {
                files: &change,
                folders: &change,
                recursion: Recursion::None,
            },
            &cancel,
            &mut |path| done.push(path.to_path_buf()),
        )
        .unwrap();
    assert_eq!(done, paths);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o744);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].path, missing);
    assert_eq!(failures[0].step, crate::perms::AttributeStep::Inspect);
    assert_eq!(failures[0].error.kind(), io::ErrorKind::NotFound);
    assert!(
        failures[0]
            .message()
            .starts_with("Reading the attributes failed")
    );
    running.stop().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn read_only_folders_are_reported_as_locally() {
    use std::os::unix::fs::PermissionsExt;
    if nix::unistd::geteuid().is_root() {
        // Root removes them without asking (tests never run as root).
        return;
    }
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let tree = root.path().join("tree");
    let locked = tree.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("f"), b"x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let location = Location::local(&tree);
    let error = running
        .vfs
        .remove_tree(
            &location,
            crate::ReadOnlyFolders::Ask,
            &crate::CancelToken::default(),
        )
        .unwrap_err();
    assert!(
        matches!(&error, VfsError::ReadOnlyFolders(inner) if inner.folder == locked),
        "{error:?}"
    );
    running
        .vfs
        .remove_tree(
            &location,
            crate::ReadOnlyFolders::MakeWritable,
            &crate::CancelToken::default(),
        )
        .unwrap();
    assert!(!tree.exists());
    running.stop().unwrap();
}

#[test]
fn closing_the_connection_ends_the_server() {
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("f"), b"x").unwrap();
    let reader = running
        .vfs
        .open_read(&Location::local(root.path().join("f")))
        .unwrap();
    drop(reader);
    // The server ends cleanly once the connection is gone.
    running.stop().unwrap();
}

/// Talks to a server directly, frame by frame.
struct Raw {
    input: PipeReader,
    output: PipeWriter,
    server: JoinHandle<Result<(), ServeError>>,
}

impl Raw {
    fn start() -> Self {
        let (server_in, output) = io::pipe().unwrap();
        let (input, server_out) = io::pipe().unwrap();
        let server = std::thread::spawn(move || server::serve(server_in, server_out));
        Self {
            input,
            output,
            server,
        }
    }

    fn send_raw(&mut self, header: &[u8], payload: &[u8]) {
        protocol::write_frame(&mut self.output, header, payload).unwrap();
    }

    fn send(&mut self, id: u64, request: Request, payload: &[u8]) {
        let header = protocol::encode(&RequestFrame { id, request }).unwrap();
        self.send_raw(&header, payload);
    }

    fn receive(&mut self) -> ResponseFrame {
        let (header, _) = protocol::read_frame(&mut self.input).unwrap().unwrap();
        protocol::decode(&header).unwrap()
    }

    fn hello(&mut self) {
        self.send(
            1,
            Request::Hello {
                version: protocol::PROTOCOL_VERSION,
            },
            &[],
        );
        assert!(matches!(self.receive().response, Response::Hello { .. }));
    }
}

fn refused(frame: &ResponseFrame) -> bool {
    matches!(frame.response, Response::Error(WireError::Invalid(_)))
}

#[test]
fn invalid_requests_are_refused_and_the_helper_goes_on() {
    let mut raw = Raw::start();
    raw.hello();
    let absolute = std::env::temp_dir();
    let here = WireName::from(absolute.as_path());
    let cases: Vec<(Request, &[u8])> = vec![
        (
            Request::Stat {
                path: WireName::Utf8("etc/passwd".into()),
            },
            &[],
        ),
        (
            Request::Stat {
                path: WireName::from(absolute.join("a\0b").as_path()),
            },
            &[],
        ),
        (
            Request::Stat { path: here.clone() },
            b"data where none belongs",
        ),
        (
            Request::CreateSymlink {
                path: WireName::from(absolute.join("link").as_path()),
                target: WireName::Utf8(String::new()),
            },
            &[],
        ),
        (
            Request::CreateSymlink {
                path: WireName::from(absolute.join("link").as_path()),
                target: WireName::Utf8("a\0b".into()),
            },
            &[],
        ),
        (
            Request::RenameNew {
                from: here.clone(),
                to: WireName::Utf8("relative".into()),
            },
            &[],
        ),
        (
            Request::HardLink {
                existing: WireName::Utf8("relative".into()),
                link: here.clone(),
            },
            &[],
        ),
        (Request::Read { handle: 42, len: 1 }, &[]),
        (Request::Write { handle: 42 }, b"x"),
        (Request::Close { handle: 42 }, &[]),
        (
            Request::Read {
                handle: 1,
                len: u32::try_from(protocol::MAX_CHUNK + 1).unwrap(),
            },
            &[],
        ),
        (
            Request::Hello {
                version: protocol::PROTOCOL_VERSION,
            },
            &[],
        ),
        (
            Request::SetModified {
                path: here.clone(),
                modified: protocol::WireTime {
                    secs: 0,
                    nanos: 2_000_000_000,
                },
            },
            &[],
        ),
        (
            Request::ChangeAttributes {
                paths: vec![here.clone()],
                files: protocol::WireChange {
                    owner: Some(u32::MAX),
                    ..protocol::WireChange::default()
                },
                folders: protocol::WireChange::default(),
                recursion: Recursion::None,
            },
            &[],
        ),
    ];
    for (id, (request, payload)) in (100..).zip(cases) {
        let name = request.name();
        raw.send(id, request, payload);
        let answer = raw.receive();
        assert_eq!(answer.id, id);
        assert!(refused(&answer), "{name}: {answer:?}");
    }
    // Not a request: an unknown operation, a wrong type, not JSON.
    for (id, header) in [
        (
            7,
            &br#"{"id":7,"request":{"Exec":{"program":"/bin/sh"}}}"#[..],
        ),
        (8, br#"{"id":8,"request":{"Read":{"handle":"x","len":1}}}"#),
        (0, b"\xff\xfe"),
    ] {
        raw.send_raw(header, &[]);
        let answer = raw.receive();
        assert_eq!(answer.id, id);
        assert!(refused(&answer), "{answer:?}");
    }
    // Still serving.
    raw.send(5, Request::Stat { path: here }, &[]);
    assert!(matches!(raw.receive().response, Response::Entry(_)));
    // An oversized frame ends it.
    let mut lengths = Vec::new();
    lengths.extend_from_slice(&u32::MAX.to_le_bytes());
    lengths.extend_from_slice(&0u32.to_le_bytes());
    raw.output.write_all(&lengths).unwrap();
    assert!(matches!(
        raw.server.join().unwrap(),
        Err(ServeError::Frame(protocol::FrameError::TooLarge { .. }))
    ));
}

#[test]
fn the_handshake_comes_first_and_must_match() {
    let mut raw = Raw::start();
    raw.send(
        1,
        Request::Stat {
            path: WireName::from(Path::new("/")),
        },
        &[],
    );
    // The helper says which version it speaks, then stops.
    assert!(matches!(
        raw.receive().response,
        Response::Hello { version, .. } if version == protocol::PROTOCOL_VERSION
    ));
    assert!(matches!(
        raw.server.join().unwrap(),
        Err(ServeError::Handshake)
    ));

    let mut raw = Raw::start();
    raw.send(
        1,
        Request::Hello {
            version: protocol::PROTOCOL_VERSION + 1,
        },
        &[],
    );
    raw.receive();
    assert!(matches!(
        raw.server.join().unwrap(),
        Err(ServeError::Handshake)
    ));
}

#[cfg(unix)]
#[test]
fn a_new_file_is_private_from_the_start_and_takes_no_name_that_is_there() {
    use std::os::unix::fs::PermissionsExt;
    let running = Running::start(Tuning::default());
    let root = tempfile::tempdir().unwrap();
    let new = root.path().join("new");
    let mut writer = running
        .vfs
        .open_new_with_mode(
            &Location::local(&new),
            Some(0o4640),
            &CancelToken::default(),
        )
        .unwrap();
    let mode = std::fs::metadata(&new).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode & !0o640, 0, "{mode:o}");
    writer.write_all(b"content").unwrap();
    writer.flush().unwrap();
    drop(writer);
    assert_eq!(std::fs::read(&new).unwrap(), b"content");
    // Neither a file nor a link that is there is written to.
    let link = root.path().join("link");
    std::os::unix::fs::symlink(root.path().join("elsewhere"), &link).unwrap();
    for taken in [&new, &link] {
        assert!(
            running
                .vfs
                .open_new_with_mode(&Location::local(taken), None, &CancelToken::default())
                .is_err()
        );
    }
    assert!(!root.path().join("elsewhere").exists());
    running.stop().unwrap();
}

#[cfg(unix)]
#[test]
fn a_private_copy_is_closed_to_others_while_it_is_written() {
    use std::os::unix::fs::PermissionsExt;
    let running = Running::start(Tuning {
        copy_delay: Some(protocol::COPY_PROGRESS_INTERVAL),
        copy_chunk: Some(4096),
        ..Tuning::default()
    });
    running.vfs.set_native_copy(false);
    let root = tempfile::tempdir().unwrap();
    let (source, target) = (root.path().join("source"), root.path().join("target"));
    std::fs::write(&source, pattern(5 * 4096)).unwrap();
    std::fs::create_dir(&target).unwrap();
    let mut seen = Vec::new();
    running
        .vfs
        .copy_file_with_mode(
            &Location::local(&source),
            &Location::local(target.join("copy")),
            Some(0o4700),
            &CancelToken::default(),
            &mut |_| {
                for entry in std::fs::read_dir(&target).unwrap() {
                    // Renamed since: not the partial file any more.
                    if let Ok(metadata) = entry.unwrap().metadata() {
                        seen.push(metadata.permissions().mode() & 0o7777);
                    }
                }
            },
        )
        .unwrap();
    assert!(
        !seen.is_empty() && seen.iter().all(|mode| *mode == 0o600),
        "{seen:?}"
    );
    running.stop().unwrap();
}
