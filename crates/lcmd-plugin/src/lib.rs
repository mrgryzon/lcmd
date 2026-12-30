//! Writes a plugin for the lcmd file manager in Rust: implement [`Plugin`] and
//! call [`serve`]; [`archive`] helps with archive types, [`filesystem`] with file systems,
//! [`metadata`] with fields of files, [`viewer`] with what the viewer shows,
//! [`command`] with commands.
//!
//! Forms and settings need lcmd 1.0.0-beta.3: [`Request::features`] says whether it has them.
//! [`Request::settings`] holds the settings of the plugin, [`Request::form`] shows a
//! form during a command, and [`Request::password_field`],
//! [`Request::password_setting`] and [`Request::password_of_folder`] name a password.
//! Without the feature these fail instead of being sent, as an older lcmd would give
//! another password.
//! The protocol is `docs/PLUGIN_PROTOCOL.md`; this crate does the frames, the handshake, credit, cancelling and the two test methods.
//!
//! ```no_run
//! use lcmd_plugin::{ErrorCode, ErrorReply, Info, Plugin, Request, Value, json};
//!
//! struct Notes;
//!
//! impl Plugin for Notes {
//!     fn info(&self) -> Info {
//!         // As in plugin.toml.
//!         Info::new("org.example.notes", "1.0", &[])
//!     }
//!
//!     fn call(&self, request: &Request, method: &str, _params: Value) -> Result<Value, ErrorReply> {
//!         match method {
//!             "notes.count" => {
//!                 request.check_cancelled()?;
//!                 Ok(json!({ "count": 3 }))
//!             }
//!             _ => Err(ErrorReply::new(ErrorCode::UnknownMethod, "unknown method")),
//!         }
//!     }
//! }
//!
//! fn main() -> std::io::Result<()> {
//!     lcmd_plugin::serve(Notes)
//! }
//! ```
//!
//! Never print to standard output (`println!`): it belongs to the protocol. Use
//! `eprintln!`; lcmd shows the last lines when the plugin fails.
#![allow(clippy::missing_errors_doc, clippy::must_use_candidate)]

pub mod archive;
mod archive_write;
pub mod command;
pub mod filesystem;
pub mod metadata;
pub mod viewer;

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use lcmd_plugin_protocol::form::{FEATURE as FORMS, FormParams, FormReply, SETTINGS, Values};
use lcmd_plugin_protocol::frame::{self, FrameKind, MAX_DATA, MAX_MESSAGE};
use lcmd_plugin_protocol::message::{
    AskParams, AskReply, PasswordParams, PasswordReply, ReadParams, StreamParams, method,
    stream_byte,
};
use lcmd_plugin_protocol::{
    FIRST_PLUGIN_ID, Frame, MAX_PLUGIN_REQUESTS, Message, PROTOCOL_VERSION, ReceiveCredit,
    SendCredit,
};

use serde::de::DeserializeOwned;

pub use lcmd_plugin_protocol as protocol;
/// Fields of forms, for [`Request::form`].
pub mod form {
    pub use lcmd_plugin_protocol::form::{
        Choice, Condition, DefaultWhen, FieldSpec, FormParams, Group, Values,
    };
}
pub use lcmd_plugin_protocol::message::{AskChoice, Hello, HelloReply, Progress, Source};
pub use lcmd_plugin_protocol::{ErrorCode, ErrorReply};
pub use serde_json::{Value, from_value, json};

/// What the plugin says about itself; must match its `plugin.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub id: String,
    pub version: String,
    /// The kinds of `provides`.
    pub provides: Vec<String>,
}

impl Info {
    pub fn new(id: &str, version: &str, provides: &[&str]) -> Self {
        Self {
            id: id.to_owned(),
            version: version.to_owned(),
            provides: provides.iter().map(|&kind| kind.to_owned()).collect(),
        }
    }
}

/// A plugin.
pub trait Plugin: Send + Sync + 'static {
    fn info(&self) -> Info;

    /// Called once with what lcmd said in the handshake (its language).
    fn start(&self, hello: &Hello) {
        let _ = hello;
    }

    /// Answers a request. Called on a thread for each request, so several at the
    /// same time. The answer to a method it does not know is
    /// [`ErrorCode::UnknownMethod`]. After [`Request::is_cancelled`] the answer no
    /// longer matters, but must come soon.
    fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply>;
}

