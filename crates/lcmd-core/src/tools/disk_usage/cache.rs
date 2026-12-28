//! The cache of finished scans and the `usage:` location scheme.
//!
//! A usage location is a virtual location `usage:<id>[/<path>]`:
//! `<id>` names a *session* (a cached tree plus how to show it) and `<path>` is the
//! directory below the scanned root (percent-encoded segments). The "Others" row of a
//! listing is a location one page further ([`OTHERS_SEGMENT`]).

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::tree::{NodeId, UsageTree};
use super::vfs::NAMESPACE;
use super::{ScanKey, UsageOptions, UsageView};
use crate::Location;

/// Names a cached tree together with its view (top-N, mode, measure).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UsageId(pub u64);

/// A parsed usage location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsagePath {
    pub id: UsageId,
    /// Directory below the scanned root.
    pub segments: Vec<OsString>,
}

/// The segment of the location of an "Others" row. A file name cannot contain a NUL
/// byte, so it names nothing in the tree: each one means "one page further" for the
/// folder before it. Entering Others of a listing shows the next `view.top` items;
/// `[a, OTHERS, OTHERS]` is page 2 (0-based) of `a`. A folder drilled into from page
/// `k` keeps the page segments of its parent (`[a, OTHERS, b]`), so going up returns
/// to that page. A page past the end shows the last page.
pub const OTHERS_SEGMENT: &str = "\0others";

/// Builds the usage location of a directory.
pub fn usage_location(path: &UsagePath) -> Location {
    let mut id = format!("{NAMESPACE}{}", path.id.0);
    for segment in &path.segments {
        id.push('/');
        id.push_str(&encode_segment(segment));
    }
    Location::Virtual { id }
}

/// Parses a usage location; `None` for anything else.
pub fn parse_usage_location(location: &Location) -> Option<UsagePath> {
    let Location::Virtual { id } = location else {
        return None;
    };
    let rest = id.strip_prefix(NAMESPACE)?;
    if rest.contains('?') {
        return None;
    }
    let mut parts = rest.split('/');
    let id = UsageId(parts.next()?.parse().ok()?);
    let segments = parts
        .filter(|part| !part.is_empty())
        .map(decode_segment)
        .collect();
    Some(UsagePath { id, segments })
}

/// The usage location one step up from `location`: the page before for a page of
/// Others, else the folder containing the one shown (on the page it was reached
/// from). `None` at the first page of the scanned root, where the UI leaves the usage
/// view for the real parent.
pub fn parent_usage_location(location: &Location) -> Option<Location> {
    let mut path = parse_usage_location(location)?;
    path.segments.pop()?;
    Some(usage_location(&path))
}

