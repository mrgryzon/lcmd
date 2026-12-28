//! Removing an entry of the settings: it happens at once, and a toast
//! offers Undo. The one path of every remove button of Preferences, its
//! editors and the places that list the same entries.
//!
//! [`lcmd_core::removal`] takes the entry out and puts it back; this module
//! saves the settings, shows the toast and restores what a window had changed
//! with the removal (the view and sort order of tabs).
//!
//! A window shows one such toast, for its newest removal, which names the
//! entry. When it is used or goes away, the toast of the removal before
//! comes (back).

use std::cell::RefCell;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::removal::{Note, Removal, Removed, RestoreContext, Restored};
use lcmd_core::{Config, Msg, Side, SortKey, SortSpec, TabId};
use libadwaita as adw;

use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// How long the toast of a removal stays, in seconds.
const SECONDS: u32 = 10;
/// A surface narrower than this shows the whole text of the toast.
const NARROW: i32 = 500;
/// The characters of a line of the toast there.
const TOAST_CHARS: i32 = 16;

/// What a tab loses with a removed view mode or custom column.
struct TabMemo {
    window: glib::WeakRef<LcmdWindow>,
    side: Side,
    tab_id: TabId,
    view_mode: bool,
    sort: Option<SortSpec>,
}

struct Pending {
    removal: Removal,
    title: String,
    tabs: Vec<TabMemo>,
    /// The newest entry of the undo journal when the entry was removed: what
    /// was filed later is undone first by the shortcut of Undo.
    journal: Option<u64>,
    /// Where the toast goes while it can be seen there.
    surface: Option<glib::WeakRef<adw::ToastOverlay>>,
}

/// The removals of one window that can still be undone.
#[derive(Default)]
pub struct RemovalState {
    stack: Vec<Pending>,
    /// The shown toast and the overlay it is in.
    shown: Option<(adw::Toast, glib::WeakRef<adw::ToastOverlay>)>,
}

/// A widget that follows the settings: told of each undone removal, until it
/// answers `false` (its widgets are gone).
type Listener = Box<dyn Fn(&LcmdWindow, &Removal, &Restored) -> bool>;

thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = RefCell::default();
}

/// Calls `listener` after each undone removal.
pub(crate) fn on_undone(listener: impl Fn(&LcmdWindow, &Removal, &Restored) -> bool + 'static) {
    LISTENERS.with(|listeners| listeners.borrow_mut().push(Box::new(listener)));
}

fn undone(window: &LcmdWindow, removal: &Removal, restored: &Restored) {
    let mut current = LISTENERS.with(RefCell::take);
    current.retain(|listener| listener(window, removal, restored));
    LISTENERS.with(|listeners| {
        let mut listeners = listeners.borrow_mut();
        current.append(&mut listeners);
        *listeners = current;
    });
}

