//! The adapter with one of the test plugins (`test_wcx/`; `files` has those of `test_wfx/`),
//! installed by its own command
//! and run by the real host of lcmd.

pub mod files;

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::plugin::{PluginArchiveOptions, PluginArchives};
use lcmd_plugin_host::{HostOptions, Origin, PluginFolder, PluginHost};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, Location, Vfs as _, VfsError};
use serde_json::{Value, json};

/// The test plugins: with functions for wide characters, without, and with the oldest
/// functions only.
pub const KINDS: [&str; 3] = ["wide", "ansi", "old"];

pub struct World {
    pub root: PathBuf,
    pub archives: PluginArchives,
    pub vfs: ArchiveVfs,
    /// Removes `root`.
    _guard: Box<dyn Send + Sync>,
}

pub fn folder() -> (PathBuf, Box<dyn Send + Sync>) {
    let folder = lcmd_vfs::temp::dir("lcmd-tc").unwrap();
    (folder.path().to_path_buf(), Box::new(folder))
}

/// The folder of what was built for Windows, when the plugins run through Wine: set by
/// `tools/test-in-container.sh --totalcmd-wine`.
pub fn windows_build() -> Option<PathBuf> {
    std::env::var_os("LCMD_TOTALCMD_WINDOWS").map(PathBuf::from)
}

/// Whether the plugins are for Windows, on Windows or through Wine.
pub fn for_windows() -> bool {
    cfg!(windows) || windows_build().is_some()
}

/// A file Cargo has built for Windows with this many bits.
pub fn windows_file(bits: u32, name: &str) -> PathBuf {
    let target = if bits == 32 { "i686" } else { "x86_64" };
    let folder = windows_build().expect("only with Wine");
    let folder = folder.join(format!("{target}-pc-windows-gnu"));
    folder.join("debug").join(name)
}

/// The library Cargo has built from `test_wcx/<kind>.rs`.
pub fn library(kind: &str) -> PathBuf {
    example(&format!("testwcx_{kind}"))
}

/// A library Cargo has built.
pub fn example(name: &str) -> PathBuf {
    if windows_build().is_some() {
        return windows_file(64, &format!("examples/{name}.dll"));
    }
    let name = format!(
        "{}{name}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    // How far it is above the test program depends on Cargo's layout.
    std::env::current_exe()
        .unwrap()
        .ancestors()
        .map(|folder| folder.join("examples").join(&name))
        .find(|path| path.is_file())
        .expect("no test plugin; `cargo test` builds the examples")
}

/// Runs `lcmd-totalcmd` with these arguments. `data` is the user's folder for data, in
/// which Wine has its own.
pub fn adapter(args: &[&str], data: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lcmd-totalcmd"))
        .args(args)
        .env("XDG_DATA_HOME", data)
        .env("APPDATA", data)
        .output()
        .unwrap()
}

/// Installs `plugin` into the folder `plugins`.
#[track_caller]
pub fn install(plugin: &Path, plugins: &Path, more: &[&str]) {
    let mut args = Vec::new();
    for suffix in [".tcx", ".iso", ".7z", ".gz"] {
        args.extend(["--suffix", suffix]);
    }
    args.extend(more);
    install_with(plugin, plugins, &args);
}

/// The same with these arguments only.
#[track_caller]
pub fn install_with(plugin: &Path, plugins: &Path, more: &[&str]) {
    let (plugin, plugins) = (plugin.to_str().unwrap(), plugins.to_str().unwrap());
    let mut args = vec!["install", plugin, "--to", plugins];
    let programs: Vec<PathBuf> = windows_build().map_or(Vec::new(), |_| {
        [64, 32]
            .map(|bits| windows_file(bits, "lcmd-totalcmd.exe"))
            .into()
    });
    for program in &programs {
        args.extend(["--windows-program", program.to_str().unwrap()]);
    }
    args.extend(more);
    let output = adapter(&args, &data_folder());
    assert!(output.status.success(), "{output:?}");
}

/// The user's folder for data, as the plugins see it: one folder of Wine serves all tests
/// of a process.
pub fn data_folder() -> PathBuf {
    let folder = |name| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        return folder("APPDATA").unwrap();
    }
    folder("XDG_DATA_HOME").unwrap_or_else(|| folder("HOME").unwrap().join(".local/share"))
}

impl World {
    /// The plugin of this kind for `.tcx` files, and some lcmd opens itself.
    pub fn new(kind: &str) -> Self {
        Self::with(&[kind], |_| {})
    }

