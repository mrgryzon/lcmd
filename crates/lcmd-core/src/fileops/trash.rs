//! The trash as a place: listing, restoring and deleting what was moved to the trash.
//!
//! The trash is the [`Location::Remote`] `trash:///` (the URI `GVfs` uses too), served
//! by [`TrashVfs`], which the app registers for the scheme
//! ([`VfsRegistry::register_scheme`](crate::VfsRegistry::register_scheme)). A `Remote`
//! location fits better than a `Virtual` one: the scheme provider receives the whole
//! location, so the folders of trashed items get natural locations
//! (`trash:///<id>/sub/folder`); the location can be saved in the session (the trash
//! is always there to list again); and the GIO fallback backend, which would list
//! `trash:///` without original paths or deletion dates, is replaced by a provider
//! that knows them.
//!
//! What the trash holds comes from a [`TrashBackend`]:
//!
//! - [`SystemTrash`]: the `trash` crate (the freedesktop.org trash of the home
//!   directory and of other mounts on Linux, the Recycle Bin on Windows);
//! - `lcmd_gio::GioTrash`: `GVfs`'s `trash:///`, needed in a Flatpak sandbox where the
//!   crate would look into the sandbox's own data directory.
//!
//! Entries are the top-level trashed items, named as they were before the deletion,
//! with their original folder, the full original path and the deletion time as
//! `app.trash.*` properties. The data below an item is read through the backend's
//! [`TrashBackend::content`] location. In the listing the date of an item is that of
//! its deletion, which is what the trash is sorted by; [`Vfs::stat`] of an item, which
//! is what jobs ask, gives the item's own time and permissions
//! ([`TrashBackend::own_entry`]). Restoring is a rename out of the trash
//! ([`Vfs::rename`] on the item), done by the [`Restore`](crate::ops::Restore)
//! operation, which decides conflicts. The original path is metadata anyone who can
//! write to the trash can change: [`validate_original`] vets it before anything is
//! restored, and restoring never does more than the user could do by hand.

use std::borrow::Cow;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::entry::{Attrs, Entry, EntryKind};
use crate::i18n::gettext;
use crate::location::Location;
use crate::n_;
use crate::property::{Properties, PropertyDescriptor, PropertyKey, PropertyType, PropertyValue};
use crate::vfs::{
    CancelToken, FsInfo, FsKind, FsTraits, NameRules, PermissionModel, ReadOnlyReason, ReadSeek,
    TrashArrivals, Vfs, VfsCaps, WriteOpts,
};
use crate::{LocalVfs, VfsError};

/// The URI scheme of the trash.
pub const SCHEME: &str = "trash";
/// The URI of the trash itself.
pub const ROOT_URI: &str = "trash:///";

/// The folder an item was deleted from (`Text`).
pub const APP_TRASH_ORIGIN: &str = "app.trash.origin";
/// The full path the item had before it was deleted (`Text`); where it is restored to.
pub const APP_TRASH_PATH: &str = "app.trash.path";
/// When the item was deleted (`Time`).
pub const APP_TRASH_DELETED: &str = "app.trash.deleted";

static DESCRIPTORS: LazyLock<Arc<[PropertyDescriptor]>> = LazyLock::new(|| {
    Arc::from([
        PropertyDescriptor::new_static(
            APP_TRASH_ORIGIN,
            n_!("Original location"),
            PropertyType::Text,
            n_!("The folder the item was deleted from"),
        ),
        PropertyDescriptor::new_static(
            APP_TRASH_PATH,
            n_!("Original path"),
            PropertyType::Text,
            n_!("The path the item had before it was deleted"),
        ),
        PropertyDescriptor::new_static(
            APP_TRASH_DELETED,
            n_!("Deleted"),
            PropertyType::Time,
            n_!("When the item was moved to the trash"),
        ),
    ])
});

/// The descriptors of the `app.trash.*` properties.
pub fn trash_descriptors() -> Arc<[PropertyDescriptor]> {
    DESCRIPTORS.clone()
}

/// The location of the trash.
#[must_use]
pub fn root() -> Location {
    Location::Remote {
        uri: ROOT_URI.to_owned(),
    }
}

/// Whether `location` is the trash or something inside it.
#[must_use]
pub fn is_trash(location: &Location) -> bool {
    matches!(location, Location::Remote { uri } if crate::vfs::uri_scheme(uri).as_deref() == Some(SCHEME))
}

/// An item of the trash as the backend reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashItem {
    /// Opaque identifier, unique in the trash; names the item in locations.
    pub id: String,
    /// The name before the deletion.
    pub name: OsString,
    /// The full path before the deletion. Untrusted: see [`validate_original`].
    pub original_path: PathBuf,
    pub deleted: Option<SystemTime>,
    /// Bytes of a file; `None` for folders.
    pub size: Option<u64>,
    pub is_dir: bool,
    /// Where a symbolic link leads, as written in it.
    pub link: Option<OsString>,
}

/// How many items a batch of the listing has, where the backend has them all at
/// once.
const LIST_BATCH: usize = 500;