/// Focuses the `index`th widget named `name` below `root`, or the last one
/// there is; `false` without one.
pub(crate) fn focus_nth(root: &impl IsA<gtk::Widget>, name: &str, index: usize) -> bool {
    fn collect(widget: &gtk::Widget, name: &str, found: &mut Vec<gtk::Widget>) {
        if widget.widget_name() == name {
            found.push(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            collect(&current, name, found);
            child = current.next_sibling();
        }
    }
    let mut found = Vec::new();
    collect(root.upcast_ref(), name, &mut found);
    found
        .get(index.min(found.len().saturating_sub(1)))
        .is_some_and(gtk::prelude::WidgetExt::grab_focus)
}

/// Makes the shortcut of Undo undo the newest removal while the focus is in
/// `surface`. Text fields keep it for their own text.
pub(crate) fn accept_undo_key(window: &LcmdWindow, surface: &impl IsA<gtk::Widget>) {
    accept_undo_key_or(window, surface, |_, _| false);
}

/// [`accept_undo_key`] for a surface with operations of its own: `newer` is
/// given the newest journal entry there was when the removal was made, and
/// undoes what came after it, if anything did.
pub(crate) fn accept_undo_key_or(
    window: &LcmdWindow,
    surface: &impl IsA<gtk::Widget>,
    newer: impl Fn(&LcmdWindow, Option<u64>) -> bool + 'static,
) {
    let keys = gtk::EventControllerKey::new();
    let weak = window.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| match weak.upgrade() {
        Some(window) if window.is_undo_key(key, modifiers) => {
            let since = window.removals().borrow().stack.last().map(|p| p.journal);
            match since {
                Some(since) if newer(&window, since) || window.undo_removal() => {
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        }
        _ => glib::Propagation::Proceed,
    });
    surface.add_controller(keys);
}

/// A toast overlay inside `popover`, whose content is set, so that what is
/// removed there is answered there. Closing the popover moves the toast on.
pub(crate) fn toasts_in_popover(window: &LcmdWindow, popover: &gtk::Popover) -> adw::ToastOverlay {
    let content = popover.child();
    popover.set_child(None::<&gtk::Widget>);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(content.as_ref());
    popover.set_child(Some(&toasts));
    let weak = window.downgrade();
    // Weak: the handler is the popover's, which holds the overlay.
    let overlay = toasts.downgrade();
    popover.connect_closed(move |_| {
        if let (Some(window), Some(toasts)) = (weak.upgrade(), overlay.upgrade()) {
            window.carry_toasts(&toasts);
        }
    });
    accept_undo_key(window, popover);
    toasts
}

impl LcmdWindow {
    fn removals(&self) -> &RefCell<RemovalState> {
        &self.imp().removals
    }

    /// The configuration with the column widths of the panels as they are.
    fn config_to_change(&self) -> Config {
        let mut config = self.config_snapshot();
        config.view_modes = self.view_modes();
        config
    }

    /// Takes an entry out of the settings with `take` (one of the functions of
    /// [`lcmd_core::removal`]), saves and offers Undo, in `surface` if it is
    /// given. Returns the place the entry had, or `None` when nothing was
    /// removed (then the reason was shown).
    pub(crate) fn remove_entry(
        &self,
        surface: Option<&adw::ToastOverlay>,
        take: impl FnOnce(&mut Config) -> Option<Removal>,
    ) -> Option<usize> {
        let mut config = self.config_to_change();
        let before = config.clone();
        let removal = take(&mut config)?;
        let title = title_of(&before, &removal);
        let tabs = self.tab_memos(&removal);
        if !self.save_removal_keys(&removal, &config) {
            return None;
        }
        let index = removal.index;
        let journal = self.journal_last_id();
        self.removals().borrow_mut().stack.push(Pending {
            removal,
            title,
            tabs,
            journal,
            surface: surface.map(ObjectExt::downgrade),
        });
        self.show_removal_toast();
        self.removals_changed();
        Some(index)
    }

    fn save_removal_keys(&self, removal: &Removal, config: &Config) -> bool {
        for &key in removal.keys() {
            let saved = match key {
                "places.bookmarks" => self.save_config_setting(key, &config.places.bookmarks),
                "color_rules" => self.save_config_setting(key, &config.color_rules),
                "programs.rules" => self.save_config_setting(key, &config.programs.rules),
                "patterns.saved" => self.save_config_setting(key, &config.patterns.saved),
                "toolbar" => self.save_config_setting(key, &config.toolbar),
                "keymap.bindings" => self.save_config_setting(key, &config.keymap.bindings),
                "user_commands" => self.save_config_setting(key, &config.user_commands),
                "view_modes" => self.save_config_setting(key, &config.view_modes),
                "custom_columns" => self.save_config_setting(key, &config.custom_columns),
                "rename" => self.save_config_setting(key, &config.rename),
                "network.locations" => self.save_config_setting(key, &config.network.locations),
                _ => Err(format!("Unsupported setting {key}")),
            };
            if let Err(error) = saved {
                self.show_setting_error(&error);
                return false;
            }
        }
        true
    }

    /// The tabs of every main window that the removal changes.
    fn tab_memos(&self, removal: &Removal) -> Vec<TabMemo> {
        let (view, column) = match &removal.item {
            Removed::ViewMode(mode) => (Some(mode.id.clone()), None),
            Removed::CustomColumn { column, .. } => (None, Some(column.id.clone())),
            _ => return Vec::new(),
        };
        let mut windows: Vec<LcmdWindow> = self
            .application()
            .map(|application| application.windows())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|window| window.downcast().ok())
            .collect();
        if !windows.contains(self) {
            windows.push(self.clone());
        }
        let mut memos = Vec::new();
        for window in &windows {
            window.with_state(|state| {
                for side in [Side::Left, Side::Right] {
                    let panel = state.panel(side);
                    for tab in panel.tabs.iter().chain(&panel.closed_tabs) {
                        let view_mode = view.as_deref() == Some(tab.view_mode.as_str());
                        let sort = matches!(&tab.sort.key, SortKey::Custom(id)
                            if column.as_deref() == Some(id.as_str()))
                        .then(|| tab.sort.clone());
                        if view_mode || sort.is_some() {
                            memos.push(TabMemo {
                                window: window.downgrade(),
                                side,
                                tab_id: tab.id,
                                view_mode,
                                sort,
                            });
                        }
                    }
                }
            });
        }
        memos
    }

    /// Whether the key is the shortcut of Undo.
    fn is_undo_key(&self, key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> bool {
        use gtk::gdk::ModifierType as M;
        let held = modifiers & (M::CONTROL_MASK | M::SHIFT_MASK | M::ALT_MASK | M::SUPER_MASK);
        lcmd_app::command_surfaces::effective_accels(&self.config_snapshot().keymap.bindings)
            .get("edit.undo")
            .into_iter()
            .flatten()
            .filter_map(gtk::accelerator_parse)
            .any(|(wanted, with)| wanted.to_lower() == key.to_lower() && with == held)
    }

    fn journal_last_id(&self) -> Option<u64> {
        self.try_operations()
            .and_then(|operations| operations.journal_last_id())
    }

    /// Whether a removal is offered back and nothing was filed in the undo
    /// journal after it: then Undo takes back the removal.
    pub(crate) fn removal_is_newest(&self) -> bool {
        let since = self.removals().borrow().stack.last().map(|p| p.journal);
        since.is_some_and(|since| self.journal_last_id() <= since)
    }

    /// The command Undo: the newest of the removals offered back and the file
    /// operations.
    pub(crate) fn undo_newest(&self) {
        if !(self.removal_is_newest() && self.undo_removal()) {
            self.operations().undo();
        }
    }

    /// The command Undo and its menu item follow the removals.
    fn removals_changed(&self) {
        if let Some(operations) = self.try_operations() {
            operations.journal_changed();
        }
    }

    /// Undoes the newest removal that is still offered; `false` without one.
    pub(crate) fn undo_removal(&self) -> bool {
        let Some(pending) = self.removals().borrow_mut().stack.pop() else {
            return false;
        };
        self.hide_removal_toast();
        let mut config = self.config_to_change();
        let restored = pending.removal.restore(
            &mut config,
            &RestoreContext {
                shortcut_owner: &shortcut_owner,
                same_command: &same_command,
                free_name: &free_name,
            },
        );
        if !self.save_removal_keys(&pending.removal, &config) {
            self.removals().borrow_mut().stack.push(pending);
            self.show_removal_toast();
            return true;
        }
        for memo in &pending.tabs {
            let Some(window) = memo.window.upgrade() else {
                continue;
            };
            let sort = memo.sort.clone().map(|mut sort| {
                sort.key = SortKey::Custom(restored.name.clone());
                sort
            });
            window.dispatch(Msg::RestoreTabView {
                side: memo.side,
                tab_id: memo.tab_id,
                view_mode: memo.view_mode.then(|| restored.name.clone()),
                sort,
            });
        }
        let surface = pending.surface.as_ref().and_then(glib::WeakRef::upgrade);
        undone(self, &pending.removal, &restored);
        self.show_removal_toast();
        self.removals_changed();
        if !restored.notes.is_empty() {
            let text = restored.notes.iter().map(note_text).collect::<Vec<_>>();
            self.notify_in(
                surface.as_ref(),
                Notice::new(text.join(" ")).high().timeout(SECONDS),
            );
        }
        true
    }

    fn hide_removal_toast(&self) {
        // Taken first: dismissing it must not count as the user's answer.
        let shown = self.removals().borrow_mut().shown.take();
        if let Some((toast, _)) = shown {
            toast.dismiss();
        }
    }

    /// The overlay a toast about a removal goes to: `preferred` while it can
    /// be seen, else where the user looks.
    fn removal_surface(&self, preferred: Option<adw::ToastOverlay>) -> adw::ToastOverlay {
        preferred
            .filter(WidgetExt::is_mapped)
            .unwrap_or_else(|| self.current_toast_overlay())
    }

    fn show_removal_toast(&self) {
        self.hide_removal_toast();
        let Some((title, preferred)) = self.removals().borrow().stack.last().map(|pending| {
            (
                pending.title.clone(),
                pending.surface.as_ref().and_then(glib::WeakRef::upgrade),
            )
        }) else {
            return;
        };
        let surface = self.removal_surface(preferred);
        let toast = adw::Toast::new(&title);
        toast.set_use_markup(false);
        toast.set_button_label(Some(&gettext("Undo")));
        toast.set_priority(adw::ToastPriority::High);
        toast.set_timeout(SECONDS);
        // A toast cuts its title short; a narrow place wraps it.
        let narrow = surface.width() > 0 && surface.width() < NARROW;
        if narrow {
            let label = gtk::Label::new(Some(&title));
            label.set_wrap(true);
            label.set_xalign(0.0);
            label.set_max_width_chars(TOAST_CHARS);
            toast.set_custom_title(Some(&label));
        }
        let weak = self.downgrade();
        toast.connect_button_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.undo_removal();
            }
        });
        let weak = self.downgrade();
        toast.connect_dismissed(move |toast| {
            let Some(window) = weak.upgrade() else {
                return;
            };
            {
                let mut state = window.removals().borrow_mut();
                if state.shown.as_ref().map(|(shown, _)| shown) != Some(toast) {
                    return;
                }
                state.shown = None;
                state.stack.pop();
            }
            window.removals_changed();
            let weak = window.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = weak.upgrade()
                    && window.removals().borrow().shown.is_none()
                {
                    window.show_removal_toast();
                }
            });
        });
        self.removals().borrow_mut().shown = Some((toast.clone(), surface.downgrade()));
        surface.add_toast(toast);
        // A custom title is not announced by the toast itself.
        if narrow {
            surface
                .upcast_ref::<gtk::Widget>()
                .announce(&title, gtk::AccessibleAnnouncementPriority::Medium);
        }
    }

    /// `surface` goes away: the toast of a removal shown there is shown again
    /// where the user looks next.
    pub(crate) fn carry_removal_toast(&self, surface: &adw::ToastOverlay) {
        let here = {
            let mut state = self.removals().borrow_mut();
            let here = state
                .shown
                .as_ref()
                .is_some_and(|(_, overlay)| overlay.upgrade().as_ref() == Some(surface));
            if here {
                state.shown = None;
            }
            here
        };
        if here {
            let weak = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = weak.upgrade() {
                    window.show_removal_toast();
                }
            });
        }
    }

    /// The toast that offers Undo, if one is shown.
    #[cfg(test)]
    pub(crate) fn removal_toast(&self) -> Option<adw::Toast> {
        self.removals()
            .borrow()
            .shown
            .as_ref()
            .map(|(toast, _)| toast.clone())
    }

    /// What that toast says: its title, or the label that wraps it.
    #[cfg(test)]
    pub(crate) fn removal_title(&self) -> Option<String> {
        let toast = self.removal_toast()?;
        toast
            .custom_title()
            .and_downcast::<gtk::Label>()
            .map(|label| label.text().to_string())
            .or_else(|| toast.title().map(Into::into))
    }
}

