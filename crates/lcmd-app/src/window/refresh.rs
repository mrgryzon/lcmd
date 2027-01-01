use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::platform::winpath;
use lcmd_core::{
    BasicPlatform, Entry, Listing, LocalVfs, Location, Msg, PlatformServices, Side, Vfs,
};

use super::{LcmdWindow, chunk_render_delay, needs_polling};
use crate::appearance::size_format;
use crate::i18n::{Fill, gettext};

#[cfg(test)]
thread_local! {
    /// How often a folder was read again for changes that went unreported.
    pub(crate) static RESCANS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(target_os = "linux")]
use super::RemoteWatcher;

impl LcmdWindow {
    /// Whether the listing chunk that just arrived is shown now. Otherwise a
    /// render is scheduled for when the previous one is far enough in the past
    /// (see [`ChunkRender`]).
    pub(super) fn chunk_render_due(&self, key: (Side, u64, u64)) -> bool {
        let controller = self.controller();
        let mut renders = controller.chunk_renders.borrow_mut();
        let state = renders.entry(key).or_default();
        let Some((ended, cost)) = state.last else {
            return true;
        };
        let remaining = chunk_render_delay(ended, cost, Instant::now());
        if remaining.is_zero() {
            return true;
        }
        if !state.scheduled {
            state.scheduled = true;
            let weak = self.downgrade();
            glib::timeout_add_local_once(remaining, move || {
                let Some(window) = weak.upgrade() else { return };
                let controller = window.controller();
                let (side, tab_id, generation) = key;
                {
                    let mut renders = controller.chunk_renders.borrow_mut();
                    let Some(state) = renders.get_mut(&key) else {
                        return;
                    };
                    state.scheduled = false;
                }
                let loading = controller
                    .store
                    .borrow()
                    .state()
                    .panel(side)
                    .tabs
                    .iter()
                    .any(|tab| {
                        tab.id == tab_id
                            && tab.load == (lcmd_core::LoadState::Loading { r#gen: generation })
                    });
                if !loading {
                    return;
                }
                let started = Instant::now();
                window.rerender_tab(side, tab_id);
                if let Some(state) = controller.chunk_renders.borrow_mut().get_mut(&key) {
                    state.last = Some((Instant::now(), started.elapsed()));
                }
            });
        }
        false
    }

    /// Asks for the Git status of the folder a tab shows, off the main thread; the
    /// answer arrives as `Msg::SetGitView`. Only local folders (not on a network
    /// mount) of a window with `panels.git_status` on are asked.
    pub(crate) fn request_git_status(&self, side: Side, tab_id: u64, location: &Location) {
        let Location::Local(path) = location else {
            return;
        };
        if !crate::tools::git_view::enabled() {
            return;
        }
        let sender = self.controller().sender.clone();
        let location = location.clone();
        let path = path.clone();
        // The mount table is read off the main thread, too.
        std::thread::spawn(move || {
            if needs_polling(&path) {
                return;
            }
            crate::tools::git_view::service().request(path, move |view| {
                let _ = sender.send(Msg::SetGitView {
                    side,
                    tab_id,
                    location: location.clone(),
                    view,
                });
            });
        });
    }

    /// `panels.git_status` changed: ask every tab (on) or forget what they know (off).
    pub(super) fn apply_git_setting(&self, enabled: bool) {
        crate::tools::git_view::set_enabled(enabled);
        let tabs: Vec<_> = {
            let store = self.controller().store.borrow();
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| {
                    store
                        .state()
                        .panel(side)
                        .tabs
                        .iter()
                        .map(move |tab| (side, tab.id, tab.location.clone(), tab.git.is_some()))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        for (side, tab_id, location, has_git) in tabs {
            if enabled {
                self.request_git_status(side, tab_id, &location);
            } else if has_git {
                self.dispatch(Msg::SetGitView {
                    side,
                    tab_id,
                    location,
                    view: None,
                });
            }
        }
        // The Git column is hidden while the setting is off.
        let modes = self.controller().view_modes.borrow().clone();
        self.set_view_modes(modes);
        for side in [Side::Left, Side::Right] {
            let tab_id = self
                .controller()
                .store
                .borrow()
                .state()
                .panel(side)
                .active_tab()
                .id;
            self.rerender_tab(side, tab_id);
        }
    }

    /// Reads the free space below the panels of local folders again, after a
    /// file operation: the file watcher reloads the rows only.
    pub(crate) fn update_local_space_info(&self) {
        for side in [Side::Left, Side::Right] {
            let location = self.location(side);
            if matches!(location, Location::Local(_)) {
                self.update_space_info(side, &location);
            }
        }
    }

    /// Whether what is said below a panel at `location` waits until its listing
    /// is there: an archive would be read a second time meanwhile, and once
    /// more for every question after that failed, starting a plugin that does
    /// not answer over and over.
    pub(super) fn space_info_follows_listing(location: &Location) -> bool {
        matches!(location, Location::Archive { .. }) || crate::plugins::places::is_place(location)
    }

    fn space_info_is_due(&self, side: Side, location: &Location) -> bool {
        !Self::space_info_follows_listing(location)
            || self.with_state(|state| {
                let tab = state.panel(side).active_tab();
                tab.location == *location && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
            })
    }

    pub(crate) fn update_space_info(&self, side: Side, location: &Location) {
        self.panel(side).set_space_info("");
        if !self.space_info_is_due(side, location) {
            return;
        }
        let location = location.clone();
        let query = location.clone();
        let (sender, receiver) = mpsc::channel();
        // Translators: {label} is a disk name or a folder, {free} and {total}
        // are sizes such as "1.5 GiB".
        let template = gettext("{label} — {free} free of {total}");
        // Translators: shown below a panel that shows a disc image; {label} is the
        // name stored in the image, e.g. "Ubuntu 24.04 LTS amd64".
        let volume_template = gettext("Volume label: {label}");
        let archives = self.registry().archives();
        let places =
            crate::plugins::made_systems().filter(|_| crate::plugins::places::is_place(&query));
        std::thread::spawn(move || {
            if let Location::Archive { container, .. } = &query {
                // Disc images name their volume; disk images that can be
                // changed also show their free space (of the partition shown);
                // other archives show nothing.
                let cancel = lcmd_core::CancelToken::default();
                let label = archives.volume_label(container, &cancel).ok().flatten();
                // Names changed to be safe, told about once per archive.
                let names = archives
                    .name_report(container, &cancel)
                    .ok()
                    .filter(|report| !report.is_empty())
                    .map(|report| ((**container).clone(), (*report).clone()));
                let info = match archives.free_space_at(&query, &cancel) {
                    Some(space) => {
                        let label = label.map_or_else(
                            || {
                                lcmd_core::location_name(container)
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            },
                            |label| label.to_string(),
                        );
                        template.fill(&[
                            ("free", &size_format::format(space.available)),
                            ("total", &size_format::format(space.total)),
                            ("label", &label),
                        ])
                    }
                    None => label
                        .map(|label| volume_template.fill(&[("label", &label)]))
                        .unwrap_or_default(),
                };
                let _ = sender.send((info, names));
                return;
            }
            let label = space_label(&query);
            let space = match &places {
                Some(places) => places.free_space(&query, &lcmd_core::CancelToken::default()),
                None => crate::devtools::doc_shots::demo_disk()
                    .map_or_else(|| BasicPlatform.free_space(&query), Ok),
            };
            let info = space.map_or_else(
                |_| String::new(),
                |space| {
                    template.fill(&[
                        ("free", &size_format::format(space.available)),
                        ("total", &size_format::format(space.total)),
                        ("label", &label),
                    ])
                },
            );
            let _ = sender.send((info, None));
        });
        let weak = self.downgrade();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(window) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if window.location(side) != location {
                return glib::ControlFlow::Break;
            }
            match receiver.try_recv() {
                Ok((info, names)) => {
                    window.panel(side).set_space_info(&info);
                    if let Some((archive, report)) = names
                        && window
                            .controller()
                            .name_notices
                            .borrow_mut()
                            .insert(archive.clone())
                    {
                        let name = lcmd_core::location_name(&archive)
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        crate::archives::archive_names::notify(&window, &name, report);
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => glib::ControlFlow::Break,
            }
        });
    }

    /// [`Self::schedule_delta`] once `rest` is over; until then the changes
    /// the watcher reports are only collected.
    pub(super) fn schedule_delta_after(&self, rest: Duration, side: Side, tab_id: u64, r#gen: u64) {
        let key = (side, tab_id, r#gen);
        self.controller().delta_in_flight.borrow_mut().insert(key);
        let window = self.downgrade();
        glib::timeout_add_local_once(rest, move || {
            let Some(window) = window.upgrade() else {
                return;
            };
            window
                .controller()
                .delta_in_flight
                .borrow_mut()
                .remove(&key);
            let location = window
                .controller()
                .store
                .borrow()
                .state()
                .panel(side)
                .tabs
                .iter()
                .find(|tab| {
                    tab.id == tab_id && tab.load == (lcmd_core::LoadState::Loaded { r#gen })
                })
                .map(|tab| tab.location.clone());
            if let Some(location) = location {
                window.schedule_delta(side, tab_id, r#gen, &location);
            }
        });
    }

    pub(super) fn schedule_delta(&self, side: Side, tab_id: u64, r#gen: u64, location: &Location) {
        let key = (side, tab_id, r#gen);
        let controller = self.controller();
        if controller.delta_in_flight.borrow().contains(&key) {
            return;
        }
        let Some(changes) = controller.pending.borrow_mut().remove(&key) else {
            return;
        };
        controller.delta_in_flight.borrow_mut().insert(key);
        if matches!(location, Location::Local(_)) {
            let shown = changes
                .rescan
                .then(|| {
                    controller
                        .store
                        .borrow()
                        .state()
                        .panel(side)
                        .tabs
                        .iter()
                        .find(|tab| tab.id == tab_id && tab.listing.generation == r#gen)
                        .map(|tab| tab.listing.clone())
                })
                .flatten();
            if shown.is_some() {
                controller.rescans.borrow_mut().insert(key, Instant::now());
                #[cfg(test)]
                RESCANS.set(RESCANS.get() + 1);
            }
            let paths = changes.paths.into_iter().collect();
            self.stat_paths(side, tab_id, r#gen, location, paths, shown);
        } else if matches!(location, Location::Remote { .. }) {
            #[cfg(target_os = "linux")]
            self.refresh_remote_listing(side, tab_id, r#gen, location);
            #[cfg(not(target_os = "linux"))]
            controller.delta_in_flight.borrow_mut().remove(&key);
        } else {
            controller.delta_in_flight.borrow_mut().remove(&key);
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn refresh_remote_listing(
        &self,
        side: Side,
        tab_id: u64,
        r#gen: u64,
        location: &Location,
    ) {
        let controller = self.controller();
        let cancel = controller
            .watchers
            .borrow()
            .get(&(side, tab_id))
            .and_then(|watcher| watcher.downcast_ref::<RemoteWatcher>())
            .map(|watcher| watcher.cancel.clone());
        let Some(cancel) = cancel else {
            controller
                .delta_in_flight
                .borrow_mut()
                .remove(&(side, tab_id, r#gen));
            return;
        };
        let removed = controller
            .store
            .borrow()
            .state()
            .panel(side)
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id && tab.listing.generation == r#gen)
            .map(|tab| {
                tab.listing
                    .entries
                    .iter()
                    .map(|entry| entry.key())
                    .collect()
            });
        let Some(removed) = removed else {
            controller
                .delta_in_flight
                .borrow_mut()
                .remove(&(side, tab_id, r#gen));
            return;
        };
        let vfs = controller.registry.resolve(location);
        let sender = controller.sender.clone();
        let location = location.clone();
        let stamps = controller.trash_stamps.clone();
        std::thread::spawn(move || {
            let mut upserted = Vec::new();
            // A change was reported: of the trash, which takes seconds and much
            // memory to read when it is full, and reports much that is none
            // (`GVfs` every item, as it first looks at them).
            if super::listing::note_trash_stamp(&stamps, vfs.as_ref(), side, tab_id, &location) {
                let _ = sender.send(Msg::ListingDelta {
                    side,
                    tab_id,
                    r#gen,
                    removed: Vec::new(),
                    upserted: Vec::new(),
                });
                return;
            }
            let result = vfs.read_dir(&location, &cancel, &mut |entries| upserted.extend(entries));
            if cancel.is_cancelled() {
                super::listing::forget_trash_stamp(&stamps, side, tab_id);
                return;
            }
            let (removed, upserted) = match result {
                Ok(()) => (removed, upserted),
                Err(error) => {
                    super::listing::forget_trash_stamp(&stamps, side, tab_id);
                    if error.is_not_found() {
                        let _ = sender.send(Msg::FolderVanished {
                            side,
                            tab_id,
                            location: location.clone(),
                        });
                    } else {
                        eprintln!("Could not refresh {location}: {error}");
                    }
                    (Vec::new(), Vec::new())
                }
            };
            let _ = sender.send(Msg::ListingDelta {
                side,
                tab_id,
                r#gen,
                removed,
                upserted,
            });
        });
    }

    /// Looks, off the main thread, at what became of the `paths` a watcher
    /// named. With `shown`, the listing on show, changes may have gone
    /// unreported: the folder is read and compared with it.
    pub(super) fn stat_paths(
        &self,
        side: Side,
        tab_id: u64,
        r#gen: u64,
        location: &Location,
        paths: Vec<PathBuf>,
        shown: Option<Arc<Listing>>,
    ) {
        let Location::Local(directory) = location else {
            return;
        };
        let directory = directory.clone();
        // The folder the watcher was started on, to tell when another one has
        // taken its name.
        let watched = self
            .controller()
            .watchers
            .borrow()
            .get(&(side, tab_id))
            .and_then(|watcher| watcher.downcast_ref::<super::slow_loads::LocalWatch>())
            .and_then(|watch| watch.folder);
        let sender = self.controller().sender.clone();
        let registry = self.controller().registry.clone();
        let location = location.clone();
        std::thread::spawn(move || {
            // A folder that cannot be read keeps its rows, but for those of
            // the named paths.
            let reread = shown.and_then(|shown| reread_changes(&location, &shown.entries));
            let (removed, upserted) = reread.unwrap_or_else(|| {
                let ignores_case =
                    registry.info(&location).traits.case != lcmd_core::CaseSensitivity::Sensitive;
                watched_changes(&directory, &paths, ignores_case)
            });
            let _ = sender.send(Msg::ListingDelta {
                side,
                tab_id,
                r#gen,
                removed,
                upserted,
            });
            let now = super::slow_loads::identity(&directory);
            let gone = match now {
                // Deleted or renamed, or a file in its place.
                None => std::fs::metadata(&directory)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
                Some(now) => !directory.is_dir() || watched.is_some_and(|then| then != now),
            };
            if gone {
                let _ = sender.send(Msg::FolderVanished {
                    side,
                    tab_id,
                    location,
                });
            }
        });
    }

    pub fn edit_path(&self) {
        let side = self.active();
        if crate::viewer::viewer_integration::quick_view_side(self) == Some(side) {
            crate::viewer::viewer_integration::toggle_panel_quick_view(self, side);
        }
        self.controller().navigation.borrow()[side.index()].edit(&self.location(side));
    }
}

/// What is different in the folder at `location` from the entries `shown`, by
/// its whole list; `None` when it cannot be read.
fn reread_changes(
    location: &Location,
    shown: &[Arc<Entry>],
) -> Option<(Vec<lcmd_core::EntryKey>, Vec<Entry>)> {
    let mut read = Vec::new();
    let result = LocalVfs.read_dir(location, &lcmd_core::CancelToken::default(), &mut |batch| {
        read.extend(batch);
    });
    match result {
        Ok(()) => Some(lcmd_core::listing_changes(shown, read)),
        Err(error) => {
            if !error.is_not_found() {
                eprintln!("Could not refresh {location}: {error}");
            }
            None
        }
    }
}

/// What happened to the `paths` that the watcher of `directory` named: the rows
/// that are gone and those to add or replace.
fn watched_changes(
    directory: &Path,
    paths: &[PathBuf],
    ignores_case: bool,
) -> (Vec<lcmd_core::EntryKey>, Vec<Entry>) {
    let directory = winpath::plain(directory);
    let mut removed = Vec::new();
    let mut upserted = Vec::new();
    let removed_key = |path: &Path| lcmd_core::EntryKey {
        location: Location::local(path),
        name: path.file_name().unwrap_or_default().to_os_string(),
    };
    let mut paths: Vec<_> = paths
        .iter()
        .map(|path| winpath::plain(path))
        .filter(|path| path.parent() == Some(directory.as_path()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    // Where case is ignored, the old spelling of a renamed file still opens:
    // only the folder's own list says what is there.
    if !paths.is_empty()
        && ignores_case
        && let Ok((stored, gone)) =
            lcmd_core::vfs::local::stored_spellings(&directory, paths.clone())
    {
        removed.extend(
            gone.into_iter()
                .map(|path| removed_key(&winpath::exact(path))),
        );
        paths = stored;
    }
    for path in paths {
        // Spelled as the listing spells it: on Windows `name.` without the
        // `\\?\` prefix is the file `name`.
        let path = winpath::exact(path);
        match LocalVfs.stat(&Location::local(path.clone())) {
            Ok(entry) => upserted.push(entry),
            Err(_)
                if std::fs::symlink_metadata(&path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                removed.push(removed_key(&path));
            }
            Err(_) => {}
        }
    }
    (removed, upserted)
}

/// What the line about the free space at `location` calls it: the drive of a
/// local folder. Asks the system for its drives.
fn space_label(location: &Location) -> String {
    if let Location::Local(path) = location {
        // (`\\?\C:\…` is on the volume `C:\`.)
        let spelled = path.to_string_lossy();
        let volume_path = std::path::Path::new(spelled.trim_start_matches(r"\\?\"));
        BasicPlatform.volumes().unwrap_or_default().into_iter()
            .filter(|volume| matches!(&volume.location, Location::Local(mount) if volume_path.starts_with(mount)))
            .max_by_key(|volume| match &volume.location {
                Location::Local(mount) => mount.components().count(),
                _ => 0,
            })
            .map_or_else(|| path.display().to_string(), |volume| volume.name)
    } else {
        // As the path bar shows it: a place of a plugin and an SSH alias have
        // addresses inside lcmd that say nothing to the user.
        crate::network::ssh_alias::shown_location(location)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_watched_name_ending_in_a_dot_is_not_taken_for_the_plain_one() {
        let directory = std::env::temp_dir().join(format!("lcmd-watch-dot-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("doc"), "plain").unwrap();
        let dotted = directory.join("doc.");
        let spelled = winpath::exact(dotted.clone());

        // Gone: the row goes, although `doc` is still there.
        let (removed, upserted) = watched_changes(&directory, std::slice::from_ref(&dotted), true);
        assert!(upserted.is_empty(), "{upserted:?}");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].location, Location::local(spelled.clone()));

        // There: the row is the file itself.
        std::fs::write(&spelled, "dotted file").unwrap();
        let (removed, upserted) = watched_changes(&directory, &[dotted], true);
        assert!(removed.is_empty(), "{removed:?}");
        assert_eq!(upserted.len(), 1);
        assert_eq!(upserted[0].location, Location::local(spelled.clone()));
        assert_eq!(upserted[0].size, Some(11));

        std::fs::remove_file(&spelled).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
