use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use gtk::gdk_pixbuf::Pixbuf;
use gtk::gdk_pixbuf::prelude::*;
use lcmd_core::image::{self, PictureFormat};
use lcmd_core::{CancelToken, Location, VfsError, VfsRegistry};

use crate::viewer::pictures::{self, LoadError, door};
use lcmd_core::plugin_viewer::Provider;
use lcmd_core::plugin_viewer::read::{self as plugin_read, Failure, Input, Subject};

const DEFAULT_WORKERS: usize = 2;
const MAX_WORKERS: usize = 4;
const QUEUE_CAPACITY: usize = 64;
/// The longest a viewer plugin may take for one thumbnail.
const PLUGIN_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Members of archives and disk images larger than this keep their icon: a
/// thumbnail never reads more than this many bytes of one member.
pub const MAX_ARCHIVE_MEMBER_BYTES: u64 = 32 * 1024 * 1024;
/// lcmd's own cache of archive-member thumbnails is pruned (oldest first) when a
/// flavour's directory holds more than this many bytes or files.
const ARCHIVE_CACHE_MAX_BYTES: u64 = 200 * 1024 * 1024;
const ARCHIVE_CACHE_MAX_FILES: usize = 20_000;
/// The cache is also pruned after this many thumbnails written by a worker run.
const ARCHIVE_PRUNE_EVERY: u64 = 500;
/// Leftover temporary files older than this are removed by pruning.
const STALE_TEMPORARY: std::time::Duration = std::time::Duration::from_secs(3600);
static ARCHIVE_WRITES: AtomicU64 = AtomicU64::new(0);

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);
static THUMBNAIL_SERVICE: OnceLock<Result<ThumbnailService, std::io::Error>> = OnceLock::new();

/// The thumbnail sizes of the freedesktop thumbnail specification, each with its
/// own cache directory: a thumbnail is never larger than its flavour's edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flavour {
    /// 128 pixels.
    Normal,
    /// 256 pixels.
    Large,
    /// 512 pixels.
    XLarge,
}

const ALL_FLAVOURS: [Flavour; 3] = [Flavour::Normal, Flavour::Large, Flavour::XLarge];

impl Flavour {
    /// The smallest flavour whose thumbnails have at least `size` pixels (the
    /// largest one for bigger sizes).
    pub fn for_size(size: u32) -> Self {
        match size {
            0..=128 => Self::Normal,
            129..=256 => Self::Large,
            _ => Self::XLarge,
        }
    }

    /// The longest edge of a thumbnail of this flavour, in pixels.
    pub const fn limit(self) -> i32 {
        match self {
            Self::Normal => 128,
            Self::Large => 256,
            Self::XLarge => 512,
        }
    }

    /// Name of the flavour's directory in the cache.
    const fn directory(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Large => "large",
            Self::XLarge => "x-large",
        }
    }
}