/// The title of the command that uses `key` now, other than `command`.
fn shortcut_owner(config: &Config, command: &str, key: &str) -> Option<String> {
    use lcmd_app::command_surfaces::{effective_accels, lookup, shortcut_scope};
    let wanted = lcmd_core::Accelerator::parse(key).ok()?;
    effective_accels(&config.keymap.bindings)
        .into_iter()
        .filter(|(other, _)| other != command && shortcut_scope(other) == shortcut_scope(command))
        .find(|(_, keys)| {
            keys.iter()
                .any(|key| lcmd_core::Accelerator::parse(key).is_ok_and(|key| key == wanted))
        })
        .map(|(other, _)| lookup(&other).map_or(other.clone(), |found| found.title()))
}

fn same_command(one: &str, other: &str) -> bool {
    let canonical = |id: &str| {
        lcmd_app::command_surfaces::lookup(id).map_or_else(|| id.to_owned(), |c| c.id().to_owned())
    };
    canonical(one) == canonical(other)
}

fn free_name(name: &str, taken: &dyn Fn(&str) -> bool) -> String {
    // Translators: the name of a restored entry whose own name is in use; {name} is that name.
    let mut candidate = gettext("{name} (restored)").fill(&[("name", &name)]);
    let mut number = 2_u32;
    while taken(&candidate) {
        // Translators: as above with a counter; {name} is the name, {number} a number.
        candidate =
            gettext("{name} (restored {number})").fill(&[("name", &name), ("number", &number)]);
        number += 1;
    }
    candidate
}

