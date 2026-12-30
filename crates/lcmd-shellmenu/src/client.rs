//! lcmd's side: starts a helper for one menu and reports what becomes of it.
//!
//! Everything waits on threads of its own, never the caller's. A helper that
//! has shown its menu is never ended by lcmd: a copy or a dialog may live in
//! it, and what it put on the clipboard would be lost. One that shows nothing
//! in time, or that [`Helper::abandon`] is called for before, is.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::protocol::{Message, Messages, Request, Trouble};

/// The file name of the helper.
pub const PROGRAM: &str = if cfg!(windows) {
    "lcmd-shellmenu.exe"
} else {
    "lcmd-shellmenu"
};

/// What happened to a menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The menu is on the screen.
    Shown,
    /// A command was chosen; it may work for a long time.
    Chosen,
    /// The last event: nothing is to come from this helper.
    Ended(Ending),
}

/// How it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The user closed the menu without a choice.
    Closed,
    /// The command is over, as far as the helper can tell.
    Done,
    /// The helper could not be started: the reason.
    NotStarted(String),
    /// No menu in time; the helper was ended.
    NoAnswer,
    /// The helper is gone although the menu was open or still to come: a
    /// crash, most likely in the library of another program.
    Crashed {
        /// A command had been chosen, whose work may be unfinished.
        chosen: bool,
    },
    /// The helper gave up, with the error code of Windows.
    Failed(Trouble, u32),
}

/// The helper in the folder of the program `exe`, and nowhere else: a search
/// through `PATH` or the current folder could find another program.
#[must_use]
pub fn beside(exe: &Path) -> Option<PathBuf> {
    exe.is_absolute()
        .then(|| exe.with_file_name(PROGRAM))
        .filter(|program| program.is_file())
}

/// How long a menu may take. Usually it takes less than a second; the first
/// one after the start of Windows, a share that wakes up or a WSL distribution
/// that starts take several.
#[must_use]
pub fn time_limit(request: &Request) -> Duration {
    let start = if request.is_remote() { 60 } else { 15 };
    let paths = u64::try_from(request.paths().len()).unwrap_or(u64::MAX);
    // 500 files took half a second more than one.
    Duration::from_secs(start) + Duration::from_millis(paths.saturating_mul(5))
}

/// A helper that was started, or is about to be.
#[derive(Clone, Debug, Default)]
pub struct Helper {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    /// Until its menu is shown.
    child: Option<Child>,
    shown: bool,
    abandoned: bool,
}

impl Helper {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the helper if it has not shown its menu yet, for one that another
    /// menu was asked for after. No event follows then.
    pub fn abandon(&self) {
        let mut state = self.state();
        if !state.shown {
            state.abandoned = true;
            if let Some(child) = &mut state.child {
                // Gone already, or it cannot be ended: nothing else to do.
                let _ = child.kill();
            }
        }
    }

    /// Whether the helper was given up.
    fn abandoned(&self) -> bool {
        self.state().abandoned
    }
}

/// Starts `command`, a helper, and hands it `request`. `report` is called on
/// another thread, in order, with [`Event::Ended`] last. The menu has to appear
/// within `limit`.
///
/// # Errors
/// No thread could be started; `report` is not called then.
pub fn start(
    mut command: Command,
    request: &Request,
    limit: Duration,
    report: impl Fn(Event) + Send + 'static,
) -> io::Result<Helper> {
    let helper = Helper::default();
    let bytes = request.encode();
    let supervised = helper.clone();
    std::thread::Builder::new()
        .name("lcmd-shellmenu".to_owned())
        .spawn(move || {
            let started = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .and_then(|child| listen(child, bytes));
            match started {
                Ok((child, messages)) => supervise(&supervised, child, &messages, limit, &report),
                Err(error) => report(Event::Ended(Ending::NotStarted(error.to_string()))),
            }
        })?;
    Ok(helper)
}

/// Writes the request and reads the answers, each on a thread: a helper that
/// hangs takes neither.
fn listen(mut child: Child, request: Vec<u8>) -> io::Result<(Child, Receiver<Message>)> {
    let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(io::Error::from(io::ErrorKind::BrokenPipe));
    };
    let (sender, messages) = channel();
    let threads = std::thread::Builder::new()
        .spawn(move || {
            // A helper that ended early is noticed by the end of its output.
            let _ = input.write_all(&request);
        })
        .and_then(|_| std::thread::Builder::new().spawn(move || read(output, &sender)));
    match threads {
        Ok(_) => Ok((child, messages)),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

/// Reads to the end, also what nobody waits for any more: a full pipe would
/// stop the helper.
fn read(mut output: impl Read, sender: &Sender<Message>) {
    let mut messages = Messages::default();
    let mut buffer = [0; 1024];
    loop {
        match output.read(&mut buffer) {
            Ok(0) => return,
            Ok(length) => {
                for message in messages.feed(&buffer[..length]) {
                    let _ = sender.send(message);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

fn supervise(
    helper: &Helper,
    child: Child,
    messages: &Receiver<Message>,
    limit: Duration,
    report: &impl Fn(Event),
) {
    let mut conversation = Conversation::default();
    {
        let mut state = helper.state();
        state.child = Some(child);
        if state.abandoned
            && let Some(child) = &mut state.child
        {
            let _ = child.kill();
        }
    }
    let deadline = Instant::now() + limit;
    let first = loop {
        // What comes out of turn does not count, and the time goes on.
        match messages.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(message) => {
                if let Some(event) = conversation.hear(message) {
                    break event;
                }
            }
            Err(RecvTimeoutError::Timeout) => break Event::Ended(Ending::NoAnswer),
            Err(RecvTimeoutError::Disconnected) => break conversation.broken(),
        }
    };
    let mut child = {
        let mut state = helper.state();
        if first == Event::Shown && !state.abandoned {
            state.shown = true;
        }
        state.child.take()
    };
    if helper.abandoned() || matches!(first, Event::Ended(_)) {
        // No menu was shown: the helper is of no use, if it still runs.
        if let Some(child) = &mut child {
            let _ = child.kill();
            let _ = child.wait();
        }
        if !helper.abandoned() {
            report(first);
        }
        return;
    }
    report(first);
    loop {
        let event = match messages.recv() {
            Ok(message) => conversation.hear(message),
            Err(_) => Some(conversation.broken()),
        };
        if let Some(event) = event {
            let last = matches!(event, Event::Ended(_));
            report(event);
            if last {
                break;
            }
        }
    }
    if let Some(child) = &mut child {
        let _ = child.wait();
    }
}

/// The order of the answers. The helper runs the code of other programs, so
/// none is taken on trust: one out of turn is ignored.
#[derive(Debug, Default)]
struct Conversation {
    shown: bool,
    chosen: bool,
}

impl Conversation {
    fn hear(&mut self, message: Message) -> Option<Event> {
        match message {
            Message::Shown if !self.shown => {
                self.shown = true;
                Some(Event::Shown)
            }
            Message::Chosen if self.shown && !self.chosen => {
                self.chosen = true;
                Some(Event::Chosen)
            }
            Message::Closed if self.shown && !self.chosen => Some(Event::Ended(Ending::Closed)),
            Message::Done if self.chosen => Some(Event::Ended(Ending::Done)),
            Message::Failed(trouble, code) => Some(Event::Ended(Ending::Failed(trouble, code))),
            _ => None,
        }
    }

    /// The output ended without a last word.
    fn broken(&self) -> Event {
        Event::Ended(Ending::Crashed {
            chosen: self.chosen,
        })
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