/// Where the items of the trash come from and how they are taken out.
pub trait TrashBackend: Send + Sync {
    /// Every top-level item in the trash.
    fn list(&self) -> Result<Vec<TrashItem>, VfsError>;

    /// The items of [`Self::list`] in batches, as they are read; fails with
    /// [`VfsError::Cancelled`] once `cancel` is cancelled.
    fn list_batches(
        &self,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<TrashItem>),
    ) -> Result<(), VfsError> {
        let mut items = self.list()?.into_iter();
        loop {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let batch: Vec<_> = items.by_ref().take(LIST_BATCH).collect();
            if batch.is_empty() {
                return Ok(());
            }
            sink(batch);
        }
    }

    /// The item with this id.
    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        Ok(self.list()?.into_iter().find(|item| item.id == id))
    }

    /// Whether [`Self::find`] lists the whole trash: a job that looks up many
    /// items then lists once and checks each with [`Self::stamp`].
    fn lists_to_find(&self) -> bool {
        true
    }

    /// A view of this backend for one job that looks up and takes out many items,
    /// when it has a cheaper one than itself; see [`Vfs::for_job`].
    fn for_job(&self) -> Option<Arc<dyn TrashBackend>> {
        None
    }

    /// See [`Vfs::change_stamp`].
    fn change_stamp(&self) -> Option<(u64, SystemTime)> {
        None
    }

    /// See [`Vfs::watch_trash`].
    fn watch(&self, _sources: &[PathBuf]) -> Option<TrashArrivals> {
        None
    }

    /// Whether items named by the path of their record, as [`Self::watch`] names
    /// them, are items of this trash that only [`TrashVfs`] has to read: a backend
    /// whose own ids are other names.
    fn takes_record_ids(&self) -> bool {
        false
    }

    /// What the record of `item` looks like now, cheaply: it differs once the
    /// item is gone or another one has taken its id. `None` when the backend
    /// cannot tell; the item is then looked up with [`Self::find`].
    fn stamp(&self, _item: &TrashItem) -> Option<RecordStamp> {
        None
    }

    /// Where the data of `item` can be read, if the backend can show it (a path in
    /// the trash directory, a `trash:///` URI); the file system for it is
    /// [`TrashBackend::content_vfs`].
    fn content(&self, item: &TrashItem) -> Option<Location>;

    /// Whether [`TrashBackend::content`] has the data of the items at all.
    fn shows_content(&self) -> bool {
        true
    }

    /// The data of `item` as the entry it is: a link as a link, with its own time
    /// and permissions, which a copy keeps. `None` when they cannot be told.
    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        self.content_vfs().stat(&self.content(item)?).ok()
    }

    /// The path of the data of `item`, where this process can see it.
    fn data_path(&self, item: &TrashItem) -> Option<PathBuf> {
        match self.content(item)? {
            Location::Local(path) => Some(path),
            _ => None,
        }
    }

    /// The file system that serves [`TrashBackend::content`] locations.
    fn content_vfs(&self) -> Arc<dyn Vfs> {
        Arc::new(LocalVfs)
    }

    /// Moves `item` out of the trash to `destination`, which must not exist and whose
    /// folder exists, and forgets the item. Fails when that is not possible by a rename
    /// (another file system); the caller copies and [`TrashBackend::purge`]s then.
    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError>;

    /// Deletes `item` for good.
    fn purge(&self, item: &TrashItem) -> Result<(), VfsError>;
}

/// See [`TrashBackend::stamp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordStamp {
    /// Which file the record is (0 where the system does not say).
    pub file: u64,
    pub modified: SystemTime,
    pub len: u64,
}

/// Why an original path is refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OriginalPathError {
    #[error(
        "{}",
        crate::i18n::gettext("the original location is not an absolute path")
    )]
    NotAbsolute,
    #[error("{}", crate::i18n::gettext("the original location contains “..”"))]
    ParentComponent,
    #[error(
        "{}",
        crate::i18n::gettext("the original location is empty or has no file name")
    )]
    NoName,
    #[error(
        "{}",
        crate::i18n::gettext("the original location contains a null character")
    )]
    NullByte,
}

impl OriginalPathError {
    /// The message for the user.
    #[must_use]
    pub fn translated(&self) -> String {
        match self {
            Self::NotAbsolute => gettext("The original location is not an absolute path"),
            Self::ParentComponent => gettext("The original location contains “..”"),
            Self::NoName => gettext("The original location has no file name"),
            Self::NullByte => gettext("The original location contains a null character"),
        }
    }
}

