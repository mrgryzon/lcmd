//! A request to a plugin, as its caller sees it.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lcmd_plugin_protocol::form::{Field, FormReply, FormRequest};
use lcmd_plugin_protocol::frame::{FrameKind, MAX_DATA};
use lcmd_plugin_protocol::message::{AskParams, PasswordParams, Progress};
use lcmd_plugin_protocol::{ErrorCode, ErrorReply};
use lcmd_vfs::CancelToken;
use lcmd_vfs::secret::Password;
use serde_json::Value;

use crate::connection::{CANCEL_POLL, Connection, Item, Phase, Request, State, wait};
use crate::error::{PluginError, Problem};

/// What a plugin may ask lcmd while it works on a request. Called on threads of
/// their own; `cancel` is cancelled when the answer is no longer needed.
pub trait Callbacks: Send + Sync {
    /// A password: asked of the user, or known already. The time limits of the
    /// request do not run meanwhile. An [`ErrorCode::Cancelled`] error when the
    /// user declines. The prompt is safe to show as plain text.
    fn password(
        &self,
        params: &PasswordParams,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let _ = (params, cancel);
        Err(ErrorReply::new(
            ErrorCode::Unsupported,
            "no password can be asked for here",
        ))
    }

    /// A password that the plugin names by `field` or `of`: that of this
    /// `secret` field of the connection form, or that of the folder the command
    /// was started in. As [`Callbacks::password`] otherwise.
    fn named_password(
        &self,
        params: &PasswordParams,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let _ = (params, cancel);
        Err(ErrorReply::new(
            ErrorCode::Unsupported,
            "this password cannot be given here",
        ))
    }

    /// A form for the user, during a command: their answers, or an
    /// [`ErrorCode::Cancelled`] error when they cancel. The host checks the
    /// answers and keeps from the plugin what the form does not ask for. The
    /// texts are safe to show as plain text; say that they come from the plugin.
    /// The time limits do not run meanwhile.
    fn form(&self, form: &FormRequest, cancel: &CancelToken) -> Result<FormReply, ErrorReply> {
        let _ = (form, cancel);
        Err(ErrorReply::new(
            ErrorCode::Unsupported,
            "no form can be shown here",
        ))
    }

    /// A question with answers to choose from: the id of one of them. The texts
    /// are safe to show as plain text; say that they come from the plugin. The
    /// time limits do not run meanwhile. An [`ErrorCode::Cancelled`] error when the
    /// user declines.
    fn ask(&self, params: &AskParams, cancel: &CancelToken) -> Result<String, ErrorReply> {
        let _ = (params, cancel);
        Err(ErrorReply::new(
            ErrorCode::Unsupported,
            "nothing can be asked here",
        ))
    }

    /// Reads bytes of the file that the request named `source`, from `offset`,
    /// into `buffer`; 0 at the end of the file.
    fn read(
        &self,
        source: u32,
        offset: u64,
        buffer: &mut [u8],
        cancel: &CancelToken,
    ) -> io::Result<usize> {
        let _ = (source, offset, buffer, cancel);
        Err(io::Error::new(io::ErrorKind::NotFound, "no such source"))
    }
}

/// What a [`crate::PluginHost`] knows of the settings of plugins
/// ([`crate::HostOptions::settings`]). Called on any thread.
pub trait PluginSettings: Send + Sync {
    /// The saved values of the settings of the plugin `plugin`, whose manifest
    /// declares `fields`, by the `key` of the fields. The host checks them, fills
    /// the defaults and sends only what the manifest declares, never a `secret`.
    fn values(&self, plugin: &str, fields: &[Field]) -> BTreeMap<String, Value>;

    /// The saved password of the `secret` setting `key`, without asking the
    /// user.
    fn password(
        &self,
        plugin: &str,
        key: &str,
        cancel: &CancelToken,
    ) -> Result<Password, ErrorReply> {
        let _ = (plugin, key, cancel);
        Err(ErrorReply::new(
            ErrorCode::PasswordRequired,
            "no password is saved",
        ))
    }
}

/// [`Callbacks`] that offer nothing.
pub struct NoCallbacks;

impl Callbacks for NoCallbacks {}

