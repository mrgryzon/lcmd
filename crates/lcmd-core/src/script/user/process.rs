//! The programs a user command script starts.
//!
//! Always an argument list (a shell only when the script asked for `run_shell`,
//! which quotes every value), always with the user's rights: nothing here goes
//! through the administrator helper, whatever mode the window is in. A program
//! that is waited for runs in its own process group (Unix) or job object
//! (Windows), so a timeout, Cancel, or its own end stops it together with the
//! programs it started; its output is captured up to a limit, the rest is read
//! and dropped.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::CancelToken;
use crate::i18n::{Fill, gettext};

/// How long the output of a program that ended is still read when programs it
/// left behind keep the pipes open.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(10);

/// A program to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// See [`crate::shells::ShellCommand::raw_tail`] (Windows `cmd`).
    pub raw_tail: Option<OsString>,
    pub directory: PathBuf,
}

/// What a program that was waited for left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Captured {
    /// The exit code; `None` when a signal ended it or it was stopped.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Some output was dropped at the limit.
    pub truncated: bool,
    /// The timeout stopped it.
    pub timed_out: bool,
}

/// Why a program did not run to its end.
#[derive(Debug)]
pub enum ProgramError {
    /// It could not be started.
    Start(std::io::Error),
    /// The script was cancelled; the program was stopped.
    Cancelled,
}

impl ProgramError {
    /// The message for the user.
    #[must_use]
    pub fn message(&self, spec: &ProgramSpec) -> String {
        match self {
            Self::Start(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Translators: {program} is the name of a program that is not installed.
                gettext("{program} was not found")
                    .fill(&[("program", &spec.program.to_string_lossy())])
            }
            Self::Start(error) => {
                // Translators: {program} is a program, {error} the reason from the system.
                gettext("{program} could not be started: {error}").fill(&[
                    ("program", &spec.program.to_string_lossy()),
                    ("error", error),
                ])
            }
            Self::Cancelled => gettext("the script was cancelled"),
        }
    }
}

fn command(spec: &ProgramSpec) -> Command {
    let mut command = Command::new(&spec.program);
    command.args(&spec.args);
    #[cfg(windows)]
    if let Some(tail) = &spec.raw_tail {
        use std::os::windows::process::CommandExt as _;
        command.raw_arg(tail);
    }
    command.current_dir(&spec.directory);
    crate::platform::host_env::restore_host_env(&mut command);
    command
}

/// Starts a program that runs on its own (a GUI program or a background task)
/// and returns at once. It is not stopped with the script.
///
/// # Errors
/// [`ProgramError::Start`].
pub fn start(spec: &ProgramSpec) -> Result<(), ProgramError> {
    let mut process = command(spec);
    process
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        process.process_group(0);
    }
    let mut child = process.spawn().map_err(ProgramError::Start)?;
    // Reaped when it ends; nothing waits for it.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Reads `reader` to its end, keeping at most `limit` bytes.
fn read_bounded(mut reader: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                let room = limit.saturating_sub(kept.len());
                if count > room {
                    truncated = true;
                }
                kept.extend_from_slice(&chunk[..count.min(room)]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    (kept, truncated)
}

/// The process group or job object of a waited-for program, or of a plugin
/// ([`crate::plugins`]).
pub(crate) struct Tree {
    #[cfg(unix)]
    group: i32,
    #[cfg(windows)]
    job: Option<windows_job::Job>,
}

impl Tree {
    pub(crate) fn new(child: &Child) -> Self {
        #[cfg(unix)]
        {
            Self {
                group: i32::try_from(child.id()).unwrap_or(0),
            }
        }
        #[cfg(windows)]
        {
            Self {
                job: windows_job::Job::for_child(child),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = child;
            Self {}
        }
    }

    /// Stops the program and everything it started (as far as they stayed in its
    /// group or job).
    fn kill(&self, child: &mut Child) {
        self.kill_group();
        let _ = child.kill();
    }

    /// [`Tree::kill`] without the program itself where it left its group or job.
    pub(crate) fn kill_group(&self) {
        #[cfg(unix)]
        if self.group > 0 {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(self.group),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
    }
}

/// Runs a program to its end (or until `timeout` or `cancel`), feeding it `input`
/// and keeping up to `limit` bytes of each output stream. Blocks.
///
/// # Errors
/// [`ProgramError::Start`] when it cannot be started, [`ProgramError::Cancelled`]
/// when `cancel` was set (the program was stopped).
pub fn run(
    spec: &ProgramSpec,
    input: Option<Vec<u8>>,
    timeout: Duration,
    limit: usize,
    cancel: &CancelToken,
) -> Result<Captured, ProgramError> {
    let mut process = command(spec);
    process
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        process.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // No console window for a captured console program.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        process.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = process.spawn().map_err(ProgramError::Start)?;
    let tree = Tree::new(&child);

    let (sender, outputs) = mpsc::channel::<(bool, (Vec<u8>, bool))>();
    for (is_err, stream) in [
        (
            false,
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ),
        (
            true,
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ),
    ] {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let result = stream.map_or((Vec::new(), false), |stream| read_bounded(stream, limit));
            let _ = sender.send((is_err, result));
        });
    }
    drop(sender);
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        // A program that does not read its input ends the pipe: not an error.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if cancel.is_cancelled() {
            tree.kill(&mut child);
            let _ = child.wait();
            return Err(ProgramError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if Instant::now() >= deadline {
            timed_out = true;
            tree.kill(&mut child);
            break child.wait().ok();
        }
        std::thread::sleep(POLL);
    };
    // What the program left running in its group ends with it, so that the pipes
    // close.
    tree.kill(&mut child);

    let mut captured = Captured {
        code: if timed_out {
            None
        } else {
            status.and_then(|status| status.code())
        },
        timed_out,
        ..Captured::default()
    };
    let drain_until = Instant::now() + DRAIN_GRACE;
    let mut pending = 2;
    while pending > 0 {
        let wait = drain_until.saturating_duration_since(Instant::now());
        match outputs.recv_timeout(wait) {
            Ok((is_err, (bytes, truncated))) => {
                pending -= 1;
                captured.truncated |= truncated;
                if is_err {
                    captured.stderr = bytes;
                } else {
                    captured.stdout = bytes;
                }
            }
            // A program outside the group keeps a pipe open: give up on it.
            Err(_) => break,
        }
    }
    Ok(captured)
}

/// A job object that ends every process in it when it is terminated or closed.
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_job {
    use std::os::windows::io::AsRawHandle as _;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    pub(super) struct Job(HANDLE);

    // SAFETY: a job handle may be used and closed from any thread.
    unsafe impl Send for Job {}
    // SAFETY: as above; the calls used are thread-safe.
    unsafe impl Sync for Job {}

    impl Job {
        /// A new job holding `child` (and what it starts from now on); `None`
        /// when the system refuses (the program then runs without one).
        pub(super) fn for_child(child: &Child) -> Option<Self> {
            // SAFETY: no security attributes and no name are valid arguments.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let job = Self(handle);
            // SAFETY: an all-zero structure is a valid "no limits" value.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .unwrap_or(0);
            // SAFETY: `info` lives for the call and `size` is its size.
            let set = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast(),
                    size,
                )
            };
            if set == 0 {
                return None;
            }
            // SAFETY: the child's process handle is valid while `child` lives.
            let assigned =
                unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
            (assigned != 0).then_some(job)
        }

        pub(super) fn terminate(&self) {
            // SAFETY: the handle is valid until `drop`.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle was created by `for_child` and is closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
