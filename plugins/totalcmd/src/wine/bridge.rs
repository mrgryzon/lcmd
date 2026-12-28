//! Between lcmd and the Windows program: passes the frames of the protocol on.
//!
//! lcmd gives a plugin 10 seconds for the handshake, and Wine may need longer, to begin
//! with or after an update. So the handshake is answered here. Requests that come before
//! the Windows program is ready are held back, with a sign of life every second; when
//! Wine cannot be started, they get the reason as their answer.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use lcmd_plugin::protocol::archive_write::WRITE as WRITE_ARCHIVE;
use lcmd_plugin::protocol::filesystem::{READ, WRITE};
use lcmd_plugin::protocol::frame::{self, FrameKind, MAX_MESSAGE};
use lcmd_plugin::protocol::message::method;
use lcmd_plugin::protocol::{FIRST_PLUGIN_ID, Frame, Message, PROTOCOL_VERSION};
use lcmd_plugin::{
    ErrorCode, ErrorReply, Hello, HelloReply, Info, Progress, Source, Value, from_value, json,
};

use super::paths::{self, Translated};
use super::prefix::{Keeper, Lock, MAKING, Wine};
use crate::process;
use crate::temporary::{Folder, Target};
use crate::windows_names::{is_possible, to_windows};

/// How often lcmd is told that the work goes on, and the Windows program looked after.
const TICK: Duration = Duration::from_secs(1);
/// How long the Windows program may take to end. lcmd kills this process two seconds
/// after it has closed the input.
const STOP: Duration = Duration::from_millis(1500);
/// How long the end of its standard error is waited for then.
const ERRORS: Duration = Duration::from_millis(200);

/// What is to run.
pub struct Setup {
    pub info: Info,
    /// The folder of the installed plugin.
    pub folder: PathBuf,
    /// The plugin in it.
    pub plugin: String,
    pub patience: Duration,
    /// Instead of the one in `PATH`.
    pub wine: Option<PathBuf>,
}

/// The Windows program, started.
struct Running {
    child: Child,
    input: ChildStdin,
    /// Ends when everything it wrote to standard error was passed on.
    errors: Receiver<()>,
    /// The letter of the drive that shows `/`.
    drive: char,
    /// Released with the program.
    _lock: Lock,
    _keeper: Keeper,
}

enum Event {
    /// A frame of lcmd, or the end of them.
    Lcmd(Result<Option<Frame>, String>),
    Started(Result<(Running, ChildStdout), String>),
    /// The same of the Windows program that was started as this one.
    Program(u32, Result<Option<Frame>, String>),
}

enum Phase {
    /// Not started yet, or that has failed.
    Idle,
    Starting,
    /// Waits for its answer to the handshake.
    Greeting(Running, Instant),
    Running(Running),
}

/// Answers lcmd until it closes `input`.
pub fn serve(
    setup: Setup,
    folder: Folder,
    input: impl Read + Send + 'static,
    output: File,
) -> Result<(), String> {
    let (sender, events) = mpsc::channel();
    read_frames(input, sender.clone(), Event::Lcmd);
    let mut bridge = Bridge {
        setup: Arc::new(setup),
        folder,
        output,
        sender,
        hello: None,
        phase: Phase::Idle,
        starts: 0,
        held: VecDeque::new(),
        links: HashMap::new(),
    };
    let result = bridge.run(&events);
    if let Phase::Greeting(running, _) | Phase::Running(running) = bridge.phase {
        stop(running);
    }
    bridge.folder.remove();
    result
}

/// Reads frames on a thread until they end.
fn read_frames(
    input: impl Read + Send + 'static,
    sender: Sender<Event>,
    event: impl Fn(Result<Option<Frame>, String>) -> Event + Send + 'static,
) {
    thread::spawn(move || {
        let mut input = BufReader::new(input);
        loop {
            let frame = frame::read_frame(&mut input).map_err(|error| error.to_string());
            let is_last = !matches!(frame, Ok(Some(_)));
            if sender.send(event(frame)).is_err() || is_last {
                return;
            }
        }
    });
}