/// Whether a cached thumbnail of this file (a `file:` address, or the key of an
/// archive member) that names no program may show the photo unturned: lcmd up to
/// 0.6 wrote such thumbnails, without the `Software` key and without applying the
/// Exif orientation. It is made again once, for the file types that carry one;
/// those of other programs that name none are made again too, to the same result.
fn may_lie_on_its_side(uri: &str) -> bool {
    let name = match uri.strip_prefix("lcmd-archive:") {
        // The location, then four fields of the files' sizes and times.
        Some(key) => key.rsplitn(5, '|').last().unwrap_or(key),
        None => uri,
    };
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        ["jpg", "jpeg", "jpe", "jfif", "tif", "tiff", "webp", "avif"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

#[derive(Clone, Debug)]
pub struct ThumbnailCache {
    root: PathBuf,
}

impl ThumbnailCache {
    pub fn new() -> Self {
        Self {
            root: lcmd_core::portable::subdir("cache/thumbnails")
                .unwrap_or_else(|| glib::user_cache_dir().join("thumbnails")),
        }
    }

    /// lcmd's own cache for members of archives and disk images
    /// (`$XDG_CACHE_HOME/lcmd/thumbnails`; `cache/archive-thumbnails` in the
    /// data folder of portable mode): other programs cannot validate the
    /// pseudo-URIs of members, so they never go into the shared freedesktop cache.
    pub fn archives() -> Self {
        Self {
            root: lcmd_core::portable::subdir("cache/archive-thumbnails")
                .unwrap_or_else(|| glib::user_cache_dir().join("lcmd").join("thumbnails")),
        }
    }

    #[cfg(test)]
    fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn thumbnail_path(&self, uri: &str, flavour: Flavour) -> PathBuf {
        self.root
            .join(flavour.directory())
            .join(format!("{}.png", md5(uri.as_bytes())))
    }

    pub fn valid_thumbnail(
        &self,
        uri: &str,
        modified: SystemTime,
        flavour: Flavour,
    ) -> Option<PathBuf> {
        let path = self.thumbnail_path(uri, flavour);
        let pixbuf = door::cached_thumbnail(&path).ok()?;
        let expected_mtime = unix_seconds(modified).to_string();
        if pixbuf.width() > flavour.limit()
            || pixbuf.height() > flavour.limit()
            || pixbuf.option("tEXt::Thumb::URI").as_deref() != Some(uri)
            || pixbuf.option("tEXt::Thumb::MTime").as_deref() != Some(&expected_mtime)
            || (pixbuf.option("tEXt::Software").is_none() && may_lie_on_its_side(uri))
        {
            return None;
        }
        Some(path)
    }
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThumbnailResult {
    Ready {
        id: u64,
        uri: String,
        path: PathBuf,
    },
    Failed {
        id: u64,
        uri: String,
        message: String,
    },
    Cancelled {
        id: u64,
        uri: String,
    },
    /// The member is not thumbnailed on purpose (too large, encrypted, needs a
    /// password, no stable identity): the icon stays, nothing is reported.
    Skipped {
        id: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbnailQueueError {
    Full,
    Closed,
    Cancelled,
}

#[derive(Clone)]
pub struct ThumbnailService {
    jobs: mpsc::SyncSender<Job>,
    /// Thumbnails of plugins have workers of their own: a slow plugin must not
    /// keep lcmd's own pictures waiting.
    plugin_jobs: mpsc::SyncSender<Job>,
}

enum JobSource {
    Local(PathBuf),
    Archive {
        registry: Arc<VfsRegistry>,
        location: Location,
        size: Option<u64>,
    },
}

struct Job {
    id: u64,
    source: JobSource,
    uri: String,
    modified: SystemTime,
    flavour: Flavour,
    cancel: CancelToken,
    results: mpsc::Sender<ThumbnailResult>,
    /// The viewer plugin that decodes the file; `None`: lcmd does.
    plugin: Option<Box<Provider>>,
    /// The saved settings of that plugin, whose pictures may differ with them.
    plugin_settings: String,
}

impl ThumbnailService {
    pub fn global() -> Result<&'static Self, &'static std::io::Error> {
        THUMBNAIL_SERVICE.get_or_init(Self::new).as_ref()
    }

    fn new() -> std::io::Result<Self> {
        let archives = ThumbnailCache::archives();
        let service = Self::with_caches(&ThumbnailCache::new(), &archives, DEFAULT_WORKERS)?;
        // Keep the archive cache bounded without delaying anything.
        let root = archives.root.clone();
        thread::Builder::new()
            .name("thumbnail-prune".into())
            .spawn(move || prune_cache(&root))?;
        Ok(service)
    }

    #[cfg(test)]
    fn with_cache(cache: &ThumbnailCache, workers: usize) -> std::io::Result<Self> {
        let archives = ThumbnailCache::with_root(cache.root.join("archives"));
        Self::with_caches(cache, &archives, workers)
    }

    fn with_caches(
        cache: &ThumbnailCache,
        archives: &ThumbnailCache,
        workers: usize,
    ) -> std::io::Result<Self> {
        let worker_count = workers.clamp(1, MAX_WORKERS);
        let queue = |name: &str| -> std::io::Result<mpsc::SyncSender<Job>> {
            let (jobs, receiver) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
            let receiver = Arc::new(Mutex::new(receiver));
            for index in 0..worker_count {
                let receiver = Arc::clone(&receiver);
                let cache = cache.clone();
                let archives = archives.clone();
                thread::Builder::new()
                    .name(format!("{name}-{index}"))
                    .spawn(move || worker_loop(&receiver, &cache, &archives))?;
            }
            Ok(jobs)
        };
        Ok(Self {
            jobs: queue("thumbnail")?,
            plugin_jobs: queue("thumbnail-plugin")?,
        })
    }

    pub fn request(
        &self,
        id: u64,
        source: PathBuf,
        modified: SystemTime,
        flavour: Flavour,
        cancel: CancelToken,
        results: mpsc::Sender<ThumbnailResult>,
    ) -> Result<(), ThumbnailQueueError> {
        if cancel.is_cancelled() {
            return Err(ThumbnailQueueError::Cancelled);
        }
        let uri = gio::File::for_path(&source).uri().to_string();
        self.submit(Job {
            id,
            source: JobSource::Local(source),
            uri,
            modified,
            flavour,
            cancel,
            results,
            plugin: None,
            plugin_settings: String::new(),
        })
    }

    /// Requests the thumbnail of a member of an archive or disk image: the worker
    /// reads it through `registry` (never prompting for a password), up to
    /// [`MAX_ARCHIVE_MEMBER_BYTES`], and caches it in lcmd's own cache.
    #[allow(clippy::too_many_arguments)]
    pub fn request_archive_member(
        &self,
        id: u64,
        registry: Arc<VfsRegistry>,
        location: Location,
        size: Option<u64>,
        modified: Option<SystemTime>,
        flavour: Flavour,
        cancel: CancelToken,
        results: mpsc::Sender<ThumbnailResult>,
    ) -> Result<(), ThumbnailQueueError> {
        if cancel.is_cancelled() {
            return Err(ThumbnailQueueError::Cancelled);
        }
        self.submit(Job {
            id,
            uri: location.to_string(),
            source: JobSource::Archive {
                registry,
                location,
                size,
            },
            modified: modified.unwrap_or(UNIX_EPOCH),
            flavour,
            cancel,
            results,
            plugin: None,
            plugin_settings: String::new(),
        })
    }

    /// Requests the thumbnail that the viewer plugin `provider` makes of a
    /// local file, or of a member of an archive read through `registry`. It
    /// goes into lcmd's own cache: other programs do not know the plugin.
    #[allow(clippy::too_many_arguments)]
    pub fn request_plugin(
        &self,
        id: u64,
        provider: Provider,
        registry: Option<Arc<VfsRegistry>>,
        location: Location,
        size: Option<u64>,
        modified: Option<SystemTime>,
        flavour: Flavour,
        cancel: CancelToken,
        results: mpsc::Sender<ThumbnailResult>,
    ) -> Result<(), ThumbnailQueueError> {
        if cancel.is_cancelled() {
            return Err(ThumbnailQueueError::Cancelled);
        }
        let (uri, source) = match (&location, registry) {
            (Location::Local(path), _) => (
                gio::File::for_path(path).uri().to_string(),
                JobSource::Local(path.clone()),
            ),
            (_, Some(registry)) => (
                location.to_string(),
                JobSource::Archive {
                    registry,
                    location,
                    size,
                },
            ),
            _ => return Err(ThumbnailQueueError::Cancelled),
        };
        self.submit(Job {
            id,
            uri,
            source,
            modified: modified.unwrap_or(UNIX_EPOCH),
            flavour,
            cancel,
            results,
            plugin_settings: crate::plugins::settings_mark(&provider.plugin),
            plugin: Some(Box::new(provider)),
        })
    }

    fn submit(&self, job: Job) -> Result<(), ThumbnailQueueError> {
        let queue = if job.plugin.is_some() {
            &self.plugin_jobs
        } else {
            &self.jobs
        };
        queue.try_send(job).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => ThumbnailQueueError::Full,
            mpsc::TrySendError::Disconnected(_) => ThumbnailQueueError::Closed,
        })
    }
}

fn worker_loop(
    receiver: &Mutex<mpsc::Receiver<Job>>,
    cache: &ThumbnailCache,
    archives: &ThumbnailCache,
) {
    loop {
        let job = {
            let receiver = receiver
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            receiver.recv()
        };
        let Ok(job) = job else {
            break;
        };
        let result = match (&job.plugin, &job.source) {
            (Some(provider), _) => generate_plugin(archives, &job, provider),
            (None, JobSource::Local(_)) => generate(cache, &job),
            (None, JobSource::Archive { .. }) => generate_archive_member(archives, &job),
        };
        let _ = job.results.send(result);
    }
}

fn generate(cache: &ThumbnailCache, job: &Job) -> ThumbnailResult {
    if job.cancel.is_cancelled() {
        return ThumbnailResult::Cancelled {
            id: job.id,
            uri: job.uri.clone(),
        };
    }
    if let Some(path) = cache.valid_thumbnail(&job.uri, job.modified, job.flavour) {
        return ThumbnailResult::Ready {
            id: job.id,
            uri: job.uri.clone(),
            path,
        };
    }
    let JobSource::Local(source) = &job.source else {
        return ThumbnailResult::Skipped { id: job.id };
    };
    if failed_before(&job.uri, job.modified) {
        return ThumbnailResult::Skipped { id: job.id };
    }
    let path = cache.thumbnail_path(&job.uri, job.flavour);
    let result = generate_thumbnail(&path, &job.uri, job.modified, &job.cancel, || {
        load_scaled(source, &job.cancel, job.flavour.limit())
    });
    let result = remember_failure(&job.uri, job.modified, result);
    finish(job, path, result)
}

fn finish(
    job: &Job,
    path: PathBuf,
    result: Result<(), ThumbnailGenerationError>,
) -> ThumbnailResult {
    match result {
        Ok(()) => ThumbnailResult::Ready {
            id: job.id,
            uri: job.uri.clone(),
            path,
        },
        Err(ThumbnailGenerationError::Cancelled) => ThumbnailResult::Cancelled {
            id: job.id,
            uri: job.uri.clone(),
        },
        Err(ThumbnailGenerationError::Skipped) => ThumbnailResult::Skipped { id: job.id },
        Err(
            ThumbnailGenerationError::Failed(message)
            | ThumbnailGenerationError::Undecodable(message),
        ) => ThumbnailResult::Failed {
            id: job.id,
            uri: job.uri.clone(),
            message,
        },
    }
}

/// The files that could not be decoded, by address and time of change: a tile
/// that comes into view again keeps its icon without another try. Kept while
/// lcmd runs, as a decoder may be installed later.
static FAILURES: Mutex<BTreeSet<(String, u64)>> = Mutex::new(BTreeSet::new());
const MAX_FAILURES: usize = 10_000;

fn failed_before(uri: &str, modified: SystemTime) -> bool {
    FAILURES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&(uri.to_owned(), unix_seconds(modified)))
}

fn remember_failure(
    uri: &str,
    modified: SystemTime,
    result: Result<(), ThumbnailGenerationError>,
) -> Result<(), ThumbnailGenerationError> {
    if matches!(result, Err(ThumbnailGenerationError::Undecodable(_))) {
        let mut failures = FAILURES.lock().unwrap_or_else(PoisonError::into_inner);
        if failures.len() >= MAX_FAILURES {
            failures.clear();
        }
        failures.insert((uri.to_owned(), unix_seconds(modified)));
    }
    result
}

enum ThumbnailGenerationError {
    Cancelled,
    /// Not thumbnailed on purpose (see [`ThumbnailResult::Skipped`]).
    Skipped,
    /// The decoder refused the bytes: trying again would end the same way.
    Undecodable(String),
    Failed(String),
}

/// The pseudo-URI that identifies a member of an archive in lcmd's own cache: the
/// whole path through the containers plus the size and modification time of the
/// outermost container file and of the member, so a changed image or member
/// gets a new cache entry. `None` when the outermost container is not a local
/// file (no stable identity).
fn archive_key(
    location: &Location,
    member_size: Option<u64>,
    modified: SystemTime,
) -> Option<String> {
    let mut root = location;
    while let Location::Archive { container, .. } = root {
        root = container;
    }
    let Location::Local(path) = root else {
        return None;
    };
    let metadata = fs::metadata(path).ok()?;
    let container_modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    Some(format!(
        "lcmd-archive:{location}|{}|{container_modified}|{}|{}",
        metadata.len(),
        member_size.map_or_else(String::new, |size| size.to_string()),
        unix_seconds(modified),
    ))
}

/// Whether reading `location` could involve a password: the member is flagged
/// encrypted, or a password was given for one of its containers (then every
/// member is read with it). Such members never get a thumbnail, so nothing of an
/// encrypted source is written to disk.
fn involves_password(registry: &VfsRegistry, location: &Location) -> bool {
    let archives = registry.archives();
    if archives.is_encrypted_member(location) {
        return true;
    }
    let mut current = location;
    while let Location::Archive { container, .. } = current {
        if archives.password_for(container).is_some() {
            return true;
        }
        current = container;
    }
    false
}

fn generate_archive_member(cache: &ThumbnailCache, job: &Job) -> ThumbnailResult {
    let JobSource::Archive {
        registry,
        location,
        size,
    } = &job.source
    else {
        return ThumbnailResult::Skipped { id: job.id };
    };
    if job.cancel.is_cancelled() {
        return ThumbnailResult::Cancelled {
            id: job.id,
            uri: job.uri.clone(),
        };
    }
    if size.is_some_and(|size| size > MAX_ARCHIVE_MEMBER_BYTES)
        || involves_password(registry, location)
    {
        return ThumbnailResult::Skipped { id: job.id };
    }
    let Some(key) = archive_key(location, *size, job.modified) else {
        return ThumbnailResult::Skipped { id: job.id };
    };
    if let Some(path) = cache.valid_thumbnail(&key, job.modified, job.flavour) {
        touch(&path);
        return ThumbnailResult::Ready {
            id: job.id,
            uri: job.uri.clone(),
            path,
        };
    }
    if failed_before(&key, job.modified) {
        return ThumbnailResult::Skipped { id: job.id };
    }
    let path = cache.thumbnail_path(&key, job.flavour);
    let result = generate_thumbnail(&path, &key, job.modified, &job.cancel, || {
        let reader = registry
            .resolve(location)
            .open_read_with_cancel(location, &job.cancel)
            .map_err(|error| match error {
                VfsError::Cancelled => ThumbnailGenerationError::Cancelled,
                // Never prompt: an encrypted member simply keeps its icon.
                VfsError::Password(_) => ThumbnailGenerationError::Skipped,
                error => ThumbnailGenerationError::Failed(error.to_string()),
            })?;
        // Opening listed the archive if its index was not cached yet (an
        // encrypted volume of a disk image may open with a key kept for the
        // session, without any password): check again before reading.
        if involves_password(registry, location) {
            return Err(ThumbnailGenerationError::Skipped);
        }
        load_scaled_reader(
            reader,
            &lcmd_core::location::location_name(location).unwrap_or_default(),
            &job.cancel,
            Some(MAX_ARCHIVE_MEMBER_BYTES),
            job.flavour.limit(),
        )
    });
    let result = remember_failure(&key, job.modified, result);
    if result.is_ok()
        && ARCHIVE_WRITES.fetch_add(1, Ordering::Relaxed) % ARCHIVE_PRUNE_EVERY
            == ARCHIVE_PRUNE_EVERY - 1
    {
        prune_cache(&cache.root);
    }
    finish(job, path, result)
}

/// A thumbnail of a viewer plugin, for a local file or a member of an
/// archive. Members follow the rules of those lcmd decodes: a size limit and
/// nothing of encrypted sources.
fn generate_plugin(cache: &ThumbnailCache, job: &Job, provider: &Provider) -> ThumbnailResult {
    let skipped = ThumbnailResult::Skipped { id: job.id };
    if job.cancel.is_cancelled() {
        return ThumbnailResult::Cancelled {
            id: job.id,
            uri: job.uri.clone(),
        };
    }
    let viewers = crate::plugins::viewers::viewers();
    // The plugin was turned off meanwhile.
    if viewers.host_of(provider).is_none() {
        return skipped;
    }
    let key = match &job.source {
        JobSource::Local(_) => Some(job.uri.clone()),
        JobSource::Archive {
            registry,
            location,
            size,
        } => {
            if size.is_some_and(|size| size > MAX_ARCHIVE_MEMBER_BYTES)
                || involves_password(registry, location)
            {
                return skipped;
            }
            archive_key(location, *size, job.modified)
        }
    };
    let Some(key) = key else {
        return skipped;
    };
    let mut key = format!("lcmd-plugin:{}:{}:{key}", provider.key(), provider.version);
    if !job.plugin_settings.is_empty() {
        key = format!("{key}:{}", md5(job.plugin_settings.as_bytes()));
    }
    if let Some(path) = cache.valid_thumbnail(&key, job.modified, job.flavour) {
        touch(&path);
        return ThumbnailResult::Ready {
            id: job.id,
            uri: job.uri.clone(),
            path,
        };
    }
    if failed_before(&key, job.modified) {
        return skipped;
    }
    let path = cache.thumbnail_path(&key, job.flavour);
    let result = generate_thumbnail(&path, &key, job.modified, &job.cancel, || {
        load_from_plugin(job, provider)
    });
    let result = remember_failure(&key, job.modified, result);
    if result.is_ok()
        && ARCHIVE_WRITES.fetch_add(1, Ordering::Relaxed) % ARCHIVE_PRUNE_EVERY
            == ARCHIVE_PRUNE_EVERY - 1
    {
        prune_cache(&cache.root);
    }
    finish(job, path, result)
}

fn load_from_plugin(job: &Job, provider: &Provider) -> Result<Pixbuf, ThumbnailGenerationError> {
    let failed = |error: std::io::Error| ThumbnailGenerationError::Failed(error.to_string());
    let (name, input) = match &job.source {
        JobSource::Local(path) => {
            if !fs::metadata(path).map_err(failed)?.is_file() {
                return Err(ThumbnailGenerationError::Skipped);
            }
            let name = path.file_name().unwrap_or_default();
            (
                name.to_string_lossy().into_owned(),
                Input::File {
                    path: path.clone(),
                    tell_path: true,
                },
            )
        }
        JobSource::Archive {
            registry, location, ..
        } => {
            let reader = registry
                .resolve(location)
                .open_read_with_cancel(location, &job.cancel)
                .map_err(|error| match error {
                    VfsError::Cancelled => ThumbnailGenerationError::Cancelled,
                    VfsError::Password(_) => ThumbnailGenerationError::Skipped,
                    error => ThumbnailGenerationError::Failed(error.to_string()),
                })?;
            if involves_password(registry, location) {
                return Err(ThumbnailGenerationError::Skipped);
            }
            let mut chunks = Chunks {
                source: reader,
                buffer: vec![0; 64 * 1024].into_boxed_slice(),
                cancel: &job.cancel,
                total: 0,
                limit: Some(MAX_ARCHIVE_MEMBER_BYTES),
            };
            let mut bytes = Vec::new();
            while let Some(chunk) = chunks.next()? {
                bytes.extend_from_slice(chunk);
            }
            let name = lcmd_core::location::location_name(location).unwrap_or_default();
            (
                name.to_string_lossy().into_owned(),
                Input::Bytes(bytes.into()),
            )
        }
    };
    let edge = u32::try_from(job.flavour.limit()).unwrap_or(128);
    let picture = plugin_read::picture(
        crate::plugins::viewers::viewers(),
        provider,
        &Subject { name, input },
        Some(edge),
        Some(PLUGIN_TIME_LIMIT),
        &job.cancel,
    )
    .map_err(|failure| match failure {
        Failure::Cancelled => ThumbnailGenerationError::Cancelled,
        Failure::Message(message) => ThumbnailGenerationError::Undecodable(message),
    })?;
    pictures::from_plugin(picture, Some(edge))
        .map(pictures::pixbuf_of)
        .map_err(|error| ThumbnailGenerationError::Undecodable(error.to_string()))
}

/// Marks a cached thumbnail as recently used (pruning removes the least recently
/// used first). Best effort.
fn touch(path: &Path) {
    if let Ok(file) = OpenOptions::new().append(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// Removes the oldest thumbnails of `root` while it holds more than
/// [`ARCHIVE_CACHE_MAX_FILES`] files or [`ARCHIVE_CACHE_MAX_BYTES`] bytes, and
/// stale temporary files.
fn prune_cache(root: &Path) {
    // The limits apply to every flavour's directory on its own.
    for flavour in ALL_FLAVOURS {
        prune_directory(
            &root.join(flavour.directory()),
            ARCHIVE_CACHE_MAX_BYTES,
            ARCHIVE_CACHE_MAX_FILES,
            SystemTime::now(),
        );
    }
}

fn prune_directory(directory: &Path, max_bytes: u64, max_files: usize, now: SystemTime) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "tmp") {
            if now
                .duration_since(modified)
                .is_ok_and(|age| age > STALE_TEMPORARY)
            {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        files.push((modified, metadata.len(), path));
    }
    let mut bytes: u64 = files.iter().map(|(_, size, _)| size).sum();
    let mut count = files.len();
    if bytes <= max_bytes && count <= max_files {
        return;
    }
    files.sort();
    for (_, size, path) in files {
        if bytes <= max_bytes && count <= max_files {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            bytes = bytes.saturating_sub(size);
            count -= 1;
        }
    }
}

fn generate_thumbnail(
    target: &Path,
    uri: &str,
    modified: SystemTime,
    cancel: &CancelToken,
    load: impl FnOnce() -> Result<Pixbuf, ThumbnailGenerationError>,
) -> Result<(), ThumbnailGenerationError> {
    if cancel.is_cancelled() {
        return Err(ThumbnailGenerationError::Cancelled);
    }
    let directory = target
        .parent()
        .ok_or_else(|| ThumbnailGenerationError::Failed("invalid cache path".into()))?;
    create_cache_directory(directory)
        .map_err(|error| ThumbnailGenerationError::Failed(error.to_string()))?;

    let pixbuf = load()?;

    let temporary = temporary_path(target);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&temporary)
        .map_err(|error| ThumbnailGenerationError::Failed(error.to_string()))?;
    let modified = unix_seconds(modified).to_string();
    let saved = pixbuf.savev(
        &temporary,
        "png",
        &[
            ("tEXt::Software", "lcmd"),
            ("tEXt::Thumb::URI", uri),
            ("tEXt::Thumb::MTime", modified.as_str()),
        ],
    );
    if let Err(error) = saved {
        let _ = fs::remove_file(&temporary);
        return Err(ThumbnailGenerationError::Failed(error.to_string()));
    }
    if cancel.is_cancelled() {
        let _ = fs::remove_file(&temporary);
        return Err(ThumbnailGenerationError::Cancelled);
    }
    #[cfg(windows)]
    if target.exists()
        && let Err(error) = fs::remove_file(target)
    {
        let _ = fs::remove_file(&temporary);
        return Err(ThumbnailGenerationError::Failed(error.to_string()));
    }
    fs::rename(&temporary, target).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        ThumbnailGenerationError::Failed(error.to_string())
    })?;
    Ok(())
}

