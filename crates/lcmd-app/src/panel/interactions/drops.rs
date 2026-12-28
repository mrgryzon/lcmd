//! Drops of files on a panel: whether they are copied or moved, and what the
//! source of the drag is told.
//!
//! Who applies Ctrl and Shift depends on the display ([`DragKeys`]). On Wayland
//! the window under a drag has no keyboard focus and never sees the keys: the
//! compositor picks one action out of what the source and the panel offer, a
//! forced one with a key, else the one the panel prefers. So the panel has to
//! prefer what a drag without keys does here, in every answer (GTK's own answer
//! to a motion is "copy"), and the drop does what the compositor picked. That is
//! also the action the pointer shows.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::gdk::{DragAction, ModifierType};
use gtk::prelude::*;
use lcmd_core::clipboard_files::same_place;
use lcmd_core::{FsOperation, Location, OpContext, Side, parent_location};

use super::clipboard::InternalFiles;
use super::{DRAG_ACTIONS, Interactions, same_filesystem};
use crate::places::navigation::{LOCAL_ANSWER, answer_within};
use crate::window::LcmdWindow;

/// How long the compositor may take to answer a changed preference. Until then
/// its choice may still be the answer to the one before.
const ANSWER_TIME: Duration = Duration::from_millis(250);

/// Who turns Ctrl and Shift into an action during a drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DragKeys {
    /// Wayland: the compositor; the drop has the action it selected.
    Compositor,
    /// X11, macOS: lcmd, from the state of the pointer device.
    Application,
    /// Windows: lcmd too, but it sees the keys only in its own drags
    /// ([`known_modifiers`]). For every drag GDK narrows the actions of the
    /// drop to "copy" when the source saw Ctrl.
    Windows,
}

impl DragKeys {
    fn of(display: &gtk::gdk::Display) -> Self {
        match display.type_().name() {
            "GdkWaylandDisplay" => Self::Compositor,
            "GdkWin32Display" => Self::Windows,
            _ => Self::Application,
        }
    }
}

/// What is known about the keys when files are dropped.
#[derive(Clone, Copy, Debug)]
pub(super) struct DropKeys {
    pub(super) keys: DragKeys,
    /// The actions the source allows.
    pub(super) offered: DragAction,
    /// The action of the drop; anything but one single action is no answer.
    pub(super) selected: DragAction,
    /// `selected` may be the answer to an earlier preference of lcmd.
    pub(super) stale: bool,
    pub(super) modifiers: ModifierType,
}

impl DropKeys {
    /// A drop on a display where lcmd reads the modifiers.
    pub(super) fn pressed(modifiers: ModifierType) -> Self {
        Self {
            keys: DragKeys::Application,
            offered: DRAG_ACTIONS,
            selected: DRAG_ACTIONS,
            stale: false,
            modifiers,
        }
    }

    /// A drop for which a Wayland compositor selected `action`.
    #[cfg(test)]
    pub(super) fn selected(action: DragAction) -> Self {
        Self {
            keys: DragKeys::Compositor,
            selected: action,
            ..Self::pressed(ModifierType::empty())
        }
    }

    /// Whether the drop moves the files; `plain_moves` is what a drag without
    /// keys does here. In doubt it copies: that keeps the user's files.
    pub(super) fn moves(self, plain_moves: bool) -> bool {
        let by_modifiers = modifiers_move(self.modifiers, plain_moves);
        match self.keys {
            DragKeys::Application => by_modifiers,
            DragKeys::Windows => by_modifiers && self.selected.contains(DragAction::MOVE),
            DragKeys::Compositor => match self.selected {
                DragAction::COPY => false,
                // Without a copy to choose, "move" does not mean Shift.
                DragAction::MOVE => {
                    plain_moves || (!self.stale && self.offered.contains(DragAction::COPY))
                }
                _ => by_modifiers && self.offered.contains(DragAction::MOVE),
            },
        }
    }
}

