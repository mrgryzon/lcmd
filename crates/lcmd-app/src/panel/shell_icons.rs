//! Windows shell icons for the file lists: asked from the shell off the main
//! thread, kept in a bounded cache and shown as textures.
//!
//! [`lookup`] never blocks: a cached icon is returned at once; otherwise a
//! request runs on a worker thread (`lcmd_core::platform::shell_icons`) and
//! [`crate::appearance::theming`] is told when the icon has arrived, so a row first shows
//! the theme icon and then switches. Icons of a file type (extension and
//! folders) cost one request per type and size; programs, shortcuts and the
//! like (`has_per_file_icon`) have their own icon, cached by path and
//! modification time. Only so many requests run at once; the others wait, and
//! whenever one finishes [`Requests`] picks the next from what the rows show
//! then. Off Windows the shell has no icons and nothing is asked.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::path::PathBuf;
use std::time::SystemTime;

use gtk::gdk;
use gtk::prelude::*;
use lcmd_core::platform::shell_icons::{
    RgbaImage, has_per_file_icon, icon_class_size, shell_icon_for_extension, shell_icon_for_file,
};
use lcmd_core::{Entry, Location};

/// Textures kept; the oldest go first. Types are few, programs many.
const CACHE_CAPACITY: usize = 2048;
/// Requests running at once; more wait for one of them to finish.
const MAX_RUNNING: usize = 48;

/// What the icon of an entry depends on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ShellKey {
    /// The icon of a file type: lower-case extension (empty: none), or a folder.
    Type { ext: String, dir: bool },
    /// The icon of one file, valid while its modification time is the same.
    File {
        path: PathBuf,
        modified: Option<SystemTime>,
    },
}

impl ShellKey {
    /// The key of `entry`.
    pub(crate) fn of(entry: &Entry) -> Self {
        let name = entry.name.to_string_lossy();
        let dir = entry.is_dir_like();
        // The file's own icon needs the file opened, which would download a
        // cloud placeholder (OneDrive): those get the icon of their type.
        if !dir
            && !entry.needs_recall()
            && has_per_file_icon(&name)
            && let Location::Local(path) = &entry.location
        {
            return Self::File {
                path: path.clone(),
                modified: entry.modified,
            };
        }
        let ext = lcmd_core::entry::extension(&name, dir).unwrap_or_default();
        Self::Type {
            ext: ext.to_lowercase(),
            dir,
        }
    }
}

/// A cache that holds at most `capacity` values and drops the oldest first.
pub(crate) struct BoundedCache<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
    capacity: usize,
}

impl<K: Clone + Eq + Hash, V> BoundedCache<K, V> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    pub(crate) fn insert(&mut self, key: K, value: V) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
            while self.map.len() > self.capacity {
                match self.order.pop_front() {
                    Some(oldest) => {
                        self.map.remove(&oldest);
                    }
                    None => break,
                }
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

/// Whether an icon that waits for its turn is still to be asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// A row on screen shows the entry.
    Shown,
    /// A row the list keeps outside the view, or in a hidden list, does.
    Kept,
    /// No row does any more.
    No,
}

/// Which requests run and which wait for their turn. A request has a key `K`
/// and carries the data `D` needed to start it.
pub(crate) struct Requests<K, D> {
    running: HashSet<K>,
    waiting: Vec<(K, D)>,
    limit: usize,
}