fn create_cache_directory(directory: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)
}

fn load_scaled(
    source: &Path,
    cancel: &CancelToken,
    limit: i32,
) -> Result<Pixbuf, ThumbnailGenerationError> {
    let metadata = fs::metadata(source)
        .map_err(|error| ThumbnailGenerationError::Failed(error.to_string()))?;
    if !metadata.is_file() {
        return Err(ThumbnailGenerationError::Failed(
            "thumbnail source is not a regular file".into(),
        ));
    }
    let name = source.file_name().unwrap_or_default();
    let source =
        File::open(source).map_err(|error| ThumbnailGenerationError::Failed(error.to_string()))?;
    load_scaled_reader(source, name, cancel, None, limit)
}

/// Decodes an image from `source` with the same decoders as the viewer, scaled
/// down (while decoding, where the decoder can) to at most `edge` pixels; `name`
/// is a hint for its format. With a byte `limit`, a source that has more bytes
/// is [`ThumbnailGenerationError::Skipped`].
fn load_scaled_reader(
    source: impl Read,
    name: &OsStr,
    cancel: &CancelToken,
    limit: Option<u64>,
    edge: i32,
) -> Result<Pixbuf, ThumbnailGenerationError> {
    let mut source = Chunks {
        source,
        buffer: vec![0; 64 * 1024].into_boxed_slice(),
        cancel,
        total: 0,
        limit,
    };
    let mut start = Vec::new();
    while start.len() < SNIFFED_BYTES {
        match source.next()? {
            Some(chunk) => start.extend_from_slice(chunk),
            None => break,
        }
    }
    match image::recognise(&start, name) {
        Some(format) if !pictures::has_decoder(format) => Err(ThumbnailGenerationError::Skipped),
        Some(format) if format.is_decoded_here() || format == PictureFormat::Svg => {
            // Decoded in one piece.
            source.limit = Some(limit.map_or(image::MAX_FILE_BYTES, |limit| {
                limit.min(image::MAX_FILE_BYTES)
            }));
            while let Some(chunk) = source.next()? {
                start.extend_from_slice(chunk);
            }
            match pictures::small(&start, format, edge, cancel) {
                Ok(pixbuf) => Ok(pixbuf),
                Err(LoadError::Cancelled) => Err(ThumbnailGenerationError::Cancelled),
                // A variant that a loader of the system may know.
                Err(LoadError::NoDecoder { .. }) => stream(&start, &mut source, edge, Some(format)),
                Err(error) => Err(ThumbnailGenerationError::Undecodable(error.to_string())),
            }
        }
        format => stream(&start, &mut source, edge, format),
    }
}

