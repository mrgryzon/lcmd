//! Wine and the folder it keeps its "Windows" in, the prefix. lcmd has one of its own
//! for all plugins, so that nothing here touches the Wine programs of the user.
//!
//! Every process that uses the prefix holds a shared lock on [`LOCK`]. A second process,
//! the [`Keeper`], outlives the one it was started by, however that ends, and stops Wine
//! when nobody else has the lock.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, Read as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::process::{POLL, end, wait};

const LOCK: &str = "lcmd.lock";
/// There while the prefix is being made.
const UNFINISHED: &str = "lcmd-unfinished";
/// What Wine programs take for the home folder of the user.
const HOME: &str = "home";
/// How long making the prefix may take. Seconds are normal.
pub const MAKING: Duration = Duration::from_mins(5);
/// How long a small program may take.
const SHORT: Duration = Duration::from_mins(1);
/// How long the keeper waits for the lock of the process that has just ended.
const RELEASE: Duration = Duration::from_secs(1);

/// Not started: what adds plugins to the menus of the desktop, asks to install .NET and a
/// browser, or shows a dialog about a crash.
const OVERRIDES: &str = "winemenubuilder.exe,winedbg.exe,mscoree,mshtml=";

/// Left out of the environment. Without a display and the folder of the session's
/// sockets (Wayland and sound have usual names there) nothing can appear on the desktop:
/// a plugin that wants to show a window gets an error at once. The folders would lead to
/// files of the user.
const REMOVED: &[&str] = &[
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "WINEARCH",
];

pub struct Wine {
    program: PathBuf,
    /// Its server, which can end all programs in a prefix. Without it they end by
    /// themselves a few seconds after the last plugin.
    server: Option<PathBuf>,
    prefix: PathBuf,
}

/// Held while Wine is used.
pub struct Lock {
    _file: File,
}

impl Wine {
    /// Wine in `PATH`, or the program `given`.
    pub fn find(given: Option<&Path>) -> Result<Self, String> {
        let search = std::env::var_os("PATH").unwrap_or_default();
        let program = if let Some(given) = given {
            if !is_program(given) {
                return Err(format!("{} is not a program.", given.display()));
            }
            given.to_owned()
        } else {
            in_path(&search, "wine").ok_or(
                "This plugin is for Windows and needs Wine, which is not installed. Install \
                 the package \"wine\" of your distribution.",
            )?
        };
        let data = crate::install::data_folder().ok_or("There is no home folder.")?;
        Ok(Self {
            server: find_server(&program, &search),
            program,
            prefix: data.join("lcmd").join("wine"),
        })
    }

    /// Wine with the arguments still to come, for lcmd's prefix.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        set_environment(&mut command, &self.prefix);
        command
    }

    /// Waits until Wine can be used, and makes the prefix when there is none.
    pub fn enter(&self) -> Result<Lock, String> {
        let failed = |error: io::Error| format!("{}: {error}", self.prefix.display());
        self.make_folder().map_err(failed)?;
        let file = File::options()
            .create(true)
            .append(true)
            .open(self.prefix.join(LOCK))
            .map_err(failed)?;
        loop {
            file.lock_shared().map_err(failed)?;
            if self.is_ready() {
                return Ok(Lock { _file: file });
            }
            file.unlock().map_err(failed)?;
            file.lock().map_err(failed)?;
            // Another process may have been faster.
            if !self.is_ready() {
                self.make()?;
            }
            file.unlock().map_err(failed)?;
        }
    }

    /// Only for the user, as Wine wants it.
    fn make_folder(&self) -> io::Result<()> {
        if let Some(parent) = self.prefix.parent() {
            fs::create_dir_all(parent)?;
        }
        match DirBuilder::new().mode(0o700).create(&self.prefix) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
            _ => Ok(()),
        }
    }

    fn is_ready(&self) -> bool {
        self.prefix.join("drive_c").is_dir() && !self.prefix.join(UNFINISHED).exists()
    }

    fn make(&self) -> Result<(), String> {
        let failed = |error: io::Error| format!("{}: {error}", self.prefix.display());
        let unfinished = self.prefix.join(UNFINISHED);
        if unfinished.exists() {
            // Interrupted the last time.
            self.clear().map_err(failed)?;
        }
        File::create(&unfinished).map_err(failed)?;
        fs::create_dir_all(self.prefix.join(HOME)).map_err(failed)?;
        let mut command = self.command();
        command.args(["wineboot", "--init"]);
        let status = run(command, Stdio::null(), MAKING)?;
        if !self.prefix.join("drive_c").join("windows").is_dir() {
            let reason = status.map_or("it takes too long".into(), |status| status.to_string());
            return Err(format!(
                "Wine cannot prepare its folder {}: {reason}",
                self.prefix.display()
            ));
        }
        unlink_folders(&self.prefix.join("drive_c").join("users")).map_err(failed)?;
        fs::remove_file(&unfinished).map_err(failed)
    }

    /// Removes everything but the lock and the mark that this is not finished.
    fn clear(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.prefix)? {
            let entry = entry?;
            if entry.file_name() == LOCK || entry.file_name() == UNFINISHED {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// The letter of the drive that shows `/`. Wine makes Z: for that.
    pub fn drive(&self) -> Result<char, String> {
        let devices = self.prefix.join("dosdevices");
        let shows_root = |letter: char| {
            fs::read_link(devices.join(format!("{letter}:")))
                .is_ok_and(|target| target == Path::new("/"))
        };
        let letters = || ('d'..='z').rev();
        if let Some(letter) = letters().find(|letter| shows_root(*letter)) {
            return Ok(letter.to_ascii_uppercase());
        }
        let made = letters().find(|letter| {
            // Another process may make it at the same time.
            symlink("/", devices.join(format!("{letter}:"))).is_ok() || shows_root(*letter)
        });
        made.map(|letter| letter.to_ascii_uppercase())
            .ok_or_else(|| format!("{}: no drive is free.", devices.display()))
    }

    /// Checks that Wine runs the Windows program at `program`, and that it is this
    /// version. `bits`: 64 or 32.
    pub fn check(&self, program: &Path, bits: u32) -> Result<(), String> {
        let _keeper = Keeper::start(self)?;
        let _lock = self.enter()?;
        // A file and no pipe: Wine's services, which start with the first program, may
        // keep it open. Another process may do the same now.
        let name = format!("version-{}", std::process::id());
        let answer = self.prefix.join(HOME).join(name);
        let failed = |error: io::Error| format!("{}: {error}", answer.display());
        let mut command = self.command();
        command.arg(program).arg("--version");
        let output = File::create(&answer).map_err(failed)?;
        let status = run(command, output.into(), SHORT)?;
        let version = fs::read(&answer).map_err(failed)?;
        let _ = fs::remove_file(&answer);
        let version = String::from_utf8_lossy(&version);
        if version.trim() == crate::VERSION {
            return Ok(());
        }
        if status.is_some_and(|status| status.success()) {
            return Err(format!(
                "{} is not the Windows build of {}, but \"{}\".",
                program.display(),
                crate::VERSION,
                version.trim().chars().take(100).collect::<String>()
            ));
        }
        let hint = if bits == 32 {
            " This Wine may run only 64-bit programs: Debian and Ubuntu, for example, have a \
             package wine32:i386 for the others."
        } else {
            ""
        };
        Err(format!("Wine cannot start {}.{hint}", program.display()))
    }
}

/// Runs `command` without input and to its end; `None` when it was stopped because it
/// takes too long.
fn run(mut command: Command, output: Stdio, limit: Duration) -> Result<Option<ExitStatus>, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Wine cannot be started: {error}"))?;
    let status = wait(&mut child, limit);
    if status.is_none() {
        end(&mut child);
    }
    Ok(status)
}