/// Ctrl copies, Shift moves, no key does `plain_moves`.
fn modifiers_move(modifiers: ModifierType, plain_moves: bool) -> bool {
    if modifiers.contains(ModifierType::CONTROL_MASK) {
        false
    } else {
        modifiers.contains(ModifierType::SHIFT_MASK) || plain_moves
    }
}

/// The single action a panel prefers while a drag hovers over it. `plain_moves`
/// is what a drag without keys does here, `None` while that is not known (files
/// of another program): then it is a copy.
pub(super) fn hover_action(
    keys: DragKeys,
    offered: DragAction,
    modifiers: ModifierType,
    plain_moves: Option<bool>,
) -> DragAction {
    let action = |moves| {
        if moves {
            DragAction::MOVE
        } else {
            DragAction::COPY
        }
    };
    match keys {
        // Not limited to what is offered: that is the compositor's part, and
        // `offered` is already narrowed to its last choice.
        DragKeys::Compositor => action(plain_moves == Some(true)),
        DragKeys::Application | DragKeys::Windows => {
            let wanted = action(plain_moves.is_some_and(|moves| modifiers_move(modifiers, moves)));
            let allowed = offered & DRAG_ACTIONS;
            if allowed.contains(wanted) {
                wanted
            } else {
                // The other one, or nothing.
                allowed
            }
        }
    }
}

/// What the source is told at the end of a drop. Never "moved", which asks some
/// programs to delete their files: lcmd's own job removes the sources, after
/// it has copied them. A source that is not known to allow a copy is told that
/// nothing was taken (finishing with an action it does not allow is a protocol
/// error on Wayland).
pub(super) fn finish_action(offered: DragAction) -> DragAction {
    offered & DragAction::COPY
}

/// The files of a drag.
#[derive(Clone, Debug)]
pub(super) enum DroppedFiles {
    /// Dragged from lcmd: some are not local.
    Internal(Vec<Location>),
    Local(Vec<PathBuf>),
}

impl DroppedFiles {
    /// The types a panel accepts, the preferred one first.
    pub(super) fn types() -> [glib::Type; 2] {
        [
            InternalFiles::static_type(),
            gtk::gdk::FileList::static_type(),
        ]
    }

    fn from_value(value: &glib::Value) -> Option<Self> {
        if let Ok(files) = value.get::<InternalFiles>() {
            return Some(Self::Internal(files.into_locations()));
        }
        let files = value.get::<gtk::gdk::FileList>().ok()?;
        let paths = files.files().into_iter().filter_map(|file| file.path());
        Some(Self::Local(paths.collect()))
    }

    pub(super) fn from_provider(provider: &gtk::gdk::ContentProvider) -> Option<Self> {
        Self::types()
            .into_iter()
            .find_map(|kind| provider.value(kind).ok())
            .and_then(|value| Self::from_value(&value))
    }

    /// Whether dragging them to `target` without a key moves them: within one
    /// file system, archive or server.
    fn plain_moves(&self, target: &Location) -> bool {
        match self {
            Self::Internal(sources) => sources.iter().all(|source| match source {
                Location::Local(path) => same_filesystem(path, target),
                _ => same_place(source, target),
            }),
            Self::Local(paths) => paths.iter().all(|path| same_filesystem(path, target)),
        }
    }
}

/// Where files dropped on a panel go.
enum DropPlace {
    /// Into the panel's folder: on empty space, a file, or where nothing can
    /// be added at all (the drop then says why).
    Panel,
    /// Into the folder of the row under the pointer.
    Folder(Location, gtk::Widget),
    /// On a folder row that cannot take these files: nothing happens.
    Refused,
}

/// Whether `folder` is one of `sources` or lies in one.
fn holds(sources: &DroppedFiles, folder: &Location) -> bool {
    std::iter::successors(Some(folder.clone()), parent_location).any(|folder| match sources {
        DroppedFiles::Internal(sources) => sources.contains(&folder),
        DroppedFiles::Local(paths) => {
            matches!(&folder, Location::Local(folder) if paths.contains(folder))
        }
    })
}