impl<K: Clone + Eq + Hash, D> Requests<K, D> {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            running: HashSet::new(),
            waiting: Vec::new(),
            limit: limit.max(1),
        }
    }

    /// Asks for `key`. The data comes back when the request is to start now;
    /// otherwise it runs already or waits.
    pub(crate) fn ask(&mut self, key: &K, data: D) -> Option<D> {
        if self.running.contains(key) || self.waiting.iter().any(|(other, _)| other == key) {
            None
        } else if self.running.len() < self.limit {
            self.running.insert(key.clone());
            Some(data)
        } else {
            self.waiting.push((key.clone(), data));
            None
        }
    }

    /// The request for `key` is done. Returns those to start in its place,
    /// those shown on screen first and otherwise the longest waiting, and the
    /// keys given up because no row shows them any more.
    pub(crate) fn finish(
        &mut self,
        key: &K,
        mut wanted: impl FnMut(&K) -> Wanted,
    ) -> (Vec<(K, D)>, Vec<K>) {
        self.running.remove(key);
        let (mut shown, mut kept, mut dropped) = (Vec::new(), Vec::new(), Vec::new());
        for (key, data) in std::mem::take(&mut self.waiting) {
            match wanted(&key) {
                Wanted::Shown => shown.push((key, data)),
                Wanted::Kept => kept.push((key, data)),
                Wanted::No => dropped.push(key),
            }
        }
        let mut next = shown.into_iter().chain(kept);
        let free = self.limit.saturating_sub(self.running.len());
        let start: Vec<(K, D)> = next.by_ref().take(free).collect();
        self.running
            .extend(start.iter().map(|(key, _)| key.clone()));
        self.waiting = next.collect();
        (start, dropped)
    }

    /// Gives up everything that waits; what runs goes on.
    pub(crate) fn forget_waiting(&mut self) {
        self.waiting.clear();
    }
}

/// The sizes the shell serves icons in, as indices into [`Provider`]'s caches.
const CLASSES: [u32; 4] = [16, 32, 48, 256];

fn class_index(class: u32) -> usize {
    CLASSES.iter().position(|size| *size == class).unwrap_or(1)
}

/// The icons of one size; `None`: the shell has no icon for the key.
type SizeCache = BoundedCache<ShellKey, Option<gdk::Paintable>>;

struct Provider {
    sizes: [SizeCache; 4],
    /// Keyed by the size class and the entry; carries the logical size.
    requests: Requests<(u32, ShellKey), u32>,
}

impl Provider {
    fn new() -> Self {
        Self {
            sizes: std::array::from_fn(|_| BoundedCache::new(CACHE_CAPACITY)),
            requests: Requests::new(MAX_RUNNING),
        }
    }
}

thread_local! {
    static PROVIDER: RefCell<Provider> = RefCell::new(Provider::new());
}

/// The answer to [`lookup`].
pub(crate) enum Lookup {
    Ready(gdk::Paintable),
    /// Asked for; [`crate::appearance::theming::shell_icon_arrived`] is called on arrival.
    Pending,
    /// The shell has no such icon, or this is not Windows.
    Missing,
}

/// Asks the shell; runs on a worker thread.
type Fetch = fn(&ShellKey, u32) -> Option<RgbaImage>;

#[cfg(test)]
thread_local! {
    /// What a test puts in the shell's place, also off Windows.
    pub(crate) static TEST_SHELL: std::cell::Cell<Option<Fetch>> =
        const { std::cell::Cell::new(None) };
}

fn source() -> Option<Fetch> {
    #[cfg(test)]
    if let Some(fetch) = TEST_SHELL.get() {
        return Some(fetch);
    }
    cfg!(windows).then_some(fetch as Fetch)
}

/// Whether there is a shell to ask.
pub(crate) fn available() -> bool {
    source().is_some()
}

/// The shell icon for `key` shown `logical_px` pixels large on a display of
/// `scale`.
pub(crate) fn lookup(key: &ShellKey, logical_px: i32, scale: i32) -> Lookup {
    let Some(source) = source() else {
        return Lookup::Missing;
    };
    let logical = u32::try_from(logical_px.max(1)).unwrap_or(1);
    let class = icon_class_size(logical * u32::try_from(scale.max(1)).unwrap_or(1));
    PROVIDER.with(|provider| {
        let mut provider = provider.borrow_mut();
        match provider.sizes[class_index(class)].get(key) {
            Some(Some(paintable)) => return Lookup::Ready(paintable.clone()),
            Some(None) => return Lookup::Missing,
            None => {}
        }
        if let Some(logical) = provider.requests.ask(&(class, key.clone()), logical) {
            spawn_fetch(source, key.clone(), class, logical);
        }
        Lookup::Pending
    })
}

