//! Works around a race in GTK's icon cache that crashes the app.
//!
//! The icon cache of a `GtkIconTheme` does not own its icons: an icon leaves
//! it only while it is being finalized. The 100 icons used last are held by a
//! list of their own, and the thread that loads an icon in the background
//! (`GTK_ICON_LOOKUP_PRELOAD`, used by every `GtkImage`) also puts it on that
//! list, so the icon pushed off the end can lose its last reference *in that
//! thread*. If the main thread looks the same icon up before the thread has
//! taken it out of the cache, it gets a dead object: `object_ref: assertion
//! '!object_already_finalized' failed` and a crash in `icon_cache_lookup`. No
//! released GTK has a fix (<https://gitlab.gnome.org/GNOME/gtk/-/issues/8286>).
//!
//! An icon with another reference is never finalized there, so the icons lcmd
//! shows are kept here: the interface icons, including those GTK and
//! libadwaita use themselves, and every file icon shown ([`show`]). The
//! lookups must match those of GTK exactly (name, size, scale, direction and
//! flags), or they would keep another icon than the one that is shown.
//!
//! Keeping an icon looks it up, which must not find a dying one either. So the
//! icons are looked up in an *empty* cache, before anything else asks for
//! them: GTK empties it, on the main thread, when the name or the paths of the
//! theme are set, and only announces that ("changed") in a later turn of the
//! main loop. Until then images look icons up and let them go, and looking the
//! same ones up after that is the race. [`Kept::mark`] tells whether the cache
//! was emptied unnoticed (GTK found a changed theme folder); it is then
//! emptied once more. For the same reason icons are let go only when nothing
//! else has them ([`let_go`]).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{gdk, gio};

/// The interface icons (16 px). The test `every_interface_icon_is_kept` fails
/// for an icon the app uses that is missing here.
pub(crate) const INTERFACE: &[&str] = &[
    // GTK and libadwaita: arrows, switches, spin buttons, entry rows, windows.
    "adw-entry-apply-symbolic",
    "adw-entry-edit-symbolic",
    "pan-down-symbolic",
    "pan-end-symbolic",
    "pan-start-symbolic",
    "pan-up-symbolic",
    "switch-off-symbolic",
    "switch-on-symbolic",
    "value-decrease-symbolic",
    "value-increase-symbolic",
    "window-maximize-symbolic",
    "window-minimize-symbolic",
    "window-restore-symbolic",
    // lcmd.
    "application-exit-symbolic",
    "application-x-addon-symbolic",
    "application-x-executable-symbolic",
    "applications-graphics-symbolic",
    "changes-allow-symbolic",
    "changes-prevent-symbolic",
    "chat-message-new-symbolic",
    "dialog-error-symbolic",
    "dialog-password-symbolic",
    "dialog-question-symbolic",
    "dialog-warning-symbolic",
    "document-edit-symbolic",
    "document-new-symbolic",
    "document-open-recent-symbolic",
    "document-open-symbolic",
    "document-preview-symbolic",
    "document-properties-symbolic",
    "document-save-symbolic",
    "drive-harddisk-symbolic",
    "drive-removable-media-symbolic",
    "edit-clear-all-symbolic",
    "edit-clear-symbolic",
    "edit-copy-symbolic",
    "edit-cut-symbolic",
    "edit-delete-symbolic",
    "edit-find-replace-symbolic",
    "edit-find-symbolic",
    "edit-paste-symbolic",
    "edit-select-all-symbolic",
    "edit-undo-symbolic",
    "emblem-ok-symbolic",
    "folder-documents-symbolic",
    "folder-download-symbolic",
    "folder-music-symbolic",
    "folder-new-symbolic",
    "folder-open-symbolic",
    "folder-pictures-symbolic",
    "folder-publicshare-symbolic",
    "folder-remote-symbolic",
    "folder-symbolic",
    "folder-sync-symbolic",
    "folder-templates-symbolic",
    "folder-videos-symbolic",
    "format-justify-left-symbolic",
    "go-down-symbolic",
    "go-home-symbolic",
    "go-jump-symbolic",
    "go-next-symbolic",
    "go-previous-symbolic",
    "go-up-symbolic",
    "help-about-symbolic",
    "help-contents-symbolic",
    "input-keyboard-symbolic",
    "insert-link-symbolic",
    "list-add-symbolic",
    "list-drag-handle-symbolic",
    "list-remove-symbolic",
    "media-eject-symbolic",
    "media-optical-symbolic",
    "network-server-symbolic",
    "network-workgroup-symbolic",
    "object-flip-horizontal-symbolic",
    "object-flip-vertical-symbolic",
    "object-rotate-right-symbolic",
    "object-select-symbolic",
    "open-menu-symbolic",
    "package-x-generic-symbolic",
    "preferences-desktop-keyboard-shortcuts-symbolic",
    "preferences-system-symbolic",
    "process-stop-symbolic",
    "selection-mode-symbolic",
    "system-run-symbolic",
    "system-search-symbolic",
    "tab-new-symbolic",
    "text-x-generic-symbolic",
    "text-x-script-symbolic",
    "user-bookmarks-symbolic",
    "user-desktop-symbolic",
    "user-home-symbolic",
    "user-trash-symbolic",
    "utilities-terminal-symbolic",
    "view-dual-symbolic",
    "view-filter-symbolic",
    "view-fullscreen-symbolic",
    "view-grid-symbolic",
    "view-list-symbolic",
    "view-more-symbolic",
    "view-refresh-symbolic",
    "view-reveal-symbolic",
    "view-sort-ascending-symbolic",
    "view-sort-descending-symbolic",
    "window-close-symbolic",
    "window-new-symbolic",
    "x-office-calendar-symbolic",
    "zoom-fit-best-symbolic",
    "zoom-in-symbolic",
    "zoom-out-symbolic",
];

