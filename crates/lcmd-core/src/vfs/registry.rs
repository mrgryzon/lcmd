//! Routing of locations to file-system backends.
//!
//! [`VfsRegistry`] is the plug-in point for file systems. It does not know concrete
//! remote or virtual backends; they register themselves by URI scheme, by virtual-id
//! namespace or for one exact location. See "Adding a file-system backend" in
//! docs/ARCHITECTURE.md.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};

use crate::Location;
use crate::elevate::helper::HelperVfs;
use crate::vfs::archive::RemoteFiles;
use crate::vfs::{ArchiveFormat, ArchiveVfs, FsInfo, LocalVfs, UnsupportedVfs, Vfs};

/// The URI scheme of `uri` (RFC 3986: a letter followed by letters, digits, `+`, `-`
/// or `.`, then `:`), lowercased. `None` when `uri` does not start with a scheme.
pub fn uri_scheme(uri: &str) -> Option<String> {
    let (scheme, _) = uri.split_once(':')?;
    let mut chars = scheme.chars();
    let valid = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then(|| scheme.to_ascii_lowercase())
}

/// Which URI schemes the fallback remote backend handles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteSchemes {
    /// Every `Remote` location, whatever its scheme (the behaviour of
    /// [`VfsRegistry::set_remote`]).
    Any,
    /// Only these schemes (lowercase); other `Remote` locations are unsupported.
    Only(BTreeSet<String>),
}

impl RemoteSchemes {
    /// A scheme list, normalised to lowercase.
    pub fn only<I, S>(schemes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::Only(
            schemes
                .into_iter()
                .map(|scheme| scheme.as_ref().to_ascii_lowercase())
                .collect(),
        )
    }

    fn accepts(&self, scheme: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Only(schemes) => scheme.is_some_and(|scheme| schemes.contains(scheme)),
        }
    }
}

type SharedVfs = Arc<dyn Vfs>;

struct Routes {
    archive: Arc<ArchiveVfs>,
    exact: HashMap<Location, SharedVfs>,
    schemes: HashMap<String, SharedVfs>,
    /// Sorted by descending prefix length, so the first match is the longest one.
    namespaces: Vec<(String, SharedVfs)>,
    fallback_remote: Option<(SharedVfs, RemoteSchemes)>,
    /// The elevation helper, when the session is elevated: every `Local` location
    /// goes through it instead of [`LocalVfs`].
    elevated: Option<Arc<HelperVfs>>,
}

impl Routes {
    /// The provider of `uri`'s scheme, else the fallback remote backend if it
    /// accepts the scheme.
    fn remote(&self, uri: &str) -> Option<SharedVfs> {
        let scheme = uri_scheme(uri);
        if let Some(vfs) = scheme
            .as_deref()
            .and_then(|scheme| self.schemes.get(scheme))
        {
            return Some(vfs.clone());
        }
        match &self.fallback_remote {
            Some((vfs, schemes)) if schemes.accepts(scheme.as_deref()) => Some(vfs.clone()),
            _ => None,
        }
    }
}

/// Routes every [`Location`] to the backend that handles it.
///
/// Resolution order ([`VfsRegistry::resolve`]):
///
/// 1. an exact registration for the location ([`VfsRegistry::register`]), whatever
///    its variant;
/// 2. by variant:
///    - `Local` → [`LocalVfs`], or the elevation helper while the session is
///      elevated ([`VfsRegistry::elevate`]);
///    - `Archive` → [`ArchiveVfs`] (with the current archive configuration);
///    - `Remote` → the provider registered for the URI's scheme
///      ([`VfsRegistry::register_scheme`], case-insensitive), else the fallback remote
///      backend if it accepts the scheme ([`VfsRegistry::set_fallback_remote`]);
///    - `Virtual` → the provider of the longest matching id namespace prefix
///      ([`VfsRegistry::register_virtual_namespace`]);
/// 3. otherwise [`UnsupportedVfs`], which fails every operation. A `Remote` or
///    `Virtual` location never falls back to the local file system.
///
/// Clones share the same routes; all methods take `&self` and are thread-safe.
/// `resolve` only takes a read lock and clones an `Arc`.
#[derive(Clone)]
pub struct VfsRegistry {
    local: Arc<LocalVfs>,
    unsupported: SharedVfs,
    routes: Arc<RwLock<Routes>>,
    /// The view of the trash of one job ([`Vfs::for_job`]), made when it is first
    /// needed; only in the registry of a job ([`Self::for_job`]).
    job_trash: Option<Arc<OnceLock<SharedVfs>>>,
}

