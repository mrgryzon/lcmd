//! The `alacritty_terminal` emulator on a pty (`ConPTY` on Windows), with its
//! I/O thread.
//!
//! The thread parses the shell's output into the shared [`Term`]; everything it
//! has to tell the main loop travels as an [`Event`] through a channel (the
//! [`Listener`]), and the widget reads the screen under the term's lock.

use std::borrow::Cow;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, Term};
use alacritty_terminal::tty;

use crate::term::SpawnRequest;

/// The size of the screen in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub columns: usize,
    pub lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Sends the emulator's events to the main loop. Redraw requests are
/// coalesced: one is queued until the main loop has taken it.
#[derive(Clone)]
pub struct Listener {
    events: async_channel::Sender<Event>,
    wakeup_queued: Arc<AtomicBool>,
}

impl Listener {
    /// A listener and the receiver for the main loop.
    #[must_use]
    pub fn channel() -> (Self, async_channel::Receiver<Event>, Arc<AtomicBool>) {
        let (events, receiver) = async_channel::unbounded();
        let wakeup_queued = Arc::new(AtomicBool::new(false));
        (
            Self {
                events,
                wakeup_queued: Arc::clone(&wakeup_queued),
            },
            receiver,
            wakeup_queued,
        )
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(event, Event::Wakeup) && self.wakeup_queued.swap(true, Ordering::AcqRel) {
            return;
        }
        // The receiver is gone when the terminal was closed.
        let _ = self.events.try_send(event);
    }
}

/// The shared emulator state.
pub type SharedTerm = Arc<FairMutex<Term<Listener>>>;

/// A running emulator: the term, the I/O thread's channel and the child.
pub struct Emulator {
    term: SharedTerm,
    sender: EventLoopSender,
    pid: i32,
    #[cfg(unix)]
    tty: std::fs::File,
}

impl Emulator {
    /// Start the shell of `request` on a new pty of `size` cells.
    ///
    /// # Errors
    /// The pty cannot be created or the program cannot be started.
    pub fn spawn(
        request: &SpawnRequest,
        scrollback: u32,
        size: WindowSize,
        listener: Listener,
    ) -> io::Result<Self> {
        let (program, arguments) = request
            .argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no shell command"))?;
        let mut env = std::collections::HashMap::new();
        #[cfg(unix)]
        {
            env.insert("TERM".to_owned(), "xterm-256color".to_owned());
            env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
            // The pty module would take HOME from the passwd database.
            if let Ok(home) = std::env::var("HOME") {
                env.insert("HOME".to_owned(), home);
            }
        }
        for assignment in &request.env {
            if let Some((name, value)) = assignment.split_once('=') {
                env.insert(name.to_owned(), value.to_owned());
            }
        }
        let options = tty::Options {
            shell: Some(tty::Shell::new(program_text(program), arguments.to_vec())),
            working_directory: Some(PathBuf::from(&request.directory)),
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        // The ConPTY backend asserts on failures to create the console.
        let pty =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tty::new(&options, size, 0)))
                .map_err(|_| io::Error::other("the pseudo console could not be created"))??;
        #[cfg(unix)]
        let (pid, tty) = (
            i32::try_from(pty.child().id()).unwrap_or(0),
            pty.file().try_clone()?,
        );
        #[cfg(windows)]
        let pid = pty
            .child_watcher()
            .pid()
            .map_or(0, |pid| i32::try_from(pid.get()).unwrap_or(0));

        let config = Config {
            scrolling_history: scrollback as usize,
            osc52: Osc52::OnlyCopy,
            ..Config::default()
        };
        let dimensions = Size {
            columns: usize::from(size.num_cols),
            lines: usize::from(size.num_lines),
        };
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &dimensions,
            listener.clone(),
        )));
        let event_loop = EventLoop::new(Arc::clone(&term), listener, pty, true, false)?;
        let sender = event_loop.channel();
        // The thread ends with the shell, or on `Msg::Shutdown`.
        drop(event_loop.spawn());
        Ok(Self {
            term,
            sender,
            pid,
            #[cfg(unix)]
            tty,
        })
    }

    /// The shared term, for drawing.
    #[must_use]
    pub fn term(&self) -> &SharedTerm {
        &self.term
    }

    /// The shell's process id.
    #[must_use]
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Write `bytes` to the shell.
    pub fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.sender.send(Msg::Input(Cow::Owned(bytes)));
        }
    }

    /// Resize the screen and the pty.
    pub fn resize(&self, size: WindowSize) {
        self.term.lock().resize(Size {
            columns: usize::from(size.num_cols),
            lines: usize::from(size.num_lines),
        });
        let _ = self.sender.send(Msg::Resize(size));
    }

    /// Whether the shell is the foreground process group of the pty.
    #[must_use]
    pub fn foreground_idle(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            rustix::termios::tcgetpgrp(&self.tty)
                .map_or(true, |group| group.as_raw_nonzero().get() == self.pid)
        }
        // No process groups elsewhere: busy shells are told by the integration.
        #[cfg(not(target_os = "linux"))]
        true
    }
}