/// Serves `plugin` on standard input and output until lcmd closes them. Return
/// from `main` afterwards: requests still at work end with the process.
pub fn serve(plugin: impl Plugin) -> io::Result<()> {
    serve_on(plugin, io::stdin(), io::stdout())
}

/// [`serve`] on other streams (for tests).
pub fn serve_on(
    plugin: impl Plugin,
    input: impl Read,
    output: impl Write + Send + 'static,
) -> io::Result<()> {
    let link = Arc::new(Link {
        output: Mutex::new(Box::new(output)),
        state: Mutex::default(),
        news: Condvar::new(),
    });
    let plugin = Arc::new(plugin);
    let mut reader = BufReader::new(input);
    let result = loop {
        match frame::read_frame(&mut reader) {
            Ok(Some(frame)) => {
                if let Err(error) = link.receive(frame, &plugin) {
                    break Err(error);
                }
            }
            Ok(None) => break Ok(()),
            Err(frame::FrameError::Io(error)) => break Err(error),
            Err(error) => break Err(invalid(error.to_string())),
        }
    };
    let mut state = link.state();
    state.closed = true;
    link.news.notify_all();
    drop(state);
    result
}

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

fn closed() -> ErrorReply {
    ErrorReply::new(ErrorCode::Cancelled, "lcmd is gone")
}

/// Data that arrived for one stream.
#[derive(Default)]
struct Inbox {
    chunks: VecDeque<Vec<u8>>,
    /// How much of the first chunk was read.
    position: usize,
    credit: ReceiveCredit,
    complete: bool,
}

impl Inbox {
    fn receive(&mut self, chunk: Vec<u8>) -> io::Result<()> {
        if self.complete || !self.credit.receive(chunk.len()) {
            return Err(invalid("unexpected data"));
        }
        self.chunks.push_back(chunk);
        Ok(())
    }

    /// Moves bytes to `buffer`; how many, and the credit to give back.
    fn read(&mut self, buffer: &mut [u8]) -> (usize, Option<u32>) {
        let mut filled = 0;
        while filled < buffer.len()
            && let Some(chunk) = self.chunks.front()
        {
            let rest = &chunk[self.position..];
            let count = rest.len().min(buffer.len() - filled);
            buffer[filled..filled + count].copy_from_slice(&rest[..count]);
            filled += count;
            self.position += count;
            if self.position == chunk.len() {
                self.chunks.pop_front();
                self.position = 0;
            }
        }
        (filled, self.credit.consume(filled))
    }
}

/// A request of lcmd that is at work.
#[derive(Default)]
struct Serving {
    cancelled: bool,
    credit: SendCredit,
    input: Inbox,
}

/// A request of the plugin.
#[derive(Default)]
struct Asking {
    data: Inbox,
    answer: Option<Result<Value, ErrorReply>>,
    answered: bool,
    /// Nobody waits any more; it stays until lcmd has answered.
    dropped: bool,
}

#[derive(Default)]
struct State {
    greeted: bool,
    /// Of the handshake.
    features: Vec<String>,
    closed: bool,
    serving: HashMap<u32, Serving>,
    asking: HashMap<u32, Asking>,
    asked: u32,
}

/// The connection to lcmd.
struct Link {
    output: Mutex<Box<dyn Write + Send>>,
    state: Mutex<State>,
    news: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Link {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.news
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, kind: FrameKind, id: u32, payload: &[u8]) -> Result<(), ErrorReply> {
        frame::write_frame(&mut *lock(&self.output), kind, id, payload).map_err(|_| closed())
    }

    fn send(&self, id: u32, message: &Message) -> Result<(), ErrorReply> {
        let payload = encode(message)?;
        self.write(FrameKind::Message, id, &payload)
    }

