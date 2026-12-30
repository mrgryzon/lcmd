//! One running process of a plugin: its threads and the state they share.
//!
//! Lock order: `state`, then `outgoing` or `secrets`; `errors` alone.
//!
//! A [`Request`] taken out of `state` is dropped only after `state` is unlocked:
//! its callbacks may hold the last reference to the host, which then stops its
//! plugins and locks `state` again.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{BufReader, Read, Write};
use std::process::{Child, ExitStatus};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lcmd_plugin_protocol::filesystem::FieldKind;
use lcmd_plugin_protocol::form::{self, FormParams, FormReply};
use lcmd_plugin_protocol::frame::{self, FrameKind, MAX_DATA, MAX_MESSAGE};
use lcmd_plugin_protocol::message::{
    AskParams, AskReply, HelloReply, PasswordParams, PasswordReply, Progress, ReadParams,
    ReadReply, method,
};
use lcmd_plugin_protocol::{
    ErrorCode, ErrorReply, FIRST_PLUGIN_ID, Frame, HELLO_ID, MAX_PLUGIN_REQUESTS, MAX_REQUESTS,
    Manifest, Message, ReceiveCredit, SendCredit,
};
use lcmd_vfs::CancelToken;
use lcmd_vfs::secret::Password;
use serde_json::Value;

use crate::call::{Callbacks, PluginSettings};
use crate::error::Problem;
use crate::host::Times;
use crate::launch::{Hangup, ProcessTree, Started};
use crate::text::{self, Tail};

/// The longest `key` of a password or a question, in bytes.
const MAX_KEY: usize = 200;
/// The most answers a question may offer, and their longest id (in bytes) and
/// label (in characters).
const MAX_CHOICES: usize = 5;
const MAX_CHOICE_ID: usize = 64;
const MAX_CHOICE_LABEL: usize = 100;

/// How often a wait looks at its [`CancelToken`], which cannot wake anybody.
pub(crate) const CANCEL_POLL: Duration = Duration::from_millis(20);
/// How often the watcher looks whether a plugin with open requests still runs
/// (one that left a program behind may be gone with its output still open).
const ALIVE_POLL: Duration = Duration::from_millis(250);
/// Between two looks at a process that is about to end.
const EXIT_POLL: Duration = Duration::from_millis(5);
/// How long a process may take to end after it closed its output or was killed.
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// How long the last output is waited for after the process ended.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

thread_local! {
    /// Set on the threads that answer what a plugin asks: what they open may
    /// be needed for the plugin to finish a request ([`Connection::must_wait`]).
    static ANSWERING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn wait<'a, T>(
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    limit: Duration,
) -> MutexGuard<'a, T> {
    condvar
        .wait_timeout(guard, limit)
        .unwrap_or_else(PoisonError::into_inner)
        .0
}

/// Where a process is in its life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The handshake is not answered yet.
    Starting,
    Ready,
    /// It ends because lcmd wants it to; open requests have failed.
    Stopping,
    /// It ended by itself or was ended for a fault.
    Failed {
        problem: Problem,
        output: String,
    },
}