/// Vets the original path of a trash item and returns it normalised (no `.`
/// components, no repeated separators).
///
/// The path comes from metadata that the trash's owner, or any program running as
/// them, can edit, so it is never trusted: it must be absolute and must not contain a
/// `..` component (not even one that would cancel out, because a symbolic link in
/// front of it would make the file system resolve it differently than a text
/// normalisation does). Restoring happens with the user's own permissions and only
/// creates what the user could create by hand; the vetted path says where, never
/// with more rights.
///
/// # Errors
///
/// An [`OriginalPathError`] for a path that fails the rules above.
pub fn validate_original(path: &Path) -> Result<PathBuf, OriginalPathError> {
    if path.as_os_str().is_empty() {
        return Err(OriginalPathError::NoName);
    }
    if path.to_string_lossy().contains('\0') {
        return Err(OriginalPathError::NullByte);
    }
    if !path.has_root() || !path.is_absolute() {
        return Err(OriginalPathError::NotAbsolute);
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return Err(OriginalPathError::ParentComponent),
            Component::CurDir => {}
            other => clean.push(other.as_os_str()),
        }
    }
    if clean.file_name().is_none() {
        return Err(OriginalPathError::NoName);
    }
    Ok(clean)
}

/// One step of a restore: the item and where it goes, or why it cannot go there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreStep {
    pub id: String,
    pub target: Result<PathBuf, OriginalPathError>,
}

/// Plans a restore of `items`: the vetted original path of each, in order. Items
/// whose path is refused stay in the plan with their error, so the caller reports
/// one error per item and restores the rest.
#[must_use]
pub fn plan_restore(items: &[TrashItem]) -> Vec<RestoreStep> {
    items
        .iter()
        .map(|item| RestoreStep {
            id: item.id.clone(),
            target: validate_original(&item.original_path),
        })
        .collect()
}

/// The folder an item was in: the parent of its original path (empty for a path
/// without one).
#[must_use]
pub fn original_folder(path: &Path) -> String {
    path.parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// --- locations ---------------------------------------------------------------

/// The location of the trash item `id`, optionally `rest` segments below it.
#[must_use]
pub fn item_location(id: &str, rest: &[OsString]) -> Location {
    let mut uri = format!("{ROOT_URI}{}", encode(id));
    for segment in rest {
        uri.push('/');
        uri.push_str(&encode(&segment.to_string_lossy()));
    }
    Location::Remote { uri }
}

/// A location in the trash split into the item id and the path below the item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashPath {
    /// `None` for the trash itself.
    pub id: Option<String>,
    /// Names below the item.
    pub rest: Vec<OsString>,
}

/// Splits a trash location; `None` for any other location.
#[must_use]
pub fn parse(location: &Location) -> Option<TrashPath> {
    let Location::Remote { uri } = location else {
        return None;
    };
    if !is_trash(location) {
        return None;
    }
    let after = uri.split_once(':')?.1;
    let after = after.split(['?', '#']).next().unwrap_or(after);
    let mut segments = after.split('/').filter(|segment| !segment.is_empty());
    let id = segments.next().map(decode);
    let rest = segments
        .map(|segment| OsString::from(decode(segment)))
        .collect();
    Some(TrashPath { id, rest })
}

/// A short name for the place `location` names: the last folder below the item, or
/// the item's own file name in the trash directory (without `.trashinfo`); `None`
/// for the trash itself.
#[must_use]
pub fn short_name(location: &Location) -> Option<String> {
    let path = parse(location)?;
    if let Some(last) = path.rest.last() {
        return Some(last.to_string_lossy().into_owned());
    }
    let id = path.id?;
    let name = id.rsplit('/').next().unwrap_or(&id);
    Some(name.strip_suffix(".trashinfo").unwrap_or(name).to_owned())
}

/// The names from the trash down to `location`: empty for the trash itself, the
/// trashed item's name first, then the folders below it; `None` for any other
/// location.
#[must_use]
pub fn breadcrumb(location: &Location) -> Option<Vec<String>> {
    let path = parse(location)?;
    let Some(id) = path.id else {
        return Some(Vec::new());
    };
    let name = id.rsplit('/').next().unwrap_or(&id);
    let mut names = vec![name.strip_suffix(".trashinfo").unwrap_or(name).to_owned()];
    names.extend(
        path.rest
            .iter()
            .map(|name| name.to_string_lossy().into_owned()),
    );
    Some(names)
}