    fn receive<P: Plugin>(self: &Arc<Self>, frame: Frame, plugin: &Arc<P>) -> io::Result<()> {
        let id = frame.id;
        let message = match frame.kind {
            FrameKind::Message => Some(
                Message::from_bytes(&frame.payload).map_err(|error| invalid(error.to_string()))?,
            ),
            FrameKind::Data | FrameKind::End => None,
        };
        let mut state = self.state();
        if id >= FIRST_PLUGIN_ID {
            let Some(asking) = state.asking.get_mut(&id) else {
                // An answer nobody waits for.
                return Ok(());
            };
            let answer = match message {
                None if asking.dropped => return Ok(()),
                None if frame.kind == FrameKind::Data => {
                    asking.data.receive(frame.payload)?;
                    None
                }
                None => {
                    asking.data.complete = true;
                    None
                }
                Some(Message::Result { result }) => Some(Ok(result)),
                Some(Message::Error(reply)) => Some(Err(reply)),
                Some(_) => None,
            };
            if answer.is_some() {
                asking.answer = answer;
                asking.answered = true;
                if asking.dropped {
                    state.asking.remove(&id);
                }
            }
            self.news.notify_all();
            return Ok(());
        }
        match message {
            Some(Message::Request { method, params, .. }) => {
                if !state.greeted {
                    drop(state);
                    return self.greet(id, &method, params, &**plugin);
                }
                state.serving.insert(id, Serving::default());
                drop(state);
                // lcmd adds the settings to every method with a dot.
                let settings = method
                    .contains('.')
                    .then(|| params.get(SETTINGS)?.as_object())
                    .flatten()
                    .map(|values| values.clone().into_iter().collect())
                    .unwrap_or_default();
                let request = Request {
                    link: Arc::clone(self),
                    id,
                    wrote: Mutex::new(false),
                    settings,
                };
                let plugin = Arc::clone(plugin);
                let started =
                    thread::Builder::new().spawn(move || request.serve(&*plugin, &method, params));
                if started.is_err() {
                    self.answer(id, Err(ErrorReply::new(ErrorCode::Busy, "no more threads")));
                }
            }
            Some(Message::Cancel {}) => {
                if let Some(serving) = state.serving.get_mut(&id) {
                    serving.cancelled = true;
                }
            }
            Some(Message::Credit { bytes }) => {
                if let Some(serving) = state.serving.get_mut(&id)
                    && !serving.credit.add(bytes)
                {
                    return Err(invalid("too much credit"));
                }
            }
            Some(_) => return Err(invalid("a wrong message")),
            None => {
                if let Some(serving) = state.serving.get_mut(&id) {
                    if frame.kind == FrameKind::Data {
                        serving.input.receive(frame.payload)?;
                    } else {
                        serving.input.complete = true;
                    }
                }
            }
        }
        self.news.notify_all();
        Ok(())
    }

    /// The handshake.
    fn greet(&self, id: u32, method: &str, params: Value, plugin: &impl Plugin) -> io::Result<()> {
        if method != method::HELLO {
            return Err(invalid("no handshake"));
        }
        let hello: Hello = from_value(params).map_err(|error| invalid(error.to_string()))?;
        let reply = if hello.protocols.contains(&PROTOCOL_VERSION) {
            self.state().features.clone_from(&hello.features);
            plugin.start(&hello);
            let info = plugin.info();
            self.state().greeted = true;
            Message::Result {
                result: json!(HelloReply {
                    protocol: PROTOCOL_VERSION,
                    id: info.id,
                    version: info.version,
                    provides: info.provides,
                }),
            }
        } else {
            Message::Error(ErrorReply::new(
                ErrorCode::UnsupportedVersion,
                format!("only protocol {PROTOCOL_VERSION} is supported"),
            ))
        };
        self.send(id, &reply).map_err(io::Error::other)
    }

    /// Sends the final answer to a request.
    fn answer(&self, id: u32, answer: Result<Value, ErrorReply>) {
        self.state().serving.remove(&id);
        let message = match answer {
            Ok(result) => Message::Result { result },
            Err(reply) => Message::Error(reply),
        };
        if let Err(reply) = self.send(id, &message) {
            // Too long, then; when lcmd is gone this fails as well.
            let _ = self.send(id, &Message::Error(reply));
        }
    }
}

fn encode(message: &Message) -> Result<Vec<u8>, ErrorReply> {
    message
        .to_bytes()
        .ok()
        .filter(|payload| payload.len() <= MAX_MESSAGE)
        .ok_or_else(|| ErrorReply::new(ErrorCode::Internal, "a message is too long"))
}

/// A request of lcmd, in [`Plugin::call`]. Its methods fail with
/// [`ErrorCode::Cancelled`] when the request is cancelled; pass that on.
pub struct Request {
    link: Arc<Link>,
    id: u32,
    /// Output data was sent, so its end must be too.
    wrote: Mutex<bool>,
    settings: Values,
}

