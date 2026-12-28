//! Starts the program of a plugin and connects its standard streams.
//!
//! On Unix standard input and output are sockets and not pipes: a socket can be
//! shut down, which ends a read or write that waits, even when a program the
//! plugin left behind still holds the other end. On Windows the job object ends
//! every such program.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};

use lcmd_plugin_protocol::manifest::Interpreter;
use lcmd_plugin_protocol::{Manifest, Program};

use crate::error::Problem;

/// The programs a plugin started, together with it.
pub trait ProcessTree: Send {
    /// Ends all of them; also called when the plugin itself has ended already.
    fn kill(&self);
}

/// Takes charge of a plugin that was just started. On Unix it leads a process
/// group of its own. This crate has no safe way to end a whole tree, so whoever
/// makes the host gives one (`lcmd_core::plugins` does).
pub type AdoptTree = fn(&Child) -> Box<dyn ProcessTree>;

/// A started plugin.
pub(crate) struct Started {
    pub(crate) child: Child,
    pub(crate) input: Box<dyn Write + Send>,
    pub(crate) output: Box<dyn Read + Send>,
    pub(crate) errors: Option<ChildStderr>,
    pub(crate) hangup: Hangup,
}

/// Ends reads and writes that wait.
pub(crate) struct Hangup {
    #[cfg(unix)]
    streams: [std::os::unix::net::UnixStream; 2],
}

impl Hangup {
    #[cfg_attr(not(unix), allow(clippy::unused_self))]
    pub(crate) fn now(&self) {
        #[cfg(unix)]
        for stream in &self.streams {
            // Fails when the other end is gone: nothing waits then.
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Starts `program` of the plugin in `folder`.
pub(crate) fn start(folder: &Path, program: &Program) -> Result<Started, Problem> {
    let failed = |error: io::Error| Problem::Start(error.to_string());
    let folder = std::path::absolute(folder).map_err(failed)?;
    let file = program_file(&folder, &program.file)?;
    let mut command = match program.interpreter {
        None => Command::new(&file),
        Some(Interpreter::Python3) => {
            let (python, arguments) =
                find_python(std::env::var_os("PATH")).ok_or(Problem::NoInterpreter("python3"))?;
            let mut command = Command::new(python);
            command.args(arguments).arg(&file);
            command
        }
    };
    command.args(&program.args).current_dir(&folder);
    lcmd_vfs::host_env::restore_host_env(&mut command);
    spawn(command).map_err(failed)
}

/// Why the plugin in `folder` cannot be started on this system, as far as that
/// shows without starting it: no program for this system, a program that is
/// missing, outside the folder or not executable, or a missing interpreter.
pub fn program_problem(folder: &Path, manifest: &Manifest) -> Option<Problem> {
    let Some(program) = manifest.program() else {
        return Some(Problem::OtherSystem);
    };
    let file = match std::path::absolute(folder)
        .map_err(|error| Problem::Start(error.to_string()))
        .and_then(|folder| program_file(&folder, &program.file))
    {
        Ok(file) => file,
        Err(problem) => return Some(problem),
    };
    match program.interpreter {
        None => (!is_program(&file))
            .then(|| Problem::Manifest(format!("{}: not executable", program.file))),
        Some(Interpreter::Python3) => find_python(std::env::var_os("PATH"))
            .is_none()
            .then_some(Problem::NoInterpreter("python3")),
    }
}

/// The path of the program: an existing file that is inside the folder after
/// following links.
fn program_file(folder: &Path, file: &str) -> Result<PathBuf, Problem> {
    let path = file
        .split('/')
        .fold(folder.to_path_buf(), |path, part| path.join(part));
    let missing = |error: io::Error| Problem::Manifest(format!("{file}: {error}"));
    let real_folder = folder.canonicalize().map_err(missing)?;
    let real = path.canonicalize().map_err(missing)?;
    if !real.starts_with(&real_folder) {
        return Err(Problem::Manifest(format!(
            "{file}: leads out of the plugin's folder"
        )));
    }
    if !real.is_file() {
        return Err(Problem::Manifest(format!("{file}: not a file")));
    }
    // Not `real`: Windows gives it the \\?\ form, which programs stumble over.
    Ok(path)
}

/// The names of Python 3 with the arguments that go before the script.
/// `python.exe` is Python 3 in every installer of the last years; the launcher
/// `py` is in PATH when Python itself is not.
const PYTHON_NAMES: &[(&str, &[&str])] = if cfg!(windows) {
    &[
        ("python3.exe", &[]),
        ("python.exe", &[]),
        ("py.exe", &["-3"]),
    ]
} else {
    &[("python3", &[])]
};

/// Python 3 in the absolute folders of `search` (the value of `PATH`), with the
/// arguments that go before the script. A relative folder in `PATH` would mean
/// the current folder.
fn find_python(search: Option<OsString>) -> Option<(PathBuf, &'static [&'static str])> {
    let folders: Vec<PathBuf> = std::env::split_paths(&search?)
        .filter(|folder| folder.is_absolute() && !only_advertises_python(folder))
        .collect();
    PYTHON_NAMES.iter().find_map(|&(name, arguments)| {
        folders
            .iter()
            .map(|folder| folder.join(name))
            .find(|path| is_program(path))
            .map(|path| (path, arguments))
    })
}

/// Whether `folder` is the one of the Microsoft Store (`WindowsApps`, in the
/// `PATH` of every user) without a Python in it. Windows puts a `python.exe` and
/// a `python3.exe` there that only say where to get Python. A Python from the
/// Store also has a name with its version (`python3.13.exe`), and the install
/// manager has `py.exe`.
fn only_advertises_python(folder: &Path) -> bool {
    if !folder
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("WindowsApps"))
    {
        return false;
    }
    std::fs::read_dir(folder).map_or(true, |entries| {
        !holds_python(entries.flatten().map(|entry| entry.file_name()))
    })
}

fn holds_python(names: impl IntoIterator<Item = OsString>) -> bool {
    names.into_iter().any(|name| {
        let name = name.to_string_lossy().to_ascii_lowercase();
        name == "py.exe" || (name.starts_with("python3.") && name != "python3.exe")
    })
}

fn is_program(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            metadata.is_file()
        }
    })
}