/// Whether files can be added to `folder`, a row of the panel of `side`.
fn takes_files(window: &LcmdWindow, side: Side, folder: &Location) -> bool {
    let shown = window.location(side);
    let registry = window.registry();
    let results = matches!(shown, Location::Virtual { .. });
    let info = if results {
        // The rows of a results list are real folders, each with its own
        // file system.
        match folder {
            Location::Local(_) => Some(registry.info(folder).into()),
            Location::Remote { .. } => None,
            _ => return false,
        }
    } else {
        window.panel_fs_info(side)
    };
    let Some(info) = info else {
        return matches!(folder, Location::Local(_) | Location::Remote { .. });
    };
    if matches!(folder, Location::Archive { .. })
        && !crate::operations::policy_ui::changed_in_place(&info)
    {
        if !archive_answers(folder) {
            // Not known yet: the drop itself says if the archive is refused.
            return true;
        }
        return crate::operations::policy_ui::add_to_archive_denial(
            &registry,
            &[],
            false,
            folder,
            &info,
        )
        .is_none();
    }
    lcmd_core::policy::check(FsOperation::Copy, &OpContext::new().target(&info)).is_ok()
}

/// Whether the archive file of `folder` answers, so that reading whether it can
/// be changed does not hang a drag over it: it may be on a computer that is off.
pub(crate) fn archive_answers(folder: &Location) -> bool {
    thread_local! {
        /// The archives being asked.
        static ASKED: RefCell<HashSet<PathBuf>> = RefCell::default();
    }
    let Some((container, _)) = lcmd_core::ops::archive::archive_container(folder) else {
        return true;
    };
    let container = container.to_path_buf();
    if ASKED.with_borrow(|asked| asked.contains(&container)) {
        return false;
    }
    ASKED.with_borrow_mut(|asked| asked.insert(container.clone()));
    let looked = container.clone();
    answer_within(
        LOCAL_ANSWER,
        move || {
            crate::operations::destination::held();
            lcmd_core::vfs::archive::update_refusal(&looked);
        },
        move |()| {
            ASKED.with_borrow_mut(|asked| asked.remove(&container));
        },
    )
}

/// Where `files` dropped at `point` of the panel of `side` go; `files` are
/// `None` while another program has not sent them. `denied` says whether the
/// user is known not to be able to add to a local folder.
fn drop_place(
    window: &LcmdWindow,
    side: Side,
    point: (f64, f64),
    files: Option<&DroppedFiles>,
    #[cfg_attr(not(unix), allow(unused_variables))] denied: impl FnOnce(&Path) -> bool,
) -> DropPlace {
    let Some((entry, row)) = window.panel(side).row_at(point.0, point.1) else {
        return DropPlace::Panel;
    };
    let folder = match &entry {
        None => parent_location(&window.location(side)),
        Some(entry) if entry.is_dir_like() && !crate::tools::usage_view::is_others_entry(entry) => {
            Some(entry.location.clone())
        }
        Some(_) => None,
    };
    let Some(folder) = folder else {
        return DropPlace::Panel;
    };
    if files.is_some_and(|files| holds(files, &folder)) {
        return DropPlace::Refused;
    }
    if !takes_files(window, side, &folder) {
        return DropPlace::Panel;
    }
    // A folder the user cannot add to; the administrator writes anyway.
    #[cfg(unix)]
    if let Location::Local(path) = &folder
        && !window.registry().is_elevated()
        && (entry.is_some_and(|entry| entry.is_dir() && entry.attrs.readonly) || denied(path))
    {
        return DropPlace::Refused;
    }
    DropPlace::Folder(folder, row)
}

