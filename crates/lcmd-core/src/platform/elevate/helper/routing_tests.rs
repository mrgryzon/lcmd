//! An elevated session end to end: the job engine with the registry elevated
//! ([`VfsRegistry::elevate`]) against an in-process helper.
//!
//! Between the client and the server sits a proxy that rewrites paths: lcmd sees
//! the test's files under a folder that does not exist on its side
//! ([`VIRTUAL_ROOT`]), the helper the real temporary folder. A job that touched a
//! local path with `std::fs` instead of asking the helper would find nothing there
//! and fail, so a job that succeeds did everything through the helper; the
//! request counts of the connection show how (a copy as `copy_file` in the helper,
//! a move as `rename`). The same scenarios run with plain [`crate::LocalVfs`] on the
//! real folder and must give the same files.

use std::collections::BTreeMap;
use std::io::{self, PipeReader, PipeWriter};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::protocol::{
    self, Given, Owner, Request, RequestFrame, Response, ResponseFrame, WireEntry, WireError,
    WireName,
};
use super::server::{self, Tuning};
use super::{HelperConnection, HelperVfs};
use crate::fileops::fault::{Action, Point, arm};
use crate::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use crate::perms::{BitChange, ChangeAttributes, PermissionChange, Recursion};
use crate::{
    ConflictPolicy, Copy, CopyOptions, Delete, Link, LinkItem, LinkKind, Location, Move, Pack,
    PackFormat, PackOptions, TargetStyle, Unpack, VfsError, VfsRegistry,
};

/// The folder lcmd sees the test files in; it does not exist on lcmd's side.
const VIRTUAL_ROOT: &str = "/lcmd-elevated-routing-test";

fn map_name(name: &WireName, from: &Path, to: &Path) -> WireName {
    match name.to_os().map(PathBuf::from) {
        Some(path) => match path.strip_prefix(from) {
            Ok(rest) if rest.as_os_str().is_empty() => WireName::from(to),
            // "folder/." is what a link there leads to; `rest` has lost the dot.
            Ok(rest) if path.as_os_str().as_encoded_bytes().ends_with(b"/.") => {
                WireName::from(to.join(rest).join(".").as_path())
            }
            Ok(rest) => WireName::from(to.join(rest).as_path()),
            Err(_) => name.clone(),
        },
        None => name.clone(),
    }
}

/// `request` with every path below `from` moved below `to`.
fn map_request(request: Request, from: &Path, to: &Path) -> Request {
    let map = |name: WireName| map_name(&name, from, to);
    let all = |names: Vec<WireName>| names.into_iter().map(map).collect();
    match request {
        Request::Info { path } => Request::Info { path: map(path) },
        Request::ReadDir { path } => Request::ReadDir { path: map(path) },
        Request::Stat { path } => Request::Stat { path: map(path) },
        Request::OpenRead { path } => Request::OpenRead { path: map(path) },
        Request::OpenWrite { path } => Request::OpenWrite { path: map(path) },
        Request::OpenNew { path, mode } => Request::OpenNew {
            path: map(path),
            mode,
        },
        Request::CreateDir { path } => Request::CreateDir { path: map(path) },
        Request::CreateFile { path } => Request::CreateFile { path: map(path) },
        Request::SetModified { path, modified } => Request::SetModified {
            path: map(path),
            modified,
        },
        Request::Remove { path, recursive } => Request::Remove {
            path: map(path),
            recursive,
        },
        Request::RemoveTree {
            path,
            make_writable,
        } => Request::RemoveTree {
            path: map(path),
            make_writable,
        },
        Request::Rename { from, to } => Request::Rename {
            from: map(from),
            to: map(to),
        },
        Request::RenameNew { from, to } => Request::RenameNew {
            from: map(from),
            to: map(to),
        },
        Request::CreateSymlink { path, target } => Request::CreateSymlink {
            path: map(path),
            target: map(target),
        },
        Request::HardLink { existing, link } => Request::HardLink {
            existing: map(existing),
            link: map(link),
        },
        Request::CreateNewDir { path, mode } => Request::CreateNewDir {
            path: map(path),
            mode,
        },
        Request::SetPermissions { path, mode } => Request::SetPermissions {
            path: map(path),
            mode,
        },
        Request::SetEntryAttributes {
            path,
            mode,
            modified,
        } => Request::SetEntryAttributes {
            path: map(path),
            mode,
            modified,
        },
        Request::CopyFile {
            from,
            to,
            native,
            mode,
            free,
        } => Request::CopyFile {
            from: map(from),
            to: map(to),
            native,
            mode,
            free,
        },
        Request::Give { path, owner, mode } => Request::Give {
            path: map(path),
            owner,
            mode,
        },
        Request::MakeDurable { paths } => Request::MakeDurable { paths: all(paths) },
        Request::FindMount { path } => Request::FindMount { path: map(path) },
        Request::CountAttributes { paths, recursion } => Request::CountAttributes {
            paths: all(paths),
            recursion,
        },
        Request::ChangeAttributes {
            paths,
            files,
            folders,
            recursion,
        } => Request::ChangeAttributes {
            paths: all(paths),
            files,
            folders,
            recursion,
        },
        other @ (Request::Hello { .. }
        | Request::Read { .. }
        | Request::Seek { .. }
        | Request::Write { .. }
        | Request::Flush { .. }
        | Request::Close { .. }
        | Request::Cancel { .. }) => other,
    }
}