impl Request {
    fn serve(&self, plugin: &impl Plugin, method: &str, params: Value) {
        let answer = catch_unwind(AssertUnwindSafe(|| match method {
            method::ECHO => Ok(params),
            method::STREAM => self.stream(params),
            _ => plugin.call(self, method, params),
        }))
        // The panic message is on standard error.
        .unwrap_or_else(|_| Err(ErrorReply::new(ErrorCode::Internal, "the plugin panicked")));
        let answer = answer.and_then(|value| {
            if *lock(&self.wrote) {
                self.link.write(FrameKind::End, self.id, &[])?;
            }
            Ok(value)
        });
        self.link.answer(self.id, answer);
    }

    /// The test method `stream`.
    fn stream(&self, params: Value) -> Result<Value, ErrorReply> {
        let params: StreamParams = parse(params)?;
        let mut chunk = Vec::with_capacity(64 * 1024);
        let mut sent = 0;
        while sent < params.size {
            let end = params.size.min(sent + 64 * 1024);
            chunk.clear();
            chunk.extend((sent..end).map(stream_byte));
            self.send(&chunk)?;
            sent = end;
        }
        Ok(json!(params))
    }

    /// Whether lcmd no longer needs the answer.
    pub fn is_cancelled(&self) -> bool {
        let state = self.link.state();
        state.closed
            || state
                .serving
                .get(&self.id)
                .is_none_or(|serving| serving.cancelled)
    }

    /// Fails when lcmd no longer needs the answer.
    pub fn check_cancelled(&self) -> Result<(), ErrorReply> {
        if self.is_cancelled() {
            Err(ErrorReply::cancelled())
        } else {
            Ok(())
        }
    }

    /// Waits for `ready` to give a value, until the request is cancelled.
    fn wait_for<T>(&self, mut ready: impl FnMut(&mut State) -> Option<T>) -> Result<T, ErrorReply> {
        let mut state = self.link.state();
        loop {
            if state.closed
                || state
                    .serving
                    .get(&self.id)
                    .is_none_or(|serving| serving.cancelled)
            {
                return Err(ErrorReply::cancelled());
            }
            if let Some(value) = ready(&mut state) {
                return Ok(value);
            }
            state = self.link.wait(state);
        }
    }

    /// Waits until credit for at most `wanted` bytes, at least `least`, can be
    /// used.
    fn spend(&self, least: usize, wanted: usize) -> Result<usize, ErrorReply> {
        self.wait_for(|state| {
            let credit = &mut state.serving.get_mut(&self.id)?.credit;
            let size = credit.available().min(wanted);
            (size >= least && credit.spend(size)).then_some(size)
        })
    }

    /// Sends bytes of the output stream; waits while lcmd does not take more. The
    /// end of the stream is sent with the result.
    pub fn send(&self, mut bytes: &[u8]) -> Result<(), ErrorReply> {
        while !bytes.is_empty() {
            let size = self.spend(1, bytes.len().min(MAX_DATA))?;
            let (chunk, rest) = bytes.split_at(size);
            *lock(&self.wrote) = true;
            self.link.write(FrameKind::Data, self.id, chunk)?;
            bytes = rest;
        }
        Ok(())
    }

    /// Sends a part of a long answer, at most 256 KiB as JSON.
    pub fn partial(&self, result: Value) -> Result<(), ErrorReply> {
        let payload = encode(&Message::Partial { result })?;
        if payload.len() > MAX_DATA {
            return Err(ErrorReply::new(
                ErrorCode::Internal,
                "a partial result is too long",
            ));
        }
        self.spend(payload.len(), payload.len())?;
        self.link.write(FrameKind::Message, self.id, &payload)
    }

    /// Says how far the work is, and that it goes on: at least every few seconds
    /// while nothing else is sent.
    pub fn progress(&self, progress: Progress) -> Result<(), ErrorReply> {
        self.check_cancelled()?;
        self.link.send(self.id, &Message::Progress(progress))
    }

