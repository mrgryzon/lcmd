use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{BasicPlatform, Location, PlatformServices, Side, UserDirs};

use super::{
    SpaceRows, append_mount_rows, focusable_rows, heading_row, initial_row, location_name,
    mark_current_places, place_row, row, row_labels, row_location, scroll_to_top, set_detail,
    show_focus_ring, shown_location, trash_row,
};
use crate::i18n::{Fill, gettext};
use crate::places::bookmarks::{self, Focus};
use crate::places::mounts::MountClass;
use crate::places::user_folders;
use crate::window::LcmdWindow;

/// The mounts the Places popup lists, with their class: drive letters on
/// Windows, else `/proc/self/mountinfo` merged with `GVfs`'s volume monitor.
pub(super) fn current_mounts() -> Vec<(MountClass, crate::places::mounts::MountEntry)> {
    #[cfg(test)]
    if crate::places::volume_cache::overridden() {
        return drive_mounts();
    }
    #[cfg(windows)]
    {
        drive_mounts()
    }
    #[cfg(not(windows))]
    {
        let home = glib::home_dir();
        let gio = gio::VolumeMonitor::get()
            .mounts()
            .into_iter()
            .filter(|mount| !mount.is_shadowed())
            .filter_map(|mount| {
                let root = mount.root();
                (root.uri_scheme().as_deref() == Some("file")).then(|| {
                    crate::places::mounts::GioMount {
                        mount_point: root.path().unwrap_or_default(),
                        name: mount.name().to_string(),
                    }
                })
            })
            .collect::<Vec<_>>();
        let sandboxed = BasicPlatform.capabilities().flatpak_sandbox;
        crate::places::mounts::merge_gio_mounts(
            crate::places::mounts::places_mounts(&crate::places::mounts::read_mounts(), &home),
            &gio,
            &home,
        )
        .into_iter()
        // Inside Flatpak the sandbox's own bind mounts look like drives.
        .filter(|(_, entry)| {
            !sandboxed || !crate::places::mounts::is_sandbox_plumbing(&entry.mount_point, &home)
        })
        .collect()
    }
}

/// The drives as last read by the helper thread (see [`crate::places::volume_cache`]):
/// asking Windows about them can take seconds, so this never does.
#[cfg(any(windows, test))]
pub(super) fn drive_mounts() -> Vec<(MountClass, crate::places::mounts::MountEntry)> {
    crate::places::mounts::drive_places(&crate::places::volume_cache::volumes().unwrap_or_default())
}

/// How often an open Places popup looks for mounts nobody announced (a drive
/// mounted from a terminal); the volume monitor's signals refresh at once.
pub(super) const MOUNT_POLL: Duration = Duration::from_millis(1000);

/// How often it looks while the drives are still being read.
pub(super) const LOADING_POLL: Duration = Duration::from_millis(100);

/// The drives are read on a helper thread: until it has finished, looks
/// often so they appear as soon as they are known.
pub(super) fn look_while_loading(check: &Rc<impl Fn() + 'static>, active: &Rc<Cell<bool>>) {
    if !crate::places::volume_cache::loading() {
        return;
    }
    let check = Rc::clone(check);
    let active = Rc::clone(active);
    glib::timeout_add_local(LOADING_POLL, move || {
        if !active.get() {
            return glib::ControlFlow::Break;
        }
        let loading = crate::places::volume_cache::loading();
        check();
        if loading {
            glib::ControlFlow::Continue
        } else {
            glib::ControlFlow::Break
        }
    });
}