fn encode_segment(segment: &OsStr) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::new();
    if let Some(text) = segment.to_str() {
        for character in text.chars() {
            if matches!(character, '/' | '%' | '?' | '#') || character.is_control() {
                let mut buffer = [0_u8; 4];
                for byte in character.encode_utf8(&mut buffer).bytes() {
                    let _ = write!(encoded, "%{byte:02X}");
                }
            } else {
                encoded.push(character);
            }
        }
    } else {
        for byte in os_bytes(segment) {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b' ') {
                encoded.push(char::from(byte));
            } else {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

#[cfg(unix)]
fn os_bytes(segment: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    segment.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_bytes(segment: &OsStr) -> Vec<u8> {
    segment.to_string_lossy().into_owned().into_bytes()
}

fn decode_segment(segment: &str) -> OsString {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |offset: usize| {
            bytes
                .get(index + offset)
                .and_then(|byte| char::from(*byte).to_digit(16))
        };
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (hex(1), hex(2))
            && let Ok(byte) = u8::try_from(high * 16 + low)
        {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    bytes_to_os(&decoded)
}

#[cfg(unix)]
fn bytes_to_os(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStrExt;
    OsStr::from_bytes(bytes).to_owned()
}

#[cfg(not(unix))]
fn bytes_to_os(bytes: &[u8]) -> OsString {
    OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

/// A usage location resolved against the cache.
pub struct Resolved {
    pub id: UsageId,
    pub tree: Arc<UsageTree>,
    /// The directory the location shows.
    pub node: NodeId,
    pub view: UsageView,
    /// The requested page of `node`'s listing (0-based; [`OTHERS_SEGMENT`]s after
    /// the last real segment). May be past the end: the listing clamps it.
    pub page: usize,
}

struct Slot {
    tree: Arc<UsageTree>,
    used: u64,
}

struct Session {
    key: ScanKey,
    view: UsageView,
}

#[derive(Default)]
struct Inner {
    trees: HashMap<ScanKey, Slot>,
    sessions: HashMap<u64, Session>,
    next_id: u64,
    clock: u64,
}

/// Finished scans, shared between the window that started them and the
/// [`UsageVfs`](super::UsageVfs) that lists them.
///
/// Trees are keyed by [`ScanKey`] (root, link and mount policy); `top`, `mode` and
/// `measure` are per-session views, so changing them never rescans. At most
/// `max_trees` trees are kept; the least recently used goes first. Updating a tree after
/// a file operation ([`apply_removed`](Self::apply_removed),
/// [`apply_moved`](Self::apply_moved)) copies it if a listing still holds it.
pub struct UsageCache {
    inner: Mutex<Inner>,
    max_trees: usize,
}

impl Default for UsageCache {
    fn default() -> Self {
        Self::new(8)
    }
}

impl UsageCache {
    pub fn new(max_trees: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            max_trees: max_trees.max(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores a finished scan and returns the usage location of its root, shown with
    /// `options`' view. An existing tree with the same key is replaced.
    pub fn insert(&self, options: &UsageOptions, tree: UsageTree) -> Location {
        let key = tree.key().clone();
        let mut inner = self.lock();
        inner.clock += 1;
        let used = inner.clock;
        inner.trees.insert(
            key.clone(),
            Slot {
                tree: Arc::new(tree),
                used,
            },
        );
        while inner.trees.len() > self.max_trees {
            let Some(oldest) = inner
                .trees
                .iter()
                .min_by_key(|(_, slot)| slot.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            inner.trees.remove(&oldest);
            inner.sessions.retain(|_, session| session.key != oldest);
        }
        let id = session_for(&mut inner, &key, options.view());
        usage_location(&UsagePath {
            id,
            segments: Vec::new(),
        })
    }

    /// The usage location showing `options.root` if a cached tree with the same link
    /// and mount policy covers it: the same root, or a directory above it (browsing
    /// below a scanned tree needs no rescan).
    pub fn open(&self, options: &UsageOptions) -> Option<Location> {
        let mut inner = self.lock();
        let found = inner
            .trees
            .iter()
            .filter(|(key, _)| key.links == options.links && key.mounts == options.mounts)
            .filter_map(|(key, slot)| {
                let node = slot.tree.find(&options.root)?;
                slot.tree
                    .is_dir(node)
                    .then(|| (key.clone(), slot.tree.relative_names(node)))
            })
            // The deepest root is the most specific; ties cannot happen (one per key).
            .max_by_key(|(_, segments)| usize::MAX - segments.len())?;
        let (key, segments) = found;
        inner.clock += 1;
        let used = inner.clock;
        if let Some(slot) = inner.trees.get_mut(&key) {
            slot.used = used;
        }
        let id = session_for(&mut inner, &key, options.view());
        Some(usage_location(&UsagePath { id, segments }))
    }

    /// The same directory shown with another view.
    pub fn with_view(&self, location: &Location, view: UsageView) -> Option<Location> {
        let mut path = parse_usage_location(location)?;
        let mut inner = self.lock();
        let key = inner.sessions.get(&path.id.0)?.key.clone();
        path.id = session_for(&mut inner, &key, view);
        Some(usage_location(&path))
    }

    /// Drops every cached tree that covers `location` (and the sessions on it).
    pub fn invalidate(&self, location: &Location) {
        let mut inner = self.lock();
        let dropped: Vec<ScanKey> = inner
            .trees
            .iter()
            .filter(|(_, slot)| slot.tree.find(location).is_some())
            .map(|(key, _)| key.clone())
            .collect();
        for key in dropped {
            inner.trees.remove(&key);
            inner.sessions.retain(|_, session| session.key != key);
        }
    }

    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.trees.clear();
        inner.sessions.clear();
    }

    /// Cached trees.
    pub fn len(&self) -> usize {
        self.lock().trees.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Finds the tree, the directory node and the view of a usage location.
    pub fn resolve(&self, location: &Location) -> Option<Resolved> {
        let path = parse_usage_location(location)?;
        let mut inner = self.lock();
        let session = inner.sessions.get(&path.id.0)?;
        let (key, view) = (session.key.clone(), session.view);
        inner.clock += 1;
        let used = inner.clock;
        let slot = inner.trees.get_mut(&key)?;
        slot.used = used;
        let tree = slot.tree.clone();
        let mut node = tree.root();
        let mut page = 0;
        for segment in &path.segments {
            if segment == OTHERS_SEGMENT {
                page += 1;
                continue;
            }
            page = 0;
            node = tree
                .children(node)
                .find(|child| tree.name(*child) == segment.as_os_str())?;
        }
        Some(Resolved {
            id: path.id,
            tree,
            node,
            view,
            page,
        })
    }

    /// The usage location showing the real directory `real` inside the tree of
    /// session `from` (the drill-down target), with that session's view. `None` when
    /// `real` is not a directory of the tree.
    pub fn usage_location_of(&self, from: &Location, real: &Location) -> Option<Location> {
        let mut path = parse_usage_location(from)?;
        let resolved = self.resolve(from)?;
        let node = resolved.tree.find(real)?;
        if !resolved.tree.is_dir(node) {
            return None;
        }
        // Below the folder shown the path continues from `from`, so the page the item
        // was on stays in it; elsewhere (not a listed item) it is the plain path.
        let shown = resolved.tree.relative_names(resolved.node).len();
        let names = resolved.tree.relative_names(node);
        if names.len() > shown {
            path.segments.extend(names.into_iter().skip(shown));
        } else {
            path.segments = names;
        }
        Some(usage_location(&path))
    }

    /// The real location a usage location stands for (the scanned directory it shows),
    /// for "show in the other panel".
    pub fn real_location(&self, location: &Location) -> Option<Location> {
        let resolved = self.resolve(location)?;
        resolved.tree.location(resolved.node)
    }

    /// Updates every cached tree that contains `location` after it was deleted; the
    /// number of trees changed.
    pub fn apply_removed(&self, location: &Location) -> usize {
        self.update(location, |tree| tree.apply_removed(location))
    }

    /// Updates every cached tree after a removed `location` came back (undo);
    /// the number of trees that had it.
    pub fn apply_restored(&self, location: &Location) -> usize {
        let mut inner = self.lock();
        let mut changed = 0;
        for slot in inner.trees.values_mut() {
            // As in `update`, a tree a listing still holds is copied only when
            // the change is made to it.
            let mut tree = (*slot.tree).clone();
            if tree.apply_restored(location) {
                slot.tree = Arc::new(tree);
                changed += 1;
            }
        }
        changed
    }

    /// Updates every cached tree after `from` was moved or renamed to `to`; the number
    /// of trees that contained `from`.
    pub fn apply_moved(&self, from: &Location, to: &Location) -> usize {
        self.update(from, |tree| tree.apply_moved(from, to))
    }

    fn update(&self, probe: &Location, mut change: impl FnMut(&mut UsageTree) -> bool) -> usize {
        let mut inner = self.lock();
        let mut changed = 0;
        for slot in inner.trees.values_mut() {
            // Copy a tree a listing still holds only when it contains the location.
            if slot.tree.find(probe).is_some() && change(Arc::make_mut(&mut slot.tree)) {
                changed += 1;
            }
        }
        changed
    }
}

fn session_for(inner: &mut Inner, key: &ScanKey, view: UsageView) -> UsageId {
    if let Some((id, _)) = inner
        .sessions
        .iter()
        .find(|(_, session)| session.key == *key && session.view == view)
    {
        return UsageId(*id);
    }
    inner.next_id += 1;
    let id = inner.next_id;
    inner.sessions.insert(
        id,
        Session {
            key: key.clone(),
            view,
        },
    );
    UsageId(id)
}