/// The drag over the window.
pub(super) struct Hover {
    drop: glib::WeakRef<gtk::gdk::Drop>,
    /// The panel under the pointer, and the pointer's place in it.
    over: Option<(Side, (f64, f64))>,
    /// The folder row highlighted as the target.
    row: Option<glib::WeakRef<gtk::Widget>>,
    /// All actions seen. On Wayland the drop has all those of the source only
    /// until the compositor has selected one.
    offered: DragAction,
    /// The actions of the drop at the last motion, before the panel answered.
    /// On Windows the answer narrows them, and GDK sets them anew (to "copy"
    /// under Ctrl) before every motion, also the one of the drop itself.
    at_motion: DragAction,
    /// `None` until another program has sent them.
    files: Option<DroppedFiles>,
    /// What a drag of `files` without keys does in a folder.
    plain: Option<(Location, bool)>,
    /// The last action preferred, since when, and the one before.
    told: Option<(DragAction, Instant, Option<DragAction>)>,
}

impl Drop for Hover {
    fn drop(&mut self) {
        self.highlight(None);
    }
}

impl Hover {
    /// Highlights `row` instead of the one highlighted before.
    fn highlight(&mut self, row: Option<&gtk::Widget>) {
        let before = self.row.as_ref().and_then(glib::WeakRef::upgrade);
        if before.as_ref() == row {
            return;
        }
        if let Some(before) = before {
            before.remove_css_class("drop-row");
        }
        if let Some(row) = row {
            row.add_css_class("drop-row");
        }
        self.row = row.map(ObjectExt::downgrade);
    }

    fn is(&self, drop: &gtk::gdk::Drop) -> bool {
        self.drop.upgrade().as_ref() == Some(drop)
    }

    fn plain_moves(&mut self, target: &Location) -> Option<bool> {
        let files = self.files.as_ref()?;
        if let Some((folder, moves)) = &self.plain
            && folder == target
        {
            return Some(*moves);
        }
        let moves = files.plain_moves(target);
        self.plain = Some((target.clone(), moves));
        Some(moves)
    }

    /// The folder a drop at `point` goes into, `None` when it would be
    /// refused; highlights the row, else the panel.
    fn target(
        &mut self,
        window: &LcmdWindow,
        side: Side,
        point: (f64, f64),
        denied: impl FnOnce(&Path) -> bool,
    ) -> Option<Location> {
        let panel = window.panel(side);
        let (target, row) = match drop_place(window, side, point, self.files.as_ref(), denied) {
            DropPlace::Panel => (Some(window.location(side)), None),
            DropPlace::Folder(folder, row) => (Some(folder), Some(row)),
            DropPlace::Refused => (None, None),
        };
        self.highlight(row.as_ref());
        if target.is_some() && row.is_none() {
            panel.add_css_class("drop-target");
        } else {
            panel.remove_css_class("drop-target");
        }
        target
    }

    fn tell(&mut self, action: DragAction) {
        match self.told {
            Some((told, ..)) if told == action => {}
            before => self.told = Some((action, Instant::now(), before.map(|(told, ..)| told))),
        }
    }

    /// Whether `selected` may answer the preference before the last one.
    fn stale(&self, selected: DragAction) -> bool {
        self.told.is_some_and(|(_, since, before)| {
            before == Some(selected) && since.elapsed() < ANSWER_TIME
        })
    }
}

/// The keys held during a drag, asked of the display: GDK's drag and drop
/// events have no modifiers, on any display.
fn modifiers(drop: &gtk::gdk::Drop) -> ModifierType {
    let asked = drop
        .surface()
        .device_position(&drop.device())
        .map_or(ModifierType::empty(), |(_, _, modifiers)| modifiers);
    known_modifiers(DragKeys::of(&drop.display()), drop.drag().is_some(), asked)
}

/// The modifiers to believe. On Windows the keyboard state is that of the last
/// key messages lcmd got: during a drag from another program, which has the
/// focus, it can hold a Ctrl or Shift released long ago.
fn known_modifiers(keys: DragKeys, own_drag: bool, asked: ModifierType) -> ModifierType {
    if keys == DragKeys::Windows && !own_drag {
        ModifierType::empty()
    } else {
        asked
    }
}

