//! [`CloudVfs`]: the [`Vfs`] of `s3:` and `azure:` locations.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::future::Future;
use std::io::{self, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{StreamExt, TryStreamExt};
use lcmd_core::error::NotSignedIn;
use lcmd_core::i18n::gettext;
use lcmd_core::n_;
use lcmd_core::network::{CloudProvider, CloudUri, check_new_container_name};
use lcmd_core::property::{PropertyDescriptor, PropertyKey, PropertyType, PropertyValue};
use lcmd_core::vfs::{
    DirectoryModel, FsInfo, FsKind, FsTraits, HiddenModel, NameLength, NameRules, PathStyle,
    PermissionModel, ReadSeek,
};
use lcmd_core::{
    Attrs, CancelToken, Entry, EntryKind, Location, Properties, Vfs, VfsCaps, VfsError, WriteOpts,
};
use object_store::path::{Path, PathPart};
use object_store::{ObjectMeta, ObjectStore, ObjectStoreExt};

use crate::config::{CloudConfig, Timeouts};
use crate::error::{self, Subject};
use crate::hier::{self, hier_uri};
use crate::io::{CloudReader, CloudWriter};
use crate::rest::Service;

/// Sizes the backend works with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tuning {
    /// Uploads up to this size are one request; larger ones are multipart
    /// uploads in parts of this size (S3 needs at least 5 MiB per part).
    pub part_size: usize,
    /// The first range a reader fetches after opening or seeking.
    pub min_read_chunk: usize,
    /// The largest range a reader fetches (sequential reads double the range
    /// up to this).
    pub max_read_chunk: usize,
    /// Timeouts of clients made without a configuration (anonymous access).
    pub timeouts: Timeouts,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            part_size: 8 * 1024 * 1024,
            min_read_chunk: 256 * 1024,
            max_read_chunk: 8 * 1024 * 1024,
            timeouts: Timeouts::default(),
        }
    }
}

/// How often a blocked call looks at its cancellation token.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Where the client of a bucket or container came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// Made by the backend for an unconfigured bucket (anonymous access).
    Implicit,
    /// Configured for this bucket or container ([`CloudVfs::configure`],
    /// [`CloudVfs::insert_store`]).
    Configured,
    /// Made from the configuration of its account.
    Account,
}

pub(crate) struct Store {
    pub(crate) client: Arc<dyn ObjectStore>,
    origin: Origin,
    /// The REST service of the account, for folder markers and the bucket or
    /// container itself; `None` for stores plugged in by tests (markers then
    /// go through `client`, which must keep a trailing `/`).
    service: Option<Service>,
}

/// The buckets or containers of an account.
enum AccountApi {
    Rest(Service),
    /// A test seam: names in memory, each with an in-memory store.
    Memory(Mutex<BTreeSet<String>>),
}

/// An account configured at the account level.
struct Account {
    /// The configuration its buckets or containers are reached with (`None`
    /// for an in-memory account).
    config: Option<CloudConfig>,
    api: AccountApi,
}

pub(crate) struct Inner {
    runtime: tokio::runtime::Runtime,
    stores: RwLock<HashMap<String, Arc<Store>>>,
    /// Accounts by their account root URI (`s3:///`, `azure://account/`).
    accounts: RwLock<HashMap<String, Arc<Account>>>,
    /// The accounts of Azure Data Lake Storage and Azure Files by their
    /// account root URI (`adls://account/`), see `crate::hier`.
    pub(crate) hier: RwLock<HashMap<String, crate::rest::HierService>>,
    /// Roots that must not be reached until they are configured
    /// ([`CloudVfs::hold`]).
    held: RwLock<BTreeSet<String>>,
    /// Buckets and containers that their account's configuration and hold do
    /// not apply to ([`CloudVfs::set_apart`]).
    apart: RwLock<BTreeSet<String>>,
    pub(crate) tuning: Tuning,
}

impl Inner {
    /// Runs `future` on the backend's runtime and waits for it on the calling
    /// thread. A cancelled `cancel` aborts the request and returns
    /// [`VfsError::Cancelled`]; the request's own timeouts bound the wait
    /// otherwise.
    pub(crate) fn run<T, F>(&self, cancel: Option<&CancelToken>, future: F) -> Result<T, VfsError>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(VfsError::Cancelled);
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let task = self.runtime.spawn(async move {
            let _ = sender.send(future.await);
        });
        loop {
            match receiver.recv_timeout(CANCEL_POLL) {
                Ok(value) => return Ok(value),
                Err(RecvTimeoutError::Timeout) => {
                    if cancel.is_some_and(CancelToken::is_cancelled) {
                        task.abort();
                        return Err(VfsError::Cancelled);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(VfsError::Io {
                        location: String::new(),
                        source: io::Error::other(lcmd_core::i18n::gettext(
                            "the cloud request ended unexpectedly",
                        )),
                    });
                }
            }
        }
    }
}

/// The file system of cloud object stores (see the crate documentation).
///
/// One instance serves every bucket and container: clients are made per
/// bucket or container, from the configuration the app gave
/// ([`CloudVfs::configure`]) or anonymously. Clones share everything.
#[derive(Clone)]
pub struct CloudVfs {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for CloudVfs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stores = self
            .inner
            .stores
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        formatter
            .debug_struct("CloudVfs")
            .field("stores", &stores)
            .field("tuning", &self.inner.tuning)
            .finish_non_exhaustive()
    }
}

