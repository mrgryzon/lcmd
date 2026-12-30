//! The trash through `GVfs`'s `trash:///` ([`GioTrash`]): the backend of
//! [`lcmd_core::trash::TrashVfs`] where `GVfs` is available. It is what a Flatpak
//! sandbox needs: the `trash` crate would look into the sandbox's own data directory,
//! `GVfs` asks the host's trash service.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gio::prelude::*;
use lcmd_core::trash::{ROOT_URI, RecordStamp, SystemTrash, TrashBackend, TrashItem};
use lcmd_core::vfs::{CancelToken, TrashArrivals};
use lcmd_core::{BasicPlatform, Entry, Location, PlatformServices, Vfs, VfsError, job_scope};

use crate::GioVfs;

const ATTRIBUTES: &str = concat!(
    "standard::name,standard::display-name,standard::type,standard::size,",
    "standard::symlink-target,",
    "trash::orig-path,trash::deletion-date"
);

/// `GVfs`'s trash. Entries are the children of `trash:///`; an item's id is the name
/// `GVfs` gives it there.
#[derive(Clone, Copy, Debug, Default)]
pub struct GioTrash;

impl GioTrash {
    /// Whether `GVfs` can list the trash here (the `trash` scheme exists and its
    /// daemon answers). Blocks while the daemon starts: call it off the main
    /// loop where that matters.
    #[must_use]
    pub fn available() -> bool {
        let root = crate::file_for_uri(ROOT_URI);
        root.enumerate_children(
            "standard::name",
            gio::FileQueryInfoFlags::NONE,
            None::<&gio::Cancellable>,
        )
        .is_ok()
    }

    fn item_file(id: &str) -> gio::File {
        crate::file_for_uri(ROOT_URI).child(id)
    }

    /// Every top-level item with what the daemon says about it.
    fn enumerate(attributes: &str) -> Result<Vec<gio::FileInfo>, VfsError> {
        // Listed for a job, it stops when the job is cancelled: a full trash
        // takes seconds.
        let job = job_scope::current();
        crate::file_for_uri(ROOT_URI)
            .enumerate_children(
                attributes,
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                None::<&gio::Cancellable>,
            )
            .map_err(|e| error(ROOT_URI, &e))?
            .map(|info| match &job {
                Some(job) if job.cancel().is_cancelled() => Err(VfsError::Cancelled),
                _ => info.map_err(|e| error(ROOT_URI, &e)),
            })
            .collect()
    }

    fn item_from(info: &gio::FileInfo) -> TrashItem {
        let id = info.name().to_string_lossy().into_owned();
        let original: Option<PathBuf> = info
            .attribute_byte_string("trash::orig-path")
            .map(|path| PathBuf::from(path.to_string()));
        let name = original.as_deref().and_then(Path::file_name).map_or_else(
            || OsString::from(info.display_name().as_str()),
            OsString::from,
        );
        let is_dir = info.file_type() == gio::FileType::Directory;
        let deleted = info
            .attribute_string("trash::deletion-date")
            .and_then(|text| parse_deletion_date(&text));
        TrashItem {
            id,
            name,
            // A missing path stays empty, so restoring is refused as unsafe.
            original_path: original.unwrap_or_default(),
            deleted,
            size: (!is_dir).then(|| u64::try_from(info.size()).unwrap_or(0)),
            is_dir,
            link: (info.file_type() == gio::FileType::SymbolicLink)
                .then(|| info.attribute_byte_string("standard::symlink-target"))
                .flatten()
                .map(|target| OsString::from(target.to_string())),
        }
    }
}

/// `trash::deletion-date` is an ISO 8601 date in the local time zone, without offset.
fn parse_deletion_date(text: &str) -> Option<SystemTime> {
    let zone = glib::TimeZone::local();
    let date = glib::DateTime::from_iso8601(text, Some(&zone)).ok()?;
    let seconds = u64::try_from(date.to_unix()).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(seconds))
}

