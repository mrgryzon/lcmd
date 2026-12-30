//! The plugins of lcmd: which there are, and one process for each that is used.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lcmd_plugin_protocol::form;
use lcmd_plugin_protocol::frame::MAX_MESSAGE;
use lcmd_plugin_protocol::message::{Hello, method};
use lcmd_plugin_protocol::{Manifest, Message, PROTOCOL_VERSION, command};
use lcmd_vfs::CancelToken;
use serde_json::Value;

use crate::call::{Call, Callbacks, NoCallbacks, PluginSettings};
use crate::connection::{CANCEL_POLL, Connection, Ended, Expected, Offers, Phase, lock, wait};
use crate::discover::{FoundPlugin, PluginFolder, find_plugins};
use crate::error::{PluginError, Problem};
use crate::launch::{self, AdoptTree};

/// The time limits of a [`PluginHost`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Times {
    /// From the start of the program to the answer to the handshake.
    pub start: Duration,
    /// How long a plugin may be silent about a request lcmd waits for.
    pub reply: Duration,
    /// From a cancel message to the answer; then the process is ended.
    pub cancel: Duration,
    /// How long a plugin may take to end after its input was closed.
    pub stop: Duration,
    /// How long a plugin runs without a request.
    pub idle: Duration,
    /// The pause before the start after a failure; doubles with each failure in
    /// a row up to `pause_limit`.
    pub pause: Duration,
    pub pause_limit: Duration,
    /// Failures of processes that ran shorter than this are "in a row".
    pub stable: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(10),
            reply: Duration::from_secs(30),
            cancel: Duration::from_secs(3),
            stop: Duration::from_secs(2),
            idle: Duration::from_mins(5),
            pause: Duration::from_millis(500),
            pause_limit: Duration::from_secs(30),
            stable: Duration::from_mins(1),
        }
    }
}

/// What a [`PluginHost`] works with.
#[derive(Clone)]
pub struct HostOptions {
    /// Where plugins are looked for; the first folder that has an id wins.
    pub folders: Vec<PluginFolder>,
    /// The language of the interface, as plugins get it.
    pub language: String,
    pub lcmd_version: String,
    pub times: Times,
    /// Failures in a row after which a plugin is not started again
    /// ([`Problem::GaveUp`]).
    pub failure_limit: u32,
    /// Ends the programs a plugin started together with it; without it only the
    /// plugin itself is ended.
    pub adopt_tree: Option<AdoptTree>,
    /// Whether forms are offered: the feature `forms` of the handshake and the
    /// method `form`. Only for a caller whose [`Callbacks`] show them.
    pub forms: bool,
    /// The saved settings of plugins; without it they get the defaults.
    pub settings: Option<Arc<dyn PluginSettings>>,
}

impl HostOptions {
    pub fn new(folders: Vec<PluginFolder>, lcmd_version: &str) -> Self {
        Self {
            folders,
            language: "en".to_owned(),
            lcmd_version: lcmd_version.to_owned(),
            times: Times::default(),
            failure_limit: 5,
            adopt_tree: None,
            forms: false,
            settings: None,
        }
    }
}

/// The state of a plugin, for a list of plugins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Its process runs.
    pub running: bool,
    /// It is not started again before [`PluginHost::retry`].
    pub gave_up: bool,
    /// The last failure of the plugin itself (not an error it answered with).
    pub last_error: Option<PluginError>,
}

/// Finds plugins and talks to them. Can be shared between threads; the calls
/// block, so none of them (but [`PluginHost::plugins`] and
/// [`PluginHost::status`]) belongs on the main thread. Dropping it ends all
/// plugins.
pub struct PluginHost {
    options: HostOptions,
    plugins: Mutex<BTreeMap<String, Arc<Plugin>>>,
    running: Arc<Running>,
}

/// Counts the watched processes.
#[derive(Default)]
struct Running {
    count: Mutex<usize>,
    changed: Condvar,
}

/// A found plugin and its process.
struct Plugin {
    found: FoundPlugin,
    name: String,
    slot: Mutex<Slot>,
}

#[derive(Default)]
struct Slot {
    connection: Option<Arc<Connection>>,
    failures: u32,
    not_before: Option<Instant>,
    /// Not started any more: the plugin was replaced or the host ends.
    closed: bool,
    status: Status,
}

