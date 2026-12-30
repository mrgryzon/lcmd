//! Plugins in temporary folders and hosts for them.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcmd_plugin_host::{HostOptions, Origin, PluginError, PluginFolder, PluginHost};
use lcmd_vfs::CancelToken;
use serde_json::{Value, json};

/// Long enough for anything that is expected to happen.
pub const PATIENCE: Duration = Duration::from_secs(30);

pub const RUST: &str = "test.rust";
pub const PYTHON: &str = "test.python";
// Only the tests of viewers use it.
#[allow(dead_code)]
pub const VIEWER: &str = "test.viewer";

/// A temporary folder, without naming the crate that makes it.
pub struct Folder {
    pub path: PathBuf,
    _guard: Box<dyn Send + Sync>,
}

/// Windows cannot remove a folder a program still runs in or a file that is open, and
/// the last holder of a host may be a thread that is just ending. So the removal is
/// tried again; what still stays fails the test.
impl Drop for Folder {
    fn drop(&mut self) {
        let begin = Instant::now();
        while let Err(error) = std::fs::remove_dir_all(&self.path) {
            if !self.path.exists() {
                return;
            }
            if begin.elapsed() >= PATIENCE {
                assert!(
                    std::thread::panicking(),
                    "{} cannot be removed: {error}",
                    self.path.display()
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

pub fn folder() -> Folder {
    let dir = lcmd_vfs::temp::dir("lcmd-plugin-test").unwrap();
    Folder {
        path: dir.path().to_path_buf(),
        _guard: Box::new(dir),
    }
}

/// One copy of the test plugin for all tests that run at the same time (the build
/// folder may be on another file system). It is written while no other test runs:
/// a program file that is open for writing, also in a process being started by
/// another thread, cannot be started.
static PROGRAM: Mutex<(usize, Option<Folder>)> = Mutex::new((0, None));

pub struct Fixture {
    folder: Folder,
}

impl Fixture {
    pub fn new() -> Self {
        let mut program = PROGRAM.lock().unwrap_or_else(PoisonError::into_inner);
        if program.1.is_none() {
            let shared = folder();
            std::fs::copy(
                env!("CARGO_BIN_EXE_lcmd-test-plugin"),
                shared.path.join("program.exe"),
            )
            .unwrap();
            program.1 = Some(shared);
        }
        program.0 += 1;
        drop(program);
        Self { folder: folder() }
    }

    /// The folder with the plugins.
    pub fn path(&self) -> &Path {
        &self.folder.path
    }

    /// Writes files of the plugin `id`; returns its folder.
    pub fn write(&self, id: &str, files: &[(&str, &str)]) -> PathBuf {
        let folder = self.path().join(id);
        std::fs::create_dir_all(&folder).unwrap();
        for (name, text) in files {
            std::fs::write(folder.join(name), text).unwrap();
        }
        folder
    }

    /// Installs the test plugin in Rust.
    pub fn rust(&self, args: &[&str]) -> PathBuf {
        let folder = self.write(
            RUST,
            &[(
                "plugin.toml",
                &manifest(RUST, "file = \"plugin.exe\"", args),
            )],
        );
        let program = PROGRAM.lock().unwrap_or_else(PoisonError::into_inner);
        let source = program.1.as_ref().unwrap().path.join("program.exe");
        let target = folder.join("plugin.exe");
        if !target.exists() {
            std::fs::hard_link(source, target).unwrap();
        }
        folder
    }

    /// Installs the test plugin in Python; `false` when there is no Python.
    pub fn python(&self) -> bool {
        if !has_python() {
            eprintln!("SKIPPED: python3 is not installed, the Python plugin was not tested");
            return false;
        }
        self.write(
            PYTHON,
            &[
                (
                    "plugin.toml",
                    &manifest(
                        PYTHON,
                        "interpreter = \"python3\"\nfile = \"test_plugin.py\"",
                        &[],
                    ),
                ),
                ("test_plugin.py", include_str!("../python/test_plugin.py")),
                (
                    "lcmd_plugin.py",
                    include_str!("../../../../plugins/python/lcmd_plugin.py"),
                ),
            ],
        );
        true
    }

    /// Installs the test viewer, in Rust or in Python; `false` when there is
    /// no Python for that one.
    #[allow(dead_code)]
    pub fn viewer(&self, python: bool) -> bool {
        let (program, args): (&str, &[&str]) = if python {
            if !has_python() {
                eprintln!("SKIPPED: python3 is not installed, the Python plugin was not tested");
                return false;
            }
            (
                "interpreter = \"python3\"\nfile = \"viewer_plugin.py\"",
                &[],
            )
        } else {
            ("file = \"plugin.exe\"", &["--viewer"])
        };
        let manifest = format!(
            "id = \"{VIEWER}\"\nname = \"Test\"\nversion = \"1.0\"\nprotocol = 1\n\
             [program]\n{program}\nargs = {args:?}\n{}",
            include_str!("viewers.toml")
        );
        let folder = self.write(VIEWER, &[("plugin.toml", &manifest)]);
        if python {
            self.write(
                VIEWER,
                &[
                    (
                        "viewer_plugin.py",
                        include_str!("../python/viewer_plugin.py"),
                    ),
                    (
                        "lcmd_plugin.py",
                        include_str!("../../../../plugins/python/lcmd_plugin.py"),
                    ),
                ],
            );
        } else {
            let program = PROGRAM.lock().unwrap_or_else(PoisonError::into_inner);
            let source = program.1.as_ref().unwrap().path.join("program.exe");
            std::fs::hard_link(source, folder.join("plugin.exe")).unwrap();
        }
        true
    }

    /// Installs both; the ids of those that can run.
    pub fn both(&self) -> Vec<&'static str> {
        self.rust(&[]);
        let mut ids = vec![RUST];
        if self.python() {
            ids.push(PYTHON);
        }
        ids
    }

    pub fn options(&self) -> HostOptions {
        HostOptions::new(
            vec![PluginFolder {
                path: self.path().to_path_buf(),
                origin: Origin::User,
            }],
            "0.0.0",
        )
    }

    pub fn host(&self) -> PluginHost {
        PluginHost::new(self.options())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The host has to be gone first, as it ends the plugins: a `Fixture` is
        // declared before the host, or stands behind it in a struct.
        if !std::thread::panicking() {
            eventually("the plugins end", || !runs_in(self.path()));
        }
        let mut program = PROGRAM.lock().unwrap_or_else(PoisonError::into_inner);
        program.0 -= 1;
        if program.0 == 0 {
            program.1 = None;
        }
    }
}

/// Whether a process has its working folder inside `folder`. Always `false` where
/// there is no `/proc`; there the removal of the folder tells.
fn runs_in(folder: &Path) -> bool {
    let Ok(folder) = folder.canonicalize() else {
        return false;
    };
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .any(|process| {
            std::fs::read_link(process.path().join("cwd")).is_ok_and(|cwd| cwd.starts_with(&folder))
        })
}

pub fn manifest(id: &str, program: &str, args: &[&str]) -> String {
    format!(
        "id = \"{id}\"\nname = \"Test\"\nversion = \"1.0\"\nprotocol = 1\n\
         [program]\n{program}\nargs = {args:?}\n{}{}",
        include_str!("provides.toml"),
        file_systems()
    )
}

/// What the file systems of the test plugins can do besides listing and reading.
const CHANGES: &str = "'write', 'create_folder', 'remove', 'rename', 'move', 'set_modified', \
    'set_mode', 'append', 'space'";

/// What "keeps" says of deleting; it deletes files only.
pub const REMOVE_NOTE: &str = "Files are only marked; the server removes them later.";

/// The file systems of the test plugins (`test_plugin/places.rs`): one for each way to
/// read and write files.
fn file_systems() -> String {
    let mut text = String::new();
    for (scheme, more) in [
        (
            "files",
            format!("can = [{CHANGES}, 'remove_folder', 'ranges', 'copy']\nrequests = 'many'"),
        ),
        (
            "stream",
            format!("can = [{CHANGES}, 'remove_folder', 'atomic_write']\nrequests = 'many'"),
        ),
        ("serial", format!("can = [{CHANGES}, 'remove_folder']")),
        (
            "path",
            format!("can = [{CHANGES}, 'remove_folder']\nlocal_path = true"),
        ),
        (
            "keeps",
            format!("can = [{CHANGES}]\nremove_note = '{REMOVE_NOTE}'"),
        ),
        (
            "parts",
            "can = ['ranges']\nrequests = 'one_per_connection'\nignores_case = true".into(),
        ),
    ] {
        let _ = write!(
            text,
            "[[provides]]\nkind = 'filesystem'\nscheme = '{scheme}'\nlabel = 'Test {scheme}'\n{more}\n"
        );
        for key in ["root", "log", "login", "logins", "certificate", "fault"] {
            let required = key == "root";
            let _ = write!(
                text,
                "[[provides.fields]]\nkey = '{key}'\ntype = 'text'\nlabel = 'The {key}'\n\
                 required = {required}\n"
            );
        }
        text += "[[provides.fields]]\nkey = 'password'\ntype = 'secret'\nlabel = 'Password'\n";
    }
    text + "[[provides]]\nkind = 'filesystem'\nscheme = 'own'\nlabel = 'Own list'\n"
}

fn has_python() -> bool {
    let names: &[&str] = if cfg!(windows) {
        &["python3.exe", "python.exe", "py.exe"]
    } else {
        &["python3"]
    };
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|folder| names.iter().any(|name| folder.join(name).is_file()))
    })
}

pub fn call(
    host: &PluginHost,
    id: &str,
    method: &str,
    params: Value,
) -> Result<Value, PluginError> {
    host.call(id, method, params, &CancelToken::default())
}

pub fn pid(host: &PluginHost, id: &str) -> u64 {
    call(host, id, "test.pid", json!({}))
        .unwrap()
        .as_u64()
        .unwrap()
}

/// Waits until `condition` holds.
#[track_caller]
pub fn eventually(what: &str, condition: impl Fn() -> bool) {
    let begin = Instant::now();
    while !condition() {
        assert!(begin.elapsed() < PATIENCE, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Whether a process runs (one that ended but that its parent has not looked at
/// does not). Always `false` where there is no `/proc`.
pub fn runs(pid: u64) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with(['Z', 'X']))
    })
}