/// A part of an answer, in the order it came.
#[derive(Debug)]
pub(crate) enum Item {
    Partial(Value, usize),
    Data(Vec<u8>),
    End,
    Done(Result<Value, ErrorReply>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stream {
    Unused,
    Open,
    Complete,
}

/// A request of lcmd.
pub(crate) struct Request {
    pub(crate) items: VecDeque<Item>,
    pub(crate) progress: Option<Progress>,
    pub(crate) receive: ReceiveCredit,
    pub(crate) send: SendCredit,
    /// The plugin answered.
    pub(crate) finished: bool,
    /// When something about it was heard last.
    pub(crate) heard: Instant,
    /// Requests of the plugin for this one that lcmd is working on: the plugin
    /// waits for lcmd then.
    pub(crate) asks: usize,
    /// Nobody wants the answer any more: since when, and whether because it
    /// took too long.
    abandoned: Option<(Instant, bool)>,
    output: Stream,
    callbacks: Arc<dyn Callbacks>,
    cancel: CancelToken,
    /// Of a `command.run`: how many forms it may still show.
    forms: Option<u8>,
}

/// A request of the plugin.
struct Ask {
    credit: SendCredit,
    credited: Instant,
    cancel: CancelToken,
}

pub(crate) struct State {
    pub(crate) phase: Phase,
    pub(crate) requests: HashMap<u32, Request>,
    asks: HashMap<u32, Ask>,
    /// Asks whose final answer is not on its way yet; bounds what a plugin that
    /// does not read can make lcmd queue.
    asks_open: usize,
    next_id: u32,
    /// It has answered a request besides the handshake.
    served: bool,
    idle_since: Instant,
    /// What the reading thread found wrong.
    fault: Option<String>,
    output_closed: bool,
    errors_closed: bool,
    stop: bool,
}

impl State {
    /// Requests the plugin has not answered.
    pub(crate) fn open_requests(&self) -> usize {
        self.requests
            .values()
            .filter(|request| !request.finished)
            .count()
    }
}

struct Outgoing {
    frames: VecDeque<OutFrame>,
    closed: bool,
}

struct OutFrame {
    kind: FrameKind,
    id: u32,
    payload: Vec<u8>,
    /// The final answer to a request of the plugin.
    closes_ask: bool,
    /// Holds a password.
    secret: bool,
}

/// What the handshake must answer.
pub(crate) struct Expected {
    pub(crate) protocol: u32,
    pub(crate) id: String,
    pub(crate) version: String,
    pub(crate) kinds: Vec<String>,
}

/// What the plugin may ask of lcmd that depends on its manifest and on the
/// host.
pub(crate) struct Offers {
    plugin: String,
    forms: bool,
    settings: Option<Arc<dyn PluginSettings>>,
    secret_settings: BTreeSet<String>,
    /// The fields of the connection forms, and the secret ones among them.
    fields: BTreeSet<String>,
    secret_fields: BTreeSet<String>,
}

impl Offers {
    pub(crate) fn new(
        manifest: &Manifest,
        forms: bool,
        settings: Option<Arc<dyn PluginSettings>>,
    ) -> Self {
        let systems = manifest.file_systems();
        let fields = || systems.iter().flat_map(|system| &system.fields);
        Self {
            plugin: manifest.id.clone(),
            forms,
            settings,
            secret_settings: manifest
                .settings
                .fields
                .iter()
                .filter(|field| field.kind == FieldKind::Secret)
                .map(|field| field.key.clone())
                .collect(),
            fields: fields().map(|field| field.key.clone()).collect(),
            secret_fields: fields()
                .filter(|field| field.kind == FieldKind::Secret)
                .map(|field| field.key.clone())
                .collect(),
        }
    }
}

/// How the process of a [`Connection`] ended.
pub(crate) enum Ended {
    /// As lcmd wanted, or by itself while nothing was asked of it.
    Quietly,
    /// By a fault.
    Failed {
        problem: Problem,
        output: String,
        /// Starting it again would not help.
        permanent: bool,
        /// It counts towards the limit of failures in a row.
        counts: bool,
    },
}

pub(crate) struct Connection {
    state: Mutex<State>,
    /// Something for those who wait for answers or credit.
    pub(crate) news: Condvar,
    /// Something for the watcher.
    watcher: Condvar,
    outgoing: Mutex<Outgoing>,
    to_send: Condvar,
    errors: Mutex<Tail>,
    /// The passwords the plugin got, which must not come back in its texts.
    secrets: Mutex<Vec<Password>>,
    offers: Offers,
    hangup: Hangup,
    pub(crate) times: Times,
}

/// What the watcher needs besides the connection.
pub(crate) struct Process {
    child: Child,
    tree: Option<Box<dyn ProcessTree>>,
    expected: Expected,
    started: Instant,
    /// [`Connection::finish`] has seen to its end.
    finished: bool,
}

/// Never leaves a process behind that nobody watches.
impl Drop for Process {
    fn drop(&mut self) {
        if !self.finished {
            self.kill();
            self.wait(EXIT_GRACE);
        }
    }
}

impl Process {
    fn kill(&mut self) {
        if let Some(tree) = &self.tree {
            tree.kill();
        }
        // Fails when it has ended.
        let _ = self.child.kill();
    }

    /// Waits until the process has ended, at most `limit`.
    fn wait(&mut self, limit: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(EXIT_POLL),
                _ => return None,
            }
        }
    }
}

impl Connection {
    /// Takes over a started plugin and sends it the handshake `hello`. The
    /// caller runs [`Connection::watch`] on a thread of its own.
    pub(crate) fn open(
        mut started: Started,
        tree: Option<Box<dyn ProcessTree>>,
        times: Times,
        expected: Expected,
        hello: Vec<u8>,
        callbacks: Arc<dyn Callbacks>,
        offers: Offers,
    ) -> std::io::Result<(Arc<Self>, Process)> {
        let now = Instant::now();
        let connection = Arc::new(Self {
            state: Mutex::new(State {
                phase: Phase::Starting,
                requests: HashMap::new(),
                asks: HashMap::new(),
                asks_open: 0,
                next_id: HELLO_ID,
                served: false,
                idle_since: now,
                fault: None,
                output_closed: false,
                errors_closed: started.errors.is_none(),
                stop: false,
            }),
            news: Condvar::new(),
            watcher: Condvar::new(),
            outgoing: Mutex::new(Outgoing {
                frames: VecDeque::new(),
                closed: false,
            }),
            to_send: Condvar::new(),
            errors: Mutex::new(Tail::default()),
            secrets: Mutex::default(),
            offers,
            hangup: started.hangup,
            times,
        });
        let process = Process {
            child: started.child,
            tree,
            expected,
            started: now,
            finished: false,
        };
        connection.add_request(
            &mut connection.state(),
            hello,
            callbacks,
            CancelToken::default(),
            None,
        );
        let threads = [
            spawn("plugin-write", {
                let connection = Arc::clone(&connection);
                move || connection.write(started.input)
            }),
            spawn("plugin-read", {
                let connection = Arc::clone(&connection);
                move || connection.read(started.output)
            }),
            started.errors.take().map_or(Ok(()), |errors| {
                let connection = Arc::clone(&connection);
                spawn("plugin-errors", move || connection.read_errors(errors))
            }),
        ];
        if let Some(error) = threads.into_iter().find_map(Result::err) {
            drop(process);
            connection.abort();
            return Err(error);
        }
        Ok((connection, process))
    }