/// A part of the answer to a request.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The latest progress; earlier ones may have been skipped. Its text is safe
    /// to show.
    Progress(Progress),
    /// A partial result.
    Partial(Value),
    /// Bytes of the output stream.
    Data(Vec<u8>),
    /// The output stream is complete.
    DataEnd,
    /// The result: the last event.
    Done(Value),
}

/// An open request. Dropping it cancels the request.
pub struct Call {
    connection: Arc<Connection>,
    id: u32,
    plugin: String,
    cancel: CancelToken,
    /// The answer, or a failure, was returned.
    over: bool,
    failed: Option<PluginError>,
    /// The request, once it is over. Dropped with the call, when the
    /// connection is not locked any more.
    retired: Option<Request>,
}

impl Call {
    pub(crate) fn new(
        connection: Arc<Connection>,
        id: u32,
        plugin: String,
        cancel: CancelToken,
    ) -> Self {
        Self {
            connection,
            id,
            plugin,
            cancel,
            over: false,
            failed: None,
            retired: None,
        }
    }

    /// Waits for the next part of the answer; `None` after the result. Read them
    /// promptly: the plugin is paused when about 1 MiB waits here.
    ///
    /// Errors end the request: the plugin's own error, cancelling, silence for
    /// longer than [`crate::Times::reply`], the end of the process. After an error
    /// every further call returns it again.
    pub fn next_event(&mut self) -> Result<Option<Event>, PluginError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if self.over {
            return Ok(None);
        }
        let event = self.wait_event();
        if let Err(error) = &event {
            self.failed = Some(error.clone());
        }
        event
    }

    fn wait_event(&mut self) -> Result<Option<Event>, PluginError> {
        let begin = Instant::now();
        let connection = Arc::clone(&self.connection);
        let mut state = connection.state();
        loop {
            self.check_cancel(&mut state)?;
            let Some(request) = state.requests.get_mut(&self.id) else {
                return Err(self.failure(&mut state));
            };
            if let Some(item) = request.items.pop_front() {
                let used = match &item {
                    Item::Partial(_, size) => *size,
                    Item::Data(bytes) => bytes.len(),
                    Item::End | Item::Done(_) => 0,
                };
                if let Some(credit) = request.receive.consume(used)
                    && !request.finished
                {
                    connection.queue_credit(self.id, credit);
                }
                return match item {
                    Item::Partial(value, _) => Ok(Some(Event::Partial(value))),
                    Item::Data(bytes) => Ok(Some(Event::Data(bytes))),
                    Item::End => Ok(Some(Event::DataEnd)),
                    Item::Done(result) => {
                        self.end(&mut state, false);
                        result
                            .map(|value| Some(Event::Done(value)))
                            .map_err(|reply| PluginError::reply(&self.plugin, &reply))
                    }
                };
            }
            if let Some(progress) = request.progress.take() {
                return Ok(Some(Event::Progress(progress)));
            }
            let left = self.patience(&mut state, begin)?;
            state = wait(&connection.news, state, left);
        }
    }

    /// Reads the answer to its result, for methods without partial results and
    /// data (which are dropped).
    pub fn result(mut self) -> Result<Value, PluginError> {
        while let Some(event) = self.next_event()? {
            if let Event::Done(value) = event {
                return Ok(value);
            }
        }
        Ok(Value::Null)
    }

    /// The output stream as a reader (partial results and progress are dropped).
    pub fn into_reader(self) -> CallReader {
        CallReader {
            call: self,
            chunk: Vec::new(),
            position: 0,
            result: None,
        }
    }

    /// Sends bytes of the input stream; waits while the plugin does not take
    /// more.
    pub fn send(&mut self, mut bytes: &[u8]) -> Result<(), PluginError> {
        while !bytes.is_empty() {
            let size = self.input_credit(bytes.len().min(MAX_DATA))?;
            let (chunk, rest) = bytes.split_at(size);
            self.connection
                .queue_frame(FrameKind::Data, self.id, chunk.to_vec());
            bytes = rest;
        }
        Ok(())
    }

    /// Gives the request up, like dropping it, and tells when the plugin is done
    /// with it: for plugins that take one request at a time.
    pub fn abandon(self) -> Abandoned {
        Abandoned {
            connection: Arc::clone(&self.connection),
            id: self.id,
        }
        // Dropping `self` cancels it.
    }

    /// Whether the plugin has answered (or cannot any more), so that sending more
    /// is pointless and [`Call::next_event`] will not wait for long.
    pub fn is_answered(&self) -> bool {
        self.over
            || self
                .connection
                .state()
                .requests
                .get(&self.id)
                .is_none_or(|request| request.finished)
    }

    /// Ends the input stream.
    pub fn finish_input(&mut self) -> Result<(), PluginError> {
        self.input_credit(0)?;
        self.connection
            .queue_frame(FrameKind::End, self.id, Vec::new());
        Ok(())
    }

    /// Uses credit for at most `wanted` bytes, waiting for the first.
    fn input_credit(&mut self, wanted: usize) -> Result<usize, PluginError> {
        let begin = Instant::now();
        let connection = Arc::clone(&self.connection);
        let mut state = connection.state();
        loop {
            self.check_cancel(&mut state)?;
            let Some(request) = state.requests.get_mut(&self.id) else {
                return Err(self.failure(&mut state));
            };
            if request.finished {
                // It answered without reading everything: next_event says what.
                return Ok(wanted);
            }
            let size = request.send.available().min(wanted);
            if (size > 0 || wanted == 0) && request.send.spend(size) {
                return Ok(size);
            }
            let left = self.patience(&mut state, begin)?;
            state = wait(&connection.news, state, left);
        }
    }

    fn check_cancel(&mut self, state: &mut State) -> Result<(), PluginError> {
        if self.cancel.is_cancelled() {
            self.end(state, false);
            return Err(self.error(Problem::Cancelled));
        }
        Ok(())
    }

    /// How long to wait for news before looking again; fails when the process has
    /// ended or the plugin was silent for too long since `begin`.
    fn patience(&mut self, state: &mut State, begin: Instant) -> Result<Duration, PluginError> {
        if state.phase != Phase::Ready {
            return Err(self.failure(state));
        }
        let Some(request) = state.requests.get(&self.id).filter(|call| call.asks == 0) else {
            // The plugin waits for lcmd.
            return Ok(CANCEL_POLL);
        };
        let silent = request.heard.max(begin).elapsed();
        let left = self.connection.times.reply.saturating_sub(silent);
        if left.is_zero() {
            self.end(state, true);
            return Err(self.error(Problem::TimedOut));
        }
        Ok(left.min(CANCEL_POLL))
    }

    /// Why there is no answer although nobody cancelled.
    fn failure(&mut self, state: &mut State) -> PluginError {
        self.end(state, false);
        match &state.phase {
            Phase::Failed { problem, output } => PluginError {
                output: output.clone(),
                ..self.error(problem.clone())
            },
            _ => self.error(Problem::Stopped),
        }
    }

    fn error(&self, problem: Problem) -> PluginError {
        PluginError::new(&self.plugin, problem)
    }

    fn end(&mut self, state: &mut State, timed_out: bool) {
        self.over = true;
        let over = self.connection.abandon(state, self.id, timed_out);
        self.retired = self.retired.take().or(over);
    }
}