/// Forgets every icon (the display scale or the setting changed). The images
/// ask again for what they still need.
pub(crate) fn clear() {
    PROVIDER.with(|provider| {
        let mut provider = provider.borrow_mut();
        provider.requests.forget_waiting();
        for size in &mut provider.sizes {
            size.clear();
        }
    });
}

fn spawn_fetch(source: Fetch, key: ShellKey, class: u32, logical: u32) {
    glib::spawn_future_local(async move {
        let asked = key.clone();
        let image = gio::spawn_blocking(move || source(&asked, class))
            .await
            .ok()
            .flatten();
        let paintable = image.and_then(|image| paintable_of(&image, logical));
        PROVIDER.with(|provider| {
            provider.borrow_mut().sizes[class_index(class)].insert(key.clone(), paintable);
        });
        crate::appearance::theming::shell_icon_arrived(&key);
        // Chosen now, from what the rows show after this icon has arrived.
        let (start, dropped) = PROVIDER.with(|provider| {
            provider
                .borrow_mut()
                .requests
                .finish(&(class, key), |(_, key)| {
                    crate::appearance::theming::shell_icon_wanted(key)
                })
        });
        for (_, key) in dropped {
            crate::appearance::theming::shell_icon_given_up(&key);
        }
        for ((class, key), logical) in start {
            spawn_fetch(source, key, class, logical);
        }
    });
}

/// Runs on a worker thread.
fn fetch(key: &ShellKey, class: u32) -> Option<RgbaImage> {
    match key {
        ShellKey::Type { ext, dir } => shell_icon_for_extension(ext, *dir, class),
        ShellKey::File { path, .. } => shell_icon_for_file(path, class),
    }
}

fn paintable_of(image: &RgbaImage, logical: u32) -> Option<gdk::Paintable> {
    let stride = usize::try_from(image.width).ok()? * 4;
    let texture = gdk::MemoryTexture::new(
        i32::try_from(image.width).ok()?,
        i32::try_from(image.height).ok()?,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from(&image.pixels[..]),
        stride,
    );
    Some(sized::SizedTexture::new(texture.upcast(), i32::try_from(logical).ok()?).upcast())
}

/// A texture that claims a given logical size, so a `GtkImage` shows an icon
/// of 64 pixels at the size of the row's icon whatever the display scale.
mod sized {
    use std::cell::{Cell, RefCell};

    use gtk::gdk;
    use gtk::graphene;
    use gtk::subclass::prelude::*;

    mod imp {
        use super::{Cell, RefCell, gdk, graphene};
        use gtk::glib;
        use gtk::prelude::*;
        use gtk::subclass::prelude::*;

        #[derive(Default)]
        pub struct SizedTexture {
            pub(super) texture: RefCell<Option<gdk::Texture>>,
            pub(super) size: Cell<i32>,
        }

        #[glib::object_subclass]
        impl ObjectSubclass for SizedTexture {
            const NAME: &'static str = "LcmdSizedTexture";
            type Type = super::SizedTexture;
            type ParentType = glib::Object;
            type Interfaces = (gdk::Paintable,);
        }

        impl ObjectImpl for SizedTexture {}

        impl PaintableImpl for SizedTexture {
            fn flags(&self) -> gdk::PaintableFlags {
                gdk::PaintableFlags::STATIC_SIZE | gdk::PaintableFlags::STATIC_CONTENTS
            }

            fn intrinsic_width(&self) -> i32 {
                self.size.get()
            }

            fn intrinsic_height(&self) -> i32 {
                self.size.get()
            }

            fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
                if let (Some(texture), Some(snapshot)) = (
                    self.texture.borrow().as_ref(),
                    snapshot.downcast_ref::<gtk::Snapshot>(),
                ) {
                    #[allow(clippy::cast_possible_truncation)]
                    snapshot.append_texture(
                        texture,
                        &graphene::Rect::new(0.0, 0.0, width as f32, height as f32),
                    );
                }
            }
        }
    }

    glib::wrapper! {
        pub struct SizedTexture(ObjectSubclass<imp::SizedTexture>)
            @implements gdk::Paintable;
    }

    impl SizedTexture {
        pub fn new(texture: gdk::Texture, logical: i32) -> Self {
            let object: Self = glib::Object::new();
            *object.imp().texture.borrow_mut() = Some(texture);
            object.imp().size.set(logical);
            object
        }
    }

    use gtk::glib;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_drops_the_oldest_entries() {
        let mut cache = BoundedCache::new(3);
        for n in 0..5 {
            cache.insert(n, n * 10);
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(&0), None);
        assert_eq!(cache.get(&1), None);
        assert_eq!(cache.get(&4), Some(&40));
    }

    #[test]
    fn replacing_a_value_does_not_age_or_grow_the_cache() {
        let mut cache = BoundedCache::new(2);
        cache.insert("a", 1);
        cache.insert("a", 2);
        cache.insert("b", 3);
        assert_eq!(cache.get(&"a"), Some(&2));
        assert_eq!(cache.len(), 2);
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    fn entry(name: &str, dir: bool) -> Entry {
        Entry {
            name: name.into(),
            location: Location::local(name),
            kind: if dir {
                lcmd_core::EntryKind::Dir
            } else {
                lcmd_core::EntryKind::File
            },
            size: None,
            modified: None,
            created: None,
            attrs: lcmd_core::Attrs::default(),
            content_type: None,
            extra: lcmd_core::Properties::default(),
        }
    }

    #[test]
    fn waiting_requests_are_started_as_others_finish() {
        let mut requests = Requests::new(2);
        let started: Vec<u32> = (0..6).filter_map(|n| requests.ask(&n, n)).collect();
        assert_eq!(started, [0, 1]);
        // Asking again neither starts nor queues a second time.
        assert_eq!(requests.ask(&1, 1), None);
        assert_eq!(requests.ask(&5, 5), None);
        // 2 was scrolled away for good, 3 is kept by the list, 4 and 5 are
        // on screen.
        let wanted = |key: &u32| match key {
            2 => Wanted::No,
            3 => Wanted::Kept,
            _ => Wanted::Shown,
        };
        let (start, dropped) = requests.finish(&0, wanted);
        assert_eq!((start, dropped), (vec![(4, 4)], vec![2]));
        assert_eq!(requests.finish(&1, wanted).0, [(5, 5)]);
        assert_eq!(requests.finish(&4, wanted).0, [(3, 3)]);
        assert_eq!(requests.finish(&5, wanted).0, []);
        // A key that was given up can be asked for again.
        assert_eq!(requests.ask(&2, 2), Some(2));
    }

    #[test]
    fn keys_follow_the_type_except_for_programs_and_shortcuts() {
        assert_eq!(
            ShellKey::of(&entry("Notes.TXT", false)),
            ShellKey::Type {
                ext: "txt".into(),
                dir: false
            }
        );
        assert_eq!(
            ShellKey::of(&entry("src", true)),
            ShellKey::Type {
                ext: String::new(),
                dir: true
            }
        );
        assert!(matches!(
            ShellKey::of(&entry("setup.exe", false)),
            ShellKey::File { .. }
        ));
        // A cloud placeholder is never opened for its icon.
        let mut placeholder = entry("setup.exe", false);
        placeholder.attrs.windows_flags = lcmd_core::property::win_attr::RECALL_ON_DATA_ACCESS;
        assert_eq!(
            ShellKey::of(&placeholder),
            ShellKey::Type {
                ext: "exe".into(),
                dir: false
            }
        );
        // A folder named like a program keeps the folder icon.
        assert!(matches!(
            ShellKey::of(&entry("tools.exe", true)),
            ShellKey::Type { dir: true, .. }
        ));
    }
}