fn encode(segment: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let digit = |offset: usize| {
            bytes
                .get(index + offset)
                .and_then(|byte| char::from(*byte).to_digit(16))
        };
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (digit(1), digit(2))
        {
            decoded.push(u8::try_from(high * 16 + low).unwrap_or(b'?'));
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The location `rest` below `base` in the backend's own addressing: a path for a
/// local `base`, an URI otherwise.
fn content_child(base: &Location, rest: &[OsString]) -> Result<Location, VfsError> {
    match base {
        Location::Local(path) => {
            let mut path = path.clone();
            path.extend(rest);
            Ok(Location::Local(path))
        }
        Location::Remote { uri } => {
            let mut uri = uri.trim_end_matches('/').to_owned();
            for segment in rest {
                uri.push('/');
                uri.push_str(&encode(&segment.to_string_lossy()));
            }
            Ok(Location::Remote { uri })
        }
        _ => Err(VfsError::Unsupported),
    }
}

// --- the file system ----------------------------------------------------------

#[cfg(target_os = "linux")]
mod record;
#[cfg(any(windows, test))]
mod recycle_bin;
mod snapshot;

/// What to say of opening an item where the trash only names its items
/// ([`TrashBackend::shows_content`]).
#[must_use]
pub fn restore_first() -> String {
    gettext("Items in the trash cannot be opened or read there. Restore the item first.")
}

fn cannot_open(location: &Location) -> VfsError {
    VfsError::Io {
        location: location.to_string(),
        source: std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            crate::error::Refused(restore_first()),
        ),
    }
}

/// The read-only listing of the trash; see the module documentation.
pub struct TrashVfs {
    backend: Arc<dyn TrashBackend>,
    /// The items named by their record ([`TrashBackend::takes_record_ids`]).
    #[cfg(target_os = "linux")]
    records: Arc<dyn TrashBackend>,
}

impl TrashVfs {
    pub fn new(backend: Arc<dyn TrashBackend>) -> Self {
        Self {
            backend,
            #[cfg(target_os = "linux")]
            records: Arc::new(record::RecordTrash::default()),
        }
    }

    /// The backend that has the item `id`.
    fn backend_of(&self, id: &str) -> &Arc<dyn TrashBackend> {
        #[cfg(target_os = "linux")]
        if record::is_record_id(id) && self.backend.takes_record_ids() {
            return &self.records;
        }
        let _ = id;
        &self.backend
    }

    fn item(&self, location: &Location, id: &str) -> Result<TrashItem, VfsError> {
        self.backend_of(id)
            .find(id)?
            .ok_or_else(|| VfsError::NotFound(location.to_string()))
    }

    /// `item` as a job sees it: with its own time and permissions, and a link (or a
    /// device) as what it is. An unknown time stays unknown, so that nothing takes
    /// the deletion for it.
    fn own_item_entry(&self, item: &TrashItem) -> Entry {
        let own = self.backend_of(&item.id).own_entry(item);
        let mut entry = self.item_entry(item);
        entry.modified = own.as_ref().and_then(|own| own.modified);
        entry.attrs.unix_mode = own.as_ref().and_then(|own| own.attrs.unix_mode);
        if let Some(own) = own
            && !matches!(own.kind, EntryKind::File | EntryKind::Dir)
            && self.backend_of(&item.id).content(item).is_some()
        {
            entry.kind = own.kind;
        }
        self.without_link_mode(entry)
    }

    /// `entry` without the permissions of a link, which are open to everyone, when
    /// what it leads to can only be read through it: nothing may take them for those
    /// of the file.
    fn without_link_mode(&self, mut entry: Entry) -> Entry {
        if entry.is_link() && self.local_data(&entry.location).is_none() {
            entry.attrs.unix_mode = None;
        }
        entry
    }

    /// `item` as the listing shows it.
    fn item_entry(&self, item: &TrashItem) -> Entry {
        let modified = item.deleted.or_else(|| {
            let backend = self.backend_of(&item.id);
            let content = backend.content(item)?;
            backend.content_vfs().stat(&content).ok()?.modified
        });
        let mut extra = vec![
            (
                PropertyKey::from_static(APP_TRASH_ORIGIN),
                PropertyValue::text(original_folder(&item.original_path)),
            ),
            (
                PropertyKey::from_static(APP_TRASH_PATH),
                PropertyValue::text(item.original_path.to_string_lossy()),
            ),
        ];
        if let Some(deleted) = item.deleted {
            extra.push((
                PropertyKey::from_static(APP_TRASH_DELETED),
                PropertyValue::Time(deleted),
            ));
        }
        Entry {
            name: item.name.clone(),
            location: item_location(&item.id, &[]),
            kind: match &item.link {
                // The listing does not look where it leads: from the trash
                // that says nothing, and it is not to be entered there.
                Some(target) => EntryKind::Symlink {
                    target: target.clone(),
                    broken: false,
                    to_dir: false,
                },
                None if item.is_dir => EntryKind::Dir,
                None => EntryKind::File,
            },
            size: if item.is_dir { None } else { item.size },
            // The date of a trash item is when it was deleted: sorting by date (and
            // by the Deleted column) orders the trash by it. The item's own time is
            // only the fallback.
            modified,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: extra.into_iter().collect(),
        }
    }

    fn root_entry(location: &Location) -> Entry {
        Entry {
            name: gettext("Trash").into(),
            location: location.clone(),
            kind: EntryKind::Dir,
            size: None,
            modified: None,
            created: None,
            attrs: Attrs {
                readonly: true,
                ..Attrs::default()
            },
            content_type: None,
            extra: Properties::default(),
        }
    }

    /// The content location below an item for `path`, with the item.
    fn content_of(
        &self,
        location: &Location,
        id: &str,
        rest: &[OsString],
    ) -> Result<Location, VfsError> {
        let item = self.item(location, id)?;
        let base = self
            .backend_of(id)
            .content(&item)
            .ok_or_else(|| cannot_open(location))?;
        content_child(&base, rest)
    }

    /// An entry of the content file system, as an entry of the trash below `id`.
    fn nested_entry(mut entry: Entry, id: &str, rest: &[OsString]) -> Entry {
        let mut path = rest.to_vec();
        path.push(entry.name.clone());
        entry.location = item_location(id, &path);
        entry.attrs.readonly = true;
        entry
    }
}

impl Vfs for TrashVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ | VfsCaps::REMOVE | VfsCaps::SEEK | VfsCaps::TRASH_BIN
    }

    fn info(&self, location: &Location) -> FsInfo {
        let nested = parse(location).is_some_and(|path| path.id.is_some());
        FsInfo {
            kind: FsKind::TRASH,
            label: Cow::Borrowed(n_!("Trash")),
            // What can be taken out of the trash is decided on its top level: the
            // folder the entries are in. Below an item everything is read-only.
            caps: if nested {
                VfsCaps::READ | VfsCaps::SEEK
            } else {
                self.capabilities()
            },
            traits: FsTraits {
                names: NameRules::permissive(),
                permissions: PermissionModel::None,
                ..FsTraits::posix()
            },
            properties: trash_descriptors(),
            read_only: nested.then_some(ReadOnlyReason::Backend),
        }
    }

    fn restorable(&self, _location: &Location) -> bool {
        true
    }

    fn opens_items(&self) -> bool {
        self.backend.shows_content()
    }

    fn backing(&self, location: &Location) -> Option<(Location, Arc<dyn Vfs>)> {
        let path = parse(location)?;
        let content = self.content_of(location, &path.id?, &path.rest).ok()?;
        let id = parse(location)?.id?;
        Some((content, self.backend_of(&id).content_vfs()))
    }

    fn local_data(&self, location: &Location) -> Option<PathBuf> {
        let path = parse(location)?;
        let item = self.item(location, &path.id?).ok()?;
        let mut data = self.backend_of(&item.id).data_path(&item)?;
        data.extend(path.rest);
        Some(data)
    }

    fn for_job(&self) -> Option<Arc<dyn Vfs>> {
        let backend = self
            .backend
            .for_job()
            .unwrap_or_else(|| self.backend.clone());
        Some(Arc::new(Self::new(Arc::new(snapshot::Snapshot::new(
            backend,
        )))))
    }

    /// Only of the list of items: a change inside a trashed folder does not show in
    /// the records.
    fn change_stamp(&self, location: &Location) -> Option<(u64, SystemTime)> {
        parse(location)?
            .id
            .is_none()
            .then(|| self.backend.change_stamp())?
    }

    fn watch_trash(&self, sources: &[PathBuf]) -> Option<TrashArrivals> {
        self.backend.watch(sources)
    }

    fn trash_original(&self, location: &Location) -> Option<PathBuf> {
        match parse(location)? {
            TrashPath { id: Some(id), rest } if rest.is_empty() => {
                Some(self.item(location, &id).ok()?.original_path)
            }
            _ => None,
        }
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let path = parse(location).ok_or(VfsError::Unsupported)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let Some(id) = path.id else {
            return self.backend.list_batches(cancel, &mut |items| {
                sink(items.iter().map(|item| self.item_entry(item)).collect());
            });
        };
        let content = self.content_of(location, &id, &path.rest)?;
        self.backend_of(&id)
            .content_vfs()
            .read_dir(&content, cancel, &mut |entries| {
                sink(
                    entries
                        .into_iter()
                        .map(|entry| Self::nested_entry(entry, &id, &path.rest))
                        .collect(),
                );
            })
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let path = parse(location).ok_or(VfsError::Unsupported)?;
        let Some(id) = path.id else {
            return Ok(Self::root_entry(location));
        };
        if path.rest.is_empty() {
            return Ok(self.own_item_entry(&self.item(location, &id)?));
        }
        let content = self.content_of(location, &id, &path.rest)?;
        let entry = self.backend_of(&id).content_vfs().stat(&content)?;
        let parent = &path.rest[..path.rest.len() - 1];
        Ok(self.without_link_mode(Self::nested_entry(entry, &id, parent)))
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let path = parse(location).ok_or(VfsError::Unsupported)?;
        let id = path.id.ok_or(VfsError::Unsupported)?;
        let content = self.content_of(location, &id, &path.rest)?;
        self.backend_of(&id).content_vfs().open_read(&content)
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::PermissionDenied(location.to_string()))
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        Err(VfsError::PermissionDenied(location.to_string()))
    }

    /// Deletes a top-level item for good. Anything below an item stays: the trash
    /// takes whole items out.
    fn remove(&self, location: &Location, _recursive: bool) -> Result<(), VfsError> {
        let path = parse(location).ok_or(VfsError::Unsupported)?;
        match path {
            TrashPath { id: Some(id), rest } if rest.is_empty() => {
                let item = self.item(location, &id)?;
                self.backend_of(&id).purge(&item)
            }
            _ => Err(VfsError::PermissionDenied(location.to_string())),
        }
    }

    /// Moving an item out of the trash to a local path restores it there.
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let path = parse(from).ok_or(VfsError::Unsupported)?;
        let (Some(id), true, Location::Local(destination)) = (path.id, path.rest.is_empty(), to)
        else {
            return Err(VfsError::PermissionDenied(from.to_string()));
        };
        let item = self.item(from, &id)?;
        self.backend_of(&id).restore(&item, destination)
    }
}