/// A request nobody waits for any more ([`Call::abandon`]).
pub struct Abandoned {
    connection: Arc<Connection>,
    id: u32,
}

impl Abandoned {
    /// Whether the plugin has answered it, or its process ends. It has the time for
    /// that which every cancelled request has.
    pub fn is_over(&self) -> bool {
        !self.connection.state().requests.contains_key(&self.id)
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if !self.over {
            let connection = Arc::clone(&self.connection);
            self.end(&mut connection.state(), false);
        }
    }
}

/// The output stream of a request ([`Call::into_reader`]). An error of the
/// request is an I/O error that carries the [`PluginError`].
pub struct CallReader {
    call: Call,
    chunk: Vec<u8>,
    position: usize,
    result: Option<Value>,
}

impl CallReader {
    /// The result, once everything was read.
    pub fn result(&self) -> Option<&Value> {
        self.result.as_ref()
    }
}

impl Read for CallReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.position == self.chunk.len() {
            match self.call.next_event().map_err(io::Error::other)? {
                Some(Event::Data(bytes)) => {
                    self.chunk = bytes;
                    self.position = 0;
                }
                Some(Event::Done(value)) => self.result = Some(value),
                Some(Event::Partial(_) | Event::Progress(_) | Event::DataEnd) => {}
                None => return Ok(0),
            }
        }
        let rest = &self.chunk[self.position..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.position += count;
        Ok(count)
    }
}
