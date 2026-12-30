use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{
    BasicPlatform, ContextMenuAction, ContextMenuModel, Entry, Location, PlatformServices, Side,
};

use super::{DRAG_ACTIONS, Interactions, append_duplicate_marks, append_split_items};
use crate::i18n::{Fill, gettext, pgettext};
use crate::window::LcmdWindow;
use crate::window::file_facts::Look;

impl Interactions {
    pub fn install(window: &LcmdWindow) {
        let interactions = Rc::new(Self {
            window: window.downgrade(),
            open_with: RefCell::new(HashMap::new()),
            context_popover: RefCell::new(None),
            cursor_only: RefCell::new(None),
            hover: RefCell::new(None),
            folder_access: RefCell::default(),
            system_menu: super::system_menu::SystemMenus::default(),
        });
        interactions.install_system_menu(window);
        interactions.install_actions(window);
        interactions.install_drag_and_drop(window);
        window.install_interactions(interactions);
    }

    pub(super) fn install_actions(self: &Rc<Self>, window: &LcmdWindow) {
        for name in [
            "clipboard-copy",
            "clipboard-cut",
            "clipboard-paste",
            "context-open",
            "context-enter",
            "context-rename",
            "context-trash",
            "context-delete",
            "context-properties",
            "context-folder-properties",
            "context-paste-folder",
            "context-open-terminal",
            "context-calculate-size",
            "context-change-attributes",
            "external-editor",
            "copy-names",
            "copy-paths",
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(interactions) = weak.upgrade() {
                    interactions.activate(name);
                }
            });
            window.add_action(&action);
        }

        let action = gio::SimpleAction::new("open-with", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, target| {
            let (Some(interactions), Some(target)) = (weak.upgrade(), target) else {
                return;
            };
            interactions.launch_with(target.str().unwrap_or_default());
        });
        window.add_action(&action);
    }

    pub(super) fn install_drag_and_drop(self: &Rc<Self>, window: &LcmdWindow) {
        for side in [Side::Left, Side::Right] {
            let panel = window.panel(side);
            for view in [
                panel.view().upcast_ref::<gtk::Widget>(),
                panel.grid().upcast_ref::<gtk::Widget>(),
            ] {
                let source = gtk::DragSource::new();
                source.set_actions(DRAG_ACTIONS);
                let weak = Rc::downgrade(self);
                source.connect_prepare(move |_, _, _| {
                    weak.upgrade()
                        .and_then(|interactions| interactions.drag_content(side))
                });
                view.add_controller(source);
            }
            self.install_drop_target(window, side);
        }
    }

    /// The row the context menu is restricted to (see `cursor_only`), for
    /// `side`.
    pub(crate) fn cursor_only(&self, side: Side) -> Option<lcmd_core::EntryKey> {
        self.cursor_only
            .borrow()
            .as_ref()
            .filter(|(only, _)| *only == side)
            .map(|(_, key)| key.clone())
    }

    /// The open context menu, if any.
    pub(crate) fn context_popover(&self) -> Option<gtk::PopoverMenu> {
        self.context_popover
            .borrow()
            .as_ref()
            .and_then(glib::WeakRef::upgrade)
            .filter(WidgetExt::is_visible)
    }

    /// Open the context menu of `side`'s panel at `point` (coordinates of the
    /// panel widget): the item menu for `entry`, or the folder menu for the
    /// current folder when `entry` is `None`.
    ///
    /// Marks: a menu on a marked row acts on all marked rows, like the
    /// keyboard commands; on an unmarked row it acts on that row only while
    /// the menu is open, and the marks stay.
    pub fn show_context_menu(
        &self,
        side: Side,
        entry: Option<&Entry>,
        point: (f64, f64),
    ) -> Option<gtk::PopoverMenu> {
        let window = self.window.upgrade()?;
        // The Others row of a usage view only summarises: nothing to act on.
        if entry.is_some_and(crate::tools::usage_view::is_others_entry) {
            return None;
        }
        if let Some(previous) = self.context_popover() {
            previous.popdown();
        }
        let (menu, more) = match entry {
            Some(entry) => self.item_menu(entry),
            None => (Self::folder_menu(&window.location(side)), None),
        };
        // Paste stays in the menu but is insensitive with nothing to paste;
        // the policy refresh on close restores the actions for the keyboard.
        let nothing_to_paste = !Self::clipboard_pastable();
        if nothing_to_paste {
            for name in ["clipboard-paste", "context-paste-folder"] {
                if let Some(action) = window
                    .lookup_action(name)
                    .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
                {
                    action.set_enabled(false);
                }
            }
        }
        *self.cursor_only.borrow_mut() = entry.and_then(|entry| {
            let key = entry.key();
            let others_marked = !window.operation_marks_of(side).is_empty();
            let marked = !window
                .operation_marks(side, std::slice::from_ref(&key))
                .is_empty();
            (others_marked && !marked).then_some((side, key))
        });
        // In the item menu the commands of plugins are under "More".
        if let Some(plugins) = crate::plugins::commands::context_submenu(&window, side, entry) {
            if let Some(more) = &more {
                more.append_submenu(Some(&gettext("Plugins")), &plugins);
            } else {
                let section = gio::Menu::new();
                section.append_submenu(Some(&gettext("Plugins")), &plugins);
                menu.append_section(None, &section);
            }
        }
        self.append_system_menu(&menu, more.as_ref(), side, entry, point);
        let panel = window.panel(side);
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        popover.set_position(gtk::PositionType::Bottom);
        popover.set_parent(panel);
        #[allow(clippy::cast_possible_truncation)]
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
            point.0 as i32,
            point.1 as i32,
            1,
            1,
        )));
        let weak = Rc::downgrade(window.interactions());
        let weak_panel = panel.downgrade();
        let weak_window = window.downgrade();
        popover.connect_closed(move |popover| {
            let popover = popover.clone();
            let weak = weak.clone();
            let weak_panel = weak_panel.clone();
            let weak_window = weak_window.clone();
            // After the activated item's action ran: drop the one-row scope,
            // remove the popover and give the focus back to the list.
            glib::idle_add_local_once(move || {
                if let Some(interactions) = weak.upgrade() {
                    interactions.cursor_only.borrow_mut().take();
                }
                if let Some(window) = weak_window.upgrade() {
                    window.refresh_policy_actions();
                }
                let window = weak_panel.upgrade().and_then(|panel| {
                    panel
                        .root()
                        .and_downcast::<gtk::Window>()
                        .map(|window| (panel, window))
                });
                popover.unparent();
                if let Some((panel, window)) = window {
                    let focus = gtk::prelude::GtkWindowExt::focus(&window);
                    if focus.is_none_or(|focus| !focus.is_ancestor(&panel)) && window.is_active() {
                        panel.focus_list();
                    }
                }
            });
        });
        *self.context_popover.borrow_mut() = Some(popover.downgrade());
        popover.popup();
        Some(popover)
    }

    pub(super) fn folder_menu(location: &Location) -> gio::Menu {
        let in_trash = lcmd_core::trash::is_trash(location);
        let model = if in_trash {
            ContextMenuModel::for_trash_folder()
        } else {
            ContextMenuModel::for_folder(matches!(location, Location::Local(_)))
        };
        let menu = gio::Menu::new();
        let section = gio::Menu::new();
        let details = gio::Menu::new();
        for action in &model.actions {
            match action {
                ContextMenuAction::Paste => {
                    section.append(
                        Some(&pgettext("context menu", "Paste")),
                        Some("win.clipboard-paste"),
                    );
                }
                ContextMenuAction::NewFolder => {
                    section.append(Some(&gettext("New folder")), Some("win.mkdir"));
                }
                ContextMenuAction::NewFile => {
                    section.append(Some(&gettext("New file…")), Some("win.new-file"));
                }
                ContextMenuAction::NewDiskImage => {
                    section.append(
                        Some(&gettext("New disk image…")),
                        Some("win.new-disk-image"),
                    );
                }
                ContextMenuAction::OpenTerminal => {
                    section.append(
                        Some(&gettext("Open terminal here")),
                        Some("win.context-open-terminal"),
                    );
                }
                ContextMenuAction::Refresh => {
                    section.append(Some(&gettext("Refresh")), Some("win.refresh"));
                }
                ContextMenuAction::EmptyTrash => {
                    section.append(Some(&gettext("Empty trash")), Some("win.empty-trash"));
                }
                ContextMenuAction::Properties => {
                    details.append(
                        Some(&gettext("Properties")),
                        Some("win.context-folder-properties"),
                    );
                }
                _ => {}
            }
        }
        menu.append_section(None, &section);
        menu.append_section(None, &details);
        menu
    }

    /// The menu of `entry`. It has to fit a window of a small screen without
    /// scrolling, so only what most people use is at the top; the rest is under
    /// "More", and what opens the item in another way is in "Open with".
    /// Returns the menu and, where there is a "More", its last section (for the
    /// commands of plugins). The menu of an item in the trash is short and has
    /// no "More".
    #[allow(clippy::too_many_lines)]
    pub(super) fn item_menu(&self, entry: &Entry) -> (gio::Menu, Option<gio::Menu>) {
        let has_file_ops = matches!(
            entry.location,
            Location::Local(_) | Location::Archive { .. }
        );
        let in_trash = lcmd_core::trash::is_trash(&entry.location);
        let mut model = if in_trash {
            ContextMenuModel::for_trash_entry(entry.is_dir())
        } else {
            // What the panel's location can do (servers and cloud storage).
            let info = self
                .window
                .upgrade()
                .and_then(|window| window.panel_fs_info(window.active()));
            ContextMenuModel::for_entry(
                &BasicPlatform.capabilities(),
                entry.is_dir(),
                has_file_ops,
                info.as_deref(),
            )
        };
        // "Move to trash" only where it moves to a trash: not inside archives,
        // and not while deletions are set to be permanent.
        let no_trash = matches!(entry.location, Location::Archive { .. })
            || self
                .window
                .upgrade()
                .is_some_and(|window| !window.config_snapshot().general.use_trash);
        if no_trash {
            model
                .actions
                .retain(|action| *action != ContextMenuAction::Trash);
        }
        // Sections, in display order. Top level: open, clipboard, change (and,
        // outside the trash, Properties and "More"). "More": copying as text,
        // then the rest. The trash keeps `details` as a section of its own.
        let [open, clipboard, change, details, as_text, rest, file_tools]: [gio::Menu; 7] =
            std::array::from_fn(|_| gio::Menu::new());
        let more_text = if in_trash { &clipboard } else { &as_text };
        let tools = if in_trash { &details } else { &rest };
        let trashes = model.contains(ContextMenuAction::Trash);
        // "Open with", which also gets the other ways to open the item.
        let mut open_with: Option<gio::Menu> = None;
        // Other ways to open the item: under "Open with", else under "More".
        let mut variants: Vec<(String, &str)> = Vec::new();
        // Asked off the main thread: the item may be on a computer that is off.
        let facts = self
            .window
            .upgrade()
            .map(|window| Look::new(&window, entry).soon())
            .unwrap_or_default();
        // An archive has "Unpack…" at the top, anything else "Pack…".
        let unpacks = !in_trash && facts.unpacks;
        for action in &model.actions {
            let (section, label, name) = match action {
                ContextMenuAction::Open => {
                    // A folder in an archive is entered, which needs no file an
                    // application could open (what "Open" is denied for there).
                    let enters =
                        entry.is_dir_like() && matches!(entry.location, Location::Archive { .. });
                    let name = if enters {
                        "win.context-enter"
                    } else {
                        "win.context-open"
                    };
                    (&open, pgettext("context menu", "Open"), name)
                }
                ContextMenuAction::OpenWith => {
                    if matches!(entry.location, Location::Local(_)) {
                        let submenu = self.open_with_menu(entry);
                        open.append_submenu(Some(&gettext("Open with")), &submenu);
                        open_with = Some(submenu);
                    }
                    continue;
                }
                ContextMenuAction::BrowseInside => {
                    variants.push((gettext("Browse inside"), "win.enter-archive"));
                    continue;
                }
                ContextMenuAction::Cut => (
                    &clipboard,
                    pgettext("context menu", "Cut"),
                    "win.clipboard-cut",
                ),
                ContextMenuAction::Copy => (
                    &clipboard,
                    pgettext("context menu", "Copy"),
                    "win.clipboard-copy",
                ),
                ContextMenuAction::Paste if entry.is_dir() => (
                    &clipboard,
                    gettext("Paste into folder"),
                    "win.context-paste-folder",
                ),
                ContextMenuAction::Paste => (
                    &clipboard,
                    pgettext("context menu", "Paste"),
                    "win.clipboard-paste",
                ),
                ContextMenuAction::CopyPath => {
                    (more_text, gettext("Copy full paths"), "win.copy-paths")
                }
                ContextMenuAction::CopyName => (more_text, gettext("Copy names"), "win.copy-names"),
                ContextMenuAction::Rename => (&change, gettext("Rename"), "win.context-rename"),
                ContextMenuAction::Trash => {
                    (&change, gettext("Move to trash"), "win.context-trash")
                }
                // Next to "Move to trash" it is the rarer of the two.
                ContextMenuAction::Delete => (
                    if trashes { &as_text } else { &change },
                    gettext("Delete permanently"),
                    "win.context-delete",
                ),
                ContextMenuAction::Restore => (&open, gettext("Restore"), "win.restore"),
                ContextMenuAction::Pack => (
                    if unpacks { tools } else { &clipboard },
                    gettext("Pack…"),
                    "win.pack",
                ),
                ContextMenuAction::CreateLink => (tools, gettext("Create link…"), "win.link"),
                ContextMenuAction::CalculateSize => (
                    tools,
                    gettext("Calculate size"),
                    "win.context-calculate-size",
                ),
                ContextMenuAction::Properties => (
                    if in_trash { &details } else { &change },
                    gettext("Properties"),
                    "win.context-properties",
                ),
                ContextMenuAction::ChangeAttributes => (
                    tools,
                    gettext("Change attributes"),
                    "win.context-change-attributes",
                ),
                ContextMenuAction::NewFolder
                | ContextMenuAction::NewFile
                | ContextMenuAction::NewDiskImage
                | ContextMenuAction::OpenTerminal
                | ContextMenuAction::EmptyTrash
                | ContextMenuAction::Refresh => continue,
            };
            section.append(Some(&label), Some(name));
        }
        // Unpack near the top for an archive: what people look for on one.
        if unpacks {
            open.append(Some(&gettext("Unpack…")), Some("win.unpack"));
        }
        // A program runs on Enter; the document way stays one click away.
        if !in_trash && facts.program {
            variants.push((gettext("Open as document"), "win.open-as-document"));
        }
        // A local folder, archive or disk image can be opened again with
        // administrator rights (with the helper, in administrator mode; else where
        // the GVfs admin backend is there).
        if matches!(&entry.location, Location::Local(_))
            && !in_trash
            && (facts.is_dir || facts.browses)
            && self
                .window
                .upgrade()
                .is_some_and(|window| crate::elevate::can_enter(&window))
        {
            variants.push((
                gettext("Open as administrator"),
                "win.open-as-administrator",
            ));
        }
        // Two files that can be compared by content (the selection fits).
        if !entry.is_dir_like()
            && self
                .window
                .upgrade()
                .is_some_and(|window| window.compare_pair().is_ok())
        {
            file_tools.append(Some(&gettext("Compare by content")), Some("win.compare"));
        }
        // A single file can be cut into parts; the parts (and their `.crc` file) can be joined.
        append_split_items(&file_tools, entry);
        // Only for checksum files: the verification of the files they list.
        if !in_trash
            && !entry.is_dir_like()
            && lcmd_core::checksum::is_checksum_file_name(&entry.name.to_string_lossy())
        {
            file_tools.append(
                Some(&gettext("Verify checksums…")),
                Some("win.checksum-verify"),
            );
        }
        append_duplicate_marks(&file_tools, entry);
        let of_plugin = crate::plugins::places::is_place(&entry.location);
        if of_plugin {
            open.prepend(
                Some(&pgettext("context menu", "Open")),
                Some("win.context-open"),
            );
        }
        if matches!(&entry.location, Location::Remote { uri }
            if !lcmd_core::network::is_cloud_uri(uri) && !crate::network::builtin::handles(uri))
            && !of_plugin
            && !in_trash
            && crate::network::available()
        {
            open.prepend(
                Some(&pgettext("context menu", "Open")),
                Some("win.context-open"),
            );
            if !entry.is_dir_like() {
                let submenu = self.open_with_menu(entry);
                open.append_submenu(Some(&gettext("Open with")), &submenu);
                open_with = Some(submenu);
            }
        }
        // Last in "Open with", with "Open with other application…".
        if !variants.is_empty() {
            let other = open_with.as_ref().and_then(|submenu| {
                let last = submenu.n_items().checked_sub(1).filter(|last| *last >= 0)?;
                submenu
                    .item_link(last, gio::MENU_LINK_SECTION)
                    .and_downcast::<gio::Menu>()
            });
            for (label, name) in &variants {
                other
                    .as_ref()
                    .unwrap_or(&rest)
                    .append(Some(label), Some(name));
            }
        }
        if !in_trash && file_tools.n_items() > 0 {
            rest.append_submenu(Some(&gettext("File tools")), &file_tools);
        }
        let more = gio::Menu::new();
        if !in_trash {
            more.append_section(None, &as_text);
            more.append_section(None, &rest);
            change.append_submenu(Some(&pgettext("context menu", "More")), &more);
        }
        let menu = gio::Menu::new();
        // Only the trash menu has the file tools and `details` at the top.
        let at_top = if in_trash {
            vec![&open, &clipboard, &change, &file_tools, &details]
        } else {
            vec![&open, &clipboard, &change]
        };
        for section in at_top {
            if section.n_items() > 0 {
                menu.append_section(None, section);
            }
        }
        (menu, (!in_trash).then_some(rest))
    }

    #[cfg(test)]
    pub(crate) fn test_item_menu(&self, entry: &Entry) -> gio::Menu {
        self.item_menu(entry).0
    }

    pub(super) fn open_with_menu(&self, entry: &Entry) -> gio::Menu {
        let menu = gio::Menu::new();
        let content_type = crate::launch::open_with::content_type_of(entry);
        let apps = lcmd_gio::GioPlatform::apps_for_type(&content_type);
        let mut open_with = self.open_with.borrow_mut();
        open_with.clear();
        for named in apps {
            let lcmd_gio::NamedApp { name, app, default } = named;
            let label = if default {
                // Translators: an application of the "Open with" menu that is
                // the system's default for the file; {app} is its name.
                gettext("{app} (default)").fill(&[("app", &name)])
            } else {
                name
            };
            let Some(id) = app.id() else { continue };
            if open_with.contains_key(id.as_str()) {
                continue;
            }
            let item = gio::MenuItem::new(Some(label.as_str()), Some("win.open-with"));
            item.set_action_and_target_value(Some("win.open-with"), Some(&id.to_variant()));
            menu.append_item(&item);
            open_with.insert(id.to_string(), app);
        }
        // The chooser also serves files nothing is registered for.
        let other = gio::Menu::new();
        other.append(
            Some(&gettext("Open with other application…")),
            Some("win.open-with-other"),
        );
        menu.append_section(None, &other);
        menu
    }
}
