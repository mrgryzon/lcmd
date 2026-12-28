//! The virtual listing of a usage view.

use std::borrow::Cow;
use std::io::Write;
use std::sync::{Arc, LazyLock};

use super::cache::{
    OTHERS_SEGMENT, Resolved, UsageCache, UsagePath, parse_usage_location, usage_location,
};
use super::tree::{NodeId, UsageItem, UsageOthers, UsageTree};
use crate::VfsError;
use crate::entry::{Attrs, Entry, EntryKind};
use crate::i18n::gettext;
use crate::location::Location;
use crate::n_;
use crate::property::{Properties, PropertyDescriptor, PropertyKey, PropertyType, PropertyValue};
use crate::vfs::{
    CancelToken, FsInfo, FsKind, FsTraits, NameRules, PermissionModel, ReadOnlyReason, ReadSeek,
    Vfs, VfsCaps, WriteOpts,
};

/// The virtual-namespace prefix to register the [`UsageVfs`] under
/// ([`VfsRegistry::register_virtual_namespace`](crate::VfsRegistry::register_virtual_namespace)).
pub const NAMESPACE: &str = "usage:";

/// Total size with everything below (`Size`), in the view's measure.
pub const APP_USAGE_SIZE: &str = "app.usage.size";
/// Share of the listed total in per-mille (`UInt`, 0..=1000; the shares of one listing
/// add up to 1000).
pub const APP_USAGE_SHARE: &str = "app.usage.share";
/// Files in the subtree, or for the Others row the files it stands for (`UInt`).
pub const APP_USAGE_FILES: &str = "app.usage.files";
/// True on the aggregate "Others" row (`Bool`); absent on real items.
pub const APP_USAGE_OTHERS: &str = "app.usage.others";
/// Path relative to the listed directory, with `/` (`Text`); tells apart equal names
/// in the any-level mode. Absent on the Others row.
pub const APP_USAGE_PATH: &str = "app.usage.path";
/// How many items the Others row stands for (`UInt`); only on that row.
pub const APP_USAGE_COUNT: &str = "app.usage.count";

static DESCRIPTORS: LazyLock<Arc<[PropertyDescriptor]>> = LazyLock::new(|| {
    Arc::from([
        PropertyDescriptor::new_static(
            APP_USAGE_COUNT,
            n_!("Items"),
            PropertyType::UInt,
            n_!("Items summarized by the Others row"),
        ),
        PropertyDescriptor::new_static(
            APP_USAGE_FILES,
            n_!("Files"),
            PropertyType::UInt,
            n_!("Files inside the item"),
        ),
        PropertyDescriptor::new_static(
            APP_USAGE_OTHERS,
            n_!("Others"),
            PropertyType::Bool,
            n_!("The row that sums up all items not listed"),
        ),
        PropertyDescriptor::new_static(
            APP_USAGE_PATH,
            n_!("Path in scan"),
            PropertyType::Text,
            n_!("Path relative to the listed folder"),
        ),
        PropertyDescriptor::new_static(
            APP_USAGE_SHARE,
            n_!("Share"),
            PropertyType::UInt,
            n_!("Share of the listed total in per-mille"),
        ),
        PropertyDescriptor::new_static(
            APP_USAGE_SIZE,
            n_!("Total size"),
            PropertyType::Size,
            n_!("Size with everything inside"),
        ),
    ])
});

/// The descriptors of the `app.usage.*` properties.
pub fn usage_descriptors() -> Arc<[PropertyDescriptor]> {
    DESCRIPTORS.clone()
}

/// Resolves a real location to the back end that can stat it.
pub type Resolver = Arc<dyn Fn(&Location) -> Arc<dyn Vfs> + Send + Sync>;

/// Read-only listing of a cached scan: the top items of a directory as the real
/// entries (their locations point at the real files, so copy, move and delete act on
/// them) plus a summary "Others" row for the rest (opening it lists the next page).
///
/// Register one instance under [`NAMESPACE`]. `resolver` gives the back end that can
/// stat a real location (typically `registry.resolve`); hold the registry weakly there
/// to avoid a reference cycle. In [`UsageMode::Children`](super::UsageMode) a
/// directory entry keeps its real location; the UI turns Enter on it into the usage
/// location from [`UsageCache::usage_location_of`] to drill down.
pub struct UsageVfs {
    cache: Arc<UsageCache>,
    resolver: Resolver,
}

impl UsageVfs {
    pub fn new(cache: Arc<UsageCache>, resolver: Resolver) -> Self {
        Self { cache, resolver }
    }

    pub fn cache(&self) -> &Arc<UsageCache> {
        &self.cache
    }

    fn resolve(&self, location: &Location) -> Result<Resolved, VfsError> {
        if parse_usage_location(location).is_none() {
            return Err(VfsError::Unsupported);
        }
        self.cache
            .resolve(location)
            .ok_or_else(|| VfsError::NotFound(location.to_string()))
    }