fn key_label(accelerator: &str) -> String {
    gtk::accelerator_parse(accelerator).map_or_else(
        || accelerator.to_owned(),
        |(key, modifiers)| gtk::accelerator_get_label(key, modifiers).to_string(),
    )
}

fn note_text(note: &Note) -> String {
    match note {
        Note::AlreadyThere => gettext("It was there again already."),
        // Translators: {old} and {new} are the names of an entry.
        Note::Renamed { from, to } => gettext("The name “{old}” is in use; it is back as “{new}”.")
            .fill(&[("old", from), ("new", to)]),
        // Translators: {name} is the name of an entry.
        Note::SameName(name) => {
            gettext("Another entry is called “{name}” too.").fill(&[("name", name)])
        }
        // Translators: {old} and {new} are identifiers of an entry.
        Note::NewId { from, to } => gettext(
            "The id “{old}” is in use; it is back as “{new}”, without what referred to the old id.",
        )
        .fill(&[("old", from), ("new", to)]),
        // Translators: {shortcut} is a key combination, {command} the name of a command.
        Note::ShortcutTaken { key, owner } => {
            gettext("{shortcut} is used by {command} now and was not given back.")
                .fill(&[("shortcut", &key_label(key)), ("command", owner)])
        }
        Note::ShortcutsChanged => gettext("The command has other shortcuts now; they were kept."),
    }
}