/// A key that is a folder (its contents are listed with `key/` as prefix).
struct Listing {
    files: Vec<ObjectMeta>,
    /// Names of the folders directly inside.
    dirs: BTreeSet<String>,
}

impl Listing {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty()
    }
}

static S3_PROPERTIES: &[PropertyDescriptor] = &[
    PropertyDescriptor::new_static(
        "s3.etag",
        n_!("ETag"),
        PropertyType::Text,
        n_!("The entity tag of the object: changes whenever its content changes"),
    ),
    PropertyDescriptor::new_static(
        "s3.version",
        n_!("Version"),
        PropertyType::Text,
        n_!("The version id of the object in a bucket with versioning"),
    ),
];

static AZURE_PROPERTIES: &[PropertyDescriptor] = &[
    PropertyDescriptor::new_static(
        "azure.etag",
        n_!("ETag"),
        PropertyType::Text,
        n_!("The entity tag of the blob: changes whenever its content changes"),
    ),
    PropertyDescriptor::new_static(
        "azure.version",
        n_!("Version"),
        PropertyType::Text,
        n_!("The version id of the blob in a container with versioning"),
    ),
];

impl CloudVfs {
    /// A backend with its own runtime (two worker threads).
    pub fn new() -> io::Result<Self> {
        Self::with_tuning(Tuning::default())
    }

    pub fn with_tuning(tuning: Tuning) -> io::Result<Self> {
        crate::config::install_tls_provider();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lcmd-cloud")
            .enable_all()
            .build()?;
        Ok(Self {
            inner: Arc::new(Inner {
                runtime,
                stores: RwLock::new(HashMap::new()),
                accounts: RwLock::new(HashMap::new()),
                hier: RwLock::new(HashMap::new()),
                held: RwLock::new(BTreeSet::new()),
                apart: RwLock::new(BTreeSet::new()),
                tuning,
            }),
        })
    }