fn map_response(response: Response, from: &Path, to: &Path) -> Response {
    match response {
        Response::Progress(path) => Response::Progress(map_name(&path, from, to)),
        Response::Failures(failures) => Response::Failures(
            failures
                .into_iter()
                .map(|mut failure| {
                    failure.path = map_name(&failure.path, from, to);
                    failure
                })
                .collect(),
        ),
        other => other,
    }
}

/// The owners lcmd is told, and what it does about them: a test runs as one
/// user, who cannot give a file away.
#[derive(Default)]
pub(crate) struct Accounts {
    /// Owners by the paths of lcmd; anything else has the real one.
    pub(crate) of: BTreeMap<PathBuf, Owner>,
    /// What was given away, in order.
    pub(crate) given: Vec<(PathBuf, Given, Option<u32>)>,
    /// Pass the requests on as they are: the system refuses them.
    pub(crate) refuse: bool,
    /// Entries that the helper itself may not look at.
    pub(crate) unseen: Vec<PathBuf>,
    /// The entries asked for, by the ids of the requests.
    asked: BTreeMap<u64, PathBuf>,
    /// Files that another program makes, with these texts, each right before
    /// the first rename or copy to its name.
    pub(crate) appears: Vec<(PathBuf, &'static str)>,
}

impl Accounts {
    /// Notes `frame`, whose paths are those of lcmd, and makes a change of
    /// owner one the test may do.
    fn request(&mut self, frame: &mut RequestFrame) {
        let id = frame.id;
        let path = |name: &WireName| name.to_path().unwrap();
        match &mut frame.request {
            Request::Stat { path: name } | Request::ReadDir { path: name } => {
                // "folder/." is the folder.
                let clean = path(name).components().collect();
                self.asked.insert(id, clean);
            }
            Request::Give {
                path: name,
                owner,
                mode,
            } => {
                self.given.push((path(name), *owner, *mode));
                if !self.refuse && matches!(owner, Given::Owner(_)) {
                    *owner = Given::Owner(Owner {
                        uid: nix::unistd::geteuid().as_raw(),
                        gid: nix::unistd::getegid().as_raw(),
                    });
                }
            }
            _ => {}
        }
    }

    fn response(&self, frame: &mut ResponseFrame) {
        let Some(asked) = self.asked.get(&frame.id) else {
            return;
        };
        let tell = |entry: &mut WireEntry, path: &Path| {
            if let Some(owner) = self.of.get(path) {
                (entry.uid, entry.gid) = (Some(owner.uid), Some(owner.gid));
            }
        };
        if self.unseen.contains(asked) {
            let path = asked.display().to_string();
            frame.response = Response::Error(WireError::PermissionDenied(path));
            return;
        }
        match &mut frame.response {
            Response::Entry(entry) => tell(entry, asked),
            Response::Entries(entries) => {
                for entry in entries {
                    let path = asked.join(entry.name.to_os().unwrap());
                    tell(entry, &path);
                }
            }
            _ => {}
        }
    }
}

/// The helper behind the path-rewriting proxy.
struct Elevated {
    accounts: Arc<Mutex<Accounts>>,
    helper: Arc<HelperVfs>,
    /// Set to cut the connection as if the helper had been killed.
    kill: Arc<AtomicBool>,
}

impl Elevated {
    fn start(virtual_root: &Path, real: &Path, tuning: Tuning) -> Self {
        let (server_in, proxy_to_server) = io::pipe().unwrap();
        let (proxy_from_server, server_out) = io::pipe().unwrap();
        let (proxy_from_client, client_out) = io::pipe().unwrap();
        let (client_in, proxy_to_client) = io::pipe().unwrap();
        std::thread::spawn(move || server::serve_with(server_in, server_out, tuning));
        let kill = Arc::new(AtomicBool::new(false));
        let accounts = Arc::new(Mutex::new(Accounts::default()));
        let virtual_root = virtual_root.to_path_buf();
        let real = real.to_path_buf();
        {
            let (from, to) = (virtual_root.clone(), real.clone());
            let accounts = Arc::clone(&accounts);
            std::thread::spawn(move || {
                forward_requests(proxy_from_client, proxy_to_server, &from, &to, &accounts);
            });
        }
        {
            let kill = Arc::clone(&kill);
            let accounts = Arc::clone(&accounts);
            std::thread::spawn(move || {
                forward_responses(
                    proxy_from_server,
                    proxy_to_client,
                    &real,
                    &virtual_root,
                    &kill,
                    &accounts,
                );
            });
        }
        let connection = HelperConnection::connect(client_in, client_out).unwrap();
        Self {
            accounts,
            helper: Arc::new(HelperVfs::new(Arc::new(connection))),
            kill,
        }
    }

    fn counts(&self) -> BTreeMap<&'static str, u64> {
        self.helper.connection().request_counts()
    }
}

fn forward_requests(
    mut input: PipeReader,
    mut output: PipeWriter,
    from: &Path,
    to: &Path,
    accounts: &Mutex<Accounts>,
) {
    while let Ok(Some((header, payload))) = protocol::read_frame(&mut input) {
        let Ok(mut frame) = protocol::decode::<RequestFrame>(&header) else {
            return;
        };
        accounts.lock().unwrap().request(&mut frame);
        let frame = RequestFrame {
            id: frame.id,
            request: map_request(frame.request, from, to),
        };
        if let Request::Rename { to, .. }
        | Request::RenameNew { to, .. }
        | Request::CopyFile { to, .. } = &frame.request
        {
            let to = to.to_path().unwrap();
            let appears = &mut accounts.lock().unwrap().appears;
            for (path, text) in appears.extract_if(.., |(path, _)| *path == to) {
                std::fs::write(path, text).unwrap();
            }
        }
        let header = protocol::encode(&frame).unwrap();
        if protocol::write_frame(&mut output, &header, &payload).is_err() {
            return;
        }
    }
}