/// What the toast says about `removal`; `config` still holds the entry.
fn title_of(config: &Config, removal: &Removal) -> String {
    let command_title = |id: &str| {
        if id == "view-mode" {
            gettext("View mode menu")
        } else {
            lcmd_app::command_surfaces::lookup(id).map_or_else(|| id.to_owned(), |c| c.title())
        }
    };
    let (text, name) = match &removal.item {
        Removed::Bookmark(bookmark) => (
            // Translators: {name} is the label of a removed bookmark.
            gettext("Bookmark “{name}” removed"),
            crate::plugins::places::short_name(&bookmark.location)
                .filter(|_| bookmark.label.trim().is_empty())
                .unwrap_or_else(|| lcmd_core::places::display_name(bookmark)),
        ),
        Removed::ColorRule(rule) => (
            // Translators: {name} is the mask of a removed rule.
            gettext("Color rule “{name}” removed"),
            rule.mask.clone(),
        ),
        Removed::LaunchRule(rule) if rule.mask.trim().is_empty() => {
            return gettext("Launch rule removed");
        }
        Removed::LaunchRule(rule) => (
            // Translators: {name} is the mask of a removed rule.
            gettext("Launch rule “{name}” removed"),
            rule.mask.clone(),
        ),
        Removed::SavedPattern(pattern) => (
            // Translators: {name} is the name of a removed saved pattern.
            gettext("Saved pattern “{name}” removed"),
            pattern.name.clone(),
        ),
        Removed::ToolbarButton(id) => (
            // Translators: {name} is the name of a command.
            gettext("“{name}” removed from the toolbar"),
            command_title(id),
        ),
        Removed::Shortcuts { command, .. } => (
            // Translators: {name} is the name of a command.
            gettext("Shortcuts of “{name}” removed"),
            command_title(command),
        ),
        Removed::UserCommand(command) => (
            // Translators: {name} is the name of a removed user command.
            gettext("Command “{name}” removed"),
            command.display_title().to_owned(),
        ),
        Removed::ViewMode(mode) => (
            // Translators: {name} is the name of a removed view mode.
            gettext("View “{name}” removed"),
            mode.name.clone(),
        ),
        Removed::CustomColumn { column, .. } => (
            // Translators: {name} is the title of a removed custom column.
            gettext("Column “{name}” removed"),
            if column.title.trim().is_empty() {
                column.id.clone()
            } else {
                column.title.clone()
            },
        ),
        Removed::RenamePreset(preset) => (
            // Translators: {name} is the name of a removed rename preset.
            gettext("Preset “{name}” removed"),
            preset.name.clone(),
        ),
        Removed::RenameScript(script) => {
            let used = !config.rename.presets_using_script(&script.name).is_empty();
            let text = if used {
                // Translators: {name} is the name of a removed rename script.
                gettext("Script “{name}” removed; presets that use it cannot be loaded")
            } else {
                // Translators: {name} is the name of a removed rename script.
                gettext("Script “{name}” removed")
            };
            (text, script.name.clone())
        }
        Removed::NetworkLocation(location) => (
            // Translators: {name} is the name of a removed network location.
            gettext("Location “{name}” removed"),
            location.display_name(),
        ),
    };
    text.fill(&[("name", &name)])
}