    /// Reads bytes of the input stream; 0 at its end.
    pub fn receive(&self, buffer: &mut [u8]) -> Result<usize, ErrorReply> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let (count, credit) = self.wait_for(|state| {
            let input = &mut state.serving.get_mut(&self.id)?.input;
            let read = input.read(buffer);
            (read.0 > 0 || input.complete).then_some(read)
        })?;
        if let Some(bytes) = credit {
            self.link.send(self.id, &Message::Credit { bytes })?;
        }
        Ok(count)
    }

    /// Asks the user for a password; `wrong`: the last one was refused. Fails with
    /// [`ErrorCode::Cancelled`] when they decline.
    pub fn password(&self, prompt: Option<&str>, wrong: bool) -> Result<String, ErrorReply> {
        self.password_for(None, prompt, wrong)
    }

    /// [`Request::password`] for one of several passwords of a place, named `key`.
    pub fn password_for(
        &self,
        key: Option<&str>,
        prompt: Option<&str>,
        wrong: bool,
    ) -> Result<String, ErrorReply> {
        self.ask_password(&PasswordParams {
            prompt: prompt.map(str::to_owned),
            wrong,
            key: key.map(str::to_owned),
            ..PasswordParams::default()
        })
    }

    /// What lcmd offers beyond the protocol as it was first, such as `forms`.
    pub fn features(&self) -> Vec<String> {
        self.link.state().features.clone()
    }

    /// The values of `[settings]` of the manifest, with their defaults; empty when
    /// there are none, and in an lcmd without forms.
    pub fn settings(&self) -> &Values {
        &self.settings
    }

    fn need_forms(&self) -> Result<(), ErrorReply> {
        if self.link.state().features.iter().any(|name| name == FORMS) {
            Ok(())
        } else {
            Err(ErrorReply::new(
                ErrorCode::Unsupported,
                "This needs lcmd 1.0.0-beta.3 or newer.",
            ))
        }
    }

    /// The password of the `secret` field `field` of the connection form; needs forms.
    pub fn password_field(
        &self,
        field: &str,
        prompt: Option<&str>,
        wrong: bool,
    ) -> Result<String, ErrorReply> {
        self.need_forms()?;
        self.ask_password(&PasswordParams {
            prompt: prompt.map(str::to_owned),
            wrong,
            field: Some(field.to_owned()),
            ..PasswordParams::default()
        })
    }

    /// The saved password of the `secret` field `setting` of `[settings]`; needs forms.
    /// lcmd never asks for it: fails with [`ErrorCode::PasswordRequired`] when nothing
    /// is saved.
    pub fn password_setting(&self, setting: &str) -> Result<String, ErrorReply> {
        self.need_forms()?;
        self.ask_password(&PasswordParams {
            setting: Some(setting.to_owned()),
            ..PasswordParams::default()
        })
    }

    /// In a command: the password of the place it was started in, or that of its
    /// `secret` field `field`; needs forms.
    pub fn password_of_folder(
        &self,
        field: Option<&str>,
        prompt: Option<&str>,
        wrong: bool,
    ) -> Result<String, ErrorReply> {
        self.need_forms()?;
        self.ask_password(&PasswordParams {
            prompt: prompt.map(str::to_owned),
            wrong,
            field: field.map(str::to_owned),
            of: Some(PasswordParams::OF_FOLDER.to_owned()),
            ..PasswordParams::default()
        })
    }

    fn ask_password(&self, params: &PasswordParams) -> Result<String, ErrorReply> {
        let ask = self.ask(method::PASSWORD, json!(params))?;
        let reply: PasswordReply = parse(ask.answer()?)?;
        Ok(reply.password)
    }

    /// Shows a form during a command and gives the values of its fields by their
    /// keys; an empty field is missing. Needs forms. Fails with
    /// [`ErrorCode::Cancelled`] when the user cancels; pass that on.
    pub fn form(&self, form: &FormParams) -> Result<Values, ErrorReply> {
        self.need_forms()?;
        let ask = self.ask(method::FORM, json!(form))?;
        let reply: FormReply = parse(ask.answer()?)?;
        Ok(reply.values)
    }

    /// Asks the user to choose; the id of a choice. For file systems and commands. `key` says
    /// what the answer depends on. Fails with [`ErrorCode::Cancelled`] when they
    /// decline.
    pub fn choose(
        &self,
        key: &str,
        title: &str,
        text: &str,
        choices: &[AskChoice],
    ) -> Result<String, ErrorReply> {
        let params = AskParams {
            key: key.to_owned(),
            title: title.to_owned(),
            text: text.to_owned(),
            choices: choices.to_vec(),
        };
        let ask = self.ask(method::ASK, json!(params))?;
        let reply: AskReply = parse(ask.answer()?)?;
        Ok(reply.choice)
    }

    /// Reads bytes of a [`Source`] from `offset` into `buffer`; fewer than fit
    /// only at the end of the file.
    pub fn read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> Result<usize, ErrorReply> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let params = ReadParams {
            source,
            offset,
            length: buffer.len() as u64,
        };
        let ask = self.ask(method::READ, json!(params))?;
        let mut filled = 0;
        while filled < buffer.len() {
            let count = ask.receive(&mut buffer[filled..])?;
            if count == 0 {
                break;
            }
            filled += count;
        }
        // Also the error when there was no data.
        ask.answer()?;
        Ok(filled)
    }

    /// Sends a request to lcmd.
    fn ask(&self, method: &str, params: Value) -> Result<Ask<'_>, ErrorReply> {
        let id = self.wait_for(|state| {
            if state.asking.len() >= MAX_PLUGIN_REQUESTS {
                return None;
            }
            let id = loop {
                let id = FIRST_PLUGIN_ID | state.asked;
                state.asked = (state.asked + 1) % FIRST_PLUGIN_ID;
                if !state.asking.contains_key(&id) {
                    break id;
                }
            };
            state.asking.insert(id, Asking::default());
            Some(id)
        })?;
        let ask = Ask { request: self, id };
        self.link.send(
            id,
            &Message::Request {
                method: method.to_owned(),
                params,
                parent: Some(self.id),
            },
        )?;
        Ok(ask)
    }
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, ErrorReply> {
    from_value(value).map_err(|error| ErrorReply::new(ErrorCode::InvalidParams, error.to_string()))
}