/// How much of a file is read to tell its format.
const SNIFFED_BYTES: usize = 4096;

/// Reads a source in pieces, up to a limit, until it is cancelled.
struct Chunks<'a, R> {
    source: R,
    buffer: Box<[u8]>,
    cancel: &'a CancelToken,
    total: u64,
    limit: Option<u64>,
}

impl<R: Read> Chunks<'_, R> {
    fn next(&mut self) -> Result<Option<&[u8]>, ThumbnailGenerationError> {
        if self.cancel.is_cancelled() {
            return Err(ThumbnailGenerationError::Cancelled);
        }
        let read = self
            .source
            .read(&mut self.buffer)
            .map_err(|error| ThumbnailGenerationError::Failed(error.to_string()))?;
        self.total += read as u64;
        if self.limit.is_some_and(|limit| self.total > limit) {
            return Err(ThumbnailGenerationError::Skipped);
        }
        Ok((read > 0).then(|| &self.buffer[..read]))
    }
}

/// Feeds `start` and the rest of `source` to a loader of the system; a photo is
/// turned upright after it is scaled.
fn stream(
    start: &[u8],
    source: &mut Chunks<'_, impl Read>,
    edge: i32,
    format: Option<PictureFormat>,
) -> Result<Pixbuf, ThumbnailGenerationError> {
    let undecodable = |error: glib::Error| ThumbnailGenerationError::Undecodable(error.to_string());
    let mut loader = format
        .map_or_else(|| door::Loader::for_other(start), door::Loader::new)
        .map_err(undecodable)?;
    loader.scale(move |width, height| fit_size(width, height, edge));
    loader.write(start).map_err(undecodable)?;
    while let Some(chunk) = source.next()? {
        loader.write(chunk).map_err(undecodable)?;
    }
    if source.cancel.is_cancelled() {
        return Err(ThumbnailGenerationError::Cancelled);
    }
    let pixbuf = loader.finish().map_err(undecodable)?;
    Ok(match format {
        Some(format) => pictures::upright(pixbuf, format),
        None => pixbuf,
    })
}