impl Interactions {
    pub(super) fn install_drop_target(self: &Rc<Self>, window: &LcmdWindow, side: Side) {
        let panel = window.panel(side);
        let formats = DroppedFiles::types()
            .into_iter()
            .fold(gtk::gdk::ContentFormatsBuilder::new(), |builder, kind| {
                builder.add_type(kind)
            })
            .build();
        // Not `GtkDropTarget`: it finishes a drop with the action that was
        // selected, also "move" (see `finish_action`).
        let target = gtk::DropTargetAsync::new(Some(formats), DRAG_ACTIONS);
        let weak = Rc::downgrade(self);
        target.connect_drag_enter(move |_, drop, x, y| {
            weak.upgrade().map_or(DragAction::empty(), |interactions| {
                interactions.drag_hovers(side, (x, y), drop, modifiers(drop))
            })
        });
        let weak = Rc::downgrade(self);
        target.connect_drag_motion(move |_, drop, x, y| {
            weak.upgrade().map_or(DragAction::empty(), |interactions| {
                interactions.drag_hovers(side, (x, y), drop, modifiers(drop))
            })
        });
        let weak = Rc::downgrade(self);
        let weak_panel = panel.downgrade();
        target.connect_drag_leave(move |_, _| {
            if let Some(panel) = weak_panel.upgrade() {
                panel.remove_css_class("drop-target");
            }
            if let Some(interactions) = weak.upgrade()
                && let Some(hover) = interactions.hover.borrow_mut().as_mut()
                && hover.over.is_some_and(|(over, _)| over == side)
            {
                hover.over = None;
                hover.highlight(None);
            }
        });
        let weak = Rc::downgrade(self);
        let weak_panel = panel.downgrade();
        target.connect_drop(move |_, drop, x, y| {
            // Newer GTK does not send a leave after a drop.
            if let Some(panel) = weak_panel.upgrade() {
                panel.remove_css_class("drop-target");
            }
            let Some(interactions) = weak.upgrade() else {
                return false;
            };
            interactions.dropped(side, (x, y), drop, modifiers(drop));
            true
        });
        panel.add_controller(target);
    }

    /// The action the panel of `side` prefers for the drag over it.
    fn drag_hovers(
        self: &Rc<Self>,
        side: Side,
        point: (f64, f64),
        drop: &gtk::gdk::Drop,
        modifiers: ModifierType,
    ) -> DragAction {
        let Some(window) = self.window.upgrade() else {
            return DragAction::empty();
        };
        let keys = DragKeys::of(&drop.display());
        let mut current = self.hover.borrow_mut();
        let known = current.as_ref().is_some_and(|hover| hover.is(drop));
        if !known {
            // Permissions are asked for again in every drag.
            self.folder_access.borrow_mut().clear();
            let files = drop
                .drag()
                .and_then(|drag| DroppedFiles::from_provider(&drag.content()));
            // The compositor needs to know what a drag without keys does before
            // the drop, so the files of another program are asked for now; on
            // Windows so that the pointer shows a move where the drop will move.
            if files.is_none() && keys != DragKeys::Application {
                self.load_hovering_files(drop);
            }
            *current = Some(Hover {
                drop: drop.downgrade(),
                over: None,
                row: None,
                offered: DragAction::empty(),
                at_motion: DragAction::empty(),
                files,
                plain: None,
                told: None,
            });
        }
        let Some(hover) = current.as_mut() else {
            return DragAction::empty();
        };
        hover.over = Some((side, point));
        hover.offered |= drop.actions();
        hover.at_motion = drop.actions();
        let target = hover.target(&window, side, point, |folder| self.asks_denied(folder));
        let Some(target) = target else {
            return DragAction::empty();
        };
        let plain_moves = hover.plain_moves(&target);
        let action = hover_action(keys, drop.actions(), modifiers, plain_moves);
        hover.tell(action);
        action
    }