    /// The URI schemes this backend serves (register it for each).
    pub fn schemes() -> impl Iterator<Item = &'static str> {
        CloudProvider::ALL
            .into_iter()
            .flat_map(|provider| provider.schemes().iter().copied())
    }

    /// Refuses the bucket or container of `location` (at the account level,
    /// the account) as not connected until [`CloudVfs::configure`] is called
    /// for it: nothing is sent to any server, not even without signing in.
    pub fn hold(&self, location: &CloudUri) {
        self.forget(location);
        self.inner
            .held
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(location.root_uri());
    }

    /// Takes back [`CloudVfs::hold`] without configuring: the location is
    /// reached as one nobody said anything about.
    pub fn unhold(&self, location: &CloudUri) {
        self.release(location);
    }

    /// Whether the bucket or container of `location` (at the account level,
    /// the account) has its own way, so that its account's configuration and
    /// hold leave it alone.
    pub fn set_apart(&self, location: &CloudUri, apart: bool) {
        if location.is_account_root() || hier::is_hierarchical(location) {
            return;
        }
        {
            let mut set = self
                .inner
                .apart
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if apart {
                set.insert(location.root_uri());
            } else {
                set.remove(&location.root_uri());
                return;
            }
        }
        let mut stores = self
            .inner
            .stores
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let id = location.store_id();
        if stores
            .get(&id)
            .is_some_and(|store| store.origin == Origin::Account)
        {
            stores.remove(&id);
        }
    }

    fn is_apart(&self, location: &CloudUri) -> bool {
        self.inner
            .apart
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&location.root_uri())
    }

    /// Whether the bucket or container of `location` itself (at the account
    /// level, the account) is held ([`CloudVfs::hold`]).
    pub fn is_held(&self, location: &CloudUri) -> bool {
        self.inner
            .held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&location.root_uri())
    }

    fn release(&self, location: &CloudUri) {
        let mut held = self
            .inner
            .held
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        held.remove(&location.root_uri());
        // These services are configured for the whole account.
        if hier::is_hierarchical(location) {
            held.remove(&location.account_root().root_uri());
        }
    }

    /// Uses `config` for the bucket or container of `location` from now on,
    /// replacing an earlier configuration; for the account level
    /// (`s3:///`, `azure://account/`), for the account and every bucket or
    /// container in it that has no configuration of its own. Only builds the
    /// clients: whether the credentials work shows on the first request
    /// ([`CloudVfs::check`]).
    pub fn configure(&self, location: &CloudUri, config: &CloudConfig) -> Result<(), VfsError> {
        if hier::is_hierarchical(location) {
            self.hier_configure(location, config)?;
            self.release(location);
            return Ok(());
        }
        let service = config
            .service(location)
            .map_err(|error| error::map_rest(location, Subject::Root, &error))?;
        if location.is_account_root() {
            self.release(location);
            self.insert_account(
                location,
                Account {
                    config: Some(config.clone()),
                    api: AccountApi::Rest(service),
                },
            );
            return Ok(());
        }
        let client = config
            .build(location)
            .map_err(|error| error::map(location, Subject::Root, error))?;
        self.release(location);
        self.insert(location, client, Origin::Configured, Some(service));
        Ok(())
    }

    /// Serves the bucket or container of `location` from `store` (a test seam,
    /// e.g. `object_store::memory::InMemory`, or any other implementation).
    pub fn insert_store(&self, location: &CloudUri, store: Arc<dyn ObjectStore>) {
        self.insert(location, store, Origin::Configured, None);
    }

    /// Serves the account level of `location` from memory (a test seam):
    /// `names` are its buckets or containers, each an
    /// `object_store::memory::InMemory` store; creating and deleting them works.
    pub fn insert_memory_account(&self, location: &CloudUri, names: &[&str]) {
        let account = location.account_root();
        self.insert_account(
            &account,
            Account {
                config: None,
                api: AccountApi::Memory(Mutex::new(BTreeSet::new())),
            },
        );
        for name in names {
            if let Some(bucket) = account.child(name) {
                self.create_memory_container(&bucket);
            }
        }
    }

    fn insert_account(&self, location: &CloudUri, account: Account) {
        let root = location.account_root();
        self.inner
            .accounts
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(root.to_uri(), Arc::new(account));
        self.drop_account_stores(&root);
        lcmd_core::network::set_cloud_account_browsable(&root, true);
    }

    /// Drops the clients made for the buckets or containers of the account of
    /// `location` from its configuration or anonymously (they are made again).
    fn drop_account_stores(&self, location: &CloudUri) {
        let root = location.account_root();
        self.inner
            .stores
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id, store| {
                store.origin == Origin::Configured
                    || CloudUri::parse(&format!("{id}/"))
                        .is_ok_and(|uri| uri.account_root() != root)
            });
    }

    /// Forgets the configuration of the bucket or container of `location` (or
    /// of the account, at the account level); it is reached anonymously again.
    pub fn forget(&self, location: &CloudUri) {
        if hier::is_hierarchical(location) {
            self.hier_forget(location);
            return;
        }
        if location.is_account_root() {
            self.inner
                .accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&location.to_uri());
            self.drop_account_stores(location);
            lcmd_core::network::set_cloud_account_browsable(location, false);
            return;
        }
        self.inner
            .stores
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&location.store_id());
    }

    /// Whether the app configured the bucket or container of `location` (or
    /// its account; at the account level, the account).
    pub fn is_configured(&self, location: &CloudUri) -> bool {
        if self.is_held(location) {
            return false;
        }
        if hier::is_hierarchical(location) {
            return self.hier_is_configured(location);
        }
        if !self.is_apart(location) && self.account(location).is_some() {
            return true;
        }
        !location.is_account_root()
            && self
                .inner
                .stores
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&location.store_id())
                .is_some_and(|store| store.origin != Origin::Implicit)
    }

    /// Lists the root of the bucket or container of `location` (or the
    /// buckets or containers, at the account level) once: checks that it
    /// exists and that the credentials work. Blocks (worker threads only).
    pub fn check(&self, location: &CloudUri, cancel: &CancelToken) -> Result<(), VfsError> {
        if hier::is_hierarchical(location) {
            return self.hier_check(location, cancel);
        }
        if location.is_account_root() {
            return self.list_containers(location, cancel).map(|_| ());
        }
        let mut root = location.clone();
        root.key.clear();
        let store = self.store(&root)?;
        self.list_level(&store, &root, cancel).map(|_| ())
    }

    fn insert(
        &self,
        location: &CloudUri,
        client: Arc<dyn ObjectStore>,
        origin: Origin,
        service: Option<Service>,
    ) {
        self.inner
            .stores
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                location.store_id(),
                Arc::new(Store {
                    client,
                    origin,
                    service,
                }),
            );
    }

    /// The account configured for the account of `uri`, if any.
    fn account(&self, uri: &CloudUri) -> Option<Arc<Account>> {
        self.inner
            .accounts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&uri.account_root().to_uri())
            .cloned()
    }

    fn store(&self, uri: &CloudUri) -> Result<Arc<Store>, VfsError> {
        if uri.is_account_root() {
            return Err(VfsError::Unsupported);
        }
        let id = uri.store_id();
        if let Some(store) = self
            .inner
            .stores
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
        {
            return Ok(store.clone());
        }
        if self.is_held(uri) {
            return Err(not_connected(uri));
        }
        let apart = self.is_apart(uri);
        let account = self.account(uri).filter(|_| !apart);
        if account.is_none() && !apart && self.is_held(&uri.account_root()) {
            return Err(not_connected(uri));
        }
        let (config, origin) = match account.as_deref() {
            Some(Account {
                config: Some(config),
                ..
            }) => (config.clone(), Origin::Account),
            // An in-memory account has a store for each of its containers.
            Some(Account { config: None, .. }) => {
                return Err(error::io_error(
                    &uri.to_uri(),
                    io::ErrorKind::NotFound,
                    error::missing_container(uri),
                ));
            }
            None => (
                CloudConfig {
                    timeouts: self.inner.tuning.timeouts,
                    ..CloudConfig::default()
                },
                Origin::Implicit,
            ),
        };
        let client = config
            .build(uri)
            .map_err(|error| error::map(uri, Subject::Root, error))?;
        let service = match account.as_deref() {
            Some(Account {
                api: AccountApi::Rest(service),
                ..
            }) => Some(service.clone()),
            _ => config.service(uri).ok(),
        };
        let mut stores = self
            .inner
            .stores
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        Ok(stores
            .entry(id)
            .or_insert_with(|| {
                Arc::new(Store {
                    client,
                    origin,
                    service,
                })
            })
            .clone())
    }

    /// The buckets or containers of the account of `uri`.
    fn list_containers(
        &self,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<Vec<String>, VfsError> {
        let account = self.account(uri).ok_or_else(|| {
            if self.is_held(&uri.account_root()) {
                not_connected(uri)
            } else {
                not_configured(uri)
            }
        })?;
        match &account.api {
            AccountApi::Rest(service) => {
                let service = service.clone();
                self.run(Some(cancel), service.list_containers())?
                    .map_err(|error| error::map_rest(uri, Subject::Entry, &error))
            }
            AccountApi::Memory(names) => Ok(names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .cloned()
                .collect()),
        }
    }

    /// Creates the bucket or container `uri` (its root).
    fn create_container(&self, uri: &CloudUri) -> Result<(), VfsError> {
        check_new_container_name(uri.provider, &uri.container).map_err(|problem| {
            error::io_error(
                &uri.to_uri(),
                io::ErrorKind::InvalidInput,
                problem.translated(),
            )
        })?;
        let account = self.account(uri).ok_or_else(|| not_configured(uri))?;
        match &account.api {
            AccountApi::Rest(service) => {
                // S3 answers success when the caller already owns the bucket
                // (us-east-1 and many compatible servers): look first.
                if self
                    .list_containers(uri, &CancelToken::default())?
                    .contains(&uri.container)
                {
                    return Err(VfsError::already_exists(&uri.to_uri()));
                }
                let service = service.clone();
                let name = uri.container.clone();
                self.run(None, service.create_container(name))?
                    .map_err(|error| error::map_rest(uri, Subject::Root, &error))
            }
            AccountApi::Memory(names) => {
                if names
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&uri.container)
                {
                    return Err(VfsError::already_exists(&uri.to_uri()));
                }
                self.create_memory_container(uri);
                Ok(())
            }
        }
    }

    fn create_memory_container(&self, uri: &CloudUri) {
        if let Some(account) = self.account(uri)
            && let AccountApi::Memory(names) = &account.api
        {
            names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(uri.container.clone());
            self.insert(
                uri,
                Arc::new(object_store::memory::InMemory::new()),
                Origin::Account,
                None,
            );
        }
    }

    /// Deletes the bucket or container `uri` (its root). Not `recursive`: only
    /// an empty one. An S3 bucket is emptied first (the service refuses to
    /// delete one with objects); Azure deletes a container with its blobs.
    fn remove_container(
        &self,
        uri: &CloudUri,
        recursive: bool,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let store = self.store(uri)?;
        let account = self.account(uri);
        let service = match account.as_deref() {
            Some(Account {
                api: AccountApi::Rest(service),
                ..
            }) => Some(service.clone()),
            Some(_) => None,
            None => match &store.service {
                Some(service) if store.origin != Origin::Implicit => Some(service.clone()),
                _ => {
                    return Err(error::io_error(
                        &uri.to_uri(),
                        io::ErrorKind::Unsupported,
                        gettext("A bucket or container itself cannot be deleted here."),
                    ));
                }
            },
        };
        let listing = self.list_level(&store, uri, cancel)?;
        if !listing.is_empty() {
            if !recursive {
                return Err(error::io_error(
                    &uri.to_uri(),
                    io::ErrorKind::DirectoryNotEmpty,
                    gettext("The folder is not empty."),
                ));
            }
            if uri.provider == CloudProvider::S3 || service.is_none() {
                self.remove_contents(&store, uri, cancel)?;
            }
        }
        match service {
            Some(service) => {
                let name = uri.container.clone();
                self.run(Some(cancel), service.delete_container(name))?
                    .map_err(|error| error::map_rest(uri, Subject::Root, &error))?;
            }
            None => {
                if let Some(account) = &account
                    && let AccountApi::Memory(names) = &account.api
                {
                    names
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&uri.container);
                }
            }
        }
        self.inner
            .stores
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&uri.store_id());
        Ok(())
    }

    /// Deletes every object and folder marker under the folder `uri`.
    fn remove_contents(
        &self,
        store: &Store,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let mut paths = Vec::new();
        let folders = self.walk(store, uri, cancel, &mut |_, meta| {
            paths.push(meta.location.clone());
        })?;
        self.delete_paths(store, uri, paths, cancel)?;
        self.delete_markers(store, uri, &folders, cancel)
    }

    fn parse(location: &Location) -> Result<CloudUri, VfsError> {
        let Location::Remote { uri } = location else {
            return Err(VfsError::Unsupported);
        };
        CloudUri::parse(uri).map_err(|problem| {
            error::io_error(uri, io::ErrorKind::InvalidInput, problem.translated())
        })
    }

    fn run<T, F>(&self, cancel: Option<&CancelToken>, future: F) -> Result<T, VfsError>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        self.inner.run(cancel, future)
    }

    /// One level of the folder `uri`: its files and the names of its folders.
    /// Folder markers (`prefix/` objects) count as folders; the folder's own
    /// marker is left out.
    fn list_level(
        &self,
        store: &Store,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<Listing, VfsError> {
        let prefix = key_path(uri)?;
        let client = store.client.clone();
        let request = prefix.clone();
        let subject = if uri.is_root() {
            Subject::Root
        } else {
            Subject::Entry
        };
        let result = self
            .run(Some(cancel), async move {
                client
                    .list_with_delimiter((!request.is_root()).then_some(&request))
                    .await
            })?
            .map_err(|error| error::map(uri, subject, error))?;
        let base = prefix.as_ref();
        let relative = |raw: &str| -> Option<String> {
            let rest = if base.is_empty() {
                raw
            } else {
                raw.strip_prefix(base)?.strip_prefix('/')?
            };
            (!rest.is_empty()).then(|| rest.to_owned())
        };
        let mut dirs = BTreeSet::new();
        for common in &result.common_prefixes {
            if let Some(name) = relative(common.as_ref().trim_end_matches('/'))
                && !name.contains('/')
            {
                dirs.insert(name);
            }
        }
        let mut files = Vec::new();
        for meta in result.objects {
            let raw = meta.location.as_ref();
            // S3 reports the folder's own marker `prefix/` as `prefix`.
            if raw.trim_end_matches('/') == base {
                continue;
            }
            let Some(name) = relative(raw.trim_end_matches('/')) else {
                continue;
            };
            if name.contains('/') {
                continue;
            }
            if raw.ends_with('/') {
                // A marker of a folder inside (stores that list it as an object).
                dirs.insert(name);
            } else {
                files.push(meta);
            }
        }
        // A key that is both a file and a folder prefix shows as the folder.
        files.retain(|meta| {
            meta.location
                .filename()
                .is_none_or(|name| !dirs.contains(name))
        });
        Ok(Listing { files, dirs })
    }

    fn head(
        &self,
        store: &Store,
        uri: &CloudUri,
        path: Path,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<ObjectMeta>, VfsError> {
        let client = store.client.clone();
        match self.run(cancel, async move { client.head(&path).await })? {
            Ok(meta) => {
                // An empty "file" may be a directory of an account with a
                // hierarchical namespace, which the Blob API shows as a blob.
                if meta.size == 0
                    && let Some(service) = store.service.clone()
                {
                    let (container, key) = (uri.container.clone(), uri.key.clone());
                    let directory = self
                        .run(cancel, service.directory_blob(container, key))?
                        .map_err(|error| error::map_rest(uri, Subject::Entry, &error))?;
                    if directory {
                        return Ok(None);
                    }
                }
                Ok(Some(meta))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error::map(uri, Subject::Entry, error)),
        }
    }

    /// The entry of `uri`: a file (`HEAD key`), else a folder (a marker or
    /// objects under `key/`).
    fn stat_uri(
        &self,
        store: &Store,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        if uri.is_root() {
            return Ok(dir_entry(uri));
        }
        let path = key_path(uri)?;
        if let Some(meta) = self.head(store, uri, path.clone(), Some(cancel))? {
            return Ok(file_entry(uri, &meta));
        }
        if self.is_folder(store, uri, cancel)? {
            return Ok(dir_entry(uri));
        }
        Err(VfsError::NotFound(uri.to_uri()))
    }

    fn is_folder(
        &self,
        store: &Store,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<bool, VfsError> {
        if uri.is_root() {
            return Ok(true);
        }
        if self.marker_exists(store, uri, Some(cancel))? {
            return Ok(true);
        }
        Ok(!self.list_level(store, uri, cancel)?.is_empty())
    }

    /// Every file key and every folder marker key under the folder `uri`
    /// (its own marker included), walking folder by folder.
    fn walk(
        &self,
        store: &Store,
        uri: &CloudUri,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(&CloudUri, &ObjectMeta),
    ) -> Result<Vec<CloudUri>, VfsError> {
        let mut folders = Vec::new();
        let mut pending = vec![uri.clone()];
        while let Some(folder) = pending.pop() {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let listing = self.list_level(store, &folder, cancel)?;
            for meta in &listing.files {
                visit(&folder, meta);
            }
            for name in &listing.dirs {
                if let Some(child) = folder.child(name) {
                    pending.push(child);
                }
            }
            folders.push(folder);
        }
        Ok(folders)
    }

    /// Deletes `paths` in batches (bulk deletes where the service has them).
    /// Objects that are gone already count as deleted.
    fn delete_paths(
        &self,
        store: &Store,
        uri: &CloudUri,
        paths: Vec<Path>,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        if paths.is_empty() {
            return Ok(());
        }
        let client = store.client.clone();
        let results = self.run(Some(cancel), async move {
            let stream = futures_util::stream::iter(paths.into_iter().map(Ok)).boxed();
            client
                .delete_stream(stream)
                .map(|result| match result {
                    Ok(_) | Err(object_store::Error::NotFound { .. }) => Ok(()),
                    Err(error) => Err(error),
                })
                .try_collect::<Vec<()>>()
                .await
        })?;
        results
            .map(|_| ())
            .map_err(|error| error::map(uri, Subject::Entry, error))
    }

    fn copy_object(
        &self,
        store: &Store,
        uri: &CloudUri,
        from: Path,
        to: Path,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let client = store.client.clone();
        self.run(Some(cancel), async move { client.copy(&from, &to).await })?
            .map_err(|error| error::map(uri, Subject::Entry, error))
    }

    /// Writes the marker object `key/` of the folder `uri`.
    fn put_marker(&self, store: &Store, uri: &CloudUri) -> Result<(), VfsError> {
        if let Some(service) = store.service.clone() {
            let (container, key) = (uri.container.clone(), uri.key.clone());
            return self
                .run(None, service.put_marker(container, key))?
                .map_err(|error| error::map_rest(uri, Subject::Entry, &error));
        }
        let client = store.client.clone();
        let path = marker_path(uri)?;
        self.run(None, async move {
            client
                .put(&path, object_store::PutPayload::new())
                .await
                .map(|_| ())
        })?
        .map_err(|error| error::map(uri, Subject::Entry, error))
    }

    /// Whether the folder `uri` has a marker object `key/`.
    fn marker_exists(
        &self,
        store: &Store,
        uri: &CloudUri,
        cancel: Option<&CancelToken>,
    ) -> Result<bool, VfsError> {
        if uri.is_root() {
            return Ok(false);
        }
        if let Some(service) = store.service.clone() {
            let (container, key) = (uri.container.clone(), uri.key.clone());
            return self
                .run(cancel, service.marker_exists(container, key))?
                .map_err(|error| error::map_rest(uri, Subject::Entry, &error));
        }
        Ok(self.head(store, uri, marker_path(uri)?, cancel)?.is_some())
    }

    /// Deletes the marker objects of `folders` (missing ones count as
    /// deleted; roots have none).
    fn delete_markers(
        &self,
        store: &Store,
        uri: &CloudUri,
        folders: &[CloudUri],
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let folders: Vec<&CloudUri> = folders.iter().filter(|folder| !folder.is_root()).collect();
        if let Some(service) = store.service.clone() {
            if folders.is_empty() {
                return Ok(());
            }
            let container = uri.container.clone();
            let keys = folders.iter().map(|folder| folder.key.clone()).collect();
            return self
                .run(Some(cancel), service.delete_markers(container, keys))?
                .map_err(|error| error::map_rest(uri, Subject::Entry, &error));
        }
        let paths = folders
            .into_iter()
            .map(marker_path)
            .collect::<Result<Vec<_>, _>>()?;
        self.delete_paths(store, uri, paths, cancel)
    }

    /// Both locations must be in one bucket or container.
    fn same_store(from: &Location, to: &Location) -> Result<(CloudUri, CloudUri), VfsError> {
        let (from, to) = (Self::parse(from)?, Self::parse(to)?);
        if from.store_id() != to.store_id() {
            return Err(VfsError::Unsupported);
        }
        Ok((from, to))
    }

    fn info_for(provider: CloudProvider) -> FsInfo {
        let caps = Self::caps();
        FsInfo {
            kind: FsKind::from_static(provider.kind()),
            label: Cow::Borrowed(provider.fs_label()),
            caps,
            traits: FsTraits {
                path_style: PathStyle::ObjectKey,
                names: NameRules {
                    // Keys are at most 1024 bytes; one name cannot be longer.
                    max_length: Some(NameLength::Bytes(1024)),
                    forbidden_chars: Cow::Borrowed("/\0"),
                    forbid_control_chars: true,
                    reserved_names: Cow::Borrowed(&[]),
                    forbid_trailing_dot_or_space: false,
                },
                directories: DirectoryModel::Emulated,
                hidden: HiddenModel::DotPrefix,
                permissions: PermissionModel::None,
                mtime_resolution: Duration::from_secs(1),
                max_file_size: Some(match provider {
                    // 5 TiB per object.
                    CloudProvider::S3 => 5 * 1024 * 1024 * 1024 * 1024,
                    // 50,000 blocks of 4,000 MiB.
                    _ => 50_000 * 4_000 * 1024 * 1024,
                }),
                ..FsTraits::posix()
            },
            properties: Arc::from(match provider {
                CloudProvider::S3 => S3_PROPERTIES,
                _ => AZURE_PROPERTIES,
            }),
            read_only: None,
        }
    }

    /// The account level: its folders are the buckets or containers, which
    /// can be listed, created and deleted, but nothing else is possible there
    /// (no files, no renaming).
    fn account_info(provider: CloudProvider) -> FsInfo {
        FsInfo {
            kind: FsKind::from_static(provider.kind()),
            label: Cow::Borrowed(provider.account_label()),
            caps: VfsCaps::READ | VfsCaps::CREATE_DIR | VfsCaps::REMOVE,
            traits: FsTraits {
                path_style: PathStyle::ObjectKey,
                names: NameRules {
                    max_length: Some(NameLength::Bytes(63)),
                    forbidden_chars: Cow::Borrowed("/\0"),
                    forbid_control_chars: true,
                    reserved_names: Cow::Borrowed(&[]),
                    forbid_trailing_dot_or_space: false,
                },
                directories: DirectoryModel::Real,
                hidden: HiddenModel::DotPrefix,
                permissions: PermissionModel::None,
                mtime_resolution: Duration::from_secs(1),
                ..FsTraits::posix()
            },
            properties: Arc::from(Vec::<PropertyDescriptor>::new()),
            read_only: None,
        }
    }

    fn caps() -> VfsCaps {
        VfsCaps::READ
            | VfsCaps::WRITE
            | VfsCaps::RENAME
            | VfsCaps::CREATE_DIR
            | VfsCaps::REMOVE
            | VfsCaps::SEEK
            | VfsCaps::SERVER_SIDE_COPY
            | VfsCaps::ATOMIC_REPLACE
    }
}

/// The key of `uri` as an `object_store` path (verbatim, not re-encoded).
pub(crate) fn key_path(uri: &CloudUri) -> Result<Path, VfsError> {
    Path::parse(&uri.key).map_err(|source| {
        error::map(
            uri,
            Subject::Entry,
            object_store::Error::InvalidPath { source },
        )
    })
}

/// The folder marker key `key/` of `uri`.
fn marker_path(uri: &CloudUri) -> Result<Path, VfsError> {
    Ok(key_path(uri)?.join(PathPart::default()))
}

fn time(meta: &ObjectMeta) -> Option<SystemTime> {
    let seconds = u64::try_from(meta.last_modified.timestamp()).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(
        seconds,
        meta.last_modified.timestamp_subsec_nanos(),
    ))
}

fn name_of(uri: &CloudUri) -> OsString {
    if uri.is_account_root() {
        return OsString::from(uri.default_name());
    }
    OsString::from(uri.name().unwrap_or(&uri.container))
}

fn not_configured(uri: &CloudUri) -> VfsError {
    error::io_error(
        &uri.to_uri(),
        io::ErrorKind::NotConnected,
        gettext("Connect to the account first: open its saved location."),
    )
}

/// A held location ([`CloudVfs::hold`]): the panel offers to connect.
pub(crate) fn not_connected(uri: &CloudUri) -> VfsError {
    VfsError::Io {
        location: uri.to_uri(),
        source: io::Error::new(
            io::ErrorKind::NotConnected,
            NotSignedIn(gettext("The server of this folder is not connected.")),
        ),
    }
}

fn dir_entry(uri: &CloudUri) -> Entry {
    Entry {
        name: name_of(uri),
        location: Location::Remote { uri: uri.to_uri() },
        kind: EntryKind::Dir,
        size: None,
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    }
}

fn file_entry(uri: &CloudUri, meta: &ObjectMeta) -> Entry {
    let namespace = uri.provider.kind();
    let mut extra = BTreeMap::new();
    if let Some(etag) = &meta.e_tag {
        extra.insert(
            format!("{namespace}.etag"),
            PropertyValue::text(etag.trim_matches('"')),
        );
    }
    if let Some(version) = &meta.version {
        extra.insert(
            format!("{namespace}.version"),
            PropertyValue::text(version.as_str()),
        );
    }
    let extra = match extra.len() {
        0 => Properties::default(),
        _ => Properties::from_iter(
            extra
                .into_iter()
                .map(|(key, value)| (PropertyKey::new(key), value)),
        ),
    };
    Entry {
        name: name_of(uri),
        location: Location::Remote { uri: uri.to_uri() },
        kind: EntryKind::File,
        size: Some(meta.size),
        modified: time(meta),
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra,
    }
}

impl Vfs for CloudVfs {
    fn capabilities(&self) -> VfsCaps {
        Self::caps()
    }

    fn info(&self, location: &Location) -> FsInfo {
        if let Some(uri) = hier_uri(location) {
            return self.hier_info(&uri);
        }
        if let Ok(uri) = Self::parse(location)
            && uri.is_account_root()
        {
            return Self::account_info(uri.provider);
        }
        let provider = match location {
            Location::Remote { uri } => uri
                .split_once("://")
                .and_then(|(scheme, _)| CloudProvider::from_scheme(scheme)),
            _ => None,
        };
        Self::info_for(provider.unwrap_or(CloudProvider::S3))
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if let Some(uri) = hier_uri(location) {
            return self.hier_read_dir(&uri, cancel, sink);
        }
        let uri = Self::parse(location)?;
        if uri.is_account_root() {
            let names = self.list_containers(&uri, cancel)?;
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            sink(
                names
                    .iter()
                    .filter_map(|name| uri.child(name))
                    .map(|child| dir_entry(&child))
                    .collect(),
            );
            return Ok(());
        }
        let store = self.store(&uri)?;
        let listing = self.list_level(&store, &uri, cancel)?;
        if listing.is_empty()
            && !uri.is_root()
            && !self.marker_exists(&store, &uri, Some(cancel))?
        {
            return Err(VfsError::NotFound(uri.to_uri()));
        }
        let mut entries = Vec::with_capacity(listing.files.len() + listing.dirs.len());
        for name in &listing.dirs {
            if let Some(child) = uri.child(name) {
                entries.push(dir_entry(&child));
            }
        }
        for meta in &listing.files {
            if let Some(child) = meta.location.filename().and_then(|name| uri.child(name)) {
                entries.push(file_entry(&child, meta));
            }
        }
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        sink(entries);
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.stat_with_cancel(location, &CancelToken::default())
    }

    fn stat_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if let Some(uri) = hier_uri(location) {
            return self.hier_stat(&uri, cancel);
        }
        let uri = Self::parse(location)?;
        if uri.is_root() {
            return Ok(dir_entry(&uri));
        }
        let store = self.store(&uri)?;
        self.stat_uri(&store, &uri, cancel)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.open_read_with_cancel(location, &CancelToken::default())
    }

    fn open_read_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if let Some(uri) = hier_uri(location) {
            return self.hier_open_read(&uri, cancel);
        }
        let uri = Self::parse(location)?;
        if uri.is_root() {
            return Err(is_a_folder(&uri));
        }
        let store = self.store(&uri)?;
        let path = key_path(&uri)?;
        let Some(meta) = self.head(&store, &uri, path.clone(), Some(cancel))? else {
            if self.is_folder(&store, &uri, cancel)? {
                return Err(is_a_folder(&uri));
            }
            return Err(VfsError::NotFound(uri.to_uri()));
        };
        Ok(Box::new(CloudReader::new(
            self.inner.clone(),
            store.client.clone(),
            uri,
            path,
            meta.size,
            cancel.clone(),
        )))
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        if let Some(uri) = hier_uri(location) {
            return self.hier_open_write(&uri);
        }
        let uri = Self::parse(location)?;
        if uri.is_root() {
            return Err(is_a_folder(&uri));
        }
        let store = self.store(&uri)?;
        let path = key_path(&uri)?;
        Ok(Box::new(CloudWriter::new(
            self.inner.clone(),
            store.client.clone(),
            uri,
            path,
        )))
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        if let Some(uri) = hier_uri(location) {
            return self.hier_create_dir(&uri);
        }
        let uri = Self::parse(location)?;
        if uri.is_account_root() {
            return Err(VfsError::already_exists(&uri.to_uri()));
        }
        if uri.is_root() {
            return self.create_container(&uri);
        }
        let store = self.store(&uri)?;
        match self.stat_uri(&store, &uri, &CancelToken::default()) {
            Ok(_) => return Err(VfsError::already_exists(&uri.to_uri())),
            Err(VfsError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        self.put_marker(&store, &uri)
    }

    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        if let Some(uri) = hier_uri(location) {
            return self.hier_create_file(&uri);
        }
        let uri = Self::parse(location)?;
        if uri.is_root() {
            return Err(VfsError::already_exists(&uri.to_uri()));
        }
        let store = self.store(&uri)?;
        match self.stat_uri(&store, &uri, &CancelToken::default()) {
            Ok(_) => return Err(VfsError::already_exists(&uri.to_uri())),
            Err(VfsError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        let mut writer = self.open_write(location, WriteOpts)?;
        writer
            .flush()
            .map_err(|error| VfsError::from_io(&uri.to_uri(), error))
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        if let Some(uri) = hier_uri(location) {
            return self.hier_remove(&uri, recursive);
        }
        let cancel = CancelToken::default();
        let uri = Self::parse(location)?;
        if uri.is_account_root() {
            return Err(error::io_error(
                &uri.to_uri(),
                io::ErrorKind::Unsupported,
                gettext("The account itself cannot be deleted here."),
            ));
        }
        if uri.is_root() {
            return self.remove_container(&uri, recursive, &cancel);
        }
        let store = self.store(&uri)?;
        let path = key_path(&uri)?;
        if self.head(&store, &uri, path.clone(), None)?.is_some() {
            return self.delete_paths(&store, &uri, vec![path], &cancel);
        }
        if !self.is_folder(&store, &uri, &cancel)? {
            return Err(VfsError::NotFound(uri.to_uri()));
        }
        if !recursive {
            if !self.list_level(&store, &uri, &cancel)?.is_empty() {
                return Err(error::io_error(
                    &uri.to_uri(),
                    io::ErrorKind::DirectoryNotEmpty,
                    gettext("The folder is not empty."),
                ));
            }
            return self.delete_markers(&store, &uri, std::slice::from_ref(&uri), &cancel);
        }
        self.remove_contents(&store, &uri, &cancel)
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        if let (Some(from), Some(to)) = (hier_uri(from), hier_uri(to)) {
            return self.hier_rename(&from, &to);
        }
        let cancel = CancelToken::default();
        let (from_uri, to_uri) = Self::same_store(from, to)?;
        if from_uri.is_root() || to_uri.is_root() {
            return Err(VfsError::Unsupported);
        }
        let store = self.store(&from_uri)?;
        match self.stat_uri(&store, &to_uri, &cancel) {
            Ok(_) => return Err(VfsError::already_exists(&to_uri.to_uri())),
            Err(VfsError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        let source = key_path(&from_uri)?;
        if self
            .head(&store, &from_uri, source.clone(), None)?
            .is_some()
        {
            let target = key_path(&to_uri)?;
            self.copy_object(&store, &from_uri, source.clone(), target, &cancel)?;
            return self.delete_paths(&store, &from_uri, vec![source], &cancel);
        }
        if !self.is_folder(&store, &from_uri, &cancel)? {
            return Err(VfsError::NotFound(from_uri.to_uri()));
        }
        // Not atomic: every object is copied, then the originals are deleted.
        let base = source.as_ref().to_owned();
        let mut files = Vec::new();
        let folders = self.walk(&store, &from_uri, &cancel, &mut |_, meta| {
            files.push(meta.location.clone());
        })?;
        let moved = |raw: &str| -> Result<CloudUri, VfsError> {
            let rest = raw
                .strip_prefix(&base)
                .unwrap_or(raw)
                .trim_start_matches('/');
            to_uri
                .clone()
                .with_typed_key(&format!("{}/{rest}", to_uri.key))
                .map_err(|problem| {
                    error::io_error(raw, io::ErrorKind::InvalidInput, problem.translated())
                })
        };
        for file in &files {
            let target = key_path(&moved(file.as_ref())?)?;
            self.copy_object(&store, &from_uri, file.clone(), target, &cancel)?;
        }
        for folder in &folders {
            if self.marker_exists(&store, folder, Some(&cancel))? {
                self.put_marker(&store, &moved(&folder.key)?)?;
            }
        }
        self.delete_paths(&store, &from_uri, files, &cancel)?;
        self.delete_markers(&store, &from_uri, &folders, &cancel)
    }

    fn copy_file(
        &self,
        from: &Location,
        to: &Location,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        if hier_uri(from).is_some() || hier_uri(to).is_some() {
            // No server-side copy: the copy engine streams.
            return Err(VfsError::Unsupported);
        }
        let (from_uri, to_uri) = Self::same_store(from, to)?;
        if from_uri.is_root() || to_uri.is_root() {
            return Err(VfsError::Unsupported);
        }
        let store = self.store(&from_uri)?;
        self.copy_object(
            &store,
            &from_uri,
            key_path(&from_uri)?,
            key_path(&to_uri)?,
            cancel,
        )
    }
}

fn is_a_folder(uri: &CloudUri) -> VfsError {
    error::io_error(
        &uri.to_uri(),
        io::ErrorKind::IsADirectory,
        gettext("This is a folder, not a file."),
    )
}