fn fit_size(width: i32, height: i32, edge: i32) -> (i32, i32) {
    let limit = u64::try_from(edge.max(1)).unwrap_or(128);
    let width = u64::try_from(width.max(1)).unwrap_or(1);
    let height = u64::try_from(height.max(1)).unwrap_or(1);
    if width <= limit && height <= limit {
        return (
            i32::try_from(width).unwrap_or(1),
            i32::try_from(height).unwrap_or(1),
        );
    }
    let (width, height) = if width >= height {
        (limit, (height * limit / width).max(1))
    } else {
        ((width * limit / height).max(1), limit)
    };
    (
        i32::try_from(width).unwrap_or(edge),
        i32::try_from(height).unwrap_or(edge),
    )
}

fn temporary_path(target: &Path) -> PathBuf {
    let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(
        ".{}.{}.{}.tmp",
        target.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        sequence
    ))
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn md5(bytes: &[u8]) -> String {
    let mut checksum =
        glib::Checksum::new(glib::ChecksumType::Md5).expect("GLib always provides MD5 checksums");
    checksum.update(bytes);
    checksum
        .string()
        .expect("MD5 checksum should have a string representation")
}

#[cfg(test)]
mod tests {
    use crate::tests::patience::PATIENCE;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "lcmd-thumbnails-{}-{}",
                std::process::id(),
                NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cache_path_uses_freedesktop_uri_md5_and_normal_size() {
        let cache = ThumbnailCache::with_root("/cache/thumbnails");
        assert_eq!(
            cache.thumbnail_path("file:///home/alice/picture.png", Flavour::Normal),
            PathBuf::from("/cache/thumbnails/normal/f394c9f9af22c2e9f4cb8fff770a17bf.png")
        );
        assert_eq!(
            cache.thumbnail_path("file:///home/alice/picture.png", Flavour::Large),
            PathBuf::from("/cache/thumbnails/large/f394c9f9af22c2e9f4cb8fff770a17bf.png")
        );
        assert_eq!(
            cache.thumbnail_path("file:///home/alice/picture.png", Flavour::XLarge),
            PathBuf::from("/cache/thumbnails/x-large/f394c9f9af22c2e9f4cb8fff770a17bf.png")
        );
    }

    #[test]
    fn fit_size_preserves_aspect_ratio_and_never_upscales() {
        assert_eq!(fit_size(400, 100, 128), (128, 32));
        assert_eq!(fit_size(100, 400, 128), (32, 128));
        assert_eq!(fit_size(32, 16, 128), (32, 16));
        assert_eq!(fit_size(400, 100, 256), (256, 64));
        assert_eq!(fit_size(1000, 2000, 512), (256, 512));
        assert_eq!(fit_size(300, 200, 512), (300, 200));
    }

    #[test]
    fn the_flavour_is_the_smallest_one_that_is_sharp_enough() {
        for (size, flavour) in [
            (48, Flavour::Normal),
            (128, Flavour::Normal),
            (129, Flavour::Large),
            (160, Flavour::Large),
            (256, Flavour::Large),
            (384, Flavour::XLarge),
            (512, Flavour::XLarge),
            (4000, Flavour::XLarge),
        ] {
            assert_eq!(Flavour::for_size(size), flavour, "{size}");
        }
        for size in lcmd_core::THUMBNAIL_SIZES {
            assert!(
                u32::try_from(Flavour::for_size(size).limit()).unwrap() >= size,
                "{size}"
            );
        }
    }

    #[test]
    fn generated_thumbnail_has_spec_metadata_and_invalidates_on_mtime_change() {
        let directory = TestDirectory::new();
        let source = directory.path().join("source.png");
        let pixbuf = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 32, 16).unwrap();
        pixbuf.fill(0x3366_ccff);
        pixbuf.savev(&source, "png", &[]).unwrap();
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        let cache = ThumbnailCache::with_root(directory.path().join("cache").join("thumbnails"));
        let service = ThumbnailService::with_cache(&cache, 1).unwrap();
        let (sender, receiver) = mpsc::channel();

        service
            .request(
                7,
                source.clone(),
                modified,
                Flavour::Normal,
                CancelToken::default(),
                sender,
            )
            .unwrap();
        let result = receiver.recv_timeout(PATIENCE).unwrap();
        let ThumbnailResult::Ready { uri, path, .. } = result else {
            panic!("thumbnail generation failed: {result:?}");
        };
        assert!(
            cache
                .valid_thumbnail(&uri, modified, Flavour::Normal)
                .is_some()
        );
        assert!(
            cache
                .valid_thumbnail(&uri, modified + Duration::from_secs(1), Flavour::Normal)
                .is_none()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        let thumbnail = Pixbuf::from_file(path).unwrap();
        assert!(thumbnail.width() <= 128);
        assert!(thumbnail.height() <= 128);
        assert_eq!(thumbnail.width(), thumbnail.height() * 2);

        let (sender, receiver) = mpsc::channel();
        service
            .request(
                8,
                source,
                modified,
                Flavour::Normal,
                CancelToken::default(),
                sender,
            )
            .unwrap();
        assert!(matches!(
            receiver.recv_timeout(PATIENCE).unwrap(),
            ThumbnailResult::Ready { path, .. } if path == cache.thumbnail_path(&uri, Flavour::Normal)
        ));
    }

    fn request_local(
        service: &ThumbnailService,
        source: &Path,
        modified: SystemTime,
        flavour: Flavour,
    ) -> PathBuf {
        let (sender, receiver) = mpsc::channel();
        service
            .request(
                1,
                source.to_owned(),
                modified,
                flavour,
                CancelToken::default(),
                sender,
            )
            .unwrap();
        match receiver.recv_timeout(PATIENCE).unwrap() {
            ThumbnailResult::Ready { path, .. } => path,
            other => panic!("thumbnail generation failed: {other:?}"),
        }
    }

    #[test]
    fn flavours_are_sharper_cached_apart_and_never_replace_each_other() {
        let directory = TestDirectory::new();
        let source = directory.path().join("big.png");
        std::fs::write(&source, png_bytes(900, 600)).unwrap();
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        let cache = ThumbnailCache::with_root(directory.path().join("cache").join("thumbnails"));
        let service = ThumbnailService::with_cache(&cache, 1).unwrap();

        let normal = request_local(&service, &source, modified, Flavour::Normal);
        let large = request_local(&service, &source, modified, Flavour::Large);
        let xlarge = request_local(&service, &source, modified, Flavour::XLarge);
        let edges = |path: &Path| {
            let pixbuf = Pixbuf::from_file(path).unwrap();
            (pixbuf.width(), pixbuf.height())
        };
        assert_eq!(edges(&normal), (128, 85));
        assert_eq!(edges(&large), (256, 170));
        assert_eq!(edges(&xlarge), (512, 341));
        assert!(normal.starts_with(cache.root.join("normal")));
        assert!(large.starts_with(cache.root.join("large")));
        assert!(xlarge.starts_with(cache.root.join("x-large")));

        // Asking again, in any order, reads the cache: nothing is rewritten.
        let written = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        let before = [&normal, &large, &xlarge].map(|path| written(path));
        std::thread::sleep(Duration::from_millis(30));
        for flavour in [Flavour::XLarge, Flavour::Normal, Flavour::Large] {
            request_local(&service, &source, modified, flavour);
        }
        assert_eq!(before, [&normal, &large, &xlarge].map(|path| written(path)));

        // A thumbnail too big for its flavour (another program's, a changed
        // flavour size) is not valid for it.
        let uri = gio::File::for_path(&source).uri().to_string();
        assert!(
            cache
                .valid_thumbnail(&uri, modified, Flavour::Large)
                .is_some()
        );
        fs::copy(&large, &normal).unwrap();
        assert!(
            cache
                .valid_thumbnail(&uri, modified, Flavour::Normal)
                .is_none()
        );
    }