impl Slot {
    fn forget(&mut self, connection: &Arc<Connection>) {
        if self
            .connection
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, connection))
        {
            self.connection = None;
            self.status.running = false;
        }
    }
}

impl PluginHost {
    /// A host for the plugins in the folders of `options`. Starts none.
    pub fn new(options: HostOptions) -> Self {
        let host = Self {
            options,
            plugins: Mutex::default(),
            running: Arc::default(),
        };
        host.rescan();
        host
    }

    /// Looks for plugins again. One that has changed on disk is stopped and
    /// starts anew with its next request.
    pub fn rescan(&self) {
        let found = find_plugins(&self.options.folders);
        let mut plugins = lock(&self.plugins);
        let mut old = std::mem::take(&mut *plugins);
        for found in found {
            let id = found.id.clone();
            let plugin = match old.remove(&id) {
                Some(plugin) if plugin.found == found => plugin,
                other => {
                    if let Some(plugin) = other {
                        plugin.close();
                    }
                    Arc::new(Plugin {
                        name: found.name(&self.options.language),
                        found,
                        slot: Mutex::default(),
                    })
                }
            };
            plugins.insert(id, plugin);
        }
        for plugin in old.values() {
            plugin.close();
        }
    }

    /// Every plugin that was found, also those that cannot be used, by id.
    pub fn plugins(&self) -> Vec<FoundPlugin> {
        lock(&self.plugins)
            .values()
            .map(|plugin| plugin.found.clone())
            .collect()
    }

    /// The plugin `id`, if it was found; it may be one that cannot be used.
    pub fn found(&self, id: &str) -> Option<FoundPlugin> {
        self.plugin(id).ok().map(|plugin| plugin.found.clone())
    }

    /// The language of the interface ([`HostOptions::language`]).
    pub fn language(&self) -> &str {
        &self.options.language
    }

    /// The state of the plugin `id`.
    pub fn status(&self, id: &str) -> Status {
        self.plugin(id)
            .map(|plugin| lock(&plugin.slot).status.clone())
            .unwrap_or_default()
    }

    /// Forgets the failures of a plugin, so that it is started again at once.
    pub fn retry(&self, id: &str) {
        if let Ok(plugin) = self.plugin(id) {
            let mut slot = lock(&plugin.slot);
            slot.failures = 0;
            slot.not_before = None;
            slot.status.gave_up = false;
        }
    }

    /// Ends the process of a plugin, if it runs. Its open requests fail. Does not
    /// wait; the next request starts it again.
    pub fn stop(&self, id: &str) {
        if let Ok(plugin) = self.plugin(id) {
            plugin.stop();
        }
    }

    /// Sends a request and waits for its result; for methods without partial
    /// results, data and requests of the plugin.
    pub fn call(
        &self,
        id: &str,
        method: &str,
        params: Value,
        cancel: &CancelToken,
    ) -> Result<Value, PluginError> {
        self.open(id, method, params, Arc::new(NoCallbacks), cancel)?
            .result()
    }

    /// Opens a request, starting the plugin if it does not run (which may take a
    /// moment: after a failure there is a pause). `cancel` also cancels the
    /// request later.
    ///
    /// Waits while the plugin has as many requests as it may, or has not
    /// answered a cancelled one: its process may have to be ended then, and the
    /// new request goes to the next one.
    pub fn open(
        &self,
        id: &str,
        method: &str,
        params: Value,
        callbacks: Arc<dyn Callbacks>,
        cancel: &CancelToken,
    ) -> Result<Call, PluginError> {
        let plugin = self.plugin(id)?;
        let error = |problem| PluginError::new(&plugin.name, problem);
        let manifest = plugin
            .found
            .manifest
            .as_ref()
            .map_err(|problem| error(problem.clone()))?;
        let params = self
            .with_settings(manifest, method, params)
            .ok_or_else(|| error(Problem::TooLong))?;
        // Only a command may show forms.
        let command = (method == command::RUN).then_some(form::MAX_FORMS);
        let payload = Message::Request {
            method: method.to_owned(),
            params,
            parent: None,
        }
        .to_bytes()
        .ok()
        .filter(|payload| payload.len() <= MAX_MESSAGE)
        .ok_or_else(|| error(Problem::TooLong))?;
        loop {
            let connection = self.connect(&plugin, manifest, cancel)?;
            let mut state = connection.state();
            while state.phase == Phase::Ready && Connection::must_wait(&state) {
                if cancel.is_cancelled() {
                    return Err(error(Problem::Cancelled));
                }
                state = wait(&connection.news, state, CANCEL_POLL);
            }
            // Otherwise it was just stopped (idle) or has failed: once more.
            if state.phase == Phase::Ready {
                let request =
                    connection.add_request(&mut state, payload, callbacks, cancel.child(), command);
                drop(state);
                return Ok(Call::new(
                    connection,
                    request,
                    plugin.name.clone(),
                    cancel.clone(),
                ));
            }
        }
    }

