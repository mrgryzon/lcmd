//! Portable mode: temporary files go into `lcmd-data`, not onto the host.
//!
//! A test binary of its own: the portable state belongs to the process, so no
//! other test sees it. The tests here take [`LOCK`] to change it in turn.

#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use lcmd_core::portable::{self, Probe};
use lcmd_core::viewer::{SpooledFile, ViewerFile, format::FormatKind};
use lcmd_core::{CancelToken, open_temp};
use lcmd_vfs::temp;

static LOCK: Mutex<()> = Mutex::new(());

struct Stick {
    program: tempfile::TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl Stick {
    /// A program folder with an `lcmd-data` folder, portable mode switched on.
    fn new() -> Self {
        let lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let program = tempfile::tempdir().unwrap();
        std::fs::write(program.path().join("lcmd"), "").unwrap();
        std::fs::create_dir(program.path().join("lcmd-data")).unwrap();
        portable::init(
            &Probe {
                exe: Some(program.path().join("lcmd")),
                ..Probe::default()
            },
            None,
        );
        Self {
            program,
            _lock: lock,
        }
    }

    fn temp(&self) -> PathBuf {
        // The app resolves links, and on Windows short names (`RUNNER~1`), but
        // has no `\\?\` prefix.
        let program = self.program.path().canonicalize().unwrap();
        #[cfg(windows)]
        let program = PathBuf::from(
            lcmd_core::platform::winpath::normalize(&program.to_string_lossy()).into_owned(),
        );
        program.join("lcmd-data").join("temp")
    }

    fn root(&self) -> PathBuf {
        self.temp()
            .join("open")
            .join(open_temp::root_name(std::process::id()))
    }
}

fn member_copy() -> SpooledFile {
    SpooledFile::copy_from(&mut &b"abc"[..], &CancelToken::default(), 10, false).unwrap()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn viewer_copies_go_into_the_data_folder_and_are_removed_on_close() {
    let stick = Stick::new();
    let copy = member_copy();
    let path = copy.path().to_owned();
    assert_eq!(path.parent(), Some(stick.root().as_path()), "{path:?}");
    #[cfg(unix)]
    {
        assert_eq!(mode(&path), 0o600);
        for dir in [&stick.root(), &stick.temp().join("open")] {
            assert_eq!(mode(dir), 0o700, "{dir:?}");
        }
    }
    drop(copy);
    assert!(!path.exists());

    let source = stick.program.path().join("a.json");
    std::fs::write(&source, r#"{"a":1}"#).unwrap();
    let (viewer, _) = ViewerFile::open_formatted(
        &source,
        encoding_rs::UTF_8,
        FormatKind::Json,
        1 << 20,
        &CancelToken::default(),
    )
    .unwrap();
    let formatted = || {
        std::fs::read_dir(stick.root())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("lcmd-formatted-")
            })
            .count()
    };
    assert_eq!(formatted(), 1);
    drop(viewer);
    assert_eq!(formatted(), 0);
}

#[test]
fn staging_folders_and_unnamed_files_go_into_the_data_folder() {
    let stick = Stick::new();
    let dir = temp::dir("lcmd-test-").unwrap();
    assert_eq!(dir.path().parent(), Some(stick.root().as_path()));
    #[cfg(unix)]
    assert_eq!(mode(dir.path()), 0o700);
    // This file system keeps modes, links and names: unpacking stays here too.
    let staging = temp::staging("lcmd-unpack-").unwrap();
    assert_eq!(staging.path().parent(), Some(stick.root().as_path()));
    #[cfg(unix)]
    {
        assert_eq!(mode(staging.path()), 0o700);
        assert_eq!(std::fs::read_dir(staging.path()).unwrap().count(), 0);
    }
    let list = temp::file("lcmd-list-", ".txt").unwrap();
    assert!(list.path().starts_with(stick.root()));
    // A file without a name: the system says where it is (Linux).
    #[cfg(target_os = "linux")]
    {
        use std::io::Write as _;
        use std::os::fd::AsRawFd as _;
        let place = |file: &std::fs::File| {
            std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap()
        };
        let unnamed = temp::unnamed().unwrap();
        assert!(place(&unnamed).starts_with(stick.root()));
        let mut spool = temp::spooled(4);
        spool.write_all(b"more than four bytes").unwrap();
        match spool.into_inner() {
            tempfile::SpooledData::OnDisk(file) => {
                assert!(place(&file).starts_with(stick.root()));
            }
            tempfile::SpooledData::InMemory(_) => panic!("the spool stayed in memory"),
        }
    }
}

/// The system's folder, as without portable mode.
fn assert_fallback(stick: &Stick) {
    let copy = member_copy();
    let system = std::env::temp_dir();
    assert_eq!(copy.path().parent(), Some(system.as_path()));
    assert!(!copy.path().starts_with(stick.temp()));
}

#[test]
fn a_missing_temp_folder_is_made_and_an_unusable_one_is_not_used() {
    let stick = Stick::new();
    assert!(!stick.temp().exists());
    assert!(member_copy().path().starts_with(stick.temp()));

    // Not a folder.
    std::fs::remove_dir_all(stick.temp()).unwrap();
    std::fs::write(stick.temp(), "").unwrap();
    assert_fallback(&stick);
    std::fs::remove_file(stick.temp()).unwrap();

    #[cfg(unix)]
    {
        // Others can enter it, and this file system keeps modes.
        std::fs::create_dir_all(stick.temp().join("open")).unwrap();
        set_mode(&stick.temp().join("open"), 0o755);
        assert_fallback(&stick);
        set_mode(&stick.temp().join("open"), 0o700);

        // Private but not writable.
        std::fs::create_dir(stick.root()).unwrap();
        set_mode(&stick.root(), 0o500);
        assert_fallback(&stick);
        set_mode(&stick.root(), 0o700);
    }
}