#[cfg(unix)]
fn spawn(mut command: Command) -> io::Result<Started> {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt as _;

    // Two pairs, one per direction: closing a socket with unread data would
    // look like an error to the reader of the other direction.
    let (input, child_input) = UnixStream::pair()?;
    let (output, child_output) = UnixStream::pair()?;
    let hangup = Hangup {
        streams: [input.try_clone()?, output.try_clone()?],
    };
    command
        .stdin(OwnedFd::from(child_input))
        .stdout(OwnedFd::from(child_output))
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn()?;
    // `command` holds the plugin's ends of the sockets.
    drop(command);
    let errors = child.stderr.take();
    Ok(Started {
        child,
        input: Box::new(SocketInput(input)),
        output: Box::new(output),
        errors,
        hangup,
    })
}

/// The plugin sees the end of its input when this is dropped, although
/// [`Hangup`] holds the socket too.
#[cfg(unix)]
struct SocketInput(std::os::unix::net::UnixStream);

#[cfg(unix)]
impl Write for SocketInput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(unix)]
impl Drop for SocketInput {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Write);
    }
}

#[cfg(not(unix))]
fn spawn(mut command: Command) -> io::Result<Started> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // No console window: lcmd is a program without a console.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("no standard streams"));
    };
    let errors = child.stderr.take();
    Ok(Started {
        child,
        input: Box::new(input),
        output: Box::new(output),
        errors,
        hangup: Hangup {},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_is_not_taken_from_relative_folders() {
        assert_eq!(find_python(None), None);
        assert_eq!(find_python(Some(":.:bin".into())), None);
    }

    #[test]
    fn the_advertisement_of_the_microsoft_store_is_not_python() {
        let holds = |names: &[&str]| holds_python(names.iter().map(OsString::from));
        assert!(!holds(&["python.exe", "python3.exe", "winget.exe"]));
        assert!(holds(&["python.exe", "python3.exe", "Python3.13.exe"]));
        assert!(holds(&["python.exe", "py.exe"]));
        assert!(!only_advertises_python(Path::new("/opt/python/bin")));
        assert!(only_advertises_python(Path::new("/nowhere/windowsapps")));
    }
}