impl Emulator {
    /// The process group in the foreground of the pty when it is not the
    /// shell's.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn foreground_group(&self) -> Option<i32> {
        let group = rustix::termios::tcgetpgrp(&self.tty).ok()?;
        Some(group.as_raw_nonzero().get()).filter(|group| *group != self.pid)
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
    }
}

/// The program as the pty module wants it: on Windows it is pasted into the
/// command line unquoted, so a path with spaces needs its own quotes.
fn program_text(program: &str) -> String {
    if cfg!(windows) && program.contains(' ') && !program.starts_with('"') {
        format!("\"{program}\"")
    } else {
        program.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::patience::PATIENCE;

    #[test]
    fn programs_with_spaces_are_quoted_for_windows_only() {
        assert_eq!(program_text("/bin/sh"), "/bin/sh");
        if cfg!(windows) {
            assert_eq!(
                program_text(r"C:\Program Files\PowerShell\7\pwsh.exe"),
                r#""C:\Program Files\PowerShell\7\pwsh.exe""#
            );
        }
    }

    #[cfg(unix)]
    fn size() -> WindowSize {
        WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 16,
        }
    }

    /// Everything the shell sends until it exits.
    #[cfg(unix)]
    fn run(script: &str) -> (Vec<Event>, String) {
        let (listener, receiver, _) = Listener::channel();
        let request = SpawnRequest {
            directory: "/tmp".to_owned(),
            argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()],
            env: Vec::new(),
        };
        let emulator = Emulator::spawn(&request, 100, size(), listener).unwrap();
        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + PATIENCE;
        loop {
            if let Ok(event) = receiver.try_recv() {
                let exited = matches!(event, Event::Exit);
                events.push(event);
                if exited {
                    break;
                }
            } else {
                assert!(std::time::Instant::now() < deadline, "no exit: {events:?}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let text = {
            let term = emulator.term().lock();
            term.bounds_to_string(
                alacritty_terminal::index::Point::new(
                    term.topmost_line(),
                    alacritty_terminal::index::Column(0),
                ),
                alacritty_terminal::index::Point::new(term.bottommost_line(), term.last_column()),
            )
        };
        (events, text)
    }

    #[cfg(unix)]
    #[test]
    fn titles_and_output_reach_the_application() {
        let (events, text) =
            run(r"printf '\033]2;lcmd:file:///tmp/a%%20b#lcmd-ack=3\007\033]2;other\007hello\n'");
        let titles: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Title(title) => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["lcmd:file:///tmp/a%20b#lcmd-ack=3", "other"]);
        assert!(text.contains("hello"), "{text:?}");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ChildExit(_)))
        );
    }

    /// bash with the integration (reports as titles): a compound `cd` is
    /// reported at the next prompt.
    #[cfg(unix)]
    #[test]
    fn integrated_bash_reports_directories_as_titles() {
        use crate::shell_integration::{Reports, directory_report, local_hosts, prepare};
        if std::process::Command::new("bash")
            .arg("-c")
            .arg("true")
            .output()
            .is_err()
        {
            return;
        }
        let launch = prepare(vec!["bash".to_owned()], Reports::Title);
        assert!(launch.integrated);
        let (listener, receiver, _) = Listener::channel();
        let target = std::env::temp_dir().join(format!("lcmd emu 'q' {}", std::process::id()));
        std::fs::create_dir_all(&target).unwrap();
        let request = SpawnRequest {
            directory: "/".to_owned(),
            argv: launch.argv,
            env: launch.env,
        };
        let emulator = Emulator::spawn(&request, 100, size(), listener).unwrap();
        let titles = |wanted: usize| {
            let mut titles = Vec::new();
            let deadline = std::time::Instant::now() + PATIENCE;
            while titles.len() < wanted {
                assert!(std::time::Instant::now() < deadline, "titles: {titles:?}");
                while let Ok(event) = receiver.try_recv() {
                    // The shell's own title (user@host: dir) is not ours.
                    if let Event::Title(title) = event
                        && title.starts_with("lcmd:")
                    {
                        titles.push(title);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            titles
        };
        // The first prompt.
        assert!(titles(1)[0].starts_with("lcmd:file:///"), "first prompt");
        let quoted = crate::shell_integration::quote(
            target.to_str().unwrap(),
            crate::shell_integration::ShellKind::Bash,
        );
        emulator.write(format!("true && cd {quoted} && echo moved\n").into_bytes());
        let reported = titles(2);
        let last = reported.last().unwrap().strip_prefix("lcmd:").unwrap();
        assert_eq!(
            directory_report(last, &local_hosts()).map(|(path, _)| path),
            Some(target.clone()),
            "{reported:?}"
        );
        drop(emulator);
        std::fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn wakeups_are_coalesced() {
        let (listener, receiver, queued) = Listener::channel();
        for _ in 0..5 {
            listener.send_event(Event::Wakeup);
        }
        listener.send_event(Event::Bell);
        assert!(matches!(receiver.try_recv(), Ok(Event::Wakeup)));
        assert!(matches!(receiver.try_recv(), Ok(Event::Bell)));
        assert!(receiver.try_recv().is_err());
        queued.store(false, Ordering::Release);
        listener.send_event(Event::Wakeup);
        assert!(matches!(receiver.try_recv(), Ok(Event::Wakeup)));
    }
}