fn forward_responses(
    mut input: PipeReader,
    mut output: PipeWriter,
    from: &Path,
    to: &Path,
    kill: &AtomicBool,
    accounts: &Mutex<Accounts>,
) {
    while let Ok(Some((header, payload))) = protocol::read_frame(&mut input) {
        if kill.load(Ordering::SeqCst) {
            // The client sees its helper's output end.
            return;
        }
        let Ok(mut frame) = protocol::decode::<ResponseFrame>(&header) else {
            return;
        };
        accounts.lock().unwrap().response(&mut frame);
        let frame = ResponseFrame {
            id: frame.id,
            response: map_response(frame.response, from, to),
        };
        let header = protocol::encode(&frame).unwrap();
        if protocol::write_frame(&mut output, &header, &payload).is_err() {
            return;
        }
    }
}

/// Where a scenario runs: lcmd's own access to the real folder, or the elevated
/// session that sees it as [`VIRTUAL_ROOT`].
pub(crate) struct Session {
    pub(crate) registry: Arc<VfsRegistry>,
    manager: JobManager,
    events: std::sync::mpsc::Receiver<JobEvent>,
    /// The folder the jobs are given paths in.
    root: PathBuf,
    /// The real folder (for the tests' own setup and checks).
    real: PathBuf,
    elevated: Option<Elevated>,
}

impl Session {
    pub(crate) fn native(real: &Path) -> Self {
        Self::new(real.to_path_buf(), real, None)
    }

    /// What lcmd is told about owners, and what it did.
    pub(crate) fn accounts(&self) -> std::sync::MutexGuard<'_, Accounts> {
        self.elevated.as_ref().unwrap().accounts.lock().unwrap()
    }

    pub(crate) fn elevated(real: &Path) -> Self {
        Self::elevated_with(real, Tuning::default())
    }

    /// An elevated session in `closed`, a folder which this process may not look
    /// into, whatever is there for the helper.
    pub(crate) fn closed(closed: &Path, real: &Path) -> Self {
        let denied = std::fs::symlink_metadata(closed.join("any")).unwrap_err();
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        let elevated = Elevated::start(closed, real, Tuning::default());
        Self::new(closed.to_path_buf(), real, Some(elevated))
    }

    fn elevated_with(real: &Path, tuning: Tuning) -> Self {
        let elevated = Elevated::start(Path::new(VIRTUAL_ROOT), real, tuning);
        Self::new(PathBuf::from(VIRTUAL_ROOT), real, Some(elevated))
    }

    fn new(root: PathBuf, real: &Path, elevated: Option<Elevated>) -> Self {
        let registry = Arc::new(VfsRegistry::default());
        if let Some(elevated) = &elevated {
            // Asked about in `owner_tests`.
            elevated
                .helper
                .set_copy_owner(crate::AdminCopyOwner::Original);
            registry.elevate(Arc::clone(&elevated.helper));
        }
        let manager =
            JobManager::with_services(1, Arc::clone(&registry), Arc::new(crate::BasicPlatform));
        let events = manager.subscribe();
        Self {
            registry,
            manager,
            events,
            root,
            real: real.to_path_buf(),
            elevated,
        }
    }

    /// The real path of `relative`, for the test's own setup and checks.
    pub(crate) fn real_path(&self, relative: &str) -> PathBuf {
        self.real.join(relative)
    }

    pub(crate) fn at(&self, relative: &str) -> Location {
        Location::local(self.root.join(relative))
    }

    pub(crate) fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    pub(crate) fn run(&self, operation: impl Operation + 'static) -> Outcome {
        let id = self.manager.submit(operation);
        self.finished(id)
    }

    /// Waits for the end of the job `id`.
    fn finished(&self, id: crate::jobs::JobId) -> Outcome {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left).expect("the job finishes") {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return outcome,
                _ => {}
            }
        }
    }

    pub(crate) fn counts(&self) -> BTreeMap<&'static str, u64> {
        self.elevated
            .as_ref()
            .map(Elevated::counts)
            .unwrap_or_default()
    }
}

/// A source tree: nested folders, files of several sizes and modes, a link.
fn build_tree(root: &Path) {
    let source = root.join("source");
    std::fs::create_dir_all(source.join("nested/deeper")).unwrap();
    std::fs::create_dir(source.join("empty")).unwrap();
    std::fs::write(source.join("a.txt"), b"alpha").unwrap();
    std::fs::write(source.join("nested/b.bin"), pattern(300_000)).unwrap();
    std::fs::write(source.join("nested/deeper/c.txt"), b"gamma").unwrap();
    std::fs::set_permissions(
        source.join("nested/deeper/c.txt"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    std::os::unix::fs::symlink("nested/b.bin", source.join("link")).unwrap();
    std::fs::create_dir(root.join("target")).unwrap();
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from((index * 7 + index / 509) % 256).unwrap())
        .collect()
}

/// What is below `root`: relative path → kind and content (link text, file data,
/// mode bits for files).
pub(crate) fn snapshot(root: &Path) -> BTreeMap<PathBuf, String> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            let value = if metadata.file_type().is_symlink() {
                format!("link {}", std::fs::read_link(&path).unwrap().display())
            } else if metadata.is_dir() {
                pending.push(path);
                "dir".to_owned()
            } else {
                let data = std::fs::read(&path).unwrap();
                format!(
                    "file {:o} {} {}",
                    metadata.permissions().mode() & 0o777,
                    data.len(),
                    blake3::hash(&data)
                )
            };
            found.insert(relative, value);
        }
    }
    found
}