impl std::fmt::Debug for VfsRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let routes = self.read();
        formatter
            .debug_struct("VfsRegistry")
            .field("local", &self.local)
            .field("exact", &routes.exact.len())
            .field("schemes", &routes.schemes.keys().collect::<BTreeSet<_>>())
            .field(
                "namespaces",
                &routes
                    .namespaces
                    .iter()
                    .map(|(prefix, _)| prefix)
                    .collect::<Vec<_>>(),
            )
            .field(
                "fallback_remote",
                &routes.fallback_remote.as_ref().map(|(_, schemes)| schemes),
            )
            .finish_non_exhaustive()
    }
}

impl Default for VfsRegistry {
    fn default() -> Self {
        Self::with_archives_config(crate::ArchivesConfig::default())
    }
}

impl VfsRegistry {
    pub fn with_archives_config(config: crate::ArchivesConfig) -> Self {
        // Archive files that are `Remote` locations (`admin:///…`) are read
        // through the backend this registry routes them to (a weak reference:
        // the routes own the archive file system).
        let routes = Arc::new_cyclic(|routes: &Weak<RwLock<Routes>>| {
            let routes = routes.clone();
            // Local archive files of an elevated session are read through the
            // helper too.
            let remote: RemoteFiles = Arc::new(move |location: &Location| {
                let routes = routes.upgrade()?;
                let routes = routes.read().unwrap_or_else(PoisonError::into_inner);
                match location {
                    Location::Remote { uri } => routes.remote(uri),
                    Location::Local(_) => {
                        routes.elevated.clone().map(|helper| helper as Arc<dyn Vfs>)
                    }
                    _ => None,
                }
            });
            RwLock::new(Routes {
                archive: Arc::new(ArchiveVfs::new(config).with_remote_files(remote)),
                exact: HashMap::new(),
                schemes: HashMap::new(),
                namespaces: Vec::new(),
                fallback_remote: None,
                elevated: None,
            })
        });
        Self {
            local: Arc::new(LocalVfs),
            unsupported: Arc::new(UnsupportedVfs),
            routes,
            job_trash: None,
        }
    }

    /// The same registry for one job, however many items it looks up: the trash,
    /// which can only find an item by listing itself, does so once for the job.
    #[must_use]
    pub fn for_job(&self) -> Self {
        let mut registry = self.clone();
        registry.job_trash.get_or_insert_default();
        registry
    }