    #[test]
    fn archive_members_get_the_requested_flavour() {
        let directory = TestDirectory::new();
        let zip = directory.path().join("photos.zip");
        let data = png_bytes(1000, 500);
        zip_with_png(&zip, "photo.png", &data);
        let shared = ThumbnailCache::with_root(directory.path().join("shared"));
        let own = ThumbnailCache::with_root(directory.path().join("own"));
        let service = ThumbnailService::with_caches(&shared, &own, 1).unwrap();
        let registry = Arc::new(VfsRegistry::default());
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        for (flavour, edge, directory_name) in [
            (Flavour::Normal, 128, "normal"),
            (Flavour::Large, 256, "large"),
            (Flavour::XLarge, 512, "x-large"),
        ] {
            let (sender, receiver) = mpsc::channel();
            service
                .request_archive_member(
                    1,
                    Arc::clone(&registry),
                    member(&zip, "photo.png"),
                    Some(data.len() as u64),
                    Some(modified),
                    flavour,
                    CancelToken::default(),
                    sender,
                )
                .unwrap();
            let ThumbnailResult::Ready { path, .. } = receiver.recv_timeout(PATIENCE).unwrap()
            else {
                panic!("member thumbnail failed");
            };
            assert!(path.starts_with(directory.path().join("own").join(directory_name)));
            let pixbuf = Pixbuf::from_file(&path).unwrap();
            assert_eq!((pixbuf.width(), pixbuf.height()), (edge, edge / 2));
        }
    }

    #[test]
    fn cancelled_requests_are_not_queued() {
        let directory = TestDirectory::new();
        let service =
            ThumbnailService::with_cache(&ThumbnailCache::with_root(directory.path()), 1).unwrap();
        let (sender, _) = mpsc::channel();
        let token = CancelToken::default();
        token.cancel();

        assert_eq!(
            service.request(
                1,
                directory.path().join("image.png"),
                SystemTime::now(),
                Flavour::Normal,
                token,
                sender,
            ),
            Err(ThumbnailQueueError::Cancelled)
        );
    }

    #[test]
    fn generates_fifty_thumbnails_within_three_seconds() {
        let directory = TestDirectory::new();
        let cache = ThumbnailCache::with_root(directory.path().join("cache").join("thumbnails"));
        let service = ThumbnailService::with_cache(&cache, 2).unwrap();
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        let (sender, receiver) = mpsc::channel();

        let mut sources = Vec::new();
        for id in 0..50 {
            let source = directory.path().join(format!("{id}.png"));
            let pixbuf = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 32, 16).unwrap();
            pixbuf.fill(0x3366_ccff);
            pixbuf.savev(&source, "png", &[]).unwrap();
            sources.push(source);
        }
        let started = Instant::now();
        for (id, source) in sources.into_iter().enumerate() {
            service
                .request(
                    u64::try_from(id).unwrap(),
                    source,
                    modified,
                    Flavour::Normal,
                    CancelToken::default(),
                    sender.clone(),
                )
                .unwrap();
        }