/// An open request of the plugin.
struct Ask<'a> {
    request: &'a Request,
    id: u32,
}

impl Ask<'_> {
    fn answer(&self) -> Result<Value, ErrorReply> {
        self.request
            .wait_for(|state| state.asking.get_mut(&self.id)?.answer.take())?
    }

    /// Reads bytes of the output stream; 0 at its end, or when there was an
    /// answer without it.
    fn receive(&self, buffer: &mut [u8]) -> Result<usize, ErrorReply> {
        let (count, credit) = self.request.wait_for(|state| {
            let asking = state.asking.get_mut(&self.id)?;
            let read = asking.data.read(buffer);
            (read.0 > 0 || asking.data.complete || asking.answer.is_some()).then_some(read)
        })?;
        if let Some(bytes) = credit {
            self.request
                .link
                .send(self.id, &Message::Credit { bytes })?;
        }
        Ok(count)
    }
}

impl Drop for Ask<'_> {
    fn drop(&mut self) {
        let link = &self.request.link;
        let mut state = link.state();
        if let Some(asking) = state.asking.get_mut(&self.id) {
            if asking.answered {
                state.asking.remove(&self.id);
                link.news.notify_all();
            } else {
                asking.dropped = true;
                drop(state);
                // When lcmd is gone nothing is left to cancel.
                let _ = link.send(self.id, &Message::Cancel {});
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Panics;

    impl Plugin for Panics {
        fn info(&self) -> Info {
            Info::new("x", "1", &[])
        }

        fn call(&self, _: &Request, method: &str, _: Value) -> Result<Value, ErrorReply> {
            assert!(method != "panic", "a bug");
            Err(ErrorReply::new(ErrorCode::UnknownMethod, method))
        }
    }

    fn request(id: u32, method: &str, params: Value) -> Vec<u8> {
        let message = Message::Request {
            method: method.to_owned(),
            params,
            parent: None,
        };
        let mut bytes = Vec::new();
        frame::write_frame(
            &mut bytes,
            FrameKind::Message,
            id,
            &message.to_bytes().unwrap(),
        )
        .unwrap();
        bytes
    }

    fn hello(protocols: &[u32]) -> Vec<u8> {
        request(
            1,
            "hello",
            json!({"protocols": protocols, "language": "en", "lcmd_version": "0", "plugin_id": "x"}),
        )
    }

    /// Serves `input` and returns the answers.
    fn answers(input: &[u8], count: usize) -> Vec<(u32, Message)> {
        answers_of(Panics, input, count)
    }

    fn answers_of(plugin: impl Plugin, input: &[u8], count: usize) -> Vec<(u32, Message)> {
        let (reader, writer) = io::pipe().unwrap();
        let mut reader = BufReader::new(reader);
        // The input stays open until every answer is there.
        let (hold, more) = io::pipe().unwrap();
        let input = io::Cursor::new(input.to_vec()).chain(hold);
        let server = thread::spawn(move || serve_on(plugin, input, writer));
        let answers = (0..count)
            .map(|_| {
                let frame = frame::read_frame(&mut reader).unwrap().unwrap();
                (frame.id, Message::from_bytes(&frame.payload).unwrap())
            })
            .collect();
        drop(more);
        server.join().unwrap().unwrap();
        answers
    }

    #[test]
    fn a_panic_is_an_error_of_that_request_only() {
        let mut input = hello(&[1, 9]);
        input.extend(request(2, "panic", Value::Null));
        let found = answers(&input, 2);
        assert!(matches!(&found[0], (1, Message::Result { .. })));
        assert!(matches!(
            &found[1],
            (2, Message::Error(reply)) if reply.code == ErrorCode::Internal
        ));
        let mut input = hello(&[1]);
        input.extend(request(2, "other", Value::Null));
        assert!(matches!(
            &answers(&input, 2)[1],
            (2, Message::Error(reply)) if reply.code == ErrorCode::UnknownMethod
        ));
    }

    /// Uses everything that needs forms, and says what it has.
    struct Asks;

    impl Plugin for Asks {
        fn info(&self) -> Info {
            Info::new("x", "1", &[])
        }

        fn call(&self, request: &Request, _: &str, _: Value) -> Result<Value, ErrorReply> {
            let refused: Vec<ErrorCode> = [
                request.password_field("proxy", None, false),
                request.password_setting("api_key"),
                request.password_of_folder(None, None, false),
                request.form(&FormParams::default()).map(|_| String::new()),
            ]
            .into_iter()
            .filter_map(Result::err)
            .map(|error| error.code)
            .collect();
            Ok(json!({
                "refused": refused,
                "features": request.features(),
                "settings": request.settings(),
            }))
        }
    }

    #[test]
    fn without_forms_nothing_new_is_sent() {
        let mut input = hello(&[1]);
        input.extend(request(2, "test.x", json!({"settings": {"limit": 5}})));
        // The second message is already the answer: no request of the plugin went out.
        let found = answers_of(Asks, &input, 2);
        let (2, Message::Result { result }) = &found[1] else {
            panic!("{found:?}");
        };
        assert_eq!(result["refused"], json!(vec![ErrorCode::Unsupported; 4]));
        assert_eq!(result["features"], json!([]));
        assert_eq!(result["settings"], json!({"limit": 5}));
    }

    #[test]
    fn passwords_and_forms_are_named_with_the_feature() {
        let (reader, writer) = io::pipe().unwrap();
        let mut reader = BufReader::new(reader);
        let (hold, mut more) = io::pipe().unwrap();
        let mut input = request(
            1,
            "hello",
            json!({"protocols": [1], "language": "en", "lcmd_version": "0", "plugin_id": "x",
                   "features": ["forms"]}),
        );
        input.extend(request(2, "test.x", Value::Null));
        let input = io::Cursor::new(input).chain(hold);
        let server = thread::spawn(move || serve_on(Asks, input, writer));
        let mut next = || {
            let frame = frame::read_frame(&mut reader).unwrap().unwrap();
            (frame.id, Message::from_bytes(&frame.payload).unwrap())
        };
        next();
        for expected in [
            json!({"wrong": false, "field": "proxy"}),
            json!({"wrong": false, "setting": "api_key"}),
            json!({"wrong": false, "of": "folder"}),
            json!({"key": "", "fields": []}),
        ] {
            let (id, Message::Request { params, .. }) = next() else {
                panic!("not a request");
            };
            assert_eq!(params, expected);
            let result = json!({"password": "p", "values": {}});
            let answer = Message::Result { result }.to_bytes().unwrap();
            frame::write_frame(&mut more, FrameKind::Message, id, &answer).unwrap();
        }
        let (2, Message::Result { result }) = next() else {
            panic!("not the result");
        };
        assert_eq!(result["refused"], json!([]));
        assert_eq!(result["features"], json!(["forms"]));
        drop(more);
        server.join().unwrap().unwrap();
    }

    #[test]
    fn other_protocols_are_refused() {
        assert!(matches!(
            &answers(&hello(&[2]), 1)[0],
            (1, Message::Error(reply)) if reply.code == ErrorCode::UnsupportedVersion
        ));
    }
}
