//! Reads the fields that are asked for and not known yet, on threads that live
//! while there is something to read. Each provider has its own queue, so a slow
//! one does not delay another; messages on servers have a queue apart from the
//! local ones.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::thread;

use super::{FieldStore, FieldValue, FileKey, Provider, messages, split_key};
use crate::i18n::{Fill as _, gettext};
use crate::plugins::protocol::message::Source;
use crate::plugins::protocol::metadata::{self, ReadParams, ReadReply, Requests};
use crate::plugins::{Callbacks, PluginHost};
use crate::vfs::VfsRegistry;
use crate::{CancelToken, Entry, EntryKind, Location};

/// The id of the file in every request: there is only one source.
const SOURCE: u32 = 1;
/// The most requests of one provider at a time.
const PARALLEL: usize = 4;
/// The most messages read from servers at a time.
const PARALLEL_SERVER: usize = 2;

/// What is asked of one provider about one file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct JobKey {
    file: FileKey,
    /// [`Provider::id`], or [`messages::PROVIDER`].
    provider: String,
    fields: Vec<String>,
}

/// Who reads a job.
#[derive(Clone)]
enum Reads {
    Plugin(Arc<Provider>),
    /// lcmd itself, an e-mail message.
    Message,
}

impl Reads {
    /// The queue of the job of `key`, and the most threads that serve it.
    fn queue(&self, key: &JobKey, entry: &Entry) -> (String, usize) {
        match self {
            Self::Plugin(provider) => (
                key.provider.clone(),
                match provider.table.requests {
                    Requests::One => 1,
                    Requests::Many => PARALLEL,
                },
            ),
            Self::Message if matches!(entry.location, Location::Local(_)) => {
                (key.provider.clone(), PARALLEL)
            }
            Self::Message => (format!("{}:server", key.provider), PARALLEL_SERVER),
        }
    }
}

/// What those who wait for a job see of it.
#[derive(Default)]
struct JobState {
    done: AtomicBool,
    error: Mutex<Option<Arc<str>>>,
}

struct Job {
    entry: Arc<Entry>,
    reads: Reads,
    queue: String,
    holders: usize,
    /// Set while it is read.
    running: Option<CancelToken>,
    state: Arc<JobState>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<JobKey>,
    workers: usize,
}

#[derive(Default)]
struct Jobs {
    jobs: HashMap<JobKey, Job>,
    /// By [`Reads::queue`].
    queues: HashMap<String, Queue>,
}

struct Inner {
    /// None until plugins are on; messages need none.
    host: OnceLock<Arc<PluginHost>>,
    store: Arc<FieldStore>,
    /// What messages are read from.
    files: RwLock<Option<Arc<VfsRegistry>>>,
    jobs: Mutex<Jobs>,
}

impl Inner {
    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reads the fields of plugins and of messages into a [`FieldStore`]. Cheap to
/// clone.
#[derive(Clone)]
pub struct FieldReader {
    inner: Arc<Inner>,
}

/// An open request for fields of a file. Dropping it gives it up: what nobody
/// else waits for is not read, or cancelled.
pub struct FieldRequest {
    inner: Arc<Inner>,
    held: Vec<(JobKey, Arc<JobState>)>,
}

impl FieldRequest {
    /// Whether everything asked for has been read (or failed).
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.held
            .iter()
            .all(|(_, state)| state.done.load(Ordering::Acquire))
    }