fn set_environment(command: &mut Command, prefix: &Path) {
    for name in REMOVED {
        command.env_remove(name);
    }
    command
        .env("WINEPREFIX", prefix)
        .env("HOME", prefix.join(HOME))
        .env("WINEDEBUG", "-all")
        .env("WINEDLLOVERRIDES", OVERRIDES);
    // Wine reads file names in the character set of the locale.
    if !is_utf8_locale(|name| std::env::var_os(name)) {
        command.env("LC_ALL", "C.UTF-8");
    }
}

fn is_utf8_locale<V: AsRef<OsStr>>(get: impl Fn(&str) -> Option<V>) -> bool {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(get)
        .find(|value| !value.as_ref().is_empty())
        .is_some_and(|value| {
            let value = value.as_ref().to_string_lossy().to_ascii_lowercase();
            value.contains("utf-8") || value.contains("utf8")
        })
}

/// Makes folders of the links to the user's own (Documents and others) that Wine puts
/// into its folders of the user.
fn unlink_folders(users: &Path) -> io::Result<()> {
    let mut left = vec![users.to_owned()];
    while let Some(folder) = left.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                fs::remove_file(entry.path())?;
                fs::create_dir(entry.path())?;
            } else if kind.is_dir() {
                left.push(entry.path());
            }
        }
    }
    Ok(())
}

fn is_program(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o111 != 0)
}

/// The program `name` in the absolute folders of `search`, the value of `PATH`.
fn in_path(search: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(search)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|path| is_program(path))
}

/// The server that belongs to the Wine at `program`: next to it, also when it is a link,
/// or where Debian has it.
fn find_server(program: &Path, search: &OsStr) -> Option<PathBuf> {
    let beside = |program: &Path| Some(program.parent()?.join("wineserver"));
    let real = program.canonicalize().ok();
    [
        beside(program),
        real.as_deref().and_then(beside),
        in_path(search, "wineserver"),
        Some("/usr/lib/wine/wineserver".into()),
    ]
    .into_iter()
    .flatten()
    .find(|path| is_program(path))
}

/// Stops Wine after this process, also when that is killed: lcmd ends the process group
/// of a plugin, but the server and the services of Wine leave it.
///
/// It is this program again, in a group of its own, waiting for the end of its input.
pub struct Keeper {
    _input: Option<ChildStdin>,
}

impl Keeper {
    pub fn start(wine: &Wine) -> Result<Self, String> {
        let Some(server) = &wine.server else {
            return Ok(Self { _input: None });
        };
        let failed = |error: io::Error| format!("The keeper of Wine cannot be started: {error}");
        let mut child = Command::new(std::env::current_exe().map_err(failed)?)
            .arg("keep-wine")
            .arg(server)
            .arg(&wine.prefix)
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(failed)?;
        Ok(Self {
            _input: child.stdin.take(),
        })
    }
}

/// The work of the [`Keeper`].
pub fn keep(server: &Path, prefix: &Path) {
    let mut rest = Vec::new();
    // An error is an end as well.
    let _ = io::stdin().read_to_end(&mut rest);
    let Ok(lock) = File::open(prefix.join(LOCK)) else {
        return;
    };
    let begin = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if begin.elapsed() < RELEASE => thread::sleep(POLL),
            // Others use Wine; the last of them has a keeper too.
            Err(_) => return,
        }
    }
    let mut command = Command::new(server);
    set_environment(&mut command, prefix);
    command.arg("-k").stdin(Stdio::null());
    if let Ok(mut child) = command.spawn() {
        let _ = child.wait();
    }
}