type Tree = BTreeMap<PathBuf, String>;
type Counts = BTreeMap<&'static str, u64>;

/// Runs `scenario` once natively and once elevated, each on a fresh copy of the
/// tree, and returns both results (and the elevated session's request counts).
fn both(scenario: impl Fn(&Session) -> Outcome) -> (Tree, Tree, Counts) {
    let native_dir = tempfile::tempdir().unwrap();
    build_tree(native_dir.path());
    let native = Session::native(native_dir.path());
    assert_eq!(scenario(&native), Outcome::Ok, "native");

    let elevated_dir = tempfile::tempdir().unwrap();
    build_tree(elevated_dir.path());
    let elevated = Session::elevated(elevated_dir.path());
    assert!(!Path::new(VIRTUAL_ROOT).exists());
    assert_eq!(scenario(&elevated), Outcome::Ok, "elevated");
    (
        snapshot(native_dir.path()),
        snapshot(elevated_dir.path()),
        elevated.counts(),
    )
}

fn assert_none_of(counts: &BTreeMap<&'static str, u64>, names: &[&str]) {
    for name in names {
        assert!(!counts.contains_key(name), "{name} in {counts:?}");
    }
}

#[test]
fn copying_a_tree_copies_every_file_in_the_helper() {
    let (native, elevated, counts) = both(|session| {
        let options = CopyOptions {
            preserve_permissions: true,
            ..CopyOptions::default()
        };
        session.run(Copy::with_options(
            vec![session.at("source")],
            session.at("target"),
            options,
        ))
    });
    assert_eq!(native, elevated);
    assert!(elevated.contains_key(Path::new("target/source/nested/deeper/c.txt")));
    assert_eq!(
        elevated[Path::new("target/source/link")],
        "link nested/b.bin"
    );
    // Three files, each one request; the data never passed through lcmd.
    assert_eq!(counts.get("copy_file"), Some(&3), "{counts:?}");
    assert!(counts.contains_key("create_new_dir"), "{counts:?}");
    assert_eq!(counts.get("create_symlink"), Some(&1), "{counts:?}");
    assert_none_of(&counts, &["open_read", "open_write", "read", "write"]);
}

#[test]
fn copying_a_file_onto_an_existing_one_replaces_it() {
    let (native, elevated, counts) = both(|session| {
        std::fs::write(session.real_path("target/a.txt"), b"old").unwrap();
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        };
        session.run(Copy::with_options(
            vec![session.at("source/a.txt")],
            session.at("target"),
            options,
        ))
    });
    assert_eq!(native, elevated);
    assert!(elevated[Path::new("target/a.txt")].ends_with(&blake3::hash(b"alpha").to_string()));
    assert_eq!(counts.get("copy_file"), Some(&1), "{counts:?}");
}

#[test]
fn moving_within_a_file_system_renames_in_the_helper() {
    let (native, elevated, counts) =
        both(|session| session.run(Move::new(vec![session.at("source")], session.at("target"))));
    assert_eq!(native, elevated);
    assert!(!elevated.contains_key(Path::new("source")));
    assert!(elevated.contains_key(Path::new("target/source/nested/b.bin")));
    assert_eq!(counts.get("rename_new"), Some(&1), "{counts:?}");
    assert_none_of(&counts, &["copy_file", "open_read", "open_write"]);
}

#[test]
fn a_merging_move_keeps_newer_files_in_the_helper() {
    let (native, elevated, counts) = both(|session| {
        std::fs::create_dir_all(session.real_path("target/source/nested")).unwrap();
        // Written after the source: newer than it.
        std::fs::write(session.real_path("target/source/nested/b.bin"), b"newer").unwrap();
        std::fs::File::open(session.real_path("source/nested/b.bin"))
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let mut operation = Move::new(vec![session.at("source")], session.at("target"));
        operation.options.copy_options.conflict_policy = ConflictPolicy::OverwriteOlder;
        let outcome = session.run(operation);
        assert!(
            matches!(&outcome, Outcome::Partial { errors, skipped, .. }
                if errors.is_empty() && skipped.len() == 1),
            "{outcome:?}"
        );
        Outcome::Ok
    });
    assert_eq!(native, elevated);
    assert!(elevated.contains_key(Path::new("source/nested/b.bin")));
    assert!(!elevated.contains_key(Path::new("source/a.txt")));
    assert!(!elevated.contains_key(Path::new("source/nested/deeper")));
    assert!(elevated.contains_key(Path::new("target/source/nested/deeper/c.txt")));
    assert_eq!(counts.get("rename"), None, "{counts:?}");
}

/// The tree of [`build_tree`] with the folder `elsewhere` on another file system:
/// the RAM disk. `None` when that is no other one here.
fn tree_and_elsewhere() -> Option<(tempfile::TempDir, tempfile::TempDir)> {
    use std::os::unix::fs::MetadataExt;
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        eprintln!("skipped: no /dev/shm");
        return None;
    };
    let real = tempfile::tempdir().unwrap();
    let device = |path: &Path| std::fs::metadata(path).unwrap().dev();
    if device(other.path()) == device(real.path()) {
        eprintln!("skipped: /dev/shm is on the same file system");
        return None;
    }
    build_tree(real.path());
    // The other file system appears in the virtual folder too.
    std::os::unix::fs::symlink(other.path(), real.path().join("elsewhere")).unwrap();
    Some((real, other))
}