// --- the system trash ---------------------------------------------------------

/// The trash of the operating system through the `trash` crate: the freedesktop.org
/// trash (home trash and the trash folders of other mounts) on Linux, the Recycle Bin
/// on Windows. The real behaviour on Windows is unverified (the code compiles there
/// but has not been run).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTrash;

#[cfg(any(target_os = "linux", windows))]
mod system {
    #[cfg(windows)]
    use std::collections::HashSet;

    #[cfg(windows)]
    use super::CancelToken;
    use super::{Duration, Location, OsString, Path, TrashItem, UNIX_EPOCH, VfsError};

    fn error(what: &str, error: trash::Error) -> VfsError {
        VfsError::from_io(&what, crate::platform::trash_error(error))
    }

    #[cfg(windows)]
    pub(super) fn to_crate_item(item: &TrashItem) -> trash::TrashItem {
        trash::TrashItem {
            id: OsString::from(&item.id),
            name: item.name.clone(),
            original_parent: item
                .original_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            time_deleted: item
                .deleted
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
                .unwrap_or(0),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn list() -> Result<Vec<TrashItem>, VfsError> {
        let items = trash::os_limited::list().map_err(|e| error("trash:///", e))?;
        let items = items.into_iter().filter_map(listed);
        Ok(items
            .filter(|item| super::record::usable_record(&item.id))
            .collect())
    }

    /// The Recycle Bin from the records of each drive: the listing of the shell
    /// asks about one item after another, which takes most of a minute for
    /// some thousands of items. The shell is asked only when a record or the
    /// bin of a drive cannot be read, or items may be elsewhere than on the
    /// drives, for what is missing then.
    #[cfg(windows)]
    pub(super) fn list_batches(
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<TrashItem>),
    ) -> Result<(), VfsError> {
        use super::recycle_bin;

        let mut seen = HashSet::new();
        let mut unclear = true;
        if let Some(sid) = recycle_bin::user_sid() {
            unclear = false;
            for drive in recycle_bin::drives(&sid) {
                for folder in &drive.folders {
                    if cancel.is_cancelled() {
                        return Err(VfsError::Cancelled);
                    }
                    let mut unnamed = false;
                    let scanned = recycle_bin::scan(folder, cancel, &mut |found| {
                        let items: Vec<_> = found.iter().filter_map(recorded).collect();
                        // A record that names no file: the shell may know more.
                        unnamed |= items.len() < found.len();
                        seen.extend(items.iter().map(|item| item.id.to_lowercase()));
                        sink(items);
                    });
                    unclear |= unnamed;
                    match scanned {
                        Ok(recycle_bin::Scanned::Complete) => {}
                        Ok(recycle_bin::Scanned::Cancelled) => return Err(VfsError::Cancelled),
                        Ok(recycle_bin::Scanned::Unclear) => unclear = true,
                        // A drive that is not there now (no medium, locked, a
                        // server that is away) has nothing to show. The shell
                        // does not show a network drive's bin that cannot be read.
                        Err(_) => unclear |= !drive.remote && drive.root.metadata().is_ok(),
                    }
                }
            }
            let names = seen
                .iter()
                .filter_map(|id| id.rsplit('\\').next())
                .map(str::to_owned)
                .collect();
            unclear |= recycle_bin::items_elsewhere(&sid, &names);
        }
        if unclear {
            let items = trash::os_limited::list().map_err(|e| error("trash:///", e))?;
            let mut batch = Vec::new();
            for item in items {
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                if !item
                    .id
                    .to_str()
                    .is_some_and(|id| seen.contains(&id.to_lowercase()))
                {
                    batch.extend(listed(item));
                }
                if batch.len() >= super::LIST_BATCH {
                    sink(std::mem::take(&mut batch));
                }
            }
            if !batch.is_empty() {
                sink(batch);
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn list() -> Result<Vec<TrashItem>, VfsError> {
        let mut items = Vec::new();
        list_batches(&CancelToken::default(), &mut |batch| items.extend(batch))?;
        Ok(items)
    }

    /// The item of a record, with what the folder of the bin says about its data.
    #[cfg(windows)]
    fn recorded(found: &super::recycle_bin::Found) -> Option<TrashItem> {
        use std::os::windows::fs::MetadataExt as _;

        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        let name = found.original.file_name()?;
        // A link or a junction, where it leads can be read.
        let link = found
            .metadata
            .is_symlink()
            .then(|| std::fs::read_link(&found.data).ok())
            .flatten()
            .map(std::path::PathBuf::into_os_string);
        let is_dir =
            link.is_none() && found.metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
        Some(TrashItem {
            id: found.data.to_str()?.to_owned(),
            name: name.to_owned(),
            original_path: found.original.parent()?.join(name),
            deleted: u64::try_from(found.deleted)
                .ok()
                .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
            size: (!is_dir && link.is_none()).then_some(found.metadata.len()),
            is_dir,
            link,
        })
    }

    /// `item` of the crate as lcmd lists it.
    fn listed(item: trash::TrashItem) -> Option<TrashItem> {
        let Kind { size, is_dir, link } = kind_of(&item);
        let deleted = u64::try_from(item.time_deleted)
            .ok()
            .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds));
        Some(TrashItem {
            // An id that is not text cannot be named in a location.
            id: item.id.to_str()?.to_owned(),
            original_path: item.original_path(),
            name: item.name,
            deleted,
            size,
            is_dir,
            link,
        })
    }

    /// The record of an item cannot tell what it is.
    #[cfg(windows)]
    pub(super) struct Unclear;

    /// The item named `id` from its record alone, so that a lookup does not
    /// take longer the fuller the Recycle Bin is; `Unclear` when only the
    /// listing can tell.
    #[cfg(windows)]
    pub(super) fn find(id: &str) -> Result<Option<TrashItem>, Unclear> {
        use super::recycle_bin;
        if !recycle_bin::user_sid().is_some_and(|sid| recycle_bin::in_bin(id, &sid)) {
            return Err(Unclear);
        }
        let metadata = match std::fs::symlink_metadata(id) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Unclear),
        };
        let data = std::path::PathBuf::from(id);
        let (original, deleted) = recycle_bin::read_item(&data).ok_or(Unclear)?;
        recorded(&recycle_bin::Found {
            data,
            original,
            deleted,
            metadata,
        })
        .map(Some)
        .ok_or(Unclear)
    }