/// Lets the Windows program end by itself, for a while.
fn stop(running: Running) {
    let Running {
        mut child,
        input,
        errors,
        _lock,
        _keeper,
        ..
    } = running;
    drop(input);
    if process::wait(&mut child, STOP).is_none() {
        process::end(&mut child);
    }
    // lcmd shows what it said last.
    let _ = errors.recv_timeout(ERRORS);
}

struct Bridge {
    setup: Arc<Setup>,
    /// For links to archives and other files and, in the Windows program, for the files it
    /// extracts or fetches.
    folder: Folder,
    output: File,
    sender: Sender<Event>,
    /// lcmd's handshake, for the Windows program.
    hello: Option<Frame>,
    phase: Phase,
    /// How many times the Windows program was started.
    starts: u32,
    /// Frames for the Windows program that came before it was ready.
    held: VecDeque<Frame>,
    /// By the request that needs it.
    links: HashMap<u32, Vec<Target>>,
}

impl Bridge {
    fn run(&mut self, events: &Receiver<Event>) -> Result<(), String> {
        let mut next_tick = Instant::now() + TICK;
        loop {
            let left = next_tick.saturating_duration_since(Instant::now());
            match events.recv_timeout(left) {
                Ok(Event::Lcmd(frame)) => {
                    let Some(frame) = frame? else {
                        return Ok(());
                    };
                    self.on_lcmd(frame)?;
                }
                Ok(Event::Started(Ok((running, output)))) => self.greet(running, output)?,
                Ok(Event::Started(Err(reason))) => self.give_up(&reason)?,
                // Not from one that was given up.
                Ok(Event::Program(start, frame)) if start == self.starts => {
                    self.on_program(frame)?;
                }
                Ok(Event::Program(..)) => {}
                Err(RecvTimeoutError::Timeout) => {
                    self.tick()?;
                    next_tick = Instant::now() + TICK;
                }
                // Impossible, as this has a sender itself.
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }

    fn tick(&mut self) -> Result<(), String> {
        match &mut self.phase {
            Phase::Idle => return Ok(()),
            Phase::Running(running) => {
                // Usually seen by the end of its output, unless a program it has started
                // keeps that open.
                return match running.child.try_wait() {
                    Ok(Some(status)) => Err(format!("The Windows program has ended: {status}")),
                    _ => Ok(()),
                };
            }
            Phase::Greeting(running, since) => {
                let ended = matches!(running.child.try_wait(), Ok(Some(_)));
                if ended || since.elapsed() > MAKING {
                    return self.give_up(CANNOT_START);
                }
            }
            Phase::Starting => {}
        }
        let progress = Message::Progress(Progress {
            message: Some("Starting Wine".into()),
            ..Progress::default()
        });
        for id in self.held_requests() {
            self.answer(id, &progress)?;
        }
        Ok(())
    }

    /// The requests that wait for the start.
    fn held_requests(&self) -> Vec<u32> {
        let requests = self.held.iter().filter(|frame| {
            let message = message(frame);
            matches!(message, Some(Message::Request { .. }))
        });
        requests.map(|frame| frame.id).collect()
    }

    fn on_lcmd(&mut self, frame: Frame) -> Result<(), String> {
        if self.hello.is_none() {
            return self.greeted(frame);
        }
        if matches!(self.phase, Phase::Running(_)) {
            return self.forward(frame);
        }
        match message(&frame) {
            Some(Message::Cancel {}) => {
                let is_held = self.held_requests().contains(&frame.id);
                self.held.retain(|held| held.id != frame.id);
                if is_held {
                    self.answer(frame.id, &Message::Error(ErrorReply::cancelled()))?;
                }
            }
            Some(Message::Request { .. }) => {
                self.held.push_back(frame);
                if matches!(self.phase, Phase::Idle) {
                    // Failed before; the user may have installed Wine since then.
                    self.start();
                }
            }
            _ if self.held.iter().any(|held| held.id == frame.id) => self.held.push_back(frame),
            // About a request that was answered already.
            _ => {}
        }
        Ok(())
    }

    /// Answers the handshake.
    fn greeted(&mut self, frame: Frame) -> Result<(), String> {
        let Some(Message::Request { method, params, .. }) = message(&frame) else {
            return Err("no handshake".into());
        };
        if method != method::HELLO {
            return Err("no handshake".into());
        }
        let hello: Hello = from_value(params).map_err(|error| error.to_string())?;
        if !hello.protocols.contains(&PROTOCOL_VERSION) {
            let text = format!("only protocol {PROTOCOL_VERSION} is supported");
            let reply = ErrorReply::new(ErrorCode::UnsupportedVersion, text);
            return self.answer(frame.id, &Message::Error(reply));
        }
        let info = &self.setup.info;
        let result = json!(HelloReply {
            protocol: PROTOCOL_VERSION,
            id: info.id.clone(),
            version: info.version.clone(),
            provides: info.provides.clone(),
        });
        self.answer(frame.id, &Message::Result { result })?;
        self.hello = Some(frame);
        self.start();
        Ok(())
    }

    /// Starts Wine on a thread.
    fn start(&mut self) {
        self.phase = Phase::Starting;
        self.starts += 1;
        let sender = self.sender.clone();
        let setup = Arc::clone(&self.setup);
        let temporary = self.folder.path().to_owned();
        thread::spawn(move || {
            // Nobody waits for it any more when this process ends.
            let _ = sender.send(Event::Started(start(&setup, &temporary)));
        });
    }

    /// Passes lcmd's handshake on.
    fn greet(&mut self, mut running: Running, output: ChildStdout) -> Result<(), String> {
        let start = self.starts;
        read_frames(output, self.sender.clone(), move |frame| {
            Event::Program(start, frame)
        });
        let written = self.hello.as_ref().map(|hello| {
            frame::write_frame(&mut running.input, hello.kind, hello.id, &hello.payload)
        });
        self.phase = Phase::Greeting(running, Instant::now());
        match written {
            Some(Err(_)) => self.give_up(CANNOT_START),
            _ => Ok(()),
        }
    }

    /// Tells every request that waits why there is no plugin.
    fn give_up(&mut self, reason: &str) -> Result<(), String> {
        eprintln!("{reason}");
        if let Phase::Greeting(mut running, _) = std::mem::replace(&mut self.phase, Phase::Idle) {
            process::end(&mut running.child);
        }
        let requests = self.held_requests();
        self.held.clear();
        let reply = Message::Error(ErrorReply::new(ErrorCode::Unavailable, reason));
        requests
            .into_iter()
            .try_for_each(|id| self.answer(id, &reply))
    }

    fn on_program(&mut self, frame: Result<Option<Frame>, String>) -> Result<(), String> {
        match (&self.phase, frame) {
            (Phase::Idle | Phase::Starting, _) => Ok(()),
            (Phase::Greeting(..), Ok(Some(frame))) => {
                let hello = self.hello.as_ref().map(|hello| hello.id);
                let reply = match message(&frame) {
                    Some(Message::Result { result }) => from_value::<HelloReply>(result).ok(),
                    _ => None,
                };
                let is_right = hello == Some(frame.id)
                    && reply.is_some_and(|reply| reply.id == self.setup.info.id);
                if !is_right {
                    return self.give_up("The Windows program does not answer as it should.");
                }
                if let Phase::Greeting(running, _) = std::mem::replace(&mut self.phase, Phase::Idle)
                {
                    self.phase = Phase::Running(running);
                }
                std::mem::take(&mut self.held)
                    .into_iter()
                    .try_for_each(|frame| self.forward(frame))
            }
            (Phase::Greeting(..), _) => self.give_up(CANNOT_START),
            (Phase::Running(_), Ok(Some(frame))) => {
                if self.links.contains_key(&frame.id)
                    && matches!(
                        message(&frame),
                        Some(Message::Result { .. } | Message::Error(_))
                    )
                {
                    self.links.remove(&frame.id);
                }
                self.write(frame.kind, frame.id, &frame.payload)
            }
            (Phase::Running(_), Ok(None)) => Err("The Windows program has ended.".into()),
            (Phase::Running(_), Err(error)) => Err(format!("The Windows program: {error}")),
        }
    }

    /// Passes a frame of lcmd on.
    fn forward(&mut self, frame: Frame) -> Result<(), String> {
        let Phase::Running(running) = &mut self.phase else {
            return Ok(());
        };
        let mut payload = frame.payload;
        if frame.kind == FrameKind::Message && frame.id < FIRST_PLUGIN_ID {
            match translate(payload, running.drive, &self.folder) {
                Ok((translated, links)) => {
                    payload = translated;
                    if !links.is_empty() {
                        self.links.insert(frame.id, links);
                    }
                }
                Err(reply) => return self.answer(frame.id, &Message::Error(reply)),
            }
        }
        frame::write_frame(&mut running.input, frame.kind, frame.id, &payload)
            .map_err(|error| format!("The Windows program: {error}"))
    }

    fn answer(&mut self, id: u32, message: &Message) -> Result<(), String> {
        let payload = message.to_bytes().map_err(|error| error.to_string())?;
        self.write(FrameKind::Message, id, &payload)
    }

    fn write(&mut self, kind: FrameKind, id: u32, payload: &[u8]) -> Result<(), String> {
        frame::write_frame(&mut self.output, kind, id, payload)
            .map_err(|error| format!("lcmd: {error}"))
    }
}

const CANNOT_START: &str = "Wine cannot start the Windows program of the plugin. Install the \
     plugin again: that checks it.";

fn message(frame: &Frame) -> Option<Message> {
    (frame.kind == FrameKind::Message)
        .then(|| Message::from_bytes(&frame.payload).ok())
        .flatten()
}

/// The message of lcmd in `payload` with the path of its archive and of the one to write, or
/// of the file to read or write, as Windows has it, and the links that needs. Messages without
/// such a path, all but some requests, stay as they are. So do the paths in the plugin's own
/// file system. Those of files to pack come later, as data; the Windows program translates
/// them.
fn translate(
    payload: Vec<u8>,
    drive: char,
    folder: &Folder,
) -> Result<(Vec<u8>, Vec<Target>), ErrorReply> {
    const SOURCE: &str = "source";
    const LOCAL_PATH: &str = "local_path";
    const OUTPUT: &str = "output";
    let Ok(Message::Request {
        method,
        params: Value::Object(mut params),
        parent,
    }) = Message::from_bytes(&payload)
    else {
        return Ok((payload, Vec::new()));
    };
    let mut links = Vec::new();
    if [READ, WRITE].contains(&method.as_str()) {
        let Some(path) = params.get(LOCAL_PATH).and_then(Value::as_str) else {
            return Ok((payload, links));
        };
        let Translated { path, link } = paths::translate_new(path, drive, folder)?;
        params.insert(LOCAL_PATH.into(), json!(path));
        links.extend(link);
    } else {
        let source = params.get(SOURCE).cloned();
        let source = source.and_then(|source| from_value::<Source>(source).ok());
        let source = source.and_then(|source| Some((source.path.clone()?, source)));
        let output = params.get(OUTPUT).and_then(Value::as_str);
        let output = output
            .filter(|_| method == WRITE_ARCHIVE)
            .map(str::to_owned);
        if source.is_none() && output.is_none() {
            return Ok((payload, links));
        }
        if let Some((path, mut source)) = source {
            let Translated { path, link } = paths::translate(&path, drive, folder)?;
            source.path = Some(path);
            params.insert(SOURCE.into(), json!(source));
            links.extend(link);
        }
        if let Some(output) = output {
            // It has the name of the archive.
            let name = output.rsplit('/').next().unwrap_or_default();
            if !is_possible(name) {
                let text = format!(
                    "Windows cannot have an archive with the name “{name}”. Give it another one."
                );
                return Err(ErrorReply::new(ErrorCode::Unsupported, text));
            }
            let Translated { path, link } = paths::translate_new(&output, drive, folder)?;
            params.insert(OUTPUT.into(), json!(path));
            links.extend(link);
        }
    }
    let request = Message::Request {
        method,
        params: Value::Object(params),
        parent,
    };
    let payload = request.to_bytes().ok();
    let payload = payload.filter(|payload| payload.len() <= MAX_MESSAGE);
    let too_long = || ErrorReply::new(ErrorCode::Internal, "a message is too long");
    Ok((payload.ok_or_else(too_long)?, links))
}

/// Starts the Windows program in Wine, and prepares that when needed.
fn start(setup: &Setup, temporary: &Path) -> Result<(Running, ChildStdout), String> {
    if super::is_flatpak() {
        return Err(super::NO_FLATPAK.into());
    }
    let wine = Wine::find(setup.wine.as_deref())?;
    let keeper = Keeper::start(&wine)?;
    let lock = wine.enter()?;
    let drive = wine.drive()?;
    let windows = |path: &Path| {
        let path = path.to_str().and_then(|path| to_windows(path, drive));
        path.ok_or(
            "The folder of the plugin or that for temporary files has a name Windows \
                    cannot express, or a very long one.",
        )
    };
    let mut command = wine.command();
    command
        .arg(windows(&setup.folder.join(super::PROGRAM))?)
        .arg("serve")
        .arg(windows(&setup.folder.join(&setup.plugin))?)
        .arg("--patience")
        .arg(setup.patience.as_secs().to_string())
        .arg("--temporary")
        .arg(windows(temporary)?)
        .arg("--root-drive")
        .arg(drive.to_string())
        .current_dir(&setup.folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let failed = |error: io::Error| format!("Wine cannot be started: {error}");
    let mut child = command.spawn().map_err(failed)?;
    let (Some(input), Some(output), Some(errors)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        process::end(&mut child);
        return Err("Wine has no standard streams.".into());
    };
    // Not lcmd's own pipe: the services of Wine, which start with the first program, keep
    // it open as long as another plugin runs.
    let (sender, passed_on) = mpsc::channel();
    thread::spawn(move || {
        let mut errors = errors;
        let _ = io::copy(&mut errors, &mut io::stderr());
        drop::<Sender<()>>(sender);
    });
    let running = Running {
        child,
        input,
        errors: passed_on,
        drive,
        _lock: lock,
        _keeper: keeper,
    };
    Ok((running, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_of_this_system_are_translated() {
        let parent = lcmd_vfs::temp::dir("lcmd-tc").unwrap();
        let folder = Folder::new(parent.path()).unwrap();
        let translated = |method: &str, params: Value| {
            let request = Message::Request {
                method: method.into(),
                params,
                parent: None,
            };
            let (payload, link) = translate(request.to_bytes().unwrap(), 'Q', &folder).unwrap();
            let Ok(Message::Request { params, .. }) = Message::from_bytes(&payload) else {
                panic!("no request");
            };
            (params, link)
        };
        for method in [READ, WRITE] {
            let (params, link) = translated(
                method,
                json!({"scheme": "wfx", "path": "/a/b", "local_path": "/tmp/x/file"}),
            );
            let expected =
                json!({"scheme": "wfx", "path": "/a/b", "local_path": "Q:\\tmp\\x\\file"});
            assert_eq!((params, link.is_empty()), (expected, true));
        }
        let same = json!({"scheme": "wfx", "path": "/a/b", "to": "/c/d", "local_path": "/e"});
        assert_eq!(translated("filesystem.rename", same.clone()).0, same);
        let (params, _) = translated(
            "archive.list",
            json!({"source": {"id": 1, "name": "a", "path": "/a"}}),
        );
        assert_eq!(params["source"]["path"], "Q:\\a");
        let (params, links) = translated(
            "archive.write",
            json!({"source": {"id": 1, "name": "a", "path": "/a:"}, "output": "/b:/a"}),
        );
        assert_eq!(links.len(), 2);
        for (path, end) in [
            (&params["source"]["path"], "\\a_"),
            (&params["output"], "\\b_\\a"),
        ] {
            let path = path.as_str().unwrap();
            assert!(path.starts_with("Q:\\") && path.ends_with(end), "{path}");
        }
        let (params, _) = translated("archive.write", json!({"output": "/b/a"}));
        assert_eq!(params["output"], "Q:\\b\\a");
        let request = Message::Request {
            method: "archive.write".into(),
            params: json!({"output": "/b/a:"}),
            parent: None,
        };
        let error = translate(request.to_bytes().unwrap(), 'Q', &folder).err();
        assert_eq!(error.unwrap().code, ErrorCode::Unsupported);
    }
}