fn error(what: &str, error: &glib::Error) -> VfsError {
    match error.kind::<gio::IOErrorEnum>() {
        Some(gio::IOErrorEnum::NotFound) => VfsError::NotFound(what.to_owned()),
        Some(gio::IOErrorEnum::PermissionDenied) => VfsError::PermissionDenied(what.to_owned()),
        Some(gio::IOErrorEnum::Cancelled) => VfsError::Cancelled,
        _ => VfsError::Io {
            location: what.to_owned(),
            source: io::Error::other(error.message().to_string()),
        },
    }
}

/// The record and the data of a trash item in a local trash directory
/// (`…/info/<name>.trashinfo`, `…/files/<name>`), by the item's target URI; `None`
/// for a URI that is not such a place. Nothing is read.
#[cfg(target_os = "linux")]
fn local_paths(target: &str) -> Option<(PathBuf, PathBuf)> {
    let data = crate::file_for_uri(target).path()?;
    let name = data.file_name()?;
    let files = data.parent()?;
    if files.file_name()? != "files" {
        return None;
    }
    let mut record = name.to_owned();
    record.push(".trashinfo");
    let record = files.parent()?.join("info").join(record);
    Some((record, data))
}

/// [`local_paths`] of `file`, when the record is visible to this process. Asks the
/// daemon.
#[cfg(target_os = "linux")]
fn local_item(file: &gio::File) -> Option<(PathBuf, PathBuf)> {
    let info = file
        .query_info(
            "standard::target-uri",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            None::<&gio::Cancellable>,
        )
        .ok()?;
    let (record, data) = local_paths(&info.attribute_string("standard::target-uri")?)?;
    std::fs::symlink_metadata(&record)
        .is_ok_and(|metadata| metadata.is_file())
        .then_some((record, data))
}