    /// What a listed item is.
    struct Kind {
        size: Option<u64>,
        is_dir: bool,
        link: Option<OsString>,
    }

    /// One look at the data: the crate's `metadata` also reads every folder to
    /// count its entries, and does not tell a link from a file.
    #[cfg(target_os = "linux")]
    fn kind_of(item: &trash::TrashItem) -> Kind {
        let info = Path::new(&item.id);
        let data = info
            .file_stem()
            .zip(info.parent().and_then(Path::parent))
            .map(|(name, folder)| folder.join("files").join(name));
        let found = data.and_then(|data| Some((std::fs::symlink_metadata(&data).ok()?, data)));
        match found {
            Some((metadata, _)) if metadata.is_dir() => Kind {
                size: None,
                is_dir: true,
                link: None,
            },
            Some((metadata, data)) => Kind {
                size: Some(metadata.len()),
                is_dir: false,
                link: metadata
                    .is_symlink()
                    .then(|| std::fs::read_link(data).ok())
                    .flatten()
                    .map(std::path::PathBuf::into_os_string),
            },
            None => Kind {
                size: None,
                is_dir: false,
                link: None,
            },
        }
    }

    #[cfg(windows)]
    fn kind_of(item: &trash::TrashItem) -> Kind {
        // The id is the path of the data. The crate takes a link, or a junction,
        // for a file or for the folder it leads to.
        let data = Path::new(&item.id);
        if std::fs::symlink_metadata(data).is_ok_and(|metadata| metadata.is_symlink())
            && let Ok(target) = std::fs::read_link(data)
        {
            return Kind {
                size: None,
                is_dir: false,
                link: Some(target.into_os_string()),
            };
        }
        let (size, is_dir) = match trash::os_limited::metadata(item).map(|m| m.size) {
            Ok(trash::TrashItemSize::Bytes(bytes)) => (Some(bytes), false),
            Ok(trash::TrashItemSize::Entries(_)) => (None, true),
            Err(_) => (None, false),
        };
        Kind {
            size,
            is_dir,
            link: None,
        }
    }