/// The icons GTK's style sheets draw (`-gtk-icontheme`), which are looked up
/// without a text direction.
const STYLE_SHEET: &[&str] = &[
    "go-next-symbolic",
    "go-previous-symbolic",
    "open-menu-symbolic",
    "pan-down-symbolic",
    "pan-end-symbolic",
    "pan-start-symbolic",
    "pan-up-symbolic",
    "system-run-symbolic",
];

const INTERFACE_SIZE: i32 = 16;

/// Icons that are not among [`INTERFACE`] or [`PAGES`], or have another size.
const OTHER: &[(&str, i32)] = &[
    // libadwaita: combo and expander rows, links in About.
    ("adw-expander-arrow-symbolic", INTERFACE_SIZE),
    ("adw-external-link-symbolic", INTERFACE_SIZE),
    // The program's own, in About.
    (crate::window::about::APP_ID, 128),
    // The mark of a link in the lists; `set_pixel_size` there.
    (LINK_EMBLEM, 12),
    (LINK_EMBLEM, INTERFACE_SIZE),
    // The properties of several items.
    ("edit-select-all-symbolic", 64),
];

/// The mark of a symbolic link beside a file icon.
pub(crate) const LINK_EMBLEM: &str = "emblem-symbolic-link";

/// The icons of the status pages (`AdwStatusPage`).
const PAGES: &[&str] = &[
    "dialog-error-symbolic",
    "edit-find-symbolic",
    "folder-symbolic",
    "network-server-symbolic",
    "object-select-symbolic",
    "system-search-symbolic",
];

/// The icon sizes of a status page: compact and normal.
const PAGE_SIZES: [i32; 2] = [96, 128];

/// Beyond this many file icons, those not in use are let go (one per file
/// extension and size is kept, so only many icon sizes in one run get there).
const MAX_FILE_ICONS: usize = 1024;

/// The size [`Kept::mark`] is looked up at: nothing shows an icon that large,
/// and GTK's list of the last used icons takes none above 128 pixels.
const MARK_SIZE: i32 = 1021;

/// An icon at a size. Two icon objects are the same when they name the same
/// icons, as in GTK's cache (`gio::Icon` itself compares the objects).
#[derive(Clone)]
struct Key {
    icon: gio::Icon,
    size: i32,
}