    /// Ends all plugins and waits until they are gone (a few seconds at most, for
    /// plugins that do not react). No plugin is started afterwards.
    pub fn shutdown(&self) {
        for plugin in lock(&self.plugins).values() {
            plugin.close();
        }
        let deadline = Instant::now() + self.options.times.stop + Duration::from_secs(3);
        let mut count = lock(&self.running.count);
        while *count > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            count = wait(&self.running.changed, count, left);
        }
    }

    /// `params` with the settings of the plugin, for the requests that carry
    /// them: those of methods with a dot, to a plugin that declares settings.
    /// `None` when the settings are longer than allowed.
    fn with_settings(&self, manifest: &Manifest, method: &str, mut params: Value) -> Option<Value> {
        let fields = &manifest.settings.fields;
        if fields.is_empty() || !method.contains('.') {
            return Some(params);
        }
        let saved = self
            .options
            .settings
            .as_ref()
            .map(|source| source.values(&manifest.id, fields))
            .unwrap_or_default();
        let values = serde_json::to_value(form::values_to_send(fields, &saved)).ok()?;
        if serde_json::to_vec(&values).ok()?.len() > form::MAX_SETTINGS {
            return None;
        }
        if params.is_null() {
            params = Value::Object(serde_json::Map::new());
        }
        if let Value::Object(members) = &mut params {
            members.insert(form::SETTINGS.to_owned(), values);
        }
        Some(params)
    }

    fn plugin(&self, id: &str) -> Result<Arc<Plugin>, PluginError> {
        lock(&self.plugins)
            .get(id)
            .cloned()
            .ok_or_else(|| PluginError::new(&crate::text::clean(id), Problem::Unknown))
    }

    /// The running process of `plugin`, started if necessary.
    fn connect(
        &self,
        plugin: &Arc<Plugin>,
        manifest: &Manifest,
        cancel: &CancelToken,
    ) -> Result<Arc<Connection>, PluginError> {
        let error = |problem| Err(PluginError::new(&plugin.name, problem));
        loop {
            if cancel.is_cancelled() {
                return error(Problem::Cancelled);
            }
            let mut slot = lock(&plugin.slot);
            if slot.closed {
                return error(Problem::Stopped);
            }
            if let Some(connection) = slot.connection.clone() {
                drop(slot);
                let mut state = connection.state();
                let was_starting = state.phase == Phase::Starting;
                while state.phase == Phase::Starting {
                    if cancel.is_cancelled() {
                        return error(Problem::Cancelled);
                    }
                    state = wait(&connection.news, state, CANCEL_POLL);
                }
                match &state.phase {
                    Phase::Ready => {
                        drop(state);
                        return Ok(connection);
                    }
                    // The failed start is the answer to everyone who waited
                    // for it.
                    Phase::Failed { problem, output } if was_starting => {
                        return Err(PluginError {
                            output: output.clone(),
                            ..PluginError::new(&plugin.name, problem.clone())
                        });
                    }
                    Phase::Stopping if was_starting => return error(Problem::Stopped),
                    _ => {}
                }
                drop(state);
                plugin.forget(&connection);
                continue;
            }
            if slot.status.gave_up {
                let last = slot.status.last_error.clone();
                let problem = last
                    .as_ref()
                    .map_or(Problem::Stopped, |last| last.problem.clone());
                return Err(PluginError {
                    output: last.map(|last| last.output).unwrap_or_default(),
                    ..PluginError::new(&plugin.name, Problem::GaveUp(Box::new(problem)))
                });
            }
            let pause = slot.not_before.map_or(Duration::ZERO, |at| {
                at.saturating_duration_since(Instant::now())
            });
            if !pause.is_zero() {
                drop(slot);
                thread::sleep(pause.min(CANCEL_POLL));
                continue;
            }
            match self.start(plugin, manifest) {
                Ok(connection) => {
                    slot.status.running = true;
                    slot.connection = Some(connection);
                }
                // Nothing ran: no pause, the next request may try again.
                Err(problem) => {
                    let failure = PluginError::new(&plugin.name, problem);
                    slot.status.last_error = Some(failure.clone());
                    return Err(failure);
                }
            }
        }
    }

    /// Starts the program and the threads of its connection.
    fn start(&self, plugin: &Arc<Plugin>, manifest: &Manifest) -> Result<Arc<Connection>, Problem> {
        let failed = |error: std::io::Error| Problem::Start(error.to_string());
        let program = manifest.program().ok_or(Problem::OtherSystem)?;
        let hello = serde_json::to_value(Hello {
            protocols: vec![PROTOCOL_VERSION],
            language: self.options.language.clone(),
            lcmd_version: self.options.lcmd_version.clone(),
            plugin_id: manifest.id.clone(),
            features: if self.options.forms {
                vec![form::FEATURE.to_owned()]
            } else {
                Vec::new()
            },
        })
        .and_then(|params| {
            Message::Request {
                method: method::HELLO.to_owned(),
                params,
                parent: None,
            }
            .to_bytes()
        })
        .map_err(|error| failed(error.into()))?;
        let expected = Expected {
            protocol: PROTOCOL_VERSION,
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            kinds: manifest.kinds().into_iter().map(str::to_owned).collect(),
        };
        let started = launch::start(&plugin.found.folder, program)?;
        let tree = self.options.adopt_tree.map(|adopt| adopt(&started.child));
        let offers = Offers::new(manifest, self.options.forms, self.options.settings.clone());
        let (connection, process) = Connection::open(
            started,
            tree,
            self.options.times,
            expected,
            hello,
            Arc::new(NoCallbacks),
            offers,
        )
        .map_err(failed)?;

        let limit = self.options.failure_limit;
        let watched = Arc::clone(&connection);
        let counted = Counted::new(&self.running);
        let owner = Arc::clone(plugin);
        // A closure that is not run (no thread) drops the process unwatched;
        // `Process` ends it then.
        thread::Builder::new()
            .name("plugin-watch".to_owned())
            .spawn(move || {
                let times = watched.times;
                watched.watch(process, |ended, ran| {
                    owner.record(&watched, ended, ran, times, limit);
                });
                drop(counted);
            })
            .map_err(|error| {
                connection.abort();
                failed(error)
            })?;
        Ok(connection)
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Counts one process in [`Running`] while it exists.
struct Counted(Arc<Running>);

impl Counted {
    fn new(running: &Arc<Running>) -> Self {
        *lock(&running.count) += 1;
        Self(Arc::clone(running))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        *lock(&self.0.count) -= 1;
        self.0.changed.notify_all();
    }
}

impl Plugin {
    fn stop(&self) {
        // Not under the lock of the slot: the watcher takes it with its own.
        let connection = lock(&self.slot).connection.clone();
        if let Some(connection) = connection {
            connection.stop();
        }
    }

    fn close(&self) {
        lock(&self.slot).closed = true;
        self.stop();
    }

    /// Drops a process that has ended or is ending from the slot.
    fn forget(&self, connection: &Arc<Connection>) {
        lock(&self.slot).forget(connection);
    }

    /// Notes how the process ended, before those who wait for it hear of it.
    fn record(
        &self,
        connection: &Arc<Connection>,
        ended: &Ended,
        ran: Duration,
        times: Times,
        limit: u32,
    ) {
        let mut slot = lock(&self.slot);
        slot.forget(connection);
        let Ended::Failed {
            problem,
            output,
            permanent,
            counts,
        } = ended
        else {
            return;
        };
        slot.status.last_error = Some(PluginError {
            output: output.clone(),
            ..PluginError::new(&self.name, problem.clone())
        });
        if !counts {
            return;
        }
        slot.failures = if ran >= times.stable {
            1
        } else {
            slot.failures.saturating_add(1)
        };
        slot.status.gave_up = *permanent || slot.failures >= limit;
        let doublings = (slot.failures - 1).min(20);
        let pause = times
            .pause
            .saturating_mul(1 << doublings)
            .min(times.pause_limit);
        slot.not_before = Some(Instant::now() + pause);
    }
}