/// Keeps the open Places popup in step with the mounts: a drive mounted while
/// it is open (or right before, when `GVfs` is still catching up) appears, an
/// unmounted one disappears, without closing and reopening the popup.
/// `GVolumeMonitor` signals refresh quickly; a slow poll of the mount list
/// covers mounts the monitor does not report. Everything stops when the popup
/// closes.
pub(super) fn watch_mounts_while_open(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
) {
    type Listed = (
        Vec<(MountClass, crate::places::mounts::MountEntry)>,
        Vec<String>,
    );
    let listed = || -> Listed {
        (
            current_mounts(),
            crate::places::drives::unmounted_volumes()
                .iter()
                .map(crate::places::drives::UnmountedVolume::key)
                .collect(),
        )
    };
    let shown: Rc<RefCell<Listed>> = Rc::new(RefCell::new(listed()));
    let check = {
        let window = window.downgrade();
        let list = list.downgrade();
        let popover = popover.downgrade();
        Rc::new(move || {
            let (Some(window), Some(list), Some(popover)) =
                (window.upgrade(), list.upgrade(), popover.upgrade())
            else {
                return;
            };
            if !popover.is_visible() {
                return;
            }
            let now = listed();
            if *shown.borrow() != now {
                *shown.borrow_mut() = now;
                populate_places(&window, side, &list, &popover, None);
            }
        })
    };
    // On Windows GIO's volume monitor asks every drive (a dead network drive
    // takes seconds): the poll below finds changes there.
    #[cfg(not(windows))]
    let monitor = gio::VolumeMonitor::get();
    #[cfg(not(windows))]
    let mut handlers = Vec::new();
    #[cfg(not(windows))]
    for signal in [
        "mount-added",
        "mount-removed",
        "mount-changed",
        "volume-added",
        "volume-removed",
        "volume-changed",
    ] {
        let check = Rc::clone(&check);
        handlers.push(monitor.connect_local(signal, false, move |_| {
            // GVfs announces a mount before the kernel list may show it, and
            // before the label is known: look again shortly.
            let check = Rc::clone(&check);
            glib::timeout_add_local_once(Duration::from_millis(150), move || check());
            None
        }));
    }
    let active = Rc::new(Cell::new(true));
    look_while_loading(&check, &active);
    glib::timeout_add_local(MOUNT_POLL, {
        let check = Rc::clone(&check);
        let active = Rc::clone(&active);
        let popover = popover.downgrade();
        move || {
            if active.get()
                && popover
                    .upgrade()
                    .is_some_and(|popover| popover.is_visible())
            {
                check();
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        }
    });
    #[cfg(not(windows))]
    let stop = Cell::new(Some(handlers));
    let hide_handler: Rc<Cell<Option<glib::SignalHandlerId>>> = Rc::default();
    let hide_id = popover.connect_hide({
        let hide_handler = Rc::clone(&hide_handler);
        move |popover| {
            active.set(false);
            #[cfg(not(windows))]
            if let Some(handlers) = stop.take() {
                for handler in handlers {
                    monitor.disconnect(handler);
                }
            }
            // One watch per show: this handler goes with it.
            if let Some(id) = hide_handler.take() {
                popover.disconnect(id);
            }
        }
    });
    hide_handler.set(Some(hide_id));
}

#[allow(clippy::too_many_lines)]
pub(crate) fn populate_places(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
    focus: Option<Focus>,
) {
    // A rebuild while the list has focus (a bookmark edited or moved, a
    // second rebuild) must not drop it: remember the row to refocus.
    let previous = list
        .root()
        .as_ref()
        .and_then(gtk::prelude::RootExt::focus)
        .and_then(|focus| focus.downcast::<gtk::ListBoxRow>().ok())
        .filter(|row| row.parent().as_ref() == Some(list.upcast_ref()))
        // On Wayland (KDE Plasma) the popup is its own surface and the window
        // does not report its focus: ask the list.
        .or_else(|| list.focus_child().and_downcast::<gtk::ListBoxRow>())
        .map(|row| (row_labels(&row).0, row_location(&row)));
    list.remove_all();
    let spaces: SpaceRows = Rc::default();
    // Windows has drive letters, which come first; elsewhere the folders do.
    if cfg!(windows) {
        append_mount_rows(
            window,
            side,
            list,
            popover,
            MountClass::Device,
            &spaces,
            Some(&gettext("Devices")),
        );
        list.append(&heading_row(&gettext("Places")));
    }
    append_folders(window, side, list, popover);
    let ctx = bookmarks::Ctx::new(window, side, list, popover);
    let (section, checks) = bookmarks::append_section(window, &ctx, list);
    bookmarks::dim_unavailable(popover, checks);
    if !cfg!(windows) {
        append_mount_rows(
            window,
            side,
            list,
            popover,
            MountClass::Device,
            &spaces,
            Some(&gettext("Devices")),
        );
    }
    let mut network_heading = true;
    if crate::network::available() {
        // Saved network locations are listed under the Network heading.
        crate::network::append_places(window, side, list, popover, &spaces);
    } else if window
        .config_snapshot()
        .network
        .locations
        .iter()
        .any(|location| {
            crate::network::cloud::valid_uri(&location.uri)
                || crate::network::builtin::handles(&location.uri)
                || location.plugin_place().is_some()
        })
        || !crate::plugins::available(&window.config_snapshot().plugins).is_empty()
    {
        // Without GVfs only cloud storage and what the built-in SFTP and FTP
        // clients serve are saved as network locations.
        list.append(&heading_row(&gettext("Network")));
        crate::network::append_saved_locations(window, side, list, popover);
        append_mount_rows(
            window,
            side,
            list,
            popover,
            MountClass::Network,
            &spaces,
            None,
        );
    } else {
        network_heading = current_mounts()
            .iter()
            .any(|(class, _)| *class == MountClass::Network);
        append_mount_rows(
            window,
            side,
            list,
            popover,
            MountClass::Network,
            &spaces,
            Some(&gettext("Network")),
        );
    }
    if crate::network::places_available() {
        if !network_heading {
            list.append(&heading_row(&gettext("Network")));
        }
        list.append(&connect_row(window, side, popover));
    }
    // Focus is set here, synchronously: the popup is already mapped when this
    // runs (from the `show` handler).
    let current = mark_current_places(list, window, side);
    match focus {
        Some(focus) => bookmarks::apply_focus(&ctx, &section, focus),
        None => {
            if let Some(row) = initial_row(list, previous.as_ref(), current.as_ref()) {
                if previous.is_none() {
                    scroll_to_top(list);
                }
                row.grab_focus();
            }
        }
    }
    show_focus_ring(list);
    // One thread per mount: a server that does not answer holds up only its
    // own row's detail.
    let (sender, receiver) = std::sync::mpsc::channel();
    let count = spaces.borrow().len();
    for (index, (_, path, read_only)) in spaces.borrow().iter().enumerate() {
        let (path, read_only) = (path.clone(), *read_only);
        let sender = sender.clone();
        let _ = std::thread::Builder::new()
            .name("lcmd-space".to_owned())
            .spawn(move || {
                let detail = BasicPlatform
                    .free_space(&Location::local(&path))
                    .ok()
                    // Unknown sizes (pseudo filesystems report 0) are not shown.
                    .filter(|space| space.total > 0)
                    .map(|space| {
                        if read_only && space.available == 0 {
                            // A disc is always full: its size is the useful number.
                            let total = crate::appearance::size_format::format(space.total);
                            return (total.clone(), total);
                        }
                        let free = crate::appearance::size_format::format(space.available);
                        (
                            // Translators: {free} is a size such as "1.5 GiB".
                            gettext("{free} free").fill(&[("free", &free)]),
                            // Translators: {free} and {total} are sizes such as "1.5 GiB".
                            gettext("{free} free of {total}").fill(&[
                                ("free", &free),
                                (
                                    "total",
                                    &crate::appearance::size_format::format(space.total),
                                ),
                            ]),
                        )
                    });
                let _ = sender.send((index, detail));
            });
    }
    drop(sender);
    let popover = popover.clone();
    let mut done = 0;
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if !popover.is_visible() {
            return glib::ControlFlow::Break;
        }
        while let Ok((index, detail)) = receiver.try_recv() {
            done += 1;
            if let Some((row, path, _)) = spaces.borrow().get(index) {
                match detail {
                    Some((short, long)) => {
                        set_detail(row, &short);
                        row.set_tooltip_text(Some(&format!("{}\n{long}", path.display())));
                    }
                    // Not known: show where it is mounted instead.
                    None => set_detail(row, &shown_location(&path.to_string_lossy())),
                }
            }
        }
        if done >= count {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// A path as compared for duplicates: without a trailing slash or `.` parts.
pub(super) fn place_key(path: &std::path::Path) -> PathBuf {
    path.components().collect()
}

/// A remote address as compared for duplicates: as GIO writes it (percent
/// decoding and escaping normalised), without a trailing slash.
pub(super) fn uri_key(uri: &str) -> String {
    let uri = lcmd_gio::file_for_uri(uri).uri();
    uri.trim_end_matches('/').to_owned()
}

/// The user's folders that exist, except those the user has bookmarked: the
/// bookmark is the row for them.
fn append_user_folders(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
    dirs: &UserDirs,
    listed: &mut std::collections::HashSet<PathBuf>,
) {
    let bookmarked: std::collections::HashSet<PathBuf> = window
        .config_snapshot()
        .places
        .bookmarks
        .iter()
        .filter_map(
            |bookmark| match lcmd_core::places::to_location(&bookmark.location) {
                Some(Location::Local(path)) => Some(place_key(&path)),
                _ => None,
            },
        )
        .collect();
    let mut rows = Vec::new();
    for folder in user_folders::user_folders(dirs) {
        // Also for a folder left out: the desktop's bookmarks file repeats it.
        listed.insert(place_key(&folder.path));
        if bookmarked.contains(&place_key(&folder.path)) {
            continue;
        }
        let line = row(
            &folder.name,
            folder.icon,
            folder.path.clone(),
            window,
            side,
            popover,
        );
        line.set_visible(!user_folders::missing(&folder.path));
        list.append(&line);
        rows.push((line, folder.path));
    }
    user_folders::check(rows.iter().map(|(_, path)| path.clone()));
    show_as_answered(popover, rows);
}

/// Hides and shows the rows of the user's folders as the answers about them
/// come in, while the popup is open.
fn show_as_answered(popover: &gtk::Popover, mut rows: Vec<(gtk::ListBoxRow, PathBuf)>) {
    let popover = popover.downgrade();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        // A rebuild of the list leaves these rows without a parent.
        if !popover
            .upgrade()
            .is_some_and(|popover| popover.is_visible())
        {
            return glib::ControlFlow::Break;
        }
        rows.retain(|(row, path)| {
            if row.parent().is_none() {
                return false;
            }
            if user_folders::asking(path) {
                return true;
            }
            let shown = !user_folders::missing(path);
            // The row with the focus goes: on to the one below it.
            if !shown
                && row.has_focus()
                && let Some(list) = row.parent().and_downcast::<gtk::ListBox>()
            {
                let next = focusable_rows(&list)
                    .into_iter()
                    .find(|next| next.index() > row.index());
                if let Some(next) = next {
                    next.grab_focus();
                }
            }
            row.set_visible(shown);
            false
        });
        if rows.is_empty() {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// The folders every machine has (home, the user folders, the root), the trash
/// and the folders listed in the desktop's bookmarks file. A bookmark of that
/// file for a folder already listed (GNOME fills it with the user folders) or
/// for a place listed by an earlier line is left out, whatever its label.
pub(super) fn append_folders(
    window: &LcmdWindow,
    side: Side,
    list: &gtk::ListBox,
    popover: &gtk::Popover,
) {
    let dirs = BasicPlatform.user_dirs();
    let mut listed = std::collections::HashSet::<PathBuf>::new();
    let mut listed_uris = std::collections::HashSet::<String>::new();
    if let Some(path) = &dirs.home {
        listed.insert(place_key(path));
        list.append(&row(
            &gettext("Home"),
            "user-home-symbolic",
            path.clone(),
            window,
            side,
            popover,
        ));
    }
    append_user_folders(window, side, list, popover, &dirs, &mut listed);
    // Windows has drive letters (under Devices) instead of one root.
    if !cfg!(windows) {
        let root = PathBuf::from(std::path::MAIN_SEPARATOR.to_string());
        listed.insert(place_key(&root));
        list.append(&row(
            &gettext("Root"),
            "folder-symbolic",
            root,
            window,
            side,
            popover,
        ));
    }
    list.append(&trash_row(window, side, popover));
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map_or_else(|| glib::home_dir().join(".config"), PathBuf::from);
    if let Ok(bookmarks) = std::fs::read_to_string(config.join("gtk-3.0/bookmarks")) {
        for line in bookmarks.lines() {
            let (uri, label) = line.split_once(' ').unwrap_or((line, ""));
            let file = lcmd_gio::file_for_uri(uri);
            if let Some(path) = file.path() {
                if !listed.insert(place_key(&path)) {
                    continue;
                }
                let name = if label.is_empty() {
                    let full = path.to_string_lossy();
                    location_name(&full).to_owned()
                } else {
                    label.to_owned()
                };
                list.append(&row(
                    &name,
                    "user-bookmarks-symbolic",
                    path,
                    window,
                    side,
                    popover,
                ));
            } else if ((crate::network::available() || crate::network::builtin::handles(uri))
                && crate::network::valid_uri(uri))
                || crate::network::cloud::valid_uri(uri)
            {
                if !listed_uris.insert(uri_key(uri)) {
                    continue;
                }
                let label = if label.is_empty() { uri } else { label };
                list.append(&server_row(label, uri, window, side, popover));
            }
        }
    }
}

/// The last Places entry: opens the Connect to server dialog.
pub(super) fn connect_row(
    window: &LcmdWindow,
    side: Side,
    popover: &gtk::Popover,
) -> gtk::ListBoxRow {
    let row = place_row(
        "network-server-symbolic",
        &gettext("Connect to server…"),
        "",
    );
    row.add_css_class("places-add");
    let (window, popover) = (window.downgrade(), popover.downgrade());
    row.connect_activate(move |_| {
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        if let Some(window) = window.upgrade() {
            crate::network::present(&window, side, None);
        }
    });
    row
}

pub(super) fn server_row(
    label: &str,
    uri: &str,
    window: &LcmdWindow,
    side: Side,
    popover: &gtk::Popover,
) -> gtk::ListBoxRow {
    let name = if label == uri {
        location_name(uri)
    } else {
        label
    };
    let row = place_row("network-server-symbolic", name, uri);
    let uri = uri.to_owned();
    let window = window.downgrade();
    let popover = popover.downgrade();
    row.connect_activate(move |_| {
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        if let Some(window) = window.upgrade() {
            if crate::network::cloud::valid_uri(&uri) {
                crate::network::cloud::open_uri(&window, side, &uri);
            } else {
                crate::network::present(&window, side, Some(&uri));
            }
        }
    });
    row
}

/// The text of the path bar: the location, for a disk usage view the real folder
/// it shows, and for search results, duplicates, branch views and the trash a
/// readable title (see [`crate::window::location_title`]).
pub(super) fn path_text(location: &Location) -> String {
    if let Some(real) = crate::tools::usage_view::real_root(location) {
        return real.to_string();
    }
    crate::window::location_title::title(location)
        .unwrap_or_else(|| crate::network::ssh_alias::shown_location(location))
}