    /// The plugins of these kinds, and changes to the options of the host. The times
    /// are short, except those that only a broken plugin reaches.
    pub fn with(kinds: &[&str], change: impl FnOnce(&mut HostOptions)) -> Self {
        let (root, guard) = folder();
        let plugins = root.join("plugins");
        for kind in kinds {
            let plugin = root.join(format!("{kind}.wcx"));
            std::fs::copy(library(kind), &plugin).unwrap();
            install(&plugin, &plugins, &[]);
        }
        let ids: Vec<String> = kinds
            .iter()
            .map(|kind| format!("totalcmd.{kind}"))
            .collect();
        Self::installed(root, guard, &ids, change)
    }

    /// The plugins with these ids, installed in `plugins` in `root`.
    pub fn installed(
        root: PathBuf,
        guard: Box<dyn Send + Sync>,
        ids: &[String],
        change: impl FnOnce(&mut HostOptions),
    ) -> Self {
        let plugins = root.join("plugins");
        let folders = vec![PluginFolder {
            path: plugins,
            origin: Origin::User,
        }];
        let mut options = HostOptions::new(folders, "0.0.0");
        options.times.pause = Duration::from_millis(1);
        options.times.pause_limit = Duration::from_millis(1);
        options.failure_limit = 1000;
        change(&mut options);
        let host = PluginHost::new(options);
        for plugin in host.plugins() {
            assert!(plugin.manifest.is_ok(), "{plugin:?}");
        }
        let archives = PluginArchives::new(Arc::new(host), PluginArchiveOptions::default());
        archives.set_enabled(ids.iter().cloned());
        let vfs = ArchiveVfs::default().with_plugin_formats(archives.formats());
        Self {
            root,
            archives,
            vfs,
            _guard: guard,
        }
    }

    /// The folder of an installed plugin.
    pub fn plugin(&self, kind: &str) -> PathBuf {
        self.root.join("plugins").join(format!("totalcmd.{kind}"))
    }

    pub fn write(&self, name: &str, content: &Value) -> Location {
        let path = self.root.join(name);
        std::fs::write(&path, content.to_string()).unwrap();
        Location::local(path)
    }

    /// An archive with these members, whose calls are logged.
    pub fn archive(&self, name: &str, members: &[Value]) -> Location {
        self.write(name, &self.content(members))
    }

    pub fn content(&self, members: &[Value]) -> Value {
        json!({ "box": 1, "log": self.root.join("log"), "members": members })
    }

    /// The lines of the log, which starts anew.
    pub fn log(&self) -> Vec<String> {
        let path = self.root.join("log");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(path);
        text.lines().map(str::to_owned).collect()
    }

    /// Waits until the log has these lines: lcmd has what it needs a moment before the
    /// archive is closed.
    #[track_caller]
    pub fn expect_log(&self, expected: &[impl AsRef<str>]) {
        let expected: Vec<&str> = expected.iter().map(AsRef::as_ref).collect();
        let path = self.root.join("log");
        // Taken only when it is complete, or a line written meanwhile could get lost.
        wait_until(|| {
            std::fs::read_to_string(&path)
                .is_ok_and(|text| text.ends_with('\n') && text.lines().count() >= expected.len())
        });
        assert_eq!(self.log(), expected);
    }

    pub fn list(&self, location: &Location) -> Result<Vec<Entry>, VfsError> {
        let mut all = Vec::new();
        self.vfs
            .read_dir(location, &CancelToken::default(), &mut |chunk| {
                all.extend(chunk);
            })?;
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    pub fn names(&self, location: &Location) -> Vec<String> {
        let entries = self.list(location).unwrap();
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    /// Every file below `location`, with its path in the archive.
    pub fn files(&self, location: &Location) -> Vec<(PathBuf, Location)> {
        let mut files = Vec::new();
        let mut folders = vec![location.clone()];
        while let Some(folder) = folders.pop() {
            for entry in self.list(&folder).unwrap() {
                if entry.is_dir() {
                    folders.push(entry.location);
                } else if let Location::Archive { inner, .. } = &entry.location {
                    files.push((inner.0.clone(), entry.location.clone()));
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    }

    pub fn read(&self, location: &Location) -> Result<String, VfsError> {
        self.read_with(location, &CancelToken::default())
    }

    pub fn read_with(&self, location: &Location, cancel: &CancelToken) -> Result<String, VfsError> {
        let mut text = String::new();
        self.vfs
            .open_read_with_cancel(location, cancel)?
            .read_to_string(&mut text)
            .map_err(|error| VfsError::from_io(location, error))?;
        Ok(text)
    }

    /// The text of the error of reading a file.
    #[track_caller]
    pub fn error(&self, location: &Location) -> String {
        self.read(location).unwrap_err().to_string()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.archives.host().shutdown();
    }
}

/// Waits for something that happens soon.
#[track_caller]
pub fn wait_until(mut condition: impl FnMut() -> bool) {
    let begin = Instant::now();
    while !condition() {
        assert!(begin.elapsed() < Duration::from_secs(30), "nothing happens");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn at(archive: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(archive.clone()),
        inner: ArchivePath(inner.into()),
    }
}