#[test]
fn moving_to_another_file_system_copies_and_removes_in_the_helper() {
    let Some((real, other)) = tree_and_elsewhere() else {
        return;
    };
    let session = Session::elevated(real.path());
    let outcome = session.run(Move::new(
        vec![session.at("source")],
        session.at("elsewhere"),
    ));
    assert_eq!(outcome, Outcome::Ok);
    assert!(!real.path().join("source").exists());
    assert_eq!(
        std::fs::read(other.path().join("source/nested/b.bin")).unwrap(),
        pattern(300_000)
    );
    let counts = session.counts();
    assert_eq!(counts.get("copy_file"), Some(&3), "{counts:?}");
    assert!(counts.contains_key("remove"), "{counts:?}");
    assert_none_of(&counts, &["open_read", "open_write"]);
}

/// Moves `source/a.txt` and `source/nested` to the other file system, `action`
/// happening when the helper is to write the copies to its disk.
fn move_elsewhere(
    masked: bool,
    action: impl FnOnce(&Path) -> Action,
    during: impl FnOnce(&Session, crate::jobs::JobId),
) -> Option<(tempfile::TempDir, tempfile::TempDir, Outcome, Counts)> {
    let (real, other) = tree_and_elsewhere()?;
    let session = Session::elevated(real.path());
    let _sync = arm(
        &real.path().join("elsewhere"),
        Point::Sync,
        1,
        action(real.path()),
    );
    let mut operation = Move::new(
        vec![session.at("source/a.txt"), session.at("source/nested")],
        session.at("elsewhere"),
    );
    operation.options.copy_options.mask = masked.then(|| crate::Mask::parse("*").unwrap());
    let id = session.manager.submit(operation);
    during(&session, id);
    let outcome = session.finished(id);
    let counts = session.counts();
    Some((real, other, outcome, counts))
}

#[test]
fn the_helper_writes_the_copies_to_disk_before_a_source_is_removed() {
    for masked in [false, true] {
        let reached = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&reached);
        let action = |real: &Path| {
            let sources = ["source/a.txt", "source/nested/deeper/c.txt"].map(|it| real.join(it));
            Action::Call(Arc::new(move |_| {
                assert!(sources.iter().all(|source| source.exists()));
                seen.store(true, Ordering::SeqCst);
            }))
        };
        let Some((real, _other, outcome, counts)) = move_elsewhere(masked, action, |_, _| {})
        else {
            return;
        };
        assert_eq!(outcome, Outcome::Ok, "masked: {masked}");
        assert!(reached.load(Ordering::SeqCst), "masked: {masked}");
        assert!(!real.path().join("source/a.txt").exists());
        assert!(!real.path().join("source/nested/deeper/c.txt").exists());
        // Once for all of them.
        assert_eq!(counts.get("make_durable"), Some(&1), "{counts:?}");
    }
}

#[test]
fn a_move_in_the_helper_keeps_the_sources_when_the_copies_cannot_be_written() {
    for masked in [false, true] {
        let Some((real, _other, outcome, _)) =
            move_elsewhere(masked, |_| Action::Fail(5), |_, _| {})
        else {
            return;
        };
        let Outcome::Partial { errors, .. } = &outcome else {
            panic!("masked: {masked}: {outcome:?}");
        };
        assert!(
            errors
                .iter()
                .all(|error| error.message.contains("could not be written to the disk")),
            "{errors:?}"
        );
        let source = snapshot(&real.path().join("source"));
        for kept in ["a.txt", "nested/b.bin", "nested/deeper/c.txt"] {
            assert!(source.contains_key(Path::new(kept)), "{kept}: {source:?}");
        }
    }
}

#[test]
fn a_cancel_while_the_helper_writes_the_copies_keeps_the_sources_and_names_the_copies() {
    for masked in [false, true] {
        let (reached, waiting) = std::sync::mpsc::channel::<()>();
        let action = |_: &Path| {
            Action::Call(Arc::new(move |_| {
                let _ = reached.send(());
                std::thread::sleep(Duration::from_secs(8));
            }))
        };
        let mut cancelled = None;
        let Some((real, _other, outcome, _)) = move_elsewhere(masked, action, |session, id| {
            waiting.recv_timeout(Duration::from_secs(30)).unwrap();
            cancelled = Some(Instant::now());
            session.manager.cancel(id);
        }) else {
            return;
        };
        assert!(cancelled.unwrap().elapsed() < Duration::from_secs(4));
        let Outcome::Partial { errors, .. } = &outcome else {
            panic!("masked: {masked}: {outcome:?}");
        };
        assert!(
            errors.iter().all(|error| {
                matches!(&error.location, Location::Local(path)
                    if path.starts_with(Path::new(VIRTUAL_ROOT).join("elsewhere")))
            }),
            "{errors:?}"
        );
        let source = snapshot(&real.path().join("source"));
        for kept in ["a.txt", "nested/b.bin", "nested/deeper/c.txt"] {
            assert!(source.contains_key(Path::new(kept)), "{kept}: {source:?}");
        }
    }
}

#[test]
fn a_move_in_the_helper_keeps_what_changed_or_came_after_it_was_copied() {
    for masked in [false, true] {
        let action = |real: &Path| {
            let source = real.join("source");
            Action::Call(Arc::new(move |_| {
                std::fs::write(source.join("a.txt"), "changed since").unwrap();
                std::fs::write(source.join("nested/new"), "new").unwrap();
            }))
        };
        let Some((real, _other, outcome, _)) = move_elsewhere(masked, action, |_, _| {}) else {
            return;
        };
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        let now = |name: &str| std::fs::read(real.path().join("source").join(name)).unwrap();
        assert_eq!(now("a.txt"), b"changed since", "masked: {masked}");
        assert_eq!(now("nested/new"), b"new", "masked: {masked}");
    }
}