impl TrashBackend for GioTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        Ok(Self::enumerate(ATTRIBUTES)?
            .iter()
            .map(Self::item_from)
            .collect())
    }

    #[cfg(target_os = "linux")]
    fn for_job(&self) -> Option<Arc<dyn TrashBackend>> {
        Some(Arc::new(job::JobTrash::default()))
    }

    fn lists_to_find(&self) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    fn change_stamp(&self) -> Option<(u64, SystemTime)> {
        SystemTrash.change_stamp()
    }

    /// Outside a Flatpak sandbox lcmd trashes with the `trash` crate, whose records
    /// are read directly: `GVfs` would have to list the whole trash.
    #[cfg(target_os = "linux")]
    fn watch(&self, sources: &[PathBuf]) -> Option<TrashArrivals> {
        SystemTrash.watch(sources)
    }

    #[cfg(target_os = "linux")]
    fn takes_record_ids(&self) -> bool {
        !PlatformServices::capabilities(&BasicPlatform).flatpak_sandbox
    }

    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        #[cfg(test)]
        tests::ITEM_REQUESTS.fetch_add(1, Ordering::Relaxed);
        let file = Self::item_file(id);
        match file.query_info(
            ATTRIBUTES,
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            None::<&gio::Cancellable>,
        ) {
            Ok(info) => Ok(Some(Self::item_from(&info))),
            Err(e) if e.matches(gio::IOErrorEnum::NotFound) => Ok(None),
            Err(e) => Err(error(id, &e)),
        }
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        Some(Location::Remote {
            uri: Self::item_file(&item.id).uri().to_string(),
        })
    }

    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        #[cfg(test)]
        tests::ITEM_REQUESTS.fetch_add(1, Ordering::Relaxed);
        GioVfs.stat(&self.content(item)?).ok()
    }

    #[cfg(target_os = "linux")]
    fn data_path(&self, item: &TrashItem) -> Option<PathBuf> {
        #[cfg(test)]
        tests::ITEM_REQUESTS.fetch_add(1, Ordering::Relaxed);
        local_item(&Self::item_file(&item.id)).map(|(_, data)| data)
    }

    fn content_vfs(&self) -> Arc<dyn Vfs> {
        Arc::new(GioVfs)
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        #[cfg(test)]
        tests::ITEM_REQUESTS.fetch_add(1, Ordering::Relaxed);
        Self::item_file(&item.id)
            .move_(
                &gio::File::for_path(destination),
                gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
                None::<&gio::Cancellable>,
                None,
            )
            .map_err(|e| error(&destination.display().to_string(), &e))
    }

    /// Deletes the whole item at once: `GVfs` refuses to delete anything below a
    /// top-level item ("Items in the trash may not be modified"), and removes a
    /// folder with its contents itself. It cannot when the item is a read-only folder
    /// (it moves the item into its `expunged` folder first, and moving a folder needs
    /// write access to it): then, for a trash directory this process can see, the
    /// item is removed directly ([`lcmd_core::trash::purge_local`]).
    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        #[cfg(test)]
        tests::ITEM_REQUESTS.fetch_add(1, Ordering::Relaxed);
        let file = Self::item_file(&item.id);
        match file.delete(None::<&gio::Cancellable>) {
            Ok(()) => Ok(()),
            Err(e)
                if e.matches(gio::IOErrorEnum::NotFound)
                    || e.matches(gio::IOErrorEnum::Cancelled) =>
            {
                Err(error(&item.id, &e))
            }
            Err(e) => {
                #[cfg(target_os = "linux")]
                if let Some((record, data)) = local_item(&file) {
                    return lcmd_core::trash::purge_local(&record, &data);
                }
                Err(error(&item.id, &e))
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod job;

static PREFER_SYSTEM: AtomicBool = AtomicBool::new(false);

/// Makes [`AutoTrash`] use the `trash` crate instead of `GVfs`, if it has not chosen
/// yet. For tests, whose isolated data directory `GVfs`'s daemon (started by the
/// session bus, with its own environment) does not know. The environment variable
/// `LCMD_TRASH_BACKEND` (`system` or `gio`) does the same for a whole run.
pub fn prefer_system_trash() {
    PREFER_SYSTEM.store(true, Ordering::Relaxed);
}

/// Whether `GVfs`'s trash daemon looks into the same trash that lcmd puts files into.
/// Outside a Flatpak sandbox lcmd trashes with the `trash` crate, which uses
/// `$XDG_DATA_HOME/Trash`, while the daemon (started by the session bus, with the
/// session's environment) uses the session's data home. When a run sets another
/// `XDG_DATA_HOME` than `$HOME/.local/share` they differ: a trashed file is then
/// not listed in `trash:///` and its move to the trash cannot be undone. Inside a
/// sandbox the portal trashes into the host's trash, which is the daemon's.
fn gvfs_sees_our_trash(
    flatpak: bool,
    data_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> bool {
    if flatpak {
        return true;
    }
    match (data_home.filter(|value| !value.is_empty()), home) {
        (None, _) => true,
        (Some(data_home), Some(home)) => {
            Path::new(data_home) == Path::new(home).join(".local/share")
        }
        (Some(_), None) => false,
    }
}

/// The trash backend of the app: `GVfs` where it can list `trash:///`, else the `trash`
/// crate. Chosen on first use (that is on a listing worker, since probing may start
/// the `GVfs` trash daemon) and kept for the run.
#[derive(Default)]
pub struct AutoTrash {
    chosen: OnceLock<Arc<dyn TrashBackend>>,
}

impl AutoTrash {
    fn backend(&self) -> &Arc<dyn TrashBackend> {
        self.chosen.get_or_init(|| {
            let forced = std::env::var("LCMD_TRASH_BACKEND").ok();
            let gio = match forced.as_deref() {
                Some("system") => false,
                Some("gio") => true,
                _ => {
                    !PREFER_SYSTEM.load(Ordering::Relaxed)
                        && gvfs_sees_our_trash(
                            PlatformServices::capabilities(&BasicPlatform).flatpak_sandbox,
                            std::env::var_os("XDG_DATA_HOME").as_deref(),
                            std::env::var_os("HOME").as_deref(),
                        )
                        && GioTrash::available()
                }
            };
            if gio {
                Arc::new(GioTrash)
            } else {
                Arc::new(SystemTrash)
            }
        })
    }
}

impl TrashBackend for AutoTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        self.backend().list()
    }

    fn list_batches(
        &self,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<TrashItem>),
    ) -> Result<(), VfsError> {
        self.backend().list_batches(cancel, sink)
    }

    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        self.backend().find(id)
    }

    fn lists_to_find(&self) -> bool {
        self.backend().lists_to_find()
    }

    fn for_job(&self) -> Option<Arc<dyn TrashBackend>> {
        self.backend().for_job()
    }

    fn change_stamp(&self) -> Option<(u64, SystemTime)> {
        self.backend().change_stamp()
    }

    fn watch(&self, sources: &[PathBuf]) -> Option<TrashArrivals> {
        self.backend().watch(sources)
    }

    fn takes_record_ids(&self) -> bool {
        self.backend().takes_record_ids()
    }

    fn stamp(&self, item: &TrashItem) -> Option<RecordStamp> {
        self.backend().stamp(item)
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        self.backend().content(item)
    }

    fn shows_content(&self) -> bool {
        self.backend().shows_content()
    }

    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        self.backend().own_entry(item)
    }

    fn data_path(&self, item: &TrashItem) -> Option<PathBuf> {
        self.backend().data_path(item)
    }

    fn content_vfs(&self) -> Arc<dyn Vfs> {
        self.backend().content_vfs()
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        self.backend().restore(item, destination)
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        self.backend().purge(item)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// How often the daemon was asked about or for one item.
    pub(super) static ITEM_REQUESTS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    #[test]
    fn gvfs_is_used_only_where_it_sees_the_trash_lcmd_writes_to() {
        use std::ffi::OsStr;
        let some = |text: &'static str| Some(OsStr::new(text));
        // The session's own data home, spelled out or left unset.
        assert!(gvfs_sees_our_trash(false, None, some("/home/u")));
        assert!(gvfs_sees_our_trash(false, some(""), some("/home/u")));
        assert!(gvfs_sees_our_trash(
            false,
            some("/home/u/.local/share"),
            some("/home/u")
        ));
        // A run with its own data home: the daemon would list another trash.
        assert!(!gvfs_sees_our_trash(
            false,
            some("/tmp/x/data"),
            some("/home/u")
        ));
        assert!(!gvfs_sees_our_trash(false, some("/tmp/x/data"), None));
        // A sandbox always sets it, and trashes through the portal into the host's.
        assert!(gvfs_sees_our_trash(
            true,
            some("/home/u/.var/app/a/data"),
            some("/home/u")
        ));
    }

    /// The Recycle Bin only names its items, and the app has to know it.
    #[test]
    fn the_chosen_trash_says_whether_its_items_open() {
        let trash = |chosen: Arc<dyn TrashBackend>| AutoTrash {
            chosen: OnceLock::from(chosen),
        };
        assert_eq!(
            trash(Arc::new(SystemTrash)).shows_content(),
            cfg!(not(windows))
        );
        assert!(!trash(Arc::new(Closed)).shows_content());
    }

    struct Closed;

    impl TrashBackend for Closed {
        fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
            Ok(Vec::new())
        }

        fn content(&self, _item: &TrashItem) -> Option<Location> {
            None
        }

        fn shows_content(&self) -> bool {
            false
        }

        fn restore(&self, _item: &TrashItem, _destination: &Path) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }

        fn purge(&self, _item: &TrashItem) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
    }

    #[test]
    fn deletion_dates_are_read_in_local_time() {
        let parsed = parse_deletion_date("2024-05-01T12:34:56").unwrap();
        let seconds = parsed.duration_since(UNIX_EPOCH).unwrap().as_secs();
        // Within a day of the UTC reading, whatever the zone of the machine.
        let utc = 1_714_566_896_u64;
        assert!(seconds.abs_diff(utc) <= 14 * 3600, "{seconds}");
        assert!(parse_deletion_date("not a date").is_none());
    }

    /// `GVfs`'s own trash: an item in the home trash is listed with its original
    /// path and deletion date, restored by `restore` and deleted by `purge`. Needs the
    /// `GVfs` trash daemon on the session bus (the test script starts a bus); the
    /// daemon uses the trash of `$HOME`, so the item is put there by hand.
    #[cfg(unix)]
    #[test]
    #[ignore = "requires GVfs on the session bus"]
    fn gvfs_trash_lists_restores_and_purges() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert!(
            home.starts_with(std::env::temp_dir()) || home.starts_with("/tmp"),
            "HOME must be a throwaway directory"
        );
        let trash = home.join(".local/share/Trash");
        std::fs::create_dir_all(trash.join("files")).unwrap();
        std::fs::create_dir_all(trash.join("info")).unwrap();
        let dir = std::env::temp_dir().join(format!("lcmd-gio-trash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put_record = |name: &str| {
            std::fs::write(
                trash.join("info").join(format!("{name}.trashinfo")),
                format!(
                    "[Trash Info]\nPath={}\nDeletionDate=2024-05-01T12:34:56\n",
                    dir.join(name).display()
                ),
            )
            .unwrap();
        };
        let put = |name: &str, text: &str| {
            std::fs::write(trash.join("files").join(name), text).unwrap();
            put_record(name);
        };
        let appears = |name: &str| {
            let started = std::time::Instant::now();
            loop {
                let found = GioTrash
                    .list()
                    .unwrap()
                    .into_iter()
                    .find(|item| item.name == name);
                if let Some(item) = found {
                    return item;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "{name} not listed"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        let (kept, purged) = (
            format!("gio-trash-restore-{}.txt", std::process::id()),
            format!("gio-trash-purge-{}.txt", std::process::id()),
        );
        put(&kept, "payload");
        put(&purged, "other");
        assert!(GioTrash::available());

        let item = appears(&kept);
        let original = dir.join(&kept);
        assert_eq!(item.original_path, original);
        assert!(item.deleted.is_some());
        assert_eq!(item.size, Some(7));
        assert_eq!(GioTrash.find(&item.id).unwrap().unwrap().id, item.id);
        assert!(GioTrash.content(&item).is_some());
        GioTrash.restore(&item, &original).unwrap();
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "payload");

        let item = appears(&purged);
        GioTrash.purge(&item).unwrap();
        assert!(GioTrash.find(&item.id).unwrap().is_none());

        // Folders: one with a read-only folder inside, one read-only itself. GVfs
        // refuses to delete what is below an item, and cannot move a read-only folder
        // into its expunge folder.
        let chmod = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let (nested, read_only) = (
            format!("gio-trash-folder-{}", std::process::id()),
            format!("gio-trash-ro-folder-{}", std::process::id()),
        );
        for name in [&nested, &read_only] {
            let data = trash.join("files").join(name);
            std::fs::create_dir_all(data.join("sub/ro")).unwrap();
            std::fs::write(data.join("sub/file.txt"), "x").unwrap();
            std::fs::write(data.join("sub/ro/inner.txt"), "y").unwrap();
            chmod(&data.join("sub/ro"), 0o555);
            put_record(name);
        }
        chmod(&trash.join("files").join(&read_only), 0o555);
        for name in [&nested, &read_only] {
            let item = appears(name);
            assert!(item.is_dir);
            GioTrash.purge(&item).unwrap();
            let data = trash.join("files").join(name);
            let started = std::time::Instant::now();
            while (data.exists() || GioTrash.find(&item.id).unwrap().is_some())
                && started.elapsed() < Duration::from_secs(10)
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            assert!(!data.exists(), "{name} purged");
            assert!(
                GioTrash.find(&item.id).unwrap().is_none(),
                "{name} unlisted"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// F5 of private items: the daemon tells their own permissions and time. A link
    /// comes out as a link, or when links are followed as private as what it leads to.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires GVfs on the session bus"]
    #[allow(clippy::too_many_lines)]
    fn gvfs_trash_items_are_copied_as_private_as_they_are() {
        use std::os::unix::fs::MetadataExt;

        use lcmd_core::jobs::{JobEvent, JobManager, JobState, Outcome};
        use lcmd_core::trash::{TrashVfs, item_location};

        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert!(
            home.starts_with(std::env::temp_dir()) || home.starts_with("/tmp"),
            "HOME must be a throwaway directory"
        );
        let trash = home.join(".local/share/Trash");
        std::fs::create_dir_all(trash.join("files")).unwrap();
        std::fs::create_dir_all(trash.join("info")).unwrap();
        let place = home.join(format!("copied-{}", std::process::id()));
        std::fs::create_dir_all(&place).unwrap();
        let set = |path: &Path, mode: u32| {
            let time = UNIX_EPOCH + Duration::from_secs(1_500_000_001);
            let file = std::fs::File::open(path).unwrap();
            file.set_modified(time).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let id = |what: &str| format!("own-{}-{what}", std::process::id());
        let data = |what: &str| trash.join("files").join(id(what));
        std::fs::write(data("file"), "secret").unwrap();
        std::fs::create_dir(data("folder")).unwrap();
        std::fs::write(data("folder").join("note"), "text").unwrap();
        let secret = home.join(id("secret"));
        std::fs::write(&secret, "linked").unwrap();
        std::os::unix::fs::symlink(&secret, data("link")).unwrap();
        std::os::unix::fs::symlink(&secret, data("folder").join("inner")).unwrap();
        set(&data("file"), 0o600);
        set(&data("folder"), 0o700);
        set(&secret, 0o600);
        let names = ["file", "folder", "link"];
        for what in names {
            std::fs::write(
                trash.join("info").join(format!("{}.trashinfo", id(what))),
                format!(
                    "[Trash Info]\nPath={}\nDeletionDate=2024-05-01T12:34:56\n",
                    home.join(id(what)).display()
                ),
            )
            .unwrap();
        }
        let started = std::time::Instant::now();
        while !names
            .iter()
            .all(|what| GioTrash.find(&id(what)).unwrap().is_some())
        {
            assert!(started.elapsed() < Duration::from_secs(10), "not listed");
            std::thread::sleep(Duration::from_millis(100));
        }
        // The listing itself shows the link as one, with where it leads.
        let listed = GioTrash.find(&id("link")).unwrap().unwrap();
        assert_eq!(listed.link.as_deref(), Some(secret.as_os_str()));
        let all = GioTrash.list().unwrap();
        let of = |what: &str| all.iter().find(|item| item.id == id(what)).unwrap();
        assert_eq!(of("link").link.as_deref(), Some(secret.as_os_str()));
        assert_eq!(of("file").link, None);
        let registry = lcmd_core::VfsRegistry::default();
        registry.register_scheme("trash", Arc::new(TrashVfs::new(Arc::new(GioTrash))));
        let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let copy = |follow_symlinks: bool, place: &Path| {
            let job = manager.submit(lcmd_core::ops::Copy::with_options(
                names
                    .iter()
                    .map(|what| item_location(&id(what), &[]))
                    .collect(),
                Location::local(place),
                lcmd_core::ops::CopyOptions {
                    preserve_permissions: true,
                    preserve_times: true,
                    follow_symlinks,
                    ..Default::default()
                },
            ));
            loop {
                match events.recv_timeout(Duration::from_secs(30)).unwrap() {
                    JobEvent::State {
                        id,
                        state: JobState::Finished(outcome),
                    } if id == job => break outcome,
                    _ => {}
                }
            }
        };
        assert_eq!(copy(false, &place), Outcome::Ok);
        assert_eq!(std::fs::read_link(place.join(id("link"))).unwrap(), secret);
        assert_eq!(
            std::fs::read_link(place.join(id("folder")).join("inner")).unwrap(),
            secret
        );
        std::fs::remove_dir_all(&place).unwrap();
        std::fs::create_dir_all(&place).unwrap();
        assert_eq!(copy(true, &place), Outcome::Ok);
        let inner = place.join(id("folder")).join("inner");
        assert_eq!(std::fs::read_to_string(&inner).unwrap(), "linked");
        assert_eq!(std::fs::metadata(&inner).unwrap().mode() & 0o7777, 0o600);
        for (what, mode) in [("file", 0o600), ("folder", 0o700), ("link", 0o600)] {
            let copy = std::fs::symlink_metadata(place.join(id(what))).unwrap();
            assert_eq!(
                (copy.mode() & 0o7777, copy.mtime()),
                (mode, 1_500_000_001),
                "{what}"
            );
        }
        std::fs::remove_dir_all(&place).unwrap();
    }

    /// A job that takes many items out of `GVfs`'s trash asks the daemon about
    /// none of them ([`job`]), and still notices what left or was replaced,
    /// overwrites nothing and brings back an item whose folder is on another file
    /// system.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires GVfs on the session bus"]
    fn gvfs_trash_restores_many_without_a_request_for_each() {
        use lcmd_core::jobs::{ConflictPolicy, JobEvent, JobManager, JobState, Outcome};
        use lcmd_core::trash::{TrashVfs, item_location};

        const COUNT: usize = 60;
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert!(
            home.starts_with(std::env::temp_dir()) || home.starts_with("/tmp"),
            "HOME must be a throwaway directory"
        );
        let trash = home.join(".local/share/Trash");
        std::fs::create_dir_all(trash.join("files")).unwrap();
        std::fs::create_dir_all(trash.join("info")).unwrap();
        // On the trash's file system, and the system's temporary folder, which
        // in the test container is another one.
        let here = home.join(format!("originals-{}", std::process::id()));
        let elsewhere = std::env::temp_dir().join(format!("originals-{}", std::process::id()));
        for folder in [&here, &elsewhere] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let record = |name: &str, original: &Path, date: &str| {
            std::fs::write(
                trash.join("info").join(format!("{name}.trashinfo")),
                format!(
                    "[Trash Info]\nPath={}\nDeletionDate={date}\n",
                    original.display()
                ),
            )
            .unwrap();
        };
        let id = |index: usize| format!("many-{}-{index:03}", std::process::id());
        let original = |index: usize| {
            if index == 0 {
                elsewhere.join(id(index))
            } else {
                here.join(id(index))
            }
        };
        for index in 0..COUNT {
            // The record first, as the trash specification asks: the daemon reads
            // it once, when it sees the item, and knows no original path of one
            // that has no record yet.
            record(&id(index), &original(index), "2024-05-01T12:34:56");
            std::fs::write(trash.join("files").join(id(index)), id(index)).unwrap();
        }
        let started = std::time::Instant::now();
        while GioTrash.list().unwrap().len() < COUNT {
            assert!(started.elapsed() < Duration::from_secs(10), "not listed");
            std::thread::sleep(Duration::from_millis(100));
        }
        let vfs = Arc::new(TrashVfs::new(Arc::new(GioTrash)));
        let location = |index: usize| item_location(&id(index), &[]);

        // Lists the trash now; what changes afterwards is noticed.
        let view = Vfs::for_job(vfs.as_ref()).unwrap();
        view.stat(&location(1)).unwrap();
        std::fs::remove_file(trash.join("info").join(format!("{}.trashinfo", id(1)))).unwrap();
        record(&id(2), &here.join("another"), "2025-01-01T00:00:00");
        std::fs::remove_file(trash.join("files").join(id(3))).unwrap();
        for index in [1, 2, 3] {
            assert!(
                matches!(view.stat(&location(index)), Err(VfsError::NotFound(_))),
                "{index}"
            );
        }
        view.stat(&location(4)).unwrap();

        std::fs::write(original(4), "there").unwrap();
        let registry = lcmd_core::VfsRegistry::default();
        registry.register_scheme("trash", vfs);
        let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
        let mut restore =
            lcmd_core::ops::Restore::new((4..COUNT).chain([0]).map(location).collect());
        restore.options.conflict_policy = ConflictPolicy::Skip;
        ITEM_REQUESTS.store(0, Ordering::Relaxed);
        let events = manager.subscribe();
        let job = manager.submit(restore);
        let outcome = loop {
            match events.recv_timeout(Duration::from_secs(30)).unwrap() {
                JobEvent::State {
                    id,
                    state: JobState::Finished(outcome),
                } if id == job => break outcome,
                _ => {}
            }
        };
        assert_eq!(ITEM_REQUESTS.load(Ordering::Relaxed), 0);
        assert!(
            matches!(&outcome, Outcome::Partial { errors, skipped, .. }
                if errors.is_empty() && skipped == &[lcmd_core::Location::local(original(4))]),
            "{outcome:?}"
        );
        assert_eq!(std::fs::read_to_string(original(4)).unwrap(), "there");
        assert!(trash.join("files").join(id(4)).exists());
        for index in (5..COUNT).chain([0]) {
            assert_eq!(std::fs::read_to_string(original(index)).unwrap(), id(index));
            assert!(!trash.join("files").join(id(index)).exists(), "{index}");
            assert!(
                !trash
                    .join("info")
                    .join(format!("{}.trashinfo", id(index)))
                    .exists(),
                "{index}"
            );
        }
        for folder in [&here, &elsewhere] {
            std::fs::remove_dir_all(folder).unwrap();
        }
    }
}