    /// The file an item's `.trashinfo` describes: `…/info/<name>.trashinfo` is
    /// `…/files/<name>`.
    #[cfg(target_os = "linux")]
    pub(super) fn physical(item: &TrashItem) -> Option<std::path::PathBuf> {
        let info = Path::new(&item.id);
        let stem = info.file_name()?.to_str()?.strip_suffix(".trashinfo")?;
        Some(info.parent()?.parent()?.join("files").join(stem))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn content(item: &TrashItem) -> Option<Location> {
        physical(item).map(Location::Local)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn content(_item: &TrashItem) -> Option<Location> {
        None
    }

    /// The folder of an item may have been replaced since it was listed.
    #[cfg(target_os = "linux")]
    fn still_in_a_trash(item: &TrashItem) -> Result<(), VfsError> {
        if super::record::usable_record(&item.id) {
            Ok(())
        } else {
            Err(VfsError::PermissionDenied(item.id.clone()))
        }
    }

    /// Linux: [`super::restore_local`], not the crate's `restore_all`, which
    /// puts an empty file or folder at the destination before its rename and
    /// leaves it there when the rename fails.
    #[cfg(target_os = "linux")]
    pub(super) fn restore(item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        still_in_a_trash(item)?;
        let physical = physical(item).ok_or(VfsError::Unsupported)?;
        super::restore_local(Path::new(&item.id), &physical, destination)
    }

    /// The Recycle Bin moves an item to whatever folder and name it is told
    /// (another name when the original one is taken).
    #[cfg(windows)]
    pub(super) fn restore(item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        let record = record_of(&item.id);
        let item = to_crate_item(item);
        let (Some(folder), Some(name)) = (destination.parent(), destination.file_name()) else {
            return Err(VfsError::Unsupported);
        };
        // It looks through a link that leads nowhere.
        if std::fs::symlink_metadata(destination).is_ok() {
            return Err(VfsError::from_io(
                &destination.display(),
                std::io::ErrorKind::AlreadyExists.into(),
            ));
        }
        let item = trash::TrashItem {
            original_parent: folder.to_path_buf(),
            name: name.to_owned(),
            ..item
        };
        trash::os_limited::restore_all([item])
            .map_err(|e| error(&destination.display().to_string(), e))?;
        if let Some(record) = record {
            record.remove_left_over();
        }
        Ok(())
    }

    /// The record of the item `id`, where that is in a bin of this user.
    #[cfg(windows)]
    fn record_of(id: &str) -> Option<super::recycle_bin::Record> {
        let sid = super::recycle_bin::user_sid()?;
        super::recycle_bin::in_bin(id, &sid)
            .then(|| super::recycle_bin::Record::of(Path::new(id)))?
    }

    /// Linux: [`super::purge_local`], not the crate's `purge_all`, whose
    /// `remove_dir_all` fails on read-only folders inside a trashed folder.
    #[cfg(target_os = "linux")]
    pub(super) fn purge(item: &TrashItem) -> Result<(), VfsError> {
        still_in_a_trash(item)?;
        let physical = physical(item).ok_or(VfsError::Unsupported)?;
        super::purge_local(Path::new(&item.id), &physical)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn purge(item: &TrashItem) -> Result<(), VfsError> {
        let record = record_of(&item.id);
        trash::os_limited::purge_all([to_crate_item(item)]).map_err(|e| error(&item.id, e))?;
        if let Some(record) = record {
            record.remove_left_over();
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", windows))]
impl TrashBackend for SystemTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        system::list()
    }

    #[cfg(windows)]
    fn list_batches(
        &self,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<TrashItem>),
    ) -> Result<(), VfsError> {
        system::list_batches(cancel, sink)
    }

    #[cfg(target_os = "linux")]
    fn change_stamp(&self) -> Option<(u64, SystemTime)> {
        use crate::PlatformServices;
        if crate::BasicPlatform.capabilities().flatpak_sandbox {
            return None;
        }
        record::change_stamp()
    }

    /// Not in a Flatpak sandbox: what is trashed there goes to the host's trash,
    /// which is not seen from inside.
    #[cfg(target_os = "linux")]
    fn watch(&self, sources: &[PathBuf]) -> Option<TrashArrivals> {
        use crate::PlatformServices;
        if crate::BasicPlatform.capabilities().flatpak_sandbox {
            return None;
        }
        record::watch(sources)
    }

    #[cfg(target_os = "linux")]
    fn stamp(&self, item: &TrashItem) -> Option<RecordStamp> {
        use std::os::unix::fs::MetadataExt;
        // The id is the path of the record.
        let record = std::fs::symlink_metadata(&item.id).ok()?;
        Some(RecordStamp {
            file: record.ino(),
            modified: record.modified().ok()?,
            len: record.len(),
        })
    }

    /// From the records of the drives the sources are on, so that a delete does
    /// not take longer the fuller the Recycle Bin is.
    #[cfg(windows)]
    fn watch(&self, sources: &[PathBuf]) -> Option<TrashArrivals> {
        recycle_bin::watch(sources)
    }

    #[cfg(windows)]
    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        if let Ok(found) = system::find(id) {
            return Ok(found);
        }
        Ok(system::list()?.into_iter().find(|item| item.id == id))
    }

    #[cfg(windows)]
    fn lists_to_find(&self) -> bool {
        false
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        system::content(item)
    }

    #[cfg(windows)]
    fn shows_content(&self) -> bool {
        false
    }

    /// The id is the path of the data.
    #[cfg(windows)]
    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        LocalVfs.stat(&Location::local(&item.id)).ok()
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        system::restore(item, destination)
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        system::purge(item)
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
impl TrashBackend for SystemTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        Ok(Vec::new())
    }

    fn content(&self, _item: &TrashItem) -> Option<Location> {
        None
    }

    fn restore(&self, _item: &TrashItem, _destination: &Path) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn purge(&self, _item: &TrashItem) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[cfg(target_os = "linux")]
mod purge;
#[cfg(target_os = "linux")]
mod put;
#[cfg(target_os = "linux")]
pub use purge::purge_local;
#[cfg(target_os = "linux")]
pub(crate) use put::Places;
#[cfg(target_os = "linux")]
mod restore_local;
#[cfg(target_os = "linux")]
pub(crate) use restore_local::rename_new_at;
#[cfg(target_os = "linux")]
pub use restore_local::restore_local;

#[cfg(all(test, target_os = "linux"))]
mod purge_tests;
#[cfg(test)]
mod tests;
#[cfg(all(test, windows))]
mod windows_tests;