/// A container has files mounted in `/etc`.
#[test]
fn a_move_refuses_a_source_with_something_mounted_inside_before_it_copies() {
    let etc = Location::local("/etc");
    let found = crate::vfs::refuse_mounted(Path::new("/etc"), &crate::CancelToken::default());
    if !matches!(found, Err(VfsError::Mounted(_))) {
        eprintln!("skipped: nothing is mounted in /etc");
        return;
    }
    for elevated in [false, true] {
        let Some((real, other)) = tree_and_elsewhere() else {
            return;
        };
        let session = if elevated {
            Session::elevated(real.path())
        } else {
            Session::native(real.path())
        };
        let outcome = session.run(Move::new(
            vec![etc.clone(), session.at("source/a.txt")],
            session.at("elsewhere"),
        ));
        let Outcome::Partial { errors, .. } = &outcome else {
            panic!("elevated: {elevated}: {outcome:?}");
        };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].location, etc);
        assert!(
            errors[0].message.contains("Something is mounted at “/etc/"),
            "{errors:?}"
        );
        // Nothing of it was copied, and the other source was moved.
        let there: Vec<_> = snapshot(other.path()).into_keys().collect();
        assert_eq!(there, [Path::new("a.txt")], "elevated: {elevated}");
        assert!(!real.path().join("source/a.txt").exists());
    }
}

#[test]
fn deleting_a_tree_removes_it_in_the_helper() {
    let (native, elevated, counts) = both(|session| {
        session.run(Delete::permanent(vec![
            session.at("source"),
            session.at("target"),
        ]))
    });
    assert_eq!(native, elevated);
    assert!(elevated.is_empty(), "{elevated:?}");
    assert_eq!(counts.get("remove_tree"), Some(&2), "{counts:?}");
}

#[test]
fn moving_to_the_trash_is_refused_with_a_reason() {
    let real = tempfile::tempdir().unwrap();
    build_tree(real.path());
    let session = Session::elevated(real.path());
    let outcome = session.run(Delete::trash(vec![session.at("source/a.txt")]));
    let Outcome::Failed(reason) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(reason.contains("permanently"), "{reason}");
    assert!(real.path().join("source/a.txt").exists());
}

#[test]
fn attributes_change_in_the_helper() {
    let (native, elevated, counts) = both(|session| {
        let change = PermissionChange {
            mode: BitChange::clear(0o004),
            ..PermissionChange::default()
        };
        session.run(
            ChangeAttributes::new(vec![session.at("source/nested")], change)
                .with_recursion(Recursion::FilesOnly),
        )
    });
    assert_eq!(native, elevated);
    assert!(elevated[Path::new("source/nested/b.bin")].starts_with("file 640"));
    assert_eq!(counts.get("count_attributes"), Some(&1), "{counts:?}");
    assert_eq!(counts.get("change_attributes"), Some(&1), "{counts:?}");
}

#[test]
fn links_are_created_by_the_helper() {
    let (native, elevated, counts) = both(|session| {
        let mut link = Link::new(
            vec![LinkItem {
                target: session.path("source/a.txt"),
                link: session.path("target/to-a"),
            }],
            LinkKind::Symbolic,
        );
        link.style = TargetStyle::Relative;
        session.run(link)
    });
    // Relative links through the helper do not resolve links in the folders,
    // which are real folders here: the same text.
    assert_eq!(native, elevated);
    assert_eq!(elevated[Path::new("target/to-a")], "link ../source/a.txt");
    assert_eq!(counts.get("create_symlink"), Some(&1), "{counts:?}");
}

#[test]
fn packing_and_unpacking_stage_through_the_helper() {
    let (native, elevated, counts) = both(|session| {
        let packed = session.run(Pack::new(
            vec![session.at("source")],
            session.path("target/source.zip"),
            PackOptions::for_format(PackFormat::Zip),
        ));
        if packed != Outcome::Ok {
            return packed;
        }
        let mut unpack = Unpack::new(
            session.path("target/source.zip"),
            session.path("target/unpacked"),
        );
        unpack.conflict_policy = ConflictPolicy::Overwrite;
        let unpacked = session.run(unpack);
        // The archive differs by its times of packing; compare the contents.
        std::fs::remove_file(session.real_path("target/source.zip")).unwrap();
        unpacked
    });
    assert_eq!(native, elevated);
    assert!(elevated.contains_key(Path::new("target/unpacked/source/nested/deeper/c.txt")));
    // The archive and the unpacked files were written by the helper.
    assert!(counts.contains_key("copy_file"), "{counts:?}");
    assert!(counts.contains_key("open_read"), "{counts:?}");
}