    fn read(&self) -> RwLockReadGuard<'_, Routes> {
        self.routes.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Routes> {
        self.routes.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the backend for `Remote` locations of any scheme without a scheme
    /// provider. Same as [`VfsRegistry::set_fallback_remote`] with
    /// [`RemoteSchemes::Any`].
    pub fn set_remote(&self, vfs: Arc<dyn Vfs>) {
        self.set_fallback_remote(vfs, RemoteSchemes::Any);
    }

    /// Sets the backend for `Remote` locations whose scheme has no provider of its own
    /// (in the app: `GioVfs`, with the schemes GIO reports), replacing the previous one.
    pub fn set_fallback_remote(&self, vfs: Arc<dyn Vfs>, schemes: RemoteSchemes) {
        self.write().fallback_remote = Some((vfs, schemes));
    }

    /// Applies a new archive configuration, keeping the registered archive formats.
    pub fn set_archives_config(&self, config: crate::ArchivesConfig) {
        let mut routes = self.write();
        routes.archive = Arc::new(routes.archive.with_config(config));
    }

    /// Adds an archive format in front of the others (see [`ArchiveVfs::with_format`]).
    pub fn add_archive_format(&self, format: Arc<dyn ArchiveFormat>) {
        let mut routes = self.write();
        routes.archive = Arc::new(routes.archive.with_format(format));
    }

    /// Replaces the archive formats of plugins, which come after all others (see
    /// [`ArchiveVfs::with_plugin_formats`]). Without any, which is how it starts,
    /// no plugin is used; that also deletes the temporary copies made for plugins,
    /// so do it before the program ends.
    pub fn set_plugin_formats(&self, formats: Vec<Arc<dyn ArchiveFormat>>) {
        let mut routes = self.write();
        routes.archive = Arc::new(routes.archive.with_plugin_formats(formats));
    }

    /// The archive file system (with the current configuration and formats).
    pub fn archives(&self) -> Arc<ArchiveVfs> {
        self.read().archive.clone()
    }

    /// Routes exactly `location` (not its descendants) to `vfs`, ahead of every other
    /// rule. Registering a location again replaces its backend; the previous one is
    /// returned. Remove it with [`VfsRegistry::unregister`] when done.
    pub fn register(&self, location: Location, vfs: Arc<dyn Vfs>) -> Option<Arc<dyn Vfs>> {
        self.write().exact.insert(location, vfs)
    }

    /// Removes an exact registration and returns its backend.
    pub fn unregister(&self, location: &Location) -> Option<Arc<dyn Vfs>> {
        self.write().exact.remove(location)
    }

    /// Routes `Remote` locations whose URI scheme is `scheme` (compared
    /// case-insensitively, without the `:`) to `vfs`, replacing and returning a
    /// previous provider of the scheme. One backend serves the whole scheme: it
    /// receives the full location in every call.
    pub fn register_scheme(&self, scheme: &str, vfs: Arc<dyn Vfs>) -> Option<Arc<dyn Vfs>> {
        self.write()
            .schemes
            .insert(scheme.to_ascii_lowercase(), vfs)
    }

    /// Removes the provider of `scheme` (case-insensitive) and returns it.
    pub fn unregister_scheme(&self, scheme: &str) -> Option<Arc<dyn Vfs>> {
        self.write().schemes.remove(&scheme.to_ascii_lowercase())
    }

    /// Routes `Virtual` locations whose id starts with `prefix` (by convention a
    /// namespace ending in `:`, such as `"search:"`) to `vfs`. The longest matching
    /// prefix wins. Registering a prefix again replaces and returns its provider.
    pub fn register_virtual_namespace(
        &self,
        prefix: &str,
        vfs: Arc<dyn Vfs>,
    ) -> Option<Arc<dyn Vfs>> {
        let mut routes = self.write();
        if let Some((_, existing)) = routes
            .namespaces
            .iter_mut()
            .find(|(existing, _)| existing == prefix)
        {
            return Some(std::mem::replace(existing, vfs));
        }
        routes.namespaces.push((prefix.to_owned(), vfs));
        routes
            .namespaces
            .sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        None
    }

    /// Removes the provider of a virtual-id namespace prefix and returns it.
    pub fn unregister_virtual_namespace(&self, prefix: &str) -> Option<Arc<dyn Vfs>> {
        let mut routes = self.write();
        let index = routes
            .namespaces
            .iter()
            .position(|(existing, _)| existing == prefix)?;
        Some(routes.namespaces.remove(index).1)
    }

    /// The backend for `location`; see the type documentation for the order.
    pub fn resolve(&self, location: &Location) -> Arc<dyn Vfs> {
        let routes = self.read();
        if !routes.exact.is_empty()
            && let Some(vfs) = routes.exact.get(location)
        {
            return vfs.clone();
        }
        match location {
            Location::Local(_) => match &routes.elevated {
                Some(helper) => helper.clone() as Arc<dyn Vfs>,
                None => self.local.clone(),
            },
            Location::Archive { .. } => routes.archive.clone(),
            Location::Remote { uri } => {
                let vfs = routes
                    .remote(uri)
                    .unwrap_or_else(|| self.unsupported.clone());
                match &self.job_trash {
                    Some(view) if crate::trash::is_trash(location) => {
                        view.get_or_init(|| vfs.for_job().unwrap_or(vfs)).clone()
                    }
                    _ => vfs,
                }
            }
            Location::Virtual { id } => routes
                .namespaces
                .iter()
                .find(|(prefix, _)| id.starts_with(prefix.as_str()))
                .map_or_else(|| self.unsupported.clone(), |(_, vfs)| vfs.clone()),
        }
    }

    /// The [`FsInfo`] of the backend that handles `location`.
    pub fn info(&self, location: &Location) -> FsInfo {
        self.resolve(location).info(location)
    }

    /// Whether `location` can be opened again in a new process, from the location
    /// alone: what the session may save. Asks the backend that handles the location
    /// ([`Vfs::restorable`]); an archive additionally needs a restorable container.
    /// A virtual location nobody provides is not restorable.
    pub fn is_restorable(&self, location: &Location) -> bool {
        if let Location::Archive { container, .. } = location
            && !self.is_restorable(container)
        {
            return false;
        }
        self.resolve(location).restorable(location)
    }

    /// The URI schemes with a backend, lowercase and sorted: registered scheme
    /// providers plus those the fallback remote backend lists. A fallback that accepts
    /// [`RemoteSchemes::Any`] adds nothing here; use [`VfsRegistry::handles_scheme`] to
    /// test one scheme.
    pub fn schemes(&self) -> Vec<String> {
        let routes = self.read();
        let mut schemes: BTreeSet<String> = routes.schemes.keys().cloned().collect();
        if let Some((_, RemoteSchemes::Only(fallback))) = &routes.fallback_remote {
            schemes.extend(fallback.iter().cloned());
        }
        schemes.into_iter().collect()
    }

    /// Whether `Remote` locations with this scheme (case-insensitive) have a backend.
    pub fn handles_scheme(&self, scheme: &str) -> bool {
        let scheme = scheme.to_ascii_lowercase();
        let routes = self.read();
        routes.schemes.contains_key(&scheme)
            || routes
                .fallback_remote
                .as_ref()
                .is_some_and(|(_, schemes)| schemes.accepts(Some(&scheme)))
    }

    /// The backend of `Location::Local` locations: [`LocalVfs`], or the elevation
    /// helper while the session is elevated.
    pub fn local(&self) -> Arc<dyn Vfs> {
        match &self.read().elevated {
            Some(helper) => helper.clone() as Arc<dyn Vfs>,
            None => self.local.clone(),
        }
    }

    /// Elevates the session: from now on every `Local` location (listing, reading,
    /// jobs, the archive files of archive locations) goes through `helper`, with its
    /// rights, instead of [`LocalVfs`]. Replaces and returns a previous helper.
    /// Locations already resolved keep their backend until resolved again.
    pub fn elevate(&self, helper: Arc<HelperVfs>) -> Option<Arc<HelperVfs>> {
        self.write().elevated.replace(helper)
    }

    /// Leaves elevated mode (the user left it, or the helper stopped): `Local`
    /// locations go through [`LocalVfs`] again. Returns the helper, which is closed
    /// once its last user drops it.
    pub fn unelevate(&self) -> Option<Arc<HelperVfs>> {
        self.write().elevated.take()
    }

    /// The elevation helper while the session is elevated.
    pub fn elevation(&self) -> Option<Arc<HelperVfs>> {
        self.read().elevated.clone()
    }

    /// Whether local files go through the elevation helper.
    pub fn is_elevated(&self) -> bool {
        self.read().elevated.is_some()
    }

    /// Leaves elevated mode when the helper has stopped (its calls fail with
    /// [`VfsError::Helper`](crate::VfsError::Helper)); `true` when it did. The UI
    /// calls it after such an error and tells the user.
    pub fn drop_dead_elevation(&self) -> bool {
        let mut routes = self.write();
        if routes
            .elevated
            .as_ref()
            .is_some_and(|helper| !helper.connection().is_alive())
        {
            routes.elevated = None;
            return true;
        }
        false
    }

    /// The native path of `location` when this process may use it directly
    /// (`std::fs`, external programs): a `Local` location whose backend is
    /// [`LocalVfs`] ([`Vfs::native_paths`]). `None` for other locations and for
    /// every local path while the session is elevated.
    pub fn native_path<'a>(&self, location: &'a Location) -> Option<&'a Path> {
        match location {
            Location::Local(path) if self.resolve(location).native_paths() => Some(path),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::path::PathBuf;

    use super::*;
    use crate::location::ArchivePath;
    use crate::vfs::{
        CancelToken, DirectoryModel, FsKind, FsTraits, MemoryVfs, PathStyle, ReadOnlyReason,
        VfsCaps,
    };
    use crate::{Attrs, Entry, EntryKind, VfsError};

    fn memory() -> Arc<dyn Vfs> {
        Arc::new(MemoryVfs::new(Vec::new()))
    }

    fn remote(uri: &str) -> Location {
        Location::Remote { uri: uri.into() }
    }

    fn virtual_id(id: &str) -> Location {
        Location::Virtual { id: id.into() }
    }

    fn same(a: &Arc<dyn Vfs>, b: &Arc<dyn Vfs>) -> bool {
        Arc::ptr_eq(a, b)
    }

    fn kind(registry: &VfsRegistry, location: &Location) -> FsKind {
        registry.info(location).kind
    }

    #[test]
    fn remote_backend_routes_descendants_and_exact_registrations_take_precedence() {
        let registry = VfsRegistry::default();
        let remote_vfs = memory();
        registry.set_remote(remote_vfs.clone());
        let root = remote("sftp://example.test/");
        let child = remote("sftp://example.test/dir/file");
        assert!(same(&registry.resolve(&child), &remote_vfs));
        let override_vfs = memory();
        registry.register(root.clone(), override_vfs.clone());
        assert!(same(&registry.resolve(&root), &override_vfs));
        assert!(same(&registry.resolve(&child), &remote_vfs));
    }

    #[test]
    fn virtual_locations_are_not_restorable_unless_the_provider_says_so() {
        struct Rebuildable(MemoryVfs);
        impl Vfs for Rebuildable {
            fn capabilities(&self) -> VfsCaps {
                self.0.capabilities()
            }
            fn restorable(&self, _location: &Location) -> bool {
                true
            }
            fn read_dir(
                &self,
                location: &Location,
                cancel: &CancelToken,
                sink: &mut dyn FnMut(Vec<Entry>),
            ) -> Result<(), VfsError> {
                self.0.read_dir(location, cancel, sink)
            }
            fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
                self.0.stat(location)
            }
            fn open_read(
                &self,
                location: &Location,
            ) -> Result<Box<dyn crate::vfs::ReadSeek + Send>, VfsError> {
                self.0.open_read(location)
            }
            fn open_write(
                &self,
                location: &Location,
                opts: crate::vfs::WriteOpts,
            ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
                self.0.open_write(location, opts)
            }
            fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
                self.0.create_dir(location)
            }
            fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
                self.0.remove(location, recursive)
            }
            fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
                self.0.rename(from, to)
            }
        }
        let registry = VfsRegistry::default();
        registry.register_virtual_namespace("mem:", memory());
        registry.register_virtual_namespace(
            "rebuild:",
            Arc::new(Rebuildable(MemoryVfs::new(Vec::new()))),
        );
        registry.register(virtual_id("exact"), memory());
        let zip = |container: Location| Location::Archive {
            container: Box::new(container),
            inner: ArchivePath(PathBuf::new()),
        };
        let table = [
            (Location::local("/tmp"), true),
            (remote("smb://host/share"), true),
            (zip(Location::local("/tmp/a.zip")), true),
            (virtual_id("mem:1"), false),
            (virtual_id("exact"), false),
            (virtual_id("unknown:1"), false),
            (virtual_id("rebuild:1"), true),
            (zip(virtual_id("mem:1")), false),
            (zip(zip(virtual_id("rebuild:1"))), true),
        ];
        for (location, expected) in table {
            assert_eq!(registry.is_restorable(&location), expected, "{location}");
        }
    }

    #[test]
    fn info_comes_from_the_resolved_backend() {
        let registry = VfsRegistry::default();
        assert_eq!(registry.info(&Location::local("/")).kind, FsKind::LOCAL);
        let search = virtual_id("search");
        registry.register(search.clone(), memory());
        let info = registry.info(&search);
        assert_eq!(info.kind, FsKind::MEMORY);
        assert_eq!(info.read_only, Some(ReadOnlyReason::Backend));
    }

    #[test]
    fn resolution_order() {
        enum Expect<'a> {
            Same(&'a Arc<dyn Vfs>),
            Kind(FsKind),
        }
        let registry = VfsRegistry::default();
        let exact = memory();
        let sftp = memory();
        let fallback = memory();
        let search = memory();
        let search_pinned = memory();
        registry.register(remote("sftp://host/pinned"), exact.clone());
        registry.register(virtual_id("search:7"), exact.clone());
        registry.register(Location::local("/pinned"), exact.clone());
        registry.register_scheme("sftp", sftp.clone());
        registry.set_fallback_remote(fallback.clone(), RemoteSchemes::only(["sftp", "smb"]));
        registry.register_virtual_namespace("search:", search.clone());
        registry.register_virtual_namespace("search:pinned:", search_pinned.clone());
        let archive = Location::Archive {
            container: Box::new(Location::local("/tmp/a.zip")),
            inner: ArchivePath(PathBuf::new()),
        };
        let table = [
            (Location::local("/pinned"), Expect::Same(&exact)),
            (Location::local("/other"), Expect::Kind(FsKind::LOCAL)),
            (remote("sftp://host/pinned"), Expect::Same(&exact)),
            (remote("sftp://host/other"), Expect::Same(&sftp)),
            (remote("smb://host/share"), Expect::Same(&fallback)),
            (remote("ftp://host/"), Expect::Kind(FsKind::UNSUPPORTED)),
            (remote("no scheme"), Expect::Kind(FsKind::UNSUPPORTED)),
            (virtual_id("search:7"), Expect::Same(&exact)),
            (virtual_id("search:8"), Expect::Same(&search)),
            (virtual_id("search:pinned:1"), Expect::Same(&search_pinned)),
            (virtual_id("other:1"), Expect::Kind(FsKind::UNSUPPORTED)),
        ];
        for (location, expect) in table {
            match expect {
                Expect::Same(vfs) => {
                    assert!(same(&registry.resolve(&location), vfs), "{location}");
                }
                Expect::Kind(expected) => {
                    assert_eq!(kind(&registry, &location), expected, "{location}");
                }
            }
        }
        let archive_vfs: Arc<dyn Vfs> = registry.read().archive.clone();
        assert!(same(&registry.resolve(&archive), &archive_vfs));
    }

    #[test]
    fn schemes_are_case_insensitive() {
        let registry = VfsRegistry::default();
        let vfs = memory();
        registry.register_scheme("S3", vfs.clone());
        assert!(same(&registry.resolve(&remote("s3://bucket/key")), &vfs));
        assert!(same(&registry.resolve(&remote("S3://bucket/key")), &vfs));
        assert!(registry.handles_scheme("s3"));
        assert!(registry.handles_scheme("S3"));
        registry.set_fallback_remote(memory(), RemoteSchemes::only(["SFTP"]));
        assert!(registry.handles_scheme("sftp"));
        assert!(!same(&registry.resolve(&remote("SFTP://h/")), &vfs));
        assert_ne!(kind(&registry, &remote("Sftp://h/")), FsKind::UNSUPPORTED);
        assert_eq!(registry.schemes(), ["s3", "sftp"]);
        assert_eq!(registry.unregister_scheme("s3").map(|_| ()), Some(()));
        assert_eq!(registry.schemes(), ["sftp"]);
    }

    #[test]
    fn uri_schemes_follow_rfc_3986() {
        assert_eq!(uri_scheme("SFTP://h/").as_deref(), Some("sftp"));
        assert_eq!(uri_scheme("svn+ssh://h/").as_deref(), Some("svn+ssh"));
        assert_eq!(uri_scheme("mailto:x").as_deref(), Some("mailto"));
        assert_eq!(uri_scheme("/etc/passwd"), None);
        assert_eq!(uri_scheme("1a://x"), None);
        assert_eq!(uri_scheme("://x"), None);
        assert_eq!(uri_scheme("a b://x"), None);
    }

    #[test]
    fn an_any_fallback_takes_every_remote_location() {
        let registry = VfsRegistry::default();
        let fallback = memory();
        registry.set_remote(fallback.clone());
        assert!(same(&registry.resolve(&remote("whatever://x")), &fallback));
        assert!(registry.handles_scheme("whatever"));
        assert_eq!(registry.schemes(), Vec::<String>::new());
    }

    #[test]
    fn unknown_schemes_never_reach_the_local_file_system() {
        let passwd = std::env::temp_dir().join(format!("lcmd-registry-{}", std::process::id()));
        std::fs::write(&passwd, b"secret").unwrap();
        let uri = format!("foo://{}", passwd.display());
        let registry = VfsRegistry::default();
        registry.set_fallback_remote(memory(), RemoteSchemes::only(["sftp"]));
        for uri in [uri.as_str(), "foo:///etc/passwd", "/etc/passwd", "file"] {
            let location = remote(uri);
            let vfs = registry.resolve(&location);
            assert!(!same(&vfs, &registry.local()), "{uri}");
            assert!(matches!(vfs.stat(&location), Err(VfsError::Unsupported)));
            assert!(matches!(
                vfs.open_read(&location),
                Err(VfsError::Unsupported)
            ));
            assert!(matches!(
                vfs.read_dir(&location, &CancelToken::default(), &mut |_| {}),
                Err(VfsError::Unsupported)
            ));
            let info = registry.info(&location);
            assert_eq!(info.kind, FsKind::UNSUPPORTED);
            assert!(info.caps.is_empty());
        }
        assert!(
            registry
                .info(&remote("foo:///etc/passwd"))
                .label
                .contains("“foo:”")
        );
        // Without any remote backend at all.
        let bare = VfsRegistry::default();
        let location = remote(&uri);
        assert!(matches!(
            bare.resolve(&location).open_read(&location),
            Err(VfsError::Unsupported)
        ));
        assert!(!bare.handles_scheme("foo"));
        std::fs::remove_file(passwd).unwrap();
    }

    #[test]
    fn registrations_are_replaced_and_removed() {
        let registry = VfsRegistry::default();
        let location = virtual_id("search-1");
        let first = memory();
        let second = memory();
        assert!(registry.register(location.clone(), first.clone()).is_none());
        let previous = registry.register(location.clone(), second.clone());
        assert!(previous.is_some_and(|previous| same(&previous, &first)));
        assert!(same(&registry.resolve(&location), &second));
        assert_eq!(registry.read().exact.len(), 1);
        assert!(registry.unregister(&location).is_some());
        assert!(registry.unregister(&location).is_none());
        assert_eq!(kind(&registry, &location), FsKind::UNSUPPORTED);

        // Clones share the routes.
        let clone = registry.clone();
        clone.register(location.clone(), first.clone());
        assert!(same(&registry.resolve(&location), &first));

        let namespace = memory();
        assert!(
            registry
                .register_virtual_namespace("branch:", memory())
                .is_none()
        );
        assert!(
            registry
                .register_virtual_namespace("branch:", namespace.clone())
                .is_some()
        );
        assert!(same(&registry.resolve(&virtual_id("branch:3")), &namespace));
        assert!(registry.unregister_virtual_namespace("branch:").is_some());
        assert_eq!(
            kind(&registry, &virtual_id("branch:3")),
            FsKind::UNSUPPORTED
        );
    }

    #[test]
    fn virtual_ids_route_by_namespace_and_existing_ids_keep_working() {
        let registry = VfsRegistry::default();
        let results = memory();
        registry.register_virtual_namespace("results:", results.clone());
        assert!(same(&registry.resolve(&virtual_id("results:a")), &results));
        assert_eq!(
            kind(&registry, &virtual_id("results")),
            FsKind::UNSUPPORTED,
            "the prefix must match"
        );
        // Today's app ids ("search-N", "branch-N") are exact registrations.
        for id in ["search-1", "branch-1"] {
            let vfs = memory();
            registry.register(virtual_id(id), vfs.clone());
            assert!(same(&registry.resolve(&virtual_id(id)), &vfs));
        }
    }

    /// A toy object store: flat keys, directories emulated from key prefixes.
    struct MockObjectStore {
        keys: Vec<(&'static str, u64)>,
    }

    impl MockObjectStore {
        fn prefix(location: &Location) -> Result<&str, VfsError> {
            let Location::Remote { uri } = location else {
                return Err(VfsError::Unsupported);
            };
            // The scheme is case-insensitive; the key prefix is not.
            uri.split_once("://bucket/")
                .map(|(_, prefix)| prefix)
                .ok_or_else(|| VfsError::NotFound(uri.clone()))
        }

        fn entry(name: &str, uri: String, kind: EntryKind, size: Option<u64>) -> Entry {
            Entry {
                name: name.into(),
                location: Location::Remote { uri },
                kind,
                size,
                modified: None,
                created: None,
                attrs: Attrs::default(),
                content_type: None,
                extra: crate::Properties::default(),
            }
        }
    }

    impl Vfs for MockObjectStore {
        fn capabilities(&self) -> VfsCaps {
            VfsCaps::READ
        }

        fn info(&self, _location: &Location) -> FsInfo {
            FsInfo {
                kind: FsKind::from_static("mock"),
                label: Cow::Borrowed("Mock object store"),
                caps: VfsCaps::READ,
                traits: FsTraits {
                    path_style: PathStyle::ObjectKey,
                    directories: DirectoryModel::Emulated,
                    ..FsTraits::posix()
                },
                properties: crate::property::no_descriptors(),
                read_only: Some(ReadOnlyReason::Backend),
            }
        }

        fn read_dir(
            &self,
            location: &Location,
            _cancel: &CancelToken,
            sink: &mut dyn FnMut(Vec<Entry>),
        ) -> Result<(), VfsError> {
            let prefix = Self::prefix(location)?;
            let mut dirs = BTreeSet::new();
            let mut entries = Vec::new();
            for (key, size) in &self.keys {
                let Some(rest) = key.strip_prefix(prefix) else {
                    continue;
                };
                match rest.split_once('/') {
                    Some((dir, _)) => {
                        dirs.insert(dir);
                    }
                    None => entries.push(Self::entry(
                        rest,
                        format!("mock://bucket/{key}"),
                        EntryKind::File,
                        Some(*size),
                    )),
                }
            }
            entries.extend(dirs.into_iter().map(|dir| {
                Self::entry(
                    dir,
                    format!("mock://bucket/{prefix}{dir}/"),
                    EntryKind::Dir,
                    None,
                )
            }));
            sink(entries);
            Ok(())
        }

        fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
            Err(VfsError::NotFound(location.to_string()))
        }

        fn open_read(
            &self,
            _location: &Location,
        ) -> Result<Box<dyn crate::vfs::ReadSeek + Send>, VfsError> {
            Err(VfsError::Unsupported)
        }

        fn open_write(
            &self,
            _location: &Location,
            _opts: crate::vfs::WriteOpts,
        ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
            Err(VfsError::Unsupported)
        }

        fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }

        fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }

        fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
    }

    #[test]
    fn an_object_store_provider_lists_through_the_registry() {
        let registry = VfsRegistry::default();
        registry.set_fallback_remote(memory(), RemoteSchemes::only(["sftp"]));
        assert!(!registry.handles_scheme("mock"));
        registry.register_scheme(
            "mock",
            Arc::new(MockObjectStore {
                keys: vec![
                    ("readme.txt", 5),
                    ("photos/2026/a.jpg", 10),
                    ("photos/b.jpg", 20),
                ],
            }),
        );
        assert_eq!(registry.schemes(), ["mock", "sftp"]);

        let list = |uri: &str| {
            let location = remote(uri);
            let mut names = Vec::new();
            registry
                .resolve(&location)
                .read_dir(&location, &CancelToken::default(), &mut |batch| {
                    names.extend(batch.into_iter().map(|entry| {
                        let marker = if entry.is_dir() { "/" } else { "" };
                        format!("{}{marker}", entry.name.to_string_lossy())
                    }));
                })
                .unwrap();
            names.sort();
            names
        };
        assert_eq!(list("mock://bucket/"), ["photos/", "readme.txt"]);
        assert_eq!(list("MOCK://bucket/photos/"), ["2026/", "b.jpg"]);

        let info = registry.info(&remote("mock://bucket/photos/"));
        assert_eq!(info.kind.as_str(), "mock");
        assert_eq!(info.traits.path_style, PathStyle::ObjectKey);
        assert_eq!(info.traits.directories, DirectoryModel::Emulated);
    }
}