        for _ in 0..50 {
            let remaining = Duration::from_secs(3).saturating_sub(started.elapsed());
            assert!(matches!(
                receiver.recv_timeout(remaining).unwrap(),
                ThumbnailResult::Ready { .. }
            ));
        }
        assert!(started.elapsed() <= Duration::from_secs(3));
    }

    #[test]
    fn photos_are_upright_in_thumbnails_of_files_and_members() {
        let directory = TestDirectory::new();
        let fixtures = crate::tests::turned::fixtures();
        let zip = directory.path().join("photos.zip");
        crate::tests::test_input::write_zip(&zip, &fixtures);
        let shared = ThumbnailCache::with_root(directory.path().join("shared"));
        let own = ThumbnailCache::with_root(directory.path().join("own"));
        let service = ThumbnailService::with_caches(&shared, &own, 1).unwrap();
        let registry = Arc::new(VfsRegistry::default());
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        let upright = |path: &Path, what: &str| {
            let pixbuf = Pixbuf::from_file(path).unwrap();
            assert_eq!((pixbuf.width(), pixbuf.height()), (48, 32), "{what}");
            let texture = gtk::gdk::Texture::for_pixbuf(&pixbuf);
            assert_eq!(crate::tests::turned::quarters(&texture), "RGBW", "{what}");
        };
        for (name, bytes) in &fixtures {
            let source = directory.path().join(name);
            fs::write(&source, bytes).unwrap();
            let path = request_local(&service, &source, modified, Flavour::Normal);
            upright(&path, name);
            let result = archive_request(
                &service,
                &registry,
                member(&zip, name),
                bytes.len() as u64,
                modified,
            );
            let ThumbnailResult::Ready { path, .. } = result else {
                panic!("{name} in the archive: {result:?}");
            };
            upright(&path, name);
        }
    }

    /// A photo with colour profile data in two well-formed segments, from the
    /// file to the cached thumbnail.
    #[test]
    fn a_photo_with_a_profile_in_several_segments_has_a_thumbnail() {
        let directory = TestDirectory::new();
        let photo = crate::tests::turned::fixtures()[5].1;
        let part = |number: u8| {
            let content = [b"ICC_PROFILE\0", &[number, 2][..], &[0; 40]].concat();
            let length = u16::try_from(content.len() + 2).unwrap().to_be_bytes();
            [&[0xff, 0xe2], &length[..], &content].concat()
        };
        let with_profile = [&photo[..2], &part(1), &part(2), &photo[2..]].concat();
        let cache = ThumbnailCache::with_root(directory.path().join("cache"));
        let service = ThumbnailService::with_cache(&cache, 1).unwrap();
        let [plain, profile] =
            [("plain.jpg", photo), ("profile.jpg", &with_profile)].map(|(name, bytes)| {
                let source = directory.path().join(name);
                fs::write(&source, bytes).unwrap();
                let path = request_local(&service, &source, UNIX_EPOCH, Flavour::Normal);
                Pixbuf::from_file(path).unwrap()
            });
        assert_eq!((profile.width(), profile.height()), (48, 32));
        // The data is no profile: nothing can apply it.
        assert_eq!(profile.read_pixel_bytes(), plain.read_pixel_bytes());
        assert_eq!(
            crate::tests::turned::quarters(&gtk::gdk::Texture::for_pixbuf(&profile)),
            "RGBW"
        );
    }

    #[test]
    fn a_cached_thumbnail_that_is_no_png_is_made_again() {
        let directory = TestDirectory::new();
        let source = directory.path().join("photo.jpg");
        let photo = crate::tests::turned::fixtures()[5].1;
        fs::write(&source, photo).unwrap();
        let cache = ThumbnailCache::with_root(directory.path().join("cache"));
        let service = ThumbnailService::with_cache(&cache, 1).unwrap();
        let path = request_local(&service, &source, UNIX_EPOCH, Flavour::Normal);
        fs::write(&path, photo).unwrap();
        assert_eq!(
            request_local(&service, &source, UNIX_EPOCH, Flavour::Normal),
            path
        );
        assert!(fs::read(&path).unwrap().starts_with(b"\x89PNG"));
    }

    /// Scaled down first, then turned: the longer edge of the upright picture
    /// is the flavour's.
    #[test]
    fn a_large_photo_on_its_side_fills_the_flavour() {
        let directory = TestDirectory::new();
        let source = directory.path().join("photo.jpg");
        let jpeg = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 600, 900).unwrap();
        jpeg.fill(0x3366_ccff);
        let jpeg = jpeg.save_to_bufferv("jpeg", &[]).unwrap();
        // Exif with the orientation 6 after the start of the image.
        let exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let length = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        fs::write(
            &source,
            [&jpeg[..2], &[0xff, 0xe1], &length, exif, &jpeg[2..]].concat(),
        )
        .unwrap();
        let cache = ThumbnailCache::with_root(directory.path().join("cache"));
        let service = ThumbnailService::with_cache(&cache, 1).unwrap();
        let path = request_local(&service, &source, UNIX_EPOCH, Flavour::Normal);
        let pixbuf = Pixbuf::from_file(path).unwrap();
        assert_eq!((pixbuf.width(), pixbuf.height()), (128, 85));
    }

    #[test]
    fn an_old_thumbnail_of_a_photo_is_made_again() {
        let directory = TestDirectory::new();
        let cache = ThumbnailCache::with_root(directory.path().join("cache"));
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        // As lcmd up to 0.6 wrote them, and as programs that name themselves do.
        let write = |uri: &str, software: Option<&str>| {
            let path = cache.thumbnail_path(uri, Flavour::Normal);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let pixbuf = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 8, 8).unwrap();
            pixbuf.fill(0);
            let mut options = vec![
                ("tEXt::Thumb::URI", uri),
                ("tEXt::Thumb::MTime", "1700000123"),
            ];
            options.extend(software.map(|software| ("tEXt::Software", software)));
            pixbuf.savev(path, "png", &options).unwrap();
        };
        let kept = |uri: &str| {
            cache
                .valid_thumbnail(uri, modified, Flavour::Normal)
                .is_some()
        };
        for (uri, without) in [
            ("file:///a/photo.JPG", false),
            ("file:///a/photo.tiff", false),
            ("lcmd-archive:/a/x.zip!/photo.webp|1|2|3|4", false),
            ("lcmd-archive:/a/x.jpg!/a|b.png|1|2|3|4", true),
            ("file:///a/photo.png", true),
            ("file:///a/jpg", true),
        ] {
            write(uri, None);
            assert_eq!(kept(uri), without, "{uri}");
            write(uri, Some("GNOME::ThumbnailFactory"));
            assert!(kept(uri), "{uri}");
        }
        // What lcmd writes now names it.
        let source = directory.path().join("photo.jpg");
        fs::write(&source, crate::tests::turned::fixtures()[5].1).unwrap();
        let service = ThumbnailService::with_cache(&cache, 1).unwrap();
        let path = request_local(&service, &source, modified, Flavour::Normal);
        let pixbuf = Pixbuf::from_file(path).unwrap();
        assert_eq!(pixbuf.option("tEXt::Software").as_deref(), Some("lcmd"));
    }

    fn png_bytes(width: i32, height: i32) -> Vec<u8> {
        let pixbuf = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, width, height).unwrap();
        pixbuf.fill(0x3366_ccff);
        pixbuf.save_to_bufferv("png", &[]).unwrap()
    }

    fn zip_with_png(path: &Path, name: &str, data: &[u8]) {
        crate::tests::test_input::write_zip(path, &[(name, data)]);
    }

    fn archive_request(
        service: &ThumbnailService,
        registry: &Arc<VfsRegistry>,
        location: Location,
        size: u64,
        modified: SystemTime,
    ) -> ThumbnailResult {
        let (sender, receiver) = mpsc::channel();
        service
            .request_archive_member(
                1,
                Arc::clone(registry),
                location,
                Some(size),
                Some(modified),
                Flavour::Normal,
                CancelToken::default(),
                sender,
            )
            .unwrap();
        receiver.recv_timeout(PATIENCE).unwrap()
    }

    fn member(zip: &Path, name: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(zip)),
            inner: lcmd_core::location::ArchivePath(name.into()),
        }
    }

    #[test]
    fn archive_key_changes_with_the_container_the_member_and_its_path() {
        let directory = TestDirectory::new();
        let zip = directory.path().join("a.zip");
        fs::write(&zip, b"one").unwrap();
        let location = member(&zip, "photo.png");
        let at = UNIX_EPOCH + Duration::from_secs(100);
        let key = archive_key(&location, Some(10), at).unwrap();
        assert_eq!(archive_key(&location, Some(10), at).unwrap(), key);
        assert!(key.starts_with("lcmd-archive:"));
        // The member changed (size or time) or is another member.
        assert_ne!(archive_key(&location, Some(11), at).unwrap(), key);
        assert_ne!(
            archive_key(&location, Some(10), at + Duration::from_secs(1)).unwrap(),
            key
        );
        assert_ne!(
            archive_key(&member(&zip, "other.png"), Some(10), at).unwrap(),
            key
        );
        // The container changed.
        fs::write(&zip, b"longer content").unwrap();
        assert_ne!(archive_key(&location, Some(10), at).unwrap(), key);
        // Containers that are not local files have no identity.
        let remote = Location::Archive {
            container: Box::new(Location::Remote {
                uri: "sftp://host/a.zip".into(),
            }),
            inner: lcmd_core::location::ArchivePath("photo.png".into()),
        };
        assert_eq!(archive_key(&remote, Some(10), at), None);
    }

    #[test]
    fn members_are_thumbnailed_cached_privately_and_invalidated() {
        let directory = TestDirectory::new();
        let zip = directory.path().join("photos.zip");
        let data = png_bytes(256, 128);
        zip_with_png(&zip, "photo.png", &data);
        let freedesktop = ThumbnailCache::with_root(directory.path().join("shared"));
        let own = ThumbnailCache::with_root(directory.path().join("own"));
        let service = ThumbnailService::with_caches(&freedesktop, &own, 1).unwrap();
        let registry = Arc::new(VfsRegistry::default());
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        let location = member(&zip, "photo.png");

        let result = archive_request(
            &service,
            &registry,
            location.clone(),
            data.len() as u64,
            modified,
        );
        let ThumbnailResult::Ready { path, .. } = result else {
            panic!("{result:?}");
        };
        assert!(path.starts_with(directory.path().join("own")), "{path:?}");
        assert!(!directory.path().join("shared").exists());
        let thumbnail = Pixbuf::from_file(&path).unwrap();
        assert_eq!((thumbnail.width(), thumbnail.height()), (128, 64));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        // Another member time or a rewritten container is another cache entry.
        let again = archive_request(
            &service,
            &registry,
            location.clone(),
            data.len() as u64,
            modified + Duration::from_secs(5),
        );
        let ThumbnailResult::Ready { path: changed, .. } = again else {
            panic!("{again:?}");
        };
        assert_ne!(changed, path);
    }

    #[test]
    fn large_members_and_unreadable_ones_keep_their_icon() {
        let directory = TestDirectory::new();
        let zip = directory.path().join("photos.zip");
        let data = png_bytes(32, 32);
        zip_with_png(&zip, "photo.png", &data);
        let freedesktop = ThumbnailCache::with_root(directory.path().join("shared"));
        let own = ThumbnailCache::with_root(directory.path().join("own"));
        let service = ThumbnailService::with_caches(&freedesktop, &own, 1).unwrap();
        let registry = Arc::new(VfsRegistry::default());
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);

        // Over the size cap (as listed): skipped without reading anything.
        let result = archive_request(
            &service,
            &registry,
            member(&zip, "photo.png"),
            MAX_ARCHIVE_MEMBER_BYTES + 1,
            modified,
        );
        assert!(
            matches!(result, ThumbnailResult::Skipped { .. }),
            "{result:?}"
        );
        // Exactly the cap is allowed.
        let result = archive_request(
            &service,
            &registry,
            member(&zip, "photo.png"),
            MAX_ARCHIVE_MEMBER_BYTES,
            modified,
        );
        assert!(
            matches!(result, ThumbnailResult::Ready { .. }),
            "{result:?}"
        );
        assert!(!directory.path().join("shared").exists());
    }

    /// Files inside an unlocked encrypted volume of a disk image get no
    /// thumbnail: nothing decrypted is written to disk.
    #[test]
    fn members_of_unlocked_encrypted_volumes_keep_their_icon() {
        unlocked_members_keep_their_icon(
            include_bytes!("../../../lcmd-formats/tests/fixtures/vdisk/luks2-pbkdf2.img.zst"),
            "vault.img",
            "README.TXT",
            b"hello from LUKS\n",
        );
    }

    /// The same for the files of an unlocked encrypted QCOW2 image (the whole
    /// image is encrypted: its partitions are unlocked with it).
    #[test]
    fn members_of_unlocked_encrypted_images_keep_their_icon() {
        unlocked_members_keep_their_icon(
            include_bytes!("../../../lcmd-formats/tests/fixtures/vdisk/qcow2-luks-gpt.qcow2.zst"),
            "vm.qcow2",
            "secret – FAT12 – 1008 KiB/README.TXT",
            b"hello from an encrypted QCOW2\n",
        );
    }

    /// The same for the files of an unlocked VDI image encrypted by
    /// `VirtualBox` (its key store is in the machine file next to it).
    #[test]
    fn members_of_unlocked_encrypted_vdi_images_keep_their_icon() {
        unlocked_members_keep_their_icon_with(
            include_bytes!("../../../lcmd-formats/tests/fixtures/vdisk/vdi-xts256.vdi.zst"),
            "vm.vdi",
            &[(
                "vdi-crypt.vbox",
                include_bytes!("../../../lcmd-formats/tests/fixtures/vdisk/vdi-crypt.vbox.zst"),
            )],
            "secret – FAT12 – 1008 KiB/README.TXT",
            b"hello from an encrypted VDI\n",
        );
    }

    fn decompress(compressed: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        lcmd_core::vfs::archive::Codec::Zstd
            .decoder(Box::new(std::io::Cursor::new(compressed.to_vec())))
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    /// Unlocks the encrypted disk image `compressed` (zstd; password
    /// `secret`) stored as `name`, reads its member `inner` (`content`) and
    /// asks for its thumbnail: skipped, nothing written.
    fn unlocked_members_keep_their_icon(
        compressed: &[u8],
        name: &str,
        inner: &str,
        content: &[u8],
    ) {
        unlocked_members_keep_their_icon_with(compressed, name, &[], inner, content);
    }

    /// [`unlocked_members_keep_their_icon`] with `siblings` (name, zstd
    /// bytes) next to the image.
    fn unlocked_members_keep_their_icon_with(
        compressed: &[u8],
        name: &str,
        siblings: &[(&str, &[u8])],
        inner: &str,
        content: &[u8],
    ) {
        use lcmd_core::Vfs;
        let directory = TestDirectory::new();
        let image = directory.path().join(name);
        fs::write(&image, decompress(compressed)).unwrap();
        for (sibling, bytes) in siblings {
            fs::write(directory.path().join(sibling), decompress(bytes)).unwrap();
        }
        let freedesktop = ThumbnailCache::with_root(directory.path().join("shared"));
        let own = ThumbnailCache::with_root(directory.path().join("own"));
        let service = ThumbnailService::with_caches(&freedesktop, &own, 1).unwrap();
        let registry = Arc::new(VfsRegistry::default());
        let archives = registry.archives();
        let container = Location::local(&image);
        archives
            .check_password(
                &container,
                &lcmd_core::Password::new("secret"),
                &CancelToken::default(),
            )
            .unwrap();
        let location = member(&image, inner);
        let mut data = Vec::new();
        archives
            .open_read(&location)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, content);
        // Even once the password is no longer remembered, the key unlocks
        // the volume for the session: the member is still encrypted.
        archives.forget_password(&container);
        for _ in 0..2 {
            let result = archive_request(
                &service,
                &registry,
                location.clone(),
                data.len() as u64,
                UNIX_EPOCH + Duration::from_secs(1_700_000_123),
            );
            assert!(
                matches!(result, ThumbnailResult::Skipped { .. }),
                "{result:?}"
            );
        }
        let written =
            fs::read_dir(directory.path().join("own").join("normal")).map_or(0, Iterator::count);
        assert_eq!(written, 0);
        assert!(!directory.path().join("shared").exists());
    }

    macro_rules! picture {
        ($name:literal) => {
            &include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../lcmd-formats/tests/fixtures/image/",
                $name
            ))[..]
        };
    }

    #[test]
    fn pictures_that_lcmd_decodes_get_a_scaled_thumbnail() {
        let cancel = CancelToken::default();
        for (name, bytes) in [
            ("a.webp", picture!("lossy.webp")),
            #[cfg(not(all(windows, target_env = "gnu")))]
            ("a.avif", picture!("8bit-420.avif")),
            ("a.jxl", picture!("lossy.jxl")),
            ("a.bmp", &crate::tests::bitmaps::bmp()),
            ("a.ico", &crate::tests::bitmaps::ico()),
            (
                "a.svg",
                b"<svg xmlns='http://www.w3.org/2000/svg' width='640' height='480'/>",
            ),
        ] {
            let Ok(pixbuf) = load_scaled_reader(bytes, name.as_ref(), &cancel, None, 32) else {
                panic!("{name}");
            };
            assert_eq!((pixbuf.width(), pixbuf.height()), (32, 24), "{name}");
            assert!(matches!(
                load_scaled_reader(bytes, name.as_ref(), &cancel, Some(20), 32),
                Err(ThumbnailGenerationError::Skipped)
            ));
        }
    }

    #[test]
    fn a_picture_that_cannot_be_decoded_is_tried_once() {
        let directory = TestDirectory::new();
        let source = directory.path().join("broken.webp");
        fs::write(&source, &picture!("lossy.webp")[..60]).unwrap();
        let cache = ThumbnailCache::with_root(directory.path().join("cache"));
        let service = ThumbnailService::with_cache(&cache, 1).unwrap();
        let request = |modified: SystemTime| {
            let (sender, receiver) = mpsc::channel();
            let cancel = CancelToken::default();
            service
                .request(1, source.clone(), modified, Flavour::Normal, cancel, sender)
                .unwrap();
            receiver.recv_timeout(PATIENCE).unwrap()
        };
        let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        assert!(matches!(request(modified), ThumbnailResult::Failed { .. }));
        assert!(matches!(request(modified), ThumbnailResult::Skipped { .. }));
        // A changed file gets another try.
        fs::write(&source, picture!("lossy.webp")).unwrap();
        let modified = modified + Duration::from_secs(1);
        assert!(matches!(request(modified), ThumbnailResult::Ready { .. }));
    }

    #[test]
    fn the_reader_stops_at_the_size_cap() {
        let data = png_bytes(32, 32);
        let name = OsStr::new("a.png");
        let cancel = CancelToken::default();
        let len = data.len() as u64;
        assert!(load_scaled_reader(&data[..], name, &cancel, Some(len), 128).is_ok());
        assert!(matches!(
            load_scaled_reader(&data[..], name, &cancel, Some(len - 1), 128),
            Err(ThumbnailGenerationError::Skipped)
        ));
        // A source that lies about its size is cut off at the cap, not read to the end.
        let endless = std::io::repeat(0).take(1 << 40);
        assert!(matches!(
            load_scaled_reader(endless, name, &cancel, Some(1024 * 1024), 128),
            Err(ThumbnailGenerationError::Skipped | ThumbnailGenerationError::Undecodable(_))
        ));
    }

    #[test]
    fn pruning_removes_the_oldest_files_beyond_the_limits_and_stale_temporaries() {
        let directory = TestDirectory::new();
        let normal = directory.path().join("normal");
        fs::create_dir(&normal).unwrap();
        let now = SystemTime::now();
        for index in 0..6_u64 {
            let path = normal.join(format!("{index}.png"));
            fs::write(&path, [0_u8; 100]).unwrap();
            let file = OpenOptions::new().append(true).open(&path).unwrap();
            // 0 is the oldest.
            file.set_modified(now - Duration::from_secs(1000 - index * 10))
                .unwrap();
        }
        let stale = normal.join(".x.tmp");
        fs::write(&stale, b"x").unwrap();
        OpenOptions::new()
            .append(true)
            .open(&stale)
            .unwrap()
            .set_modified(now - Duration::from_secs(7200))
            .unwrap();
        let fresh = normal.join(".y.tmp");
        fs::write(&fresh, b"y").unwrap();

        // Within the limits: only the stale temporary goes.
        prune_directory(&normal, 1000, 10, now);
        assert!(!stale.exists());
        assert!(fresh.exists());
        assert_eq!(fs::read_dir(&normal).unwrap().count(), 7);
        // Too many files: the oldest are removed first.
        prune_directory(&normal, 1000, 4, now);
        assert!(!normal.join("0.png").exists());
        assert!(!normal.join("1.png").exists());
        assert!(normal.join("2.png").exists());
        assert!(normal.join("5.png").exists());
        // Too many bytes.
        prune_directory(&normal, 250, 10, now);
        assert!(!normal.join("2.png").exists());
        assert!(normal.join("4.png").exists());
        assert!(normal.join("5.png").exists());
    }
}