impl Key {
    fn new(icon: &gio::Icon, size: i32) -> Self {
        Self {
            icon: icon.clone(),
            size,
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.size == other.size && self.icon.equal(Some(&other.icon))
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.size.hash(state);
        IconExt::hash(&self.icon).hash(state);
    }
}

#[derive(Default)]
struct Kept {
    /// An icon nobody but this module looks up. GTK finds the same one as long
    /// as the cache has not been emptied.
    mark: Option<gtk::IconPaintable>,
    /// The scales icons are kept for, including those of monitors that have
    /// gone: their windows may still look icons up.
    scales: Vec<i32>,
    #[cfg_attr(not(test), expect(dead_code, reason = "only holds the references"))]
    interface: Vec<gtk::IconPaintable>,
    files: HashMap<Key, Vec<gtk::IconPaintable>>,
    /// The number of `files` at which those not in use are let go.
    limit: usize,
}

thread_local! {
    static KEPT: RefCell<Kept> = RefCell::default();
}

// How often the icons were looked up anew.
#[cfg(test)]
thread_local! {
    static RENEWALS: Cell<u32> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn renewals() -> u32 {
    RENEWALS.get()
}

/// Starts keeping the interface icons. To be called before the first widget is
/// made, once the paths of the icon theme are set. Safe to call more than once.
pub(crate) fn install() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    let Some(display) = gdk::Display::default() else {
        return;
    };
    if INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    // The first widget makes GTK's default style, which must not be left to the
    // loader threads: loading an SVG icon uses it (GTK 4.24), and two of them
    // making it at the same time crash.
    drop(gtk::Image::new());
    // These run right after GTK has emptied the cache: the theme connects to
    // the setting when it is made, so before this does.
    let theme = gtk::IconTheme::for_display(&display);
    theme.connect_search_path_notify(renew);
    theme.connect_resource_path_notify(renew);
    gtk::Settings::for_display(&display).connect_gtk_icon_theme_name_notify({
        let theme = theme.clone();
        move |_| renew(&theme)
    });
    // GTK also empties the cache on its own when a folder has changed.
    theme.connect_changed(ensure);
    // Other icons are looked up for another scale.
    let monitors = display.monitors();
    watch_scale(&theme, &monitors, 0, monitors.n_items());
    monitors.connect_items_changed({
        let theme = theme.clone();
        move |monitors, position, _, added| {
            watch_scale(&theme, monitors, position, added);
            ensure(&theme);
        }
    });
    start_over(&theme);
}

fn watch_scale(theme: &gtk::IconTheme, monitors: &gio::ListModel, position: u32, added: u32) {
    for monitor in (position..position + added)
        .filter_map(|index| monitors.item(index).and_downcast::<gdk::Monitor>())
    {
        let theme = theme.clone();
        monitor.connect_scale_factor_notify(move |_| ensure(&theme));
    }
}

/// The scales images may be drawn at: 1 (a widget that is in no window yet),
/// those of the monitors and those `known` before.
fn scales(display: Option<&gdk::Display>, known: &[i32]) -> Vec<i32> {
    let mut scales = known.to_vec();
    scales.push(1);
    if let Some(display) = display {
        for monitor in display.monitors().iter::<gdk::Monitor>().flatten() {
            scales.push(monitor.scale_factor().max(1));
        }
    }
    scales.sort_unstable();
    scales.dedup();
    scales
}

/// Looks `icon` up the two ways a `GtkImage` does: when its style changes
/// (preloading) and when it is drawn. They are separate icons in the cache.
fn look_up(
    theme: &gtk::IconTheme,
    icon: &gio::Icon,
    size: i32,
    scales: &[i32],
) -> Vec<gtk::IconPaintable> {
    let direction = gtk::Widget::default_direction();
    scales
        .iter()
        .flat_map(|scale| {
            [gtk::IconLookupFlags::PRELOAD, gtk::IconLookupFlags::empty()]
                .map(|flags| theme.lookup_by_gicon(icon, size, *scale, direction, flags))
        })
        .collect()
}

fn look_up_mark(theme: &gtk::IconTheme) -> gtk::IconPaintable {
    theme.lookup_icon(
        "folder-symbolic",
        &[],
        MARK_SIZE,
        1,
        gtk::TextDirection::None,
        gtk::IconLookupFlags::empty(),
    )
}

/// Whether the cache still is the one the kept icons are in.
fn is_current(theme: &gtk::IconTheme) -> bool {
    let mark = look_up_mark(theme);
    KEPT.with_borrow(|kept| kept.mark.as_ref() == Some(&mark))
}

/// Makes sure the kept icons are those of the cache, for every scale.
fn ensure(theme: &gtk::IconTheme) {
    let complete = KEPT
        .with_borrow(|kept| scales(gdk::Display::default().as_ref(), &kept.scales) == kept.scales);
    if !complete || !is_current(theme) {
        start_over(theme);
    }
}

/// Empties the cache and looks the icons up anew: they may be in it already,
/// looked up by images that have let them go.
fn start_over(theme: &gtk::IconTheme) {
    let path = theme.search_path();
    let path: Vec<_> = path.iter().map(PathBuf::as_path).collect();
    // Setting the path empties the cache, whether it differs or not, and calls
    // `renew`.
    theme.set_search_path(&path);
}

/// Looks every kept icon up in the cache GTK has just emptied.
fn renew(theme: &gtk::IconTheme) {
    if is_current(theme) {
        return;
    }
    #[cfg(test)]
    RENEWALS.set(RENEWALS.get() + 1);
    let (scales, icons) = KEPT.with_borrow(|kept| {
        (
            scales(gdk::Display::default().as_ref(), &kept.scales),
            kept.files.keys().cloned().collect::<Vec<_>>(),
        )
    });
    // Kept until the end: letting them go could be the race again.
    let mut discarded = Vec::new();
    loop {
        let mark = look_up_mark(theme);
        let mut interface = Vec::new();
        for (name, size) in interface_icons() {
            let icon = gio::ThemedIcon::new(name).upcast();
            interface.extend(look_up(theme, &icon, size, &scales));
        }
        for name in STYLE_SHEET {
            for scale in &scales {
                interface.push(theme.lookup_icon(
                    name,
                    &[],
                    INTERFACE_SIZE,
                    *scale,
                    gtk::TextDirection::None,
                    gtk::IconLookupFlags::empty(),
                ));
            }
        }
        let files: HashMap<_, _> = icons
            .iter()
            .map(|key| (key.clone(), look_up(theme, &key.icon, key.size, &scales)))
            .collect();
        // A lookup looks for changed folders every 5 seconds and then empties
        // the cache: once more, from an empty cache again.
        if look_up_mark(theme) != mark {
            discarded.push((interface, files));
            continue;
        }
        // The old ones are dropped here, on this thread; no cache has them.
        let _old = KEPT.with_borrow_mut(|kept| {
            let limit = kept.limit;
            std::mem::replace(
                kept,
                Kept {
                    mark: Some(mark),
                    scales,
                    interface,
                    files,
                    limit,
                },
            )
        });
        return;
    }
}

/// The interface icons and the sizes they are shown at.
fn interface_icons() -> impl Iterator<Item = (&'static str, i32)> {
    let pages = PAGES
        .iter()
        .flat_map(|name| PAGE_SIZES.map(|size| (*name, size)));
    INTERFACE
        .iter()
        .map(|name| (*name, INTERFACE_SIZE))
        .chain(OTHER.iter().copied())
        .chain(pages)
}

/// Lets go of the file icons nothing else has.
///
/// One that GTK's list of the last used icons has as well would lose its last
/// reference later, maybe in a loader thread. So the interface icons are looked
/// up first, which pushes all others off that list on this thread (that is
/// safe: they are all kept here). What then has this one reference is finalized
/// right here; nothing can take another in between, as icons are looked up on
/// this thread only.
fn let_go(theme: &gtk::IconTheme) {
    for name in INTERFACE {
        let icon = gio::ThemedIcon::new(name).upcast();
        drop(look_up(theme, &icon, INTERFACE_SIZE, &[1]));
    }
    let _unused: Vec<_> = KEPT.with_borrow_mut(|kept| {
        let unused = kept
            .files
            .extract_if(|_, icons| icons.iter().all(|icon| icon.ref_count() == 1))
            .collect();
        kept.limit = MAX_FILE_ICONS.max(2 * kept.files.len());
        unused
    });
}

/// The files of the interface icons kept now.
#[cfg(test)]
pub(crate) fn kept_files() -> Vec<std::path::PathBuf> {
    KEPT.with_borrow(|kept| {
        kept.interface
            .iter()
            .filter_map(|icon| icon.file().and_then(|file| file.path()))
            .collect()
    })
}

/// Keeps `icon`, which an image is about to show at `size` pixels.
pub(crate) fn keep(icon: &gio::Icon, size: i32) {
    let key = Key::new(icon, size);
    if size <= 0
        || !icon.is::<gio::ThemedIcon>()
        || KEPT.with_borrow(|kept| kept.files.contains_key(&key))
    {
        return;
    }
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let theme = gtk::IconTheme::for_display(&display);
    if KEPT.with_borrow(|kept| kept.files.len() >= kept.limit.max(MAX_FILE_ICONS)) {
        let_go(&theme);
    }
    let scales = KEPT.with_borrow(|kept| scales(Some(&display), &kept.scales));
    let icons = look_up(&theme, icon, size, &scales);
    KEPT.with_borrow_mut(|kept| kept.files.insert(key, icons));
}

/// Keeps the icon called `name`, which a widget is about to show at `size`
/// pixels. Only for names and sizes [`install`] does not know.
pub(crate) fn keep_named(name: &str, size: i32) {
    keep(&gio::ThemedIcon::new(name).upcast(), size);
}

/// Keeps `icon` and shows it in `image`, whose pixel size is set already.
pub(crate) fn show(image: &gtk::Image, icon: &gio::Icon) {
    let size = image.pixel_size();
    keep(icon, if size > 0 { size } else { INTERFACE_SIZE });
    image.set_from_gicon(icon);
}

/// Whether the icon GTK would show for `icon` at `size` pixels is kept.
#[cfg(test)]
pub(crate) fn is_kept(icon: &gio::Icon, size: i32) -> bool {
    KEPT.with_borrow(|kept| {
        kept.files.contains_key(&Key::new(icon, size))
            || interface_icons()
                .any(|(name, kept)| kept == size && icon.equal(Some(&gio::ThemedIcon::new(name))))
    })
}

#[cfg(test)]
#[path = "tests/kept_icons_tests.rs"]
pub(crate) mod tests;