    /// Whether the user is known not to be able to add to `folder`; `false`
    /// while that is not known. A folder not asked about yet is asked about
    /// off the main thread, and the drag is looked at again with the answer.
    fn asks_denied(self: &Rc<Self>, folder: &Path) -> bool {
        if let Some(known) = self.folder_access.borrow().get(folder) {
            return *known == Some(false);
        }
        self.folder_access
            .borrow_mut()
            .insert(folder.to_path_buf(), None);
        let (weak, folder) = (Rc::downgrade(self), folder.to_path_buf());
        glib::spawn_future_local(async move {
            let asked = folder.clone();
            let answer =
                gio::spawn_blocking(move || lcmd_core::platform::folder_access::may_add_to(&asked))
                    .await;
            let (Some(interactions), Ok(writable)) = (weak.upgrade(), answer) else {
                return;
            };
            interactions
                .folder_access
                .borrow_mut()
                .insert(folder, Some(writable));
            if !writable {
                interactions.hover_again();
            }
        });
        false
    }

    /// Looks at the drag that hovers again, without waiting for it to move.
    fn hover_again(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let (side, point, drop) = {
            let mut current = self.hover.borrow_mut();
            let Some(hover) = current.as_mut() else {
                return;
            };
            let Some((side, point)) = hover.over else {
                return;
            };
            let Some(drop) = hover.drop.upgrade() else {
                hover.target(&window, side, point, |folder| self.asks_denied(folder));
                return;
            };
            (side, point, drop)
        };
        let action = self.drag_hovers(side, point, &drop, modifiers(&drop));
        drop.status(DRAG_ACTIONS, action);
    }

    /// Asks the other program for the files that are dragged and corrects the
    /// preferred action when they are there.
    fn load_hovering_files(self: &Rc<Self>, drop: &gtk::gdk::Drop) {
        let weak = Rc::downgrade(self);
        let dragged = drop.clone();
        Self::read_dropped_files(drop, move |files| {
            let Some(interactions) = weak.upgrade() else {
                return;
            };
            let side = {
                let mut current = interactions.hover.borrow_mut();
                // Another drag, or dropped already.
                let Some(hover) = current.as_mut().filter(|hover| hover.is(&dragged)) else {
                    return;
                };
                hover.files = files;
                hover.over
            };
            if let Some((side, point)) = side {
                let action = interactions.drag_hovers(side, point, &dragged, ModifierType::empty());
                dragged.status(DRAG_ACTIONS, action);
            }
        });
    }

    fn read_dropped_files(
        drop: &gtk::gdk::Drop,
        done: impl FnOnce(Option<DroppedFiles>) + 'static,
    ) {
        drop.read_value_async(
            gtk::gdk::FileList::static_type(),
            glib::Priority::DEFAULT,
            None::<&gio::Cancellable>,
            move |result| {
                done(match result {
                    Ok(value) => DroppedFiles::from_value(&value),
                    Err(error) => {
                        eprintln!("Could not read the dragged files: {error}");
                        None
                    }
                });
            },
        );
    }

    fn dropped(
        self: &Rc<Self>,
        side: Side,
        point: (f64, f64),
        drop: &gtk::gdk::Drop,
        modifiers: ModifierType,
    ) {
        let mut hover = self.hover.take().filter(|hover| hover.is(drop));
        let keys = DragKeys::of(&drop.display());
        // On Windows the panel's own answer is in `drop.actions()` by now.
        let selected = match (&hover, keys) {
            (Some(hover), DragKeys::Windows) => hover.at_motion,
            _ => drop.actions(),
        };
        let answer = DropKeys {
            keys,
            offered: selected
                | hover
                    .as_ref()
                    .map_or(DragAction::empty(), |hover| hover.offered),
            selected,
            stale: hover.as_ref().is_some_and(|hover| hover.stale(selected)),
            modifiers,
        };
        let files = hover.as_mut().and_then(|hover| hover.files.take());
        // The row loses its highlight.
        std::mem::drop(hover);
        let files = files.or_else(|| {
            drop.drag()
                .and_then(|drag| DroppedFiles::from_provider(&drag.content()))
        });
        let finish = finish_action(answer.offered);
        if let Some(files) = files {
            drop.finish(finish);
            self.drop_at(side, point, files, answer);
            return;
        }
        let weak = Rc::downgrade(self);
        let source = drop.clone();
        Self::read_dropped_files(drop, move |files| {
            // Always finished: Windows waits for it.
            let Some(files) = files else {
                source.finish(DragAction::empty());
                return;
            };
            source.finish(finish);
            if let Some(interactions) = weak.upgrade() {
                interactions.drop_at(side, point, files, answer);
            }
        });
    }