#[test]
fn links_of_a_7z_archive_are_unpacked_through_the_helper() {
    let real = tempfile::tempdir().unwrap();
    build_tree(real.path());
    std::os::unix::fs::symlink("../a.txt", real.path().join("source/nested/up")).unwrap();
    let packed = std::process::Command::new("7z")
        .args(["a", "-snl", "../links.7z", "."])
        .current_dir(real.path().join("source"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status();
    let Ok(status) = packed else {
        eprintln!("skipped: 7-Zip (7z) is not installed");
        return;
    };
    assert!(status.success());
    let session = Session::elevated(real.path());
    let outcome = session.run(Unpack::new(
        session.path("links.7z"),
        session.path("target"),
    ));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        snapshot(&real.path().join("source")),
        snapshot(&real.path().join("target"))
    );
    assert_eq!(session.counts().get("create_symlink"), Some(&2));
}

#[test]
fn search_walks_elevated_folders_through_the_helper() {
    let real = tempfile::tempdir().unwrap();
    build_tree(real.path());
    let session = Session::elevated(real.path());
    let query = crate::SearchQuery {
        roots: vec![session.at("source")],
        ..crate::SearchQuery::default()
    };
    let mut hits = Vec::new();
    crate::Searcher
        .search_with_registry(
            &query,
            &crate::CancelToken::default(),
            &session.registry,
            |event| {
                if let crate::SearchEvent::Hit(hit) = event {
                    hits.push(hit.location);
                }
            },
        )
        .unwrap();
    assert!(
        hits.contains(&session.at("source/nested/deeper/c.txt")),
        "{hits:?}"
    );
    assert!(session.counts().contains_key("read_dir"));
}

#[test]
fn a_slow_copy_in_the_helper_reports_progress() {
    let real = tempfile::tempdir().unwrap();
    std::fs::write(real.path().join("big"), pattern(1024 * 1024)).unwrap();
    std::fs::create_dir(real.path().join("target")).unwrap();
    // Without the kernel copy the helper copies 64 KiB every 50 ms: 16 chunks,
    // about 0.8 s, reported about every 100 ms.
    let session = Session::elevated_with(
        real.path(),
        Tuning {
            copy_delay: Some(Duration::from_millis(50)),
            copy_chunk: Some(64 * 1024),
            ..Tuning::default()
        },
    );
    session
        .elevated
        .as_ref()
        .unwrap()
        .helper
        .set_native_copy(false);
    let id = session
        .manager
        .submit(Copy::new(vec![session.at("big")], session.at("target")));
    let mut partial = Vec::new();
    let outcome = loop {
        match session
            .events
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
        {
            JobEvent::Progress {
                id: event,
                progress,
            } if event == id => {
                if progress.current_bytes_done > 0 && progress.current_bytes_done < 1024 * 1024 {
                    partial.push(progress.current_bytes_done);
                }
            }
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => break outcome,
            _ => {}
        }
    };
    assert_eq!(outcome, Outcome::Ok);
    assert!(partial.len() >= 2, "{partial:?}");
    assert!(
        partial.windows(2).all(|pair| pair[0] <= pair[1]),
        "{partial:?}"
    );
    assert_eq!(
        std::fs::read(real.path().join("target/big")).unwrap(),
        pattern(1024 * 1024)
    );
}

#[test]
fn a_helper_that_dies_mid_job_fails_the_job_and_the_session_falls_back() {
    let real = tempfile::tempdir().unwrap();
    std::fs::write(real.path().join("big"), pattern(1024 * 1024)).unwrap();
    std::fs::create_dir(real.path().join("target")).unwrap();
    let session = Session::elevated_with(
        real.path(),
        Tuning {
            copy_delay: Some(Duration::from_millis(50)),
            copy_chunk: Some(16 * 1024),
            ..Tuning::default()
        },
    );
    let elevated = session.elevated.as_ref().unwrap();
    elevated.helper.set_native_copy(false);
    let id = session
        .manager
        .submit(Copy::new(vec![session.at("big")], session.at("target")));
    let mut killed = false;
    let outcome = loop {
        match session
            .events
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
        {
            JobEvent::Progress {
                id: event,
                progress,
            } if event == id && progress.current_bytes_done > 0 && !killed => {
                killed = true;
                elevated.kill.store(true, Ordering::SeqCst);
            }
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => break outcome,
            _ => {}
        }
    };
    assert!(killed);
    let message = match &outcome {
        Outcome::Failed(message) => message.clone(),
        Outcome::Partial { errors, .. } => errors[0].message.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        message,
        VfsError::Helper(super::HelperError::Exited).to_string()
    );
    assert!(!elevated.helper.connection().is_alive());
    assert!(session.registry.is_elevated());
    assert!(session.registry.drop_dead_elevation());
    assert!(!session.registry.is_elevated());
    let local = Location::local(real.path());
    assert!(session.registry.native_path(&local).is_some());
    assert!(session.registry.resolve(&local).native_paths());
}

#[test]
fn an_elevated_session_refuses_what_runs_programs_as_the_user() {
    let real = tempfile::tempdir().unwrap();
    build_tree(real.path());
    let session = Session::elevated(real.path());
    let info = session.registry.info(&session.at("source"));
    assert!(info.allows(crate::VfsCaps::ELEVATED));
    assert!(!info.allows(crate::VfsCaps::TRASH));
    assert!(!info.allows(crate::VfsCaps::WATCH));
    for operation in [
        crate::FsOperation::Trash,
        crate::FsOperation::Edit,
        crate::FsOperation::TestArchive,
        crate::FsOperation::UpdateArchive,
    ] {
        let denial = session
            .registry
            .check(operation, &[session.at("source/a.txt")], None)
            .unwrap_err();
        assert_eq!(
            denial.code,
            crate::policy::DenialCode::Elevated,
            "{operation:?}"
        );
    }
    for operation in [
        crate::FsOperation::Open,
        crate::FsOperation::OpenTerminal,
        crate::FsOperation::Search,
        crate::FsOperation::Delete,
    ] {
        assert!(
            session
                .registry
                .check(operation, &[session.at("source/a.txt")], None)
                .is_ok(),
            "{operation:?}"
        );
    }
}

/// Unpacks `archive` in an elevated session, answering conflicts with `answer`.
fn unpack_elevated(
    session: &Session,
    policy: ConflictPolicy,
    answer: &crate::jobs::Answer,
) -> (Outcome, Vec<crate::jobs::JobQuestion>, Vec<Location>) {
    let mut unpack = Unpack::new(session.path("a.zip"), session.path("out"));
    unpack.conflict_policy = policy;
    run_answering(session, unpack, answer)
}

/// Runs `operation`, answering every question with `answer`.
pub(crate) fn run_answering(
    session: &Session,
    operation: impl Operation + 'static,
    answer: &crate::jobs::Answer,
) -> (Outcome, Vec<crate::jobs::JobQuestion>, Vec<Location>) {
    session.manager.submit(operation);
    let (mut asked, mut current) = (Vec::new(), Vec::new());
    loop {
        match session
            .events
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
        {
            JobEvent::Question {
                question, reply, ..
            } => {
                asked.push(question);
                reply.send(answer.clone()).unwrap();
            }
            JobEvent::Progress { progress, .. } => current.extend(progress.current),
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return (outcome, asked, current),
            JobEvent::State { .. } => {}
        }
    }
}

/// `a.zip` with members that have no time, and older files of the names.
fn undated_archive(real: &Path) {
    let names = ["file", "folder/in", "folder/new"];
    let bytes = crate::ops::archive::undated_zip(&names);
    std::fs::write(real.join("a.zip"), bytes).unwrap();
    std::fs::create_dir_all(real.join("out/folder")).unwrap();
    for name in &names[..2] {
        std::fs::write(real.join("out").join(name), "mine").unwrap();
    }
}

#[test]
fn an_elevated_unpack_asks_about_the_member_not_the_staged_file() {
    use crate::jobs::{Answer, JobQuestion};
    let real = tempfile::tempdir().unwrap();
    undated_archive(real.path());
    let session = Session::elevated(real.path());
    let (outcome, asked, _) = unpack_elevated(&session, ConflictPolicy::Ask, &Answer::Skip);
    let member = |inner: &str| Location::Archive {
        container: Box::new(session.at("a.zip")),
        inner: crate::location::ArchivePath(inner.into()),
    };
    let sources: Vec<_> = asked
        .iter()
        .map(|question| match question {
            JobQuestion::Conflict { src, src_meta, .. } => (src.clone(), src_meta.clone()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(sources[0].0, member("file"));
    assert_eq!(sources[0].1.as_deref(), Some("16 bytes · Modified unknown"));
    assert_eq!(sources[1].0, member("folder"));
    // Reported where they would be, as by an ordinary unpack.
    assert_eq!(
        outcome,
        Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![session.at("out/file"), session.at("out/folder")],
            links: crate::jobs::LeftOutLinks::default(),
        }
    );
}

/// As in a copy: one question for each entry at the top that is there, none for
/// the folders and files inside, and "for all" holds for the whole batch.
#[test]
fn an_elevated_unpack_asks_once_per_top_folder_and_once_per_batch() {
    use crate::jobs::Answer;
    let real = tempfile::tempdir().unwrap();
    let names = [
        "one/deep/deeper/file",
        "one/deep/file",
        "one/file",
        "two/deep/file",
    ];
    for archive in ["a.zip", "b.zip"] {
        let bytes = crate::ops::archive::undated_zip(&names);
        std::fs::write(real.path().join(archive), bytes).unwrap();
    }
    for target in ["out", "other"] {
        for name in names {
            let path = real.path().join(target).join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "mine").unwrap();
        }
    }
    let session = Session::elevated(real.path());
    let text = |path: &str| std::fs::read_to_string(session.real_path(path)).unwrap();
    let (outcome, asked, _) = unpack_elevated(&session, ConflictPolicy::Ask, &Answer::Overwrite);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 2, "{asked:?}");
    for name in names {
        assert_eq!(text(&format!("out/{name}")), "from the archive");
    }

    let batch = crate::JobBatch::of_archives();
    let mut asked = 0;
    for archive in ["a.zip", "b.zip"] {
        let unpack = Unpack::new(session.path(archive), session.path("other")).in_batch(&batch);
        let answer = Answer::ApplyToAll(Box::new(Answer::Skip));
        let (outcome, questions, _) = run_answering(&session, unpack, &answer);
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        asked += questions.len();
    }
    assert_eq!(asked, 1);
    assert_eq!(text("other/one/file"), "mine");
}

#[test]
fn an_elevated_unpack_replaces_nothing_by_a_member_without_a_time() {
    let real = tempfile::tempdir().unwrap();
    undated_archive(real.path());
    let session = Session::elevated(real.path());
    let answer = crate::jobs::Answer::Abort;
    let (outcome, asked, current) =
        unpack_elevated(&session, ConflictPolicy::OverwriteOlder, &answer);
    assert_eq!(asked, []);
    assert_eq!(
        outcome,
        Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![session.at("out/file"), session.at("out/folder/in")],
            links: crate::jobs::LeftOutLinks::default(),
        }
    );
    let text = |name: &str| std::fs::read_to_string(session.real_path(name)).unwrap();
    assert_eq!(text("out/file"), "mine");
    assert_eq!(text("out/folder/in"), "mine");
    assert_eq!(text("out/folder/new"), "from the archive");
    assert!(current.contains(&Location::Archive {
        container: Box::new(session.at("a.zip")),
        inner: crate::location::ArchivePath("folder/new".into()),
    }));
}