    /// The first failure, a sentence that names the plugin.
    #[must_use]
    pub fn error(&self) -> Option<Arc<str>> {
        self.held.iter().find_map(|(_, state)| {
            state
                .error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    }
}

impl Drop for FieldRequest {
    fn drop(&mut self) {
        let mut jobs = self.inner.jobs();
        for (key, state) in &self.held {
            let Some(job) = jobs.jobs.get_mut(key) else {
                continue;
            };
            if !Arc::ptr_eq(&job.state, state) {
                continue;
            }
            job.holders -= 1;
            if job.holders == 0 {
                if let Some(cancel) = &job.running {
                    cancel.cancel();
                }
                jobs.jobs.remove(key);
            }
        }
    }
}

impl FieldReader {
    #[must_use]
    pub fn new(host: Arc<PluginHost>, store: Arc<FieldStore>) -> Self {
        let reader = Self::built_in(store);
        reader.set_host(host);
        reader
    }

    /// A reader of the fields of messages only, until [`Self::set_host`].
    #[must_use]
    pub fn built_in(store: Arc<FieldStore>) -> Self {
        Self {
            inner: Arc::new(Inner {
                host: OnceLock::new(),
                store,
                files: RwLock::default(),
                jobs: Mutex::default(),
            }),
        }
    }

    /// Where the plugins are; a second host is ignored.
    pub fn set_host(&self, host: Arc<PluginHost>) {
        let _ = self.inner.host.set(host);
    }

    /// Reads messages from `files`, so that files on servers and, with
    /// administrator rights, files of other users can be read. Without this
    /// only local files are.
    pub fn set_files(&self, files: Arc<VfsRegistry>) {
        *self
            .inner
            .files
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(files);
    }

    #[must_use]
    pub fn store(&self) -> &Arc<FieldStore> {
        &self.inner.store
    }

    /// Takes the providers of the plugins of `ids` (those that are on) from
    /// the manifests. Starts none. What was read or waited for is dropped.
    pub fn set_enabled(&self, ids: &BTreeSet<String>) {
        let Some(host) = self.inner.host.get() else {
            return;
        };
        let language = host.language().to_owned();
        let providers = host
            .plugins()
            .into_iter()
            .filter(|plugin| ids.contains(&plugin.id))
            .flat_map(|plugin| {
                let name = plugin.name(&language);
                let tables = plugin
                    .manifest
                    .as_ref()
                    .map(crate::plugins::protocol::Manifest::metadata_types)
                    .unwrap_or_default();
                let language = language.clone();
                tables.into_iter().map(move |table| Provider {
                    plugin: plugin.id.clone(),
                    plugin_name: crate::plugins::clean_text(&name),
                    name: crate::plugins::clean_text(table.name_in(&language)),
                    language: language.clone(),
                    table,
                })
            })
            .collect();
        self.cancel_all();
        self.inner.store.set_providers(providers);
    }

    /// Cancels every request; those waiting are told they are done.
    fn cancel_all(&self) {
        let mut jobs = self.inner.jobs();
        for (_, job) in jobs.jobs.drain() {
            if let Some(cancel) = &job.running {
                cancel.cancel();
            }
            job.state.done.store(true, Ordering::Release);
        }
        for queue in jobs.queues.values_mut() {
            queue.waiting.clear();
        }
    }

    /// Asks for the fields `keys` of `entry` that are not known yet; `None`
    /// when there is nothing to wait for. `urgent` requests (what is on screen)
    /// are read before the others.
    #[must_use]
    pub fn request(
        &self,
        entry: &Arc<Entry>,
        keys: &[String],
        urgent: bool,
    ) -> Option<FieldRequest> {
        let store = &self.inner.store;
        let providers = store.providers();
        let mut held = Vec::new();
        for provider in providers.iter() {
            let mut fields: Vec<String> = keys
                .iter()
                .filter_map(|key| split_key(key))
                .filter(|(plugin, table, field)| {
                    *plugin == provider.plugin
                        && *table == provider.table.id
                        && provider.table.fields.iter().any(|known| known.id == *field)
                })
                .map(|(_, _, field)| field.to_owned())
                .collect();
            if fields.is_empty() || !store.applies(provider, entry) {
                continue;
            }
            fields.sort();
            fields.dedup();
            let file = FileKey::of(entry);
            let id = provider.id();
            if store.knows(&file, &id, &fields) {
                continue;
            }
            let key = JobKey {
                file,
                provider: id,
                fields,
            };
            let reads = Reads::Plugin(Arc::new(provider.clone()));
            held.push((key.clone(), self.enqueue(key, entry, reads, urgent)));
        }
        if keys.iter().any(|key| messages::is_message_key(key)) && messages::applies(entry) {
            let file = messages::file_key(entry);
            // All of them, whichever are asked for: a message is read once.
            let fields = messages::FIELDS.map(str::to_owned).to_vec();
            if !store.knows(&file, messages::PROVIDER, &fields) {
                let key = JobKey {
                    file,
                    provider: messages::PROVIDER.to_owned(),
                    fields,
                };
                held.push((
                    key.clone(),
                    self.enqueue(key, entry, Reads::Message, urgent),
                ));
            }
        }
        (!held.is_empty()).then(|| FieldRequest {
            inner: Arc::clone(&self.inner),
            held,
        })
    }

    fn enqueue(
        &self,
        key: JobKey,
        entry: &Arc<Entry>,
        reads: Reads,
        urgent: bool,
    ) -> Arc<JobState> {
        let (name, limit) = reads.queue(&key, entry);
        let mut jobs = self.inner.jobs();
        let jobs = &mut *jobs;
        let queue = jobs.queues.entry(name.clone()).or_default();
        if let Some(job) = jobs.jobs.get_mut(&key) {
            job.holders += 1;
            // Read it sooner; the earlier place in the queue is skipped.
            if urgent && job.running.is_none() {
                queue.waiting.push_front(key);
            }
            return Arc::clone(&job.state);
        }
        // Places of requests that were given up.
        if queue.waiting.len() > 2 * jobs.jobs.len() + 64 {
            queue.waiting.retain(|key| jobs.jobs.contains_key(key));
        }
        let state = Arc::new(JobState::default());
        jobs.jobs.insert(
            key.clone(),
            Job {
                entry: Arc::clone(entry),
                reads,
                queue: name.clone(),
                holders: 1,
                running: None,
                state: Arc::clone(&state),
            },
        );
        if urgent {
            queue.waiting.push_front(key);
        } else {
            queue.waiting.push_back(key);
        }
        if queue.workers < limit {
            queue.workers += 1;
            let inner = Arc::clone(&self.inner);
            let id = name.clone();
            if thread::Builder::new()
                .name("file-fields".to_owned())
                .spawn(move || work(&inner, &id))
                .is_err()
            {
                queue.workers -= 1;
                // Nothing will read it.
                if queue.workers == 0 {
                    jobs.jobs.retain(|_, job| {
                        let ours = job.queue == name;
                        if ours {
                            job.state.done.store(true, Ordering::Release);
                        }
                        !ours
                    });
                }
            }
        }
        state
    }
}

fn work(inner: &Inner, queue: &str) {
    loop {
        let (key, entry, reads, cancel, state) = {
            let mut jobs = inner.jobs();
            let jobs = &mut *jobs;
            let Some(queue) = jobs.queues.get_mut(queue) else {
                return;
            };
            let Some(key) = queue.waiting.pop_front() else {
                queue.workers -= 1;
                return;
            };
            let Some(job) = jobs.jobs.get_mut(&key) else {
                continue;
            };
            if job.running.is_some() {
                continue;
            }
            let cancel = CancelToken::default();
            job.running = Some(cancel.clone());
            (
                key,
                Arc::clone(&job.entry),
                job.reads.clone(),
                cancel,
                Arc::clone(&job.state),
            )
        };
        let result = match &reads {
            Reads::Plugin(source) => match inner.host.get() {
                Some(host) => read(host, source, &entry, &key.fields, &cancel),
                // There are no providers without a host.
                None => Ok(Vec::new()),
            },
            Reads::Message => {
                let files = inner
                    .files
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                messages::read(&entry, files.as_ref(), &cancel).map_err(|error| error.to_string())
            }
        };
        let mut jobs = inner.jobs();
        // Given up meanwhile: nobody waits, and another may have taken its place.
        if cancel.is_cancelled() {
            continue;
        }
        jobs.jobs.remove(&key);
        let (values, error) = match result {
            Ok(values) => (Some(values), None),
            // A message that cannot be read is tried again when it is next
            // shown, and nothing is said: its cells stay empty.
            Err(_) if matches!(reads, Reads::Message) => (None, None),
            Err(error) => {
                let error: Arc<str> = error.into();
                let none = key.fields.iter().map(|id| (id.clone(), None)).collect();
                (Some(none), Some(error))
            }
        };
        // Under the lock of the jobs, so that no request is made for what is
        // about to be known.
        if let Some(values) = values {
            inner
                .store
                .insert(key.file, &key.provider, values, error.clone());
        }
        state
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(&error);
        state.done.store(true, Ordering::Release);
    }
}

/// One `metadata.read`: a value or none for every field of `fields`.
fn read(
    host: &PluginHost,
    provider: &Provider,
    entry: &Entry,
    fields: &[String],
    cancel: &CancelToken,
) -> Result<Vec<(String, Option<FieldValue>)>, String> {
    let Location::Local(path) = &entry.location else {
        return Ok(fields.iter().map(|id| (id.clone(), None)).collect());
    };
    let folder = entry.is_dir_like();
    let params = ReadParams {
        id: provider.table.id.clone(),
        source: Source {
            id: SOURCE,
            name: entry.name.to_string_lossy().into_owned(),
            size: entry.size.filter(|_| !folder),
            path: path.to_str().map(str::to_owned),
        },
        modified: entry.modified.map(|time| {
            let (seconds, nanos) = lcmd_vfs::time::unix_parts(time);
            #[allow(clippy::cast_precision_loss)]
            let seconds = seconds as f64;
            seconds + f64::from(nanos) / 1e9
        }),
        folder,
        fields: fields.to_vec(),
    };
    let invalid = || {
        // Translators: {plugin} is the name of a plugin.
        gettext("The plugin “{plugin}” sent an answer that cannot be used")
            .fill(&[("plugin", &provider.plugin_name)])
    };
    let params = serde_json::to_value(params).map_err(|_| invalid())?;
    let contents = Arc::new(Contents {
        path: (entry.kind != EntryKind::Special && !folder).then(|| path.clone()),
        file: Mutex::default(),
    });
    let answer = host
        .open(&provider.plugin, metadata::READ, params, contents, cancel)
        .and_then(crate::plugins::Call::result)
        .map_err(|error| error.to_string())?;
    let reply: ReadReply = serde_json::from_value(answer).map_err(|_| invalid())?;
    // Only what was asked for, each checked; anything else is ignored.
    Ok(fields
        .iter()
        .map(|id| {
            let value = provider
                .table
                .fields
                .iter()
                .find(|field| field.id == *id)
                .and_then(|field| FieldValue::from_json(field.kind, reply.values.get(id)?));
            (id.clone(), value)
        })
        .collect())
}

/// The file as the plugin reads it with `read`; opened on first use.
struct Contents {
    path: Option<PathBuf>,
    file: Mutex<Option<File>>,
}

impl Callbacks for Contents {
    fn read(
        &self,
        source: u32,
        offset: u64,
        buffer: &mut [u8],
        _: &CancelToken,
    ) -> io::Result<usize> {
        let Some(path) = self.path.as_ref().filter(|_| source == SOURCE) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such source"));
        };
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if file.is_none() {
            *file = Some(open_regular(path)?);
        }
        let Some(file) = file.as_mut() else {
            return Err(io::ErrorKind::NotFound.into());
        };
        file.seek(SeekFrom::Start(offset))?;
        file.read(buffer)
    }
}

/// Opens a regular file; a FIFO or device that took its place is refused
/// without blocking.
pub(crate) fn open_regular(path: &std::path::Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let flags = i32::try_from(rustix::fs::OFlags::NONBLOCK.bits())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        options.custom_flags(flags);
    }
    let file = options.open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}