    /// Ends the threads of a process that is not watched.
    pub(crate) fn abort(&self) {
        self.close_input(true);
        self.hangup.now();
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// The last lines of standard error.
    pub(crate) fn errors(&self) -> String {
        let text = lock(&self.errors).text();
        self.redact(text)
    }

    /// `text` without the passwords the plugin got.
    fn redact(&self, text: String) -> String {
        lock(&self.secrets)
            .iter()
            .filter_map(|secret| std::str::from_utf8(secret.as_bytes()).ok())
            .fold(text, text::without)
    }

    // --- sending

    fn queue(&self, frame: OutFrame) {
        let mut outgoing = lock(&self.outgoing);
        if !outgoing.closed {
            outgoing.frames.push_back(frame);
            self.to_send.notify_one();
        }
    }

    pub(crate) fn queue_frame(&self, kind: FrameKind, id: u32, payload: Vec<u8>) {
        self.queue(OutFrame {
            kind,
            id,
            payload,
            closes_ask: false,
            secret: false,
        });
    }

    fn queue_message(&self, id: u32, message: &Message, closes_ask: bool) {
        // These messages always fit: they hold no text but short errors.
        if let Ok(payload) = message.to_bytes() {
            self.queue(OutFrame {
                kind: FrameKind::Message,
                id,
                payload,
                closes_ask,
                secret: false,
            });
        }
    }

    pub(crate) fn queue_credit(&self, id: u32, bytes: u32) {
        self.queue_message(id, &Message::Credit { bytes }, false);
    }

    /// Ends the plugin's input after what is queued, or (`now`) at once.
    fn close_input(&self, now: bool) {
        let mut outgoing = lock(&self.outgoing);
        outgoing.closed = true;
        if now {
            outgoing.frames.clear();
        }
        self.to_send.notify_one();
    }

    fn write(&self, mut input: Box<dyn Write + Send>) {
        loop {
            let mut frame = {
                let mut outgoing = lock(&self.outgoing);
                loop {
                    if let Some(frame) = outgoing.frames.pop_front() {
                        break frame;
                    }
                    if outgoing.closed {
                        return;
                    }
                    outgoing = self
                        .to_send
                        .wait(outgoing)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            if frame.closes_ask {
                // Before it is written: the plugin may ask again as soon as it
                // has read it.
                let mut state = self.state();
                state.asks_open = state.asks_open.saturating_sub(1);
            }
            let written = frame::write_frame(&mut input, frame.kind, frame.id, &frame.payload);
            if frame.secret {
                lcmd_vfs::secret::wipe(&mut frame.payload);
            }
            if written.is_err() {
                // The plugin does not read any more; the reading thread or the
                // time limits notice what that means.
                self.close_input(true);
                return;
            }
        }
    }

    // --- requests of lcmd

    /// Opens a request; the caller has checked that there is room for it.
    pub(crate) fn add_request(
        &self,
        state: &mut State,
        payload: Vec<u8>,
        callbacks: Arc<dyn Callbacks>,
        cancel: CancelToken,
        forms: Option<u8>,
    ) -> u32 {
        let mut id = state.next_id;
        while state.requests.contains_key(&id) {
            id = following(id);
        }
        state.next_id = following(id);
        state.requests.insert(
            id,
            Request {
                items: VecDeque::new(),
                progress: None,
                receive: ReceiveCredit::default(),
                send: SendCredit::default(),
                finished: false,
                heard: Instant::now(),
                asks: 0,
                abandoned: None,
                output: Stream::Unused,
                callbacks,
                cancel,
                forms,
            },
        );
        self.queue_frame(FrameKind::Message, id, payload);
        // The watcher may be waiting for the idle time.
        self.watcher.notify_one();
        id
    }

    /// Whether a new request has to wait: there is no room for it, or a
    /// cancelled one has no answer yet. The process is ended when that answer
    /// does not come in time, and a request sent now would end with it.
    ///
    /// What lcmd needs to answer the plugin never waits for a cancelled
    /// request, which may be waiting for that very answer.
    pub(crate) fn must_wait(state: &State) -> bool {
        state.open_requests() >= MAX_REQUESTS
            || !ANSWERING.get()
                && state
                    .requests
                    .values()
                    .any(|request| request.abandoned.is_some())
    }

    /// Nobody waits for the answer to `id` any more. Returns the request if it
    /// is over with that, to be dropped once `state` is unlocked.
    #[must_use]
    pub(crate) fn abandon(&self, state: &mut State, id: u32, timed_out: bool) -> Option<Request> {
        let request = state.requests.get_mut(&id)?;
        request.cancel.cancel();
        if request.finished || matches!(state.phase, Phase::Stopping | Phase::Failed { .. }) {
            return state.requests.remove(&id);
        }
        if request.abandoned.is_none() {
            request.abandoned = Some((Instant::now(), timed_out));
            request.items.clear();
            self.queue_message(id, &Message::Cancel {}, false);
            self.watcher.notify_one();
        }
        None
    }

    // --- receiving

    fn read(self: &Arc<Self>, output: Box<dyn Read + Send>) {
        let mut reader = BufReader::with_capacity(64 * 1024, output);
        let fault = loop {
            match frame::read_frame(&mut reader) {
                Ok(Some(frame)) => {
                    if let Err(fault) = self.receive(frame) {
                        break Some(fault);
                    }
                }
                Ok(None) | Err(frame::FrameError::Io(_)) => break None,
                Err(error) => break Some(error.to_string()),
            }
        };
        let mut state = self.state();
        state.fault = fault;
        state.output_closed = true;
        self.watcher.notify_one();
    }

    fn read_errors(&self, mut errors: impl Read) {
        let mut chunk = [0; 4096];
        loop {
            match errors.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => lock(&self.errors).push(&chunk[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        self.state().errors_closed = true;
        self.watcher.notify_one();
    }

    /// Handles a frame; the error says how it breaks the protocol.
    fn receive(self: &Arc<Self>, frame: Frame) -> Result<(), String> {
        let message = match frame.kind {
            FrameKind::Message => Some(
                Message::from_bytes(&frame.payload)
                    .map_err(|error| format!("invalid message: {error}"))?,
            ),
            FrameKind::Data | FrameKind::End => None,
        };
        let mut state = self.state();
        // What the plugin says for a request that ended with the connection
        // crossed with that end: no fault, for which it would be killed before
        // it cleaned up.
        let about = match &message {
            Some(Message::Request { parent, .. }) => *parent,
            _ => Some(frame.id).filter(|id| *id < FIRST_PLUGIN_ID),
        };
        if state.phase == Phase::Stopping
            && about.is_some_and(|id| !state.requests.contains_key(&id))
        {
            return Ok(());
        }
        if frame.id >= FIRST_PLUGIN_ID {
            return self.receive_ask(&mut state, frame.id, message);
        }
        if let Some(Message::Credit { bytes }) = message {
            // It may have crossed with the end of the request.
            if let Some(request) = state.requests.get_mut(&frame.id)
                && !request.finished
            {
                request.heard = Instant::now();
                if !request.send.add(bytes) {
                    return Err("too much credit".to_owned());
                }
                self.news.notify_all();
            }
            return Ok(());
        }
        let size = frame.payload.len();
        let item = match message {
            None if frame.kind == FrameKind::End => Item::End,
            None => Item::Data(frame.payload),
            Some(Message::Partial { result }) => Item::Partial(result, size),
            Some(Message::Result { result }) => Item::Done(Ok(result)),
            Some(Message::Error(mut reply)) => {
                reply.message = self.redact(reply.message);
                // Only the name of a field that there is.
                reply.field = reply
                    .field
                    .filter(|field| self.offers.fields.contains(field));
                Item::Done(Err(reply))
            }
            Some(Message::Progress(mut progress)) => {
                progress.message = progress.message.map(|message| self.redact(message));
                let request = answered(&mut state, frame.id)?;
                request.heard = Instant::now();
                if request.abandoned.is_none() {
                    request.progress = Some(checked(progress));
                    self.news.notify_all();
                }
                return Ok(());
            }
            Some(Message::Request { .. } | Message::Cancel {} | Message::Credit { .. }) => {
                return Err(format!("a wrong message for request {}", frame.id));
            }
        };
        let over = self.receive_item(&mut state, frame.id, item);
        drop(state);
        over.map(drop)
    }

    /// Returns a given-up request that this answer ends, to be dropped once
    /// `state` is unlocked.
    fn receive_item(
        &self,
        state: &mut State,
        id: u32,
        item: Item,
    ) -> Result<Option<Request>, String> {
        let request = answered(state, id)?;
        request.heard = Instant::now();
        let cost = match &item {
            Item::Partial(_, size) if *size > MAX_DATA => {
                return Err(format!("a partial result of {size} bytes"));
            }
            Item::Partial(_, size) => *size,
            Item::Data(bytes) => bytes.len(),
            Item::End | Item::Done(_) => 0,
        };
        if !request.receive.receive(cost) {
            return Err(format!("more data than allowed for request {id}"));
        }
        match (&item, request.output) {
            (Item::Data(_) | Item::End, Stream::Complete) => {
                return Err(format!("data after its end for request {id}"));
            }
            (Item::Data(_), _) => request.output = Stream::Open,
            (Item::End, _) => request.output = Stream::Complete,
            (Item::Done(Ok(_)), Stream::Open) => {
                return Err(format!("a result before the end of data for request {id}"));
            }
            _ => {}
        }
        let done = matches!(item, Item::Done(_));
        let mut over = None;
        if request.abandoned.is_none() {
            match (request.items.back_mut(), item) {
                // Many tiny chunks must not cost more memory than their bytes.
                (Some(Item::Data(last)), Item::Data(bytes))
                    if last.len() + bytes.len() <= MAX_DATA =>
                {
                    last.extend_from_slice(&bytes);
                }
                (_, item) => request.items.push_back(item),
            }
        }
        if done {
            request.finished = true;
            // Requests of the plugin for this one are pointless now.
            request.cancel.cancel();
            if request.abandoned.is_some() {
                over = state.requests.remove(&id);
            }
            state.served |= id != HELLO_ID;
            if state.open_requests() == 0 {
                state.idle_since = Instant::now();
            }
            self.watcher.notify_one();
        }
        self.news.notify_all();
        Ok(over)
    }

    // --- requests of the plugin

    fn receive_ask(
        self: &Arc<Self>,
        state: &mut State,
        id: u32,
        message: Option<Message>,
    ) -> Result<(), String> {
        let (name, params, parent) = match message {
            Some(Message::Request {
                method,
                params,
                parent,
            }) => (method, params, parent),
            Some(Message::Cancel {}) => {
                if let Some(ask) = state.asks.get(&id) {
                    ask.cancel.cancel();
                    self.news.notify_all();
                }
                return Ok(());
            }
            Some(Message::Credit { bytes }) => {
                if let Some(ask) = state.asks.get_mut(&id) {
                    ask.credited = Instant::now();
                    if !ask.credit.add(bytes) {
                        return Err("too much credit".to_owned());
                    }
                    self.news.notify_all();
                }
                return Ok(());
            }
            // Input of a request that was just answered, or that takes none.
            None => return Ok(()),
            Some(_) => return Err(format!("an answer to its own request {id}")),
        };
        let parent = parent.ok_or_else(|| format!("request {id} without \"for\""))?;
        if parent == HELLO_ID && state.phase == Phase::Starting {
            return Err("a request before the handshake".to_owned());
        }
        let request = answered(state, parent)?;
        request.heard = Instant::now();
        let gone = request.abandoned.is_some();
        let callbacks = Arc::clone(&request.callbacks);
        let cancel = request.cancel.child();
        let command = request.forms.is_some();
        if state.asks_open >= MAX_PLUGIN_REQUESTS {
            return Err("too many requests at once".to_owned());
        }
        if state.asks.contains_key(&id) {
            return Err(format!("request id {id} is in use"));
        }
        state.asks_open += 1;
        let refuse = |reply: ErrorReply| {
            self.queue_message(id, &Message::Error(reply), true);
        };
        if gone {
            refuse(ErrorReply::cancelled());
            return Ok(());
        }
        if let Err(reply) = self.admit(state.requests.get_mut(&parent), &name) {
            refuse(reply);
            return Ok(());
        }
        state.asks.insert(
            id,
            Ask {
                credit: SendCredit::default(),
                credited: Instant::now(),
                cancel: cancel.clone(),
            },
        );
        if let Some(request) = state.requests.get_mut(&parent) {
            request.asks += 1;
        }
        let connection = Arc::clone(self);
        let work = move || {
            ANSWERING.set(true);
            let answer = match name.as_str() {
                method::PASSWORD => connection.password(&*callbacks, params, command, &cancel),
                method::FORM => connection.form(&*callbacks, params, &cancel),
                method::ASK => ask(&*callbacks, params, &cancel),
                _ => connection.read_source(id, &*callbacks, params, &cancel),
            };
            connection.answer_ask(id, parent, answer);
        };
        if spawn("plugin-ask", work).is_err() {
            state.asks.remove(&id);
            if let Some(request) = state.requests.get_mut(&parent) {
                request.asks -= 1;
            }
            refuse(ErrorReply::new(ErrorCode::Internal, "no thread"));
        }
        Ok(())
    }

    /// Whether the plugin may call `name` for `request`; counts its forms.
    fn admit(&self, request: Option<&mut Request>, name: &str) -> Result<(), ErrorReply> {
        match name {
            method::PASSWORD | method::ASK | method::READ => Ok(()),
            method::FORM if self.offers.forms => {
                let refused = |reason| Err(ErrorReply::new(ErrorCode::Unsupported, reason));
                match request.and_then(|request| request.forms.as_mut()) {
                    Some(0) => refused("too many forms"),
                    Some(left) => {
                        *left -= 1;
                        Ok(())
                    }
                    None => refused("forms are only for commands"),
                }
            }
            _ => Err(ErrorReply::new(ErrorCode::UnknownMethod, "unknown method")),
        }
    }

    fn answer_ask(&self, id: u32, parent: u32, answer: Result<Answer, ErrorReply>) {
        let mut state = self.state();
        state.asks.remove(&id);
        if let Some(request) = state.requests.get_mut(&parent) {
            request.asks = request.asks.saturating_sub(1);
            request.heard = Instant::now();
        }
        match answer {
            Ok(answer) => self.queue(OutFrame {
                kind: FrameKind::Message,
                id,
                payload: answer.payload,
                closes_ask: true,
                secret: answer.secret,
            }),
            Err(reply) => self.queue_message(id, &Message::Error(reply), true),
        }
        self.news.notify_all();
    }

    /// The method `read` of a plugin.
    fn read_source(
        &self,
        id: u32,
        callbacks: &dyn Callbacks,
        params: Value,
        cancel: &CancelToken,
    ) -> Result<Answer, ErrorReply> {
        let params: ReadParams = parse(params)?;
        let mut sent = 0_u64;
        let mut buffer = Vec::new();
        while sent < params.length {
            if cancel.is_cancelled() {
                return Err(ErrorReply::cancelled());
            }
            let offset = params
                .offset
                .checked_add(sent)
                .ok_or_else(|| ErrorReply::new(ErrorCode::InvalidParams, "offset too large"))?;
            let size = usize::try_from(params.length - sent)
                .unwrap_or(MAX_DATA)
                .min(MAX_DATA);
            buffer.resize(size, 0);
            let count = match callbacks.read(params.source, offset, &mut buffer, cancel) {
                Ok(count) => count.min(size),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let code = match error.kind() {
                        std::io::ErrorKind::NotFound => ErrorCode::NotFound,
                        std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
                        _ => ErrorCode::Io,
                    };
                    return Err(ErrorReply::new(code, text::clean(&error.to_string())));
                }
            };
            if count == 0 {
                break;
            }
            let mut rest = &buffer[..count];
            while !rest.is_empty() {
                let room = self.ask_credit(id, rest.len(), cancel)?;
                let (chunk, after) = rest.split_at(room);
                self.queue_frame(FrameKind::Data, id, chunk.to_vec());
                rest = after;
            }
            sent += count as u64;
        }
        self.queue_frame(FrameKind::End, id, Vec::new());
        Answer::new(&ReadReply { length: sent }, false)
    }

    /// The method `password` of a plugin.
    fn password(
        &self,
        callbacks: &dyn Callbacks,
        params: Value,
        command: bool,
        cancel: &CancelToken,
    ) -> Result<Answer, ErrorReply> {
        let mut params: PasswordParams = parse(params)?;
        params.prompt = params
            .prompt
            .map(|prompt| text::clean(&prompt))
            .filter(|prompt| !prompt.is_empty());
        if params.key.as_ref().is_some_and(|key| key.len() > MAX_KEY) {
            return Err(ErrorReply::new(
                ErrorCode::InvalidParams,
                "the key is too long",
            ));
        }
        let secret = self.secret_for(callbacks, &params, command, cancel)?;
        if cancel.is_cancelled() {
            return Err(ErrorReply::cancelled());
        }
        let text = std::str::from_utf8(secret.as_bytes())
            .map_err(|_| ErrorReply::new(ErrorCode::Unsupported, "the password is not UTF-8"))?;
        let mut reply = PasswordReply {
            password: text.to_owned(),
        };
        let answer = Answer::new(&reply, true);
        let mut bytes = std::mem::take(&mut reply.password).into_bytes();
        lcmd_vfs::secret::wipe(&mut bytes);
        self.keep_secret(secret);
        answer
    }

    /// Remembers a password the plugin got, to take it out of its texts.
    fn keep_secret(&self, secret: Password) {
        let mut secrets = lock(&self.secrets);
        if !secret.is_empty() && !secrets.contains(&secret) {
            secrets.push(secret);
        }
    }

    /// The password these parameters name.
    fn secret_for(
        &self,
        callbacks: &dyn Callbacks,
        params: &PasswordParams,
        command: bool,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let wrong = |reason| Err(ErrorReply::new(ErrorCode::InvalidParams, reason));
        let named = [&params.field, &params.setting, &params.of];
        let count = named.iter().filter(|name| name.is_some()).count();
        // `of` with `field`: another password of the folder.
        let of_field = count == 2 && params.of.is_some() && params.field.is_some();
        if count > 1 && !of_field || count > 0 && params.key.is_some() {
            return wrong("only one of \"key\", \"field\", \"setting\" and \"of\"");
        }
        if let Some(key) = &params.setting {
            if !self.offers.secret_settings.contains(key) {
                return wrong("no such secret setting");
            }
            return match &self.offers.settings {
                Some(settings) => settings.password(&self.offers.plugin, key, cancel),
                None => Err(ErrorReply::new(
                    ErrorCode::PasswordRequired,
                    "no password is saved",
                )),
            };
        }
        if let Some(of) = &params.of {
            if of != PasswordParams::OF_FOLDER {
                return wrong("\"of\" is not \"folder\"");
            }
            if !command {
                return Err(ErrorReply::new(
                    ErrorCode::Unsupported,
                    "\"of\" is only for commands",
                ));
            }
        }
        if let Some(field) = &params.field {
            if !self.offers.secret_fields.contains(field) {
                return wrong("no such secret field");
            }
        } else if params.of.is_none() {
            return callbacks.password(params, cancel);
        }
        callbacks.named_password(params, cancel)
    }

    /// The method `form` of a plugin.
    fn form(
        &self,
        callbacks: &dyn Callbacks,
        params: Value,
        cancel: &CancelToken,
    ) -> Result<Answer, ErrorReply> {
        let mut params: FormParams = parse(params)?;
        text::clean_form(&mut params);
        params.text = self.redact(params.text);
        for error in params.errors.values_mut() {
            *error = self.redact(std::mem::take(error));
        }
        let request = params.check().map_err(|error| {
            ErrorReply::new(ErrorCode::InvalidParams, text::clean(&error.to_string()))
        })?;
        let mut given = callbacks.form(&request, cancel)?;
        let fields = &request.form.fields;
        let checked = if cancel.is_cancelled() {
            Err(ErrorReply::cancelled())
        } else {
            form::check_answers(fields, &given.values).map_err(|_| {
                ErrorReply::new(ErrorCode::Internal, "the answers do not fit the form")
            })
        };
        let secrets = || {
            fields
                .iter()
                .filter(|field| field.kind == FieldKind::Secret)
                .map(|field| field.key.as_str())
        };
        let answer = checked.and_then(|values| {
            let mut reply = FormReply { values };
            // Room for every password, so that no copies are left behind by
            // growing.
            let answer = Answer::with_capacity(256 * 1024, &reply, true);
            for key in secrets() {
                if let Some(Value::String(text)) = reply.values.remove(key) {
                    // Takes the bytes over, and wipes them when dropped.
                    self.keep_secret(Password::from_bytes(text.into_bytes()));
                }
            }
            answer
        });
        for key in secrets() {
            if let Some(Value::String(text)) = given.values.remove(key) {
                wipe(text);
            }
        }
        answer
    }

    /// Waits until the plugin takes more data of its request `id` and uses the
    /// credit for at most `wanted` bytes; returns how many.
    fn ask_credit(
        &self,
        id: u32,
        wanted: usize,
        cancel: &CancelToken,
    ) -> Result<usize, ErrorReply> {
        let begin = Instant::now();
        let mut state = self.state();
        loop {
            if cancel.is_cancelled() {
                return Err(ErrorReply::cancelled());
            }
            let Some(ask) = state.asks.get_mut(&id) else {
                return Err(ErrorReply::cancelled());
            };
            let room = ask.credit.available().min(wanted);
            if room > 0 && ask.credit.spend(room) {
                return Ok(room);
            }
            if ask.credited.max(begin).elapsed() >= self.times.reply {
                return Err(ErrorReply::new(
                    ErrorCode::Io,
                    "the data was not read in time",
                ));
            }
            state = wait(&self.news, state, CANCEL_POLL);
        }
    }

    // --- the watcher

    /// Asks the process to end; its requests fail at once.
    pub(crate) fn stop(&self) {
        let mut state = self.state();
        state.stop = true;
        let given_up = if matches!(state.phase, Phase::Starting | Phase::Ready) {
            self.enter(&mut state, Phase::Stopping)
        } else {
            Vec::new()
        };
        self.watcher.notify_one();
        drop(state);
        drop(given_up);
    }

    /// A last phase: requests without an answer get none. Returns the given-up
    /// ones, to be dropped once `state` is unlocked.
    #[must_use]
    fn enter(&self, state: &mut State, phase: Phase) -> Vec<Request> {
        for request in state.requests.values() {
            request.cancel.cancel();
        }
        let given_up = state
            .requests
            .extract_if(|_, request| request.abandoned.is_some())
            .map(|(_, request)| request)
            .collect();
        state.phase = phase;
        self.news.notify_all();
        given_up
    }

    /// Supervises the process until it has ended. `record` is called before
    /// anybody can see that it failed.
    pub(crate) fn watch(&self, mut process: Process, record: impl FnOnce(&Ended, Duration)) {
        let mut given_up = Vec::new();
        let verdict = self.supervise(&mut process, &mut given_up);
        let ended = self.finish(&mut process, verdict);
        record(&ended, process.started.elapsed());
        let mut state = self.state();
        let rest = match ended {
            Ended::Failed {
                problem, output, ..
            } if state.phase != Phase::Stopping => {
                self.enter(&mut state, Phase::Failed { problem, output })
            }
            _ => self.enter(&mut state, Phase::Stopping),
        };
        drop(state);
        drop((given_up, rest));
    }

    /// Watches until the process has to end, or has.
    fn supervise(&self, process: &mut Process, given_up: &mut Vec<Request>) -> Verdict {
        let mut state = self.state();
        loop {
            if let Some(fault) = state.fault.take() {
                return Verdict::Fault(Problem::Protocol(text::clean(&self.redact(fault))));
            }
            if state.stop {
                return Verdict::Stop;
            }
            let now = Instant::now();
            let open = state.open_requests();
            let mut next = if state.phase == Phase::Starting {
                // The answer counts even when the plugin ended right after it.
                if let Some(reply) = state
                    .requests
                    .get_mut(&HELLO_ID)
                    .and_then(|hello| hello.items.pop_front())
                {
                    state.requests.remove(&HELLO_ID);
                    if let Err(reason) = process.expected.check(reply) {
                        return Verdict::Handshake(reason);
                    }
                    state.phase = Phase::Ready;
                    state.idle_since = now;
                    self.news.notify_all();
                    continue;
                }
                let left = (process.started + self.times.start).saturating_duration_since(now);
                if left.is_zero() {
                    return Verdict::Fault(Problem::TimedOut);
                }
                left
            } else if open == 0 {
                let left = (state.idle_since + self.times.idle).saturating_duration_since(now);
                if left.is_zero() && !state.output_closed {
                    // From here on requests go to a new process.
                    given_up.extend(self.enter(&mut state, Phase::Stopping));
                    return Verdict::Stop;
                }
                left
            } else {
                Duration::MAX
            };
            if state.output_closed {
                // One that ends before it did anything would be started over
                // and over.
                return Verdict::Closed {
                    needed: open > 0 || !state.served,
                };
            }
            for request in state.requests.values() {
                if let Some((since, timed_out)) = request.abandoned {
                    let left = (since + self.times.cancel).saturating_duration_since(now);
                    if left.is_zero() {
                        return Verdict::Unresponsive { timed_out };
                    }
                    next = next.min(left);
                }
            }
            if open > 0 {
                next = next.min(ALIVE_POLL);
                if let Ok(Some(_)) = process.child.try_wait() {
                    // Let the reading thread take what is left, then hang up.
                    state = self.wait_closed(state, |state| state.output_closed);
                    if !state.output_closed {
                        return Verdict::Closed { needed: true };
                    }
                    continue;
                }
            }
            state = wait(&self.watcher, state, next);
        }
    }

    /// Waits a moment for a stream of the plugin to end.
    fn wait_closed<'a>(
        &self,
        mut state: MutexGuard<'a, State>,
        closed: impl Fn(&State) -> bool,
    ) -> MutexGuard<'a, State> {
        let deadline = Instant::now() + DRAIN_GRACE;
        while !closed(&state) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = wait(&self.watcher, state, left);
        }
        state
    }

    /// Ends the process and everything it started, and says how it ended.
    fn finish(&self, process: &mut Process, verdict: Verdict) -> Ended {
        let status = match verdict {
            Verdict::Stop => {
                self.close_input(false);
                process.wait(self.times.stop)
            }
            Verdict::Closed { .. } => {
                self.close_input(true);
                process.wait(EXIT_GRACE)
            }
            _ => None,
        };
        // Also after it ended by itself: programs it left behind go with it.
        process.kill();
        let status = status.or_else(|| process.wait(EXIT_GRACE));
        process.finished = true;
        self.close_input(true);
        let mut state = self.state();
        state = self.wait_closed(state, |state| state.errors_closed);
        drop(state);
        self.hangup.now();

        let (problem, permanent, counts) = match verdict {
            Verdict::Stop => return Ended::Quietly,
            Verdict::Closed { needed: false } if status.is_some_and(|status| status.success()) => {
                return Ended::Quietly;
            }
            Verdict::Closed { .. } => (
                Problem::Ended(status.and_then(|status| status.code())),
                false,
                true,
            ),
            Verdict::Fault(problem) => (problem, false, true),
            Verdict::Handshake(reason) => (Problem::Handshake(text::clean(&reason)), true, true),
            Verdict::Unresponsive { timed_out: true } => (Problem::TimedOut, false, true),
            Verdict::Unresponsive { timed_out: false } => (Problem::Killed, false, false),
        };
        Ended::Failed {
            problem,
            output: self.errors(),
            permanent,
            counts,
        }
    }
}

/// Why the watcher ends a process.
enum Verdict {
    /// lcmd wants it to end.
    Stop,
    /// It closed its output (normally by ending); `needed`: with requests open,
    /// or before it answered any.
    Closed {
        needed: bool,
    },
    Fault(Problem),
    Handshake(String),
    /// A cancelled request was not answered.
    Unresponsive {
        timed_out: bool,
    },
}

impl Expected {
    fn check(&self, reply: Item) -> Result<(), String> {
        let value = match reply {
            Item::Done(Ok(value)) => value,
            Item::Done(Err(reply)) => return Err(reply.to_string()),
            _ => return Err("no answer to the handshake".to_owned()),
        };
        let reply: HelloReply = serde_json::from_value(value).map_err(|error| error.to_string())?;
        let mut kinds = reply.provides;
        kinds.sort_unstable();
        kinds.dedup();
        if reply.protocol != self.protocol {
            return Err(format!(
                "protocol {}, not {}",
                reply.protocol, self.protocol
            ));
        }
        if reply.id != self.id {
            return Err(format!("id \"{}\", not \"{}\"", reply.id, self.id));
        }
        if reply.version != self.version {
            return Err(format!(
                "version \"{}\", not \"{}\"",
                reply.version, self.version
            ));
        }
        if kinds != self.kinds {
            return Err(format!("provides {kinds:?}, not {:?}", self.kinds));
        }
        Ok(())
    }
}

/// An answer to a request of the plugin, ready to send.
struct Answer {
    payload: Vec<u8>,
    secret: bool,
}

impl Answer {
    fn new(result: &impl serde::Serialize, secret: bool) -> Result<Self, ErrorReply> {
        // Large enough for any password of a sensible length, so that no
        // copies are left behind by growing.
        Self::with_capacity(8 * 1024, result, secret)
    }

    fn with_capacity(
        capacity: usize,
        result: &impl serde::Serialize,
        secret: bool,
    ) -> Result<Self, ErrorReply> {
        #[derive(serde::Serialize)]
        struct Reply<'a, T> {
            r#type: &'static str,
            result: &'a T,
        }
        let mut payload = Vec::with_capacity(capacity);
        let reply = Reply {
            r#type: "result",
            result,
        };
        serde_json::to_writer(&mut payload, &reply)
            .ok()
            .filter(|()| payload.len() <= MAX_MESSAGE)
            .ok_or_else(|| ErrorReply::new(ErrorCode::Internal, "the answer is too long"))?;
        Ok(Self { payload, secret })
    }
}

/// Overwrites a password that is not needed any more.
fn wipe(text: String) {
    let mut bytes = text.into_bytes();
    lcmd_vfs::secret::wipe(&mut bytes);
}

fn parse<T: serde::de::DeserializeOwned>(mut params: Value) -> Result<T, ErrorReply> {
    // Left out: every parameter may be optional.
    if params.is_null() {
        params = Value::Object(serde_json::Map::new());
    }
    serde_json::from_value(params)
        .map_err(|error| ErrorReply::new(ErrorCode::InvalidParams, error.to_string()))
}

/// The method `ask` of a plugin.
fn ask(
    callbacks: &dyn Callbacks,
    params: Value,
    cancel: &CancelToken,
) -> Result<Answer, ErrorReply> {
    let mut params: AskParams = parse(params)?;
    let invalid = |reason: &str| ErrorReply::new(ErrorCode::InvalidParams, reason);
    if !(1..=MAX_KEY).contains(&params.key.len()) {
        return Err(invalid("the key is empty or too long"));
    }
    params.title = text::clean(&params.title);
    params.text = text::clean_lines(&params.text);
    if params.title.is_empty() || !(1..=MAX_CHOICES).contains(&params.choices.len()) {
        return Err(invalid("a title and 1 to 5 choices are needed"));
    }
    let mut ids = std::collections::HashSet::new();
    for choice in &mut params.choices {
        choice.label = text::clean(&choice.label);
        if !(1..=MAX_CHOICE_ID).contains(&choice.id.len())
            || !ids.insert(choice.id.clone())
            || !(1..=MAX_CHOICE_LABEL).contains(&choice.label.chars().count())
        {
            return Err(invalid("a choice has no valid id or label"));
        }
    }
    let choice = callbacks.ask(&params, cancel)?;
    if cancel.is_cancelled() {
        return Err(ErrorReply::cancelled());
    }
    Answer::new(&AskReply { choice }, false)
}

/// The request `id`, which the plugin has not answered yet.
fn answered(state: &mut State, id: u32) -> Result<&mut Request, String> {
    state
        .requests
        .get_mut(&id)
        .filter(|request| !request.finished)
        .ok_or_else(|| format!("a message for request {id}, which is not open"))
}

/// Progress with nothing in it that a display would trip over.
fn checked(progress: Progress) -> Progress {
    let number = |value: Option<f64>| value.filter(|value| value.is_finite() && *value >= 0.0);
    Progress {
        done: number(progress.done),
        total: number(progress.total),
        message: progress
            .message
            .map(|message| text::clean(&message))
            .filter(|message| !message.is_empty()),
    }
}

/// The request id of lcmd after `id`.
fn following(id: u32) -> u32 {
    if id + 1 < FIRST_PLUGIN_ID { id + 1 } else { 1 }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_ids_wrap_before_those_of_plugins() {
        assert_eq!(following(1), 2);
        assert_eq!(following(FIRST_PLUGIN_ID - 1), 1);
    }
}