    fn item_entry(
        &self,
        resolved: &Resolved,
        item: &UsageItem,
        cancel: &CancelToken,
    ) -> Option<Entry> {
        let tree = &resolved.tree;
        let location = tree.location(item.node)?;
        let name = tree.name(item.node).to_owned();
        let mut entry = (self.resolver)(&location)
            .stat_with_cancel(&location, cancel)
            .unwrap_or_else(|_| synthetic(tree, item, location, name));
        let relative = relative_to(tree, resolved.node, item.node);
        let usage = [
            pair(APP_USAGE_FILES, PropertyValue::UInt(item.files)),
            pair(APP_USAGE_PATH, PropertyValue::text(relative)),
            pair(APP_USAGE_SHARE, PropertyValue::UInt(item.permille.into())),
            pair(APP_USAGE_SIZE, PropertyValue::Size(item.size)),
        ];
        entry.extra = entry
            .extra
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .chain(usage)
            .collect();
        Some(entry)
    }

    fn others_entry(
        resolved: &Resolved,
        location: &Location,
        page: usize,
        others: &UsageOthers,
    ) -> Entry {
        let mut path = parse_usage_location(location).unwrap_or(UsagePath {
            id: resolved.id,
            segments: Vec::new(),
        });
        // The page after the one shown (a requested page past the end was clamped).
        while path
            .segments
            .last()
            .is_some_and(|last| last == OTHERS_SEGMENT)
        {
            path.segments.pop();
        }
        path.segments
            .extend(std::iter::repeat_n(OTHERS_SEGMENT.into(), page + 1));
        let extra = Properties::new([
            pair(APP_USAGE_COUNT, PropertyValue::UInt(others.count)),
            pair(APP_USAGE_FILES, PropertyValue::UInt(others.files)),
            pair(APP_USAGE_OTHERS, PropertyValue::Bool(true)),
            pair(APP_USAGE_SHARE, PropertyValue::UInt(others.permille.into())),
            pair(APP_USAGE_SIZE, PropertyValue::Size(others.size)),
        ]);
        virtual_dir(gettext("Others").into(), usage_location(&path), extra)
    }
}

fn pair(key: &'static str, value: PropertyValue) -> (PropertyKey, PropertyValue) {
    (PropertyKey::from_static(key), value)
}

fn virtual_dir(name: std::ffi::OsString, location: Location, extra: Properties) -> Entry {
    Entry {
        name,
        location,
        kind: EntryKind::Dir,
        size: None,
        modified: None,
        created: None,
        attrs: Attrs {
            readonly: true,
            ..Attrs::default()
        },
        content_type: None,
        extra,
    }
}

/// An entry for an item whose real location cannot be stat'ed (gone, or no access).
fn synthetic(
    tree: &UsageTree,
    item: &UsageItem,
    location: Location,
    name: std::ffi::OsString,
) -> Entry {
    let kind = if item.is_dir {
        EntryKind::Dir
    } else if tree.is_link(item.node) {
        EntryKind::Symlink {
            target: std::ffi::OsString::new(),
            broken: false,
            to_dir: false,
        }
    } else {
        EntryKind::File
    };
    Entry {
        name,
        location,
        kind,
        size: (!item.is_dir).then_some(item.size),
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::empty(),
    }
}

fn relative_to(tree: &UsageTree, base: NodeId, node: NodeId) -> String {
    let skip = tree.relative_names(base).len();
    tree.relative_names(node)
        .iter()
        .skip(skip)
        .map(|name| name.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

impl Vfs for UsageVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }

    fn info(&self, _location: &Location) -> FsInfo {
        FsInfo {
            kind: FsKind::new("app/usage"),
            label: Cow::Borrowed(n_!("Disk usage")),
            caps: self.capabilities(),
            traits: FsTraits {
                names: NameRules::permissive(),
                permissions: PermissionModel::None,
                ..FsTraits::posix()
            },
            properties: usage_descriptors(),
            read_only: Some(ReadOnlyReason::Backend),
        }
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
        let resolved = self.resolve(location)?;
        let top = resolved
            .tree
            .top_page(resolved.node, &resolved.view, resolved.page);
        let mut batch = Vec::with_capacity(top.items.len().min(500) + 1);
        for item in &top.items {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            if let Some(entry) = self.item_entry(&resolved, item, cancel) {
                batch.push(entry);
            }
            if batch.len() >= 500 {
                sink(std::mem::take(&mut batch));
            }
        }
        if let Some(others) = &top.others {
            batch.push(Self::others_entry(&resolved, location, top.page, others));
        }
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if !batch.is_empty() {
            sink(batch);
        }
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let resolved = self.resolve(location)?;
        let tree = &resolved.tree;
        let measure = resolved.view.measure;
        let extra = vec![
            pair(
                APP_USAGE_FILES,
                PropertyValue::UInt(tree.files(resolved.node)),
            ),
            pair(
                APP_USAGE_SIZE,
                PropertyValue::Size(tree.size(resolved.node, measure)),
            ),
        ];
        let name = if resolved.node == tree.root() {
            gettext("Disk usage").into()
        } else {
            tree.name(resolved.node).to_owned()
        };
        Ok(virtual_dir(
            name,
            location.clone(),
            extra.into_iter().collect(),
        ))
    }

    fn open_read(&self, _location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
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