    /// Starts the copy or move of `files` dropped at `point` of the panel of
    /// `side`.
    fn drop_at(&self, side: Side, point: (f64, f64), files: DroppedFiles, keys: DropKeys) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let denied = |folder: &Path| self.folder_access.borrow().get(folder) == Some(&Some(false));
        match drop_place(&window, side, point, Some(&files), denied) {
            DropPlace::Panel => self.drop_files(side, files, keys),
            DropPlace::Folder(folder, _) => self.drop_files_into(side, files, keys, Some(folder)),
            DropPlace::Refused => {}
        }
    }

    /// Starts the copy or move of `files` dropped on `side`.
    pub(super) fn drop_files(&self, side: Side, files: DroppedFiles, keys: DropKeys) {
        self.drop_files_into(side, files, keys, None);
    }

    /// As [`Self::drop_files`]; `folder` is the folder row they were dropped on.
    fn drop_files_into(
        &self,
        side: Side,
        files: DroppedFiles,
        keys: DropKeys,
        folder: Option<Location>,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let target = folder.clone().unwrap_or_else(|| window.location(side));
        let moving = keys.moves(files.plain_moves(&target));
        match files {
            DroppedFiles::Internal(sources) => self.submit_internal(sources, side, moving, folder),
            DroppedFiles::Local(paths) => {
                self.submit_drop_to(
                    paths.into_iter().map(Location::local).collect(),
                    side,
                    moving,
                    folder,
                );
            }
        }
    }

    /// Drags the local files `paths` to `point` of the panel of `side`:
    /// the folder a drop goes into (`None`: refused) and the highlighted row.
    #[cfg(test)]
    pub(crate) fn test_hover(
        self: &Rc<Self>,
        side: Side,
        point: (f64, f64),
        paths: &[PathBuf],
    ) -> (Option<Location>, Option<gtk::Widget>) {
        let window = self.window.upgrade().expect("window");
        let mut current = self.hover.borrow_mut();
        if current.is_none() {
            self.folder_access.borrow_mut().clear();
        }
        let hover = current.get_or_insert_with(|| Hover {
            drop: glib::WeakRef::new(),
            over: None,
            row: None,
            offered: DRAG_ACTIONS,
            at_motion: DRAG_ACTIONS,
            files: None,
            plain: None,
            told: None,
        });
        hover.files = Some(DroppedFiles::Local(paths.to_vec()));
        hover.over = Some((side, point));
        let target = hover.target(&window, side, point, |folder| self.asks_denied(folder));
        let row = hover.row.as_ref().and_then(glib::WeakRef::upgrade);
        (target, row)
    }

    /// Drops the local files `paths` at `point` of the panel of `side`.
    #[cfg(test)]
    pub(crate) fn test_drop(
        &self,
        side: Side,
        point: (f64, f64),
        paths: &[PathBuf],
        modifiers: ModifierType,
    ) {
        self.drop_at(
            side,
            point,
            DroppedFiles::Local(paths.to_vec()),
            DropKeys::pressed(modifiers),
        );
    }
}

#[cfg(test)]
#[path = "tests/drops_tests.rs"]
mod tests;
