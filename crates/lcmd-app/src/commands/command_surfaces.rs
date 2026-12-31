//! Configurable command surfaces for the main window.
//!
//! Register the application resources first, install the window actions, then
//! append the returned toolbar and button-bar widgets to their window slots.
//! Place `header_menu_button()` in the header bar to provide access to the menu.
//! Visibility is controlled by the window's existing stateful `show-*`
//! actions on the slots, not by these child widgets. `build` does not install
//! actions or persist settings. Call it again to apply changed bar contents.
//!
//! Config entries use command IDs returned by `registry`, with legacy aliases
//! for the original navigation toolbar defaults. `view-mode` is a toolbar
//! submenu, not a command. Unknown entries are disabled
//! and logged. Network commands become available when `GVfs` advertises a
//! supported network backend.

#[cfg(test)]
#[path = "tests/command_surfaces_tests.rs"]
mod tests;

use gtk::prelude::*;
use lcmd_core::{AppState, CommandRegistry, CommandSpec, Config, DynamicCommand, n_};
use libadwaita as adw;

use crate::i18n::{Fill, gettext};

const MENU_RESOURCE: &str = "/io/github/mrgryzon/lcmd/ui/generated/menus.ui";

#[derive(Clone, Copy, Debug)]
pub struct Command {
    pub id: &'static str,
    pub action: &'static str,
    /// English title (the message to translate); see [`Command::title`].
    pub title_msgid: &'static str,
    /// English category, one of [`CATEGORIES`]; see [`Command::category`].
    pub category_msgid: &'static str,
    pub icon: &'static str,
    pub function_key: Option<&'static str>,
}

/// Compact labels for commands whose title is too long for a function-key
/// button. Commands not listed here use their title.
const SHORT_TITLES: &[(&str, &str)] = &[
    ("file.delete-permanent", n_!("Delete forever")),
    ("clipboard.copy", n_!("Copy clip")),
    ("clipboard.cut", n_!("Cut clip")),
    ("file.unpack", n_!("Unpack")),
    ("panel.target-source", n_!("Target=Source")),
    ("selection.clear", n_!("Unselect all")),
    ("selection.invert", n_!("Invert")),
    ("selection.mark-mask", n_!("Select mask")),
    ("selection.unmark-mask", n_!("Unselect mask")),
    ("file.synchronize", n_!("Sync")),
    ("panel.focus-command-line", n_!("Command line")),
    ("panel.insert-name", n_!("Insert name")),
    ("panel.insert-path", n_!("Insert path")),
    ("panel.toggle-shell", n_!("Shell")),
    ("show.layout-auto", n_!("Auto layout")),
    ("show.layout-horizontal", n_!("Horizontal")),
    ("show.layout-vertical", n_!("Vertical")),
    ("help.contents", n_!("Help")),
    ("help.shortcuts", n_!("Shortcuts")),
    ("help.about", n_!("About")),
];

impl Command {
    /// Short label for space-limited surfaces such as the function-key bar.
    #[must_use]
    pub fn short_title(&self) -> String {
        gettext(
            SHORT_TITLES
                .iter()
                .find(|(id, _)| *id == self.id)
                .map_or(self.title_msgid, |(_, short)| short),
        )
    }

    /// The translated title.
    #[must_use]
    pub fn title(&self) -> String {
        gettext(self.title_msgid)
    }

    /// The translated category name.
    #[must_use]
    pub fn category(&self) -> String {
        gettext(self.category_msgid)
    }

    /// String parameter for actions that require one.
    #[must_use]
    pub fn target(&self) -> Option<&'static str> {
        match self.id {
            "show.layout-auto" => Some("auto"),
            "show.layout-horizontal" => Some("horizontal"),
            "show.layout-vertical" => Some("vertical"),
            _ => None,
        }
    }
}

/// The window action every command added at run time runs through; its
/// string parameter is the command id.
pub const DYNAMIC_ACTION: &str = "run-user-command";

/// A command of either kind: from the constant catalog, or added at run time
/// (a copy of its data, so it stays valid when the list changes).
#[derive(Clone, Debug)]
pub enum CommandRef {
    Builtin(&'static Command),
    Dynamic(DynamicCommand),
}

impl CommandRef {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Builtin(command) => command.id,
            Self::Dynamic(command) => &command.id,
        }
    }

    /// The built-in command, `None` for one added at run time.
    #[must_use]
    pub fn builtin(&self) -> Option<&'static Command> {
        match self {
            Self::Builtin(command) => Some(command),
            Self::Dynamic(_) => None,
        }
    }

    /// The name of the window action (without `win.`).
    #[must_use]
    pub fn action(&self) -> &'static str {
        match self {
            Self::Builtin(command) => command.action,
            Self::Dynamic(_) => DYNAMIC_ACTION,
        }
    }

    /// String parameter for actions that require one: the id for a command
    /// added at run time.
    #[must_use]
    pub fn target(&self) -> Option<String> {
        match self {
            Self::Builtin(command) => command.target().map(str::to_owned),
            Self::Dynamic(command) => Some(command.id.clone()),
        }
    }

    /// The target as the parameter of the action.
    #[must_use]
    pub fn target_variant(&self) -> Option<glib::Variant> {
        self.target().map(|target| target.to_variant())
    }

    /// `win.<action>`, as menu items and buttons name it.
    #[must_use]
    pub fn action_name(&self) -> String {
        format!("win.{}", self.action())
    }

    #[must_use]
    pub fn icon(&self) -> &str {
        match self {
            Self::Builtin(command) => command.icon,
            Self::Dynamic(command) => &command.icon,
        }
    }

    /// The title: translated for a built-in command, as given otherwise.
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::Builtin(command) => command.title(),
            Self::Dynamic(command) => command.title.clone(),
        }
    }

    #[must_use]
    pub fn short_title(&self) -> String {
        match self {
            Self::Builtin(command) => command.short_title(),
            Self::Dynamic(command) => command.title.clone(),
        }
    }

    #[must_use]
    pub fn category(&self) -> String {
        match self {
            Self::Builtin(command) => command.category(),
            Self::Dynamic(command) => gettext(&command.category),
        }
    }

    #[must_use]
    pub fn is_dynamic(&self) -> bool {
        matches!(self, Self::Dynamic(_))
    }
}

macro_rules! commands {
    ($(($id:literal, $action:literal, $title:expr, $category:expr, $icon:literal, $key:expr)),* $(,)?) => {
        pub const COMMANDS: &[Command] = &[
            $(Command { id: $id, action: $action, title_msgid: $title, category_msgid: $category, icon: $icon, function_key: $key }),*
        ];
    };
}

/// The command of the update check, which exists only where lcmd looks for
/// its own new releases ([`update_check_offered`]).
const UPDATE_CHECK: &str = "help.check-updates";

/// The command that opens the menu of the system, which exists only where
/// there is one ([`system_menu_offered`]).
const SYSTEM_MENU: &str = "panel.system-menu";

thread_local! {
    static OFFER_UPDATE_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static OFFER_SYSTEM_MENU: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether lcmd looks for its new releases: on Windows. Elsewhere packages
/// update it, and nothing of the check is shown or sent.
#[must_use]
pub fn update_check_offered() -> bool {
    cfg!(windows) || OFFER_UPDATE_CHECK.get()
}

/// For the GUI tests of the check, which run on every system: offers it on
/// this thread.
#[doc(hidden)]
pub fn offer_update_check_for_test() {
    OFFER_UPDATE_CHECK.set(true);
}

/// Whether the system has a context menu of its own that lcmd can open: on
/// Windows. Elsewhere there is no command, no entry and no setting for it.
#[must_use]
pub fn system_menu_offered() -> bool {
    cfg!(windows) || OFFER_SYSTEM_MENU.get()
}

/// For the GUI tests of the system's menu, which run on every system: offers it
/// on this thread.
#[doc(hidden)]
pub fn offer_system_menu_for_test() {
    OFFER_SYSTEM_MENU.set(true);
}

fn exists_here(id: &str) -> bool {
    match id {
        UPDATE_CHECK => update_check_offered(),
        SYSTEM_MENU => system_menu_offered(),
        _ => true,
    }
}

/// Shortcut and command categories in display order. Every command's
/// category is one of these; the Shortcuts screen, the keyboard editor and the
/// toolbar editor list commands grouped and ordered by them.
pub const CATEGORIES: &[&str] = &[
    n_!("File operations"),
    n_!("Clipboard"),
    n_!("Open, view and edit"),
    n_!("Archives"),
    n_!("Checksums"),
    n_!("Navigation"),
    n_!("Tabs"),
    n_!("Panels"),
    n_!("Selection"),
    n_!("Search and compare"),
    n_!("Terminal and command line"),
    n_!("Display"),
    n_!("Window layout"),
    n_!("Application"),
];

commands![
    // File operations
    (
        "file.copy",
        "copy",
        n_!("Copy"),
        n_!("File operations"),
        "edit-copy-symbolic",
        Some("F5")
    ),
    (
        "file.copy-options",
        "copy-options",
        n_!("Copy with options"),
        n_!("File operations"),
        "edit-copy-symbolic",
        None
    ),
    (
        "file.copy-here",
        "copy-here",
        n_!("Copy here"),
        n_!("File operations"),
        "edit-copy-symbolic",
        None
    ),
    (
        "file.move",
        "move",
        n_!("Move"),
        n_!("File operations"),
        "go-jump-symbolic",
        Some("F6")
    ),
    (
        "file.move-options",
        "move-options",
        n_!("Move with options"),
        n_!("File operations"),
        "go-jump-symbolic",
        None
    ),
    (
        "file.rename",
        "rename",
        n_!("Rename"),
        n_!("File operations"),
        "document-edit-symbolic",
        Some("F2")
    ),
    (
        "file.multi-rename",
        "multi-rename",
        n_!("Multi-rename"),
        n_!("File operations"),
        "edit-find-replace-symbolic",
        None
    ),
    (
        "file.multi-rename-undo",
        "multi-rename-undo",
        n_!("Undo last multi-rename"),
        n_!("File operations"),
        "edit-undo-symbolic",
        None
    ),
    (
        "file.mkdir",
        "mkdir",
        n_!("New folder"),
        n_!("File operations"),
        "folder-new-symbolic",
        Some("F7")
    ),
    (
        "file.new",
        "new-file",
        n_!("New file…"),
        n_!("File operations"),
        "document-new-symbolic",
        None
    ),
    (
        "file.new-disk-image",
        "new-disk-image",
        n_!("New disk image…"),
        n_!("File operations"),
        "drive-removable-media-symbolic",
        None
    ),
    (
        "file.link",
        "link",
        n_!("Create link…"),
        n_!("File operations"),
        "insert-link-symbolic",
        None
    ),
    (
        "file.delete",
        "delete",
        n_!("Delete"),
        n_!("File operations"),
        "user-trash-symbolic",
        Some("F8")
    ),
    (
        "file.delete-permanent",
        "delete-permanent",
        n_!("Delete permanently"),
        n_!("File operations"),
        "edit-delete-symbolic",
        None
    ),
    (
        "file.restore",
        "restore",
        n_!("Restore"),
        n_!("File operations"),
        "edit-undo-symbolic",
        None
    ),
    (
        "file.empty-trash",
        "empty-trash",
        n_!("Empty trash"),
        n_!("File operations"),
        "edit-clear-all-symbolic",
        None
    ),
    // Clipboard
    (
        "clipboard.copy",
        "clipboard-copy",
        n_!("Copy to clipboard"),
        n_!("Clipboard"),
        "edit-copy-symbolic",
        None
    ),
    (
        "clipboard.cut",
        "clipboard-cut",
        n_!("Cut to clipboard"),
        n_!("Clipboard"),
        "edit-cut-symbolic",
        None
    ),
    (
        "clipboard.paste",
        "clipboard-paste",
        n_!("Paste"),
        n_!("Clipboard"),
        "edit-paste-symbolic",
        None
    ),
    (
        "clipboard.copy-names",
        "copy-names",
        n_!("Copy names"),
        n_!("Clipboard"),
        "edit-copy-symbolic",
        None
    ),
    (
        "clipboard.copy-paths",
        "copy-paths",
        n_!("Copy full paths"),
        n_!("Clipboard"),
        "edit-copy-symbolic",
        None
    ),
    (
        "clipboard.copy-file-list",
        "copy-file-list",
        n_!("Copy file list\u{2026}"),
        n_!("Clipboard"),
        "edit-copy-symbolic",
        None
    ),
    // Open, view and edit
    (
        "nav.open",
        "open",
        n_!("Open"),
        n_!("Open, view and edit"),
        "document-open-symbolic",
        None
    ),
    (
        "file.open-as-document",
        "open-as-document",
        n_!("Open as document"),
        n_!("Open, view and edit"),
        "document-open-symbolic",
        None
    ),
    (
        "file.browse-inside",
        "enter-archive",
        n_!("Browse inside"),
        n_!("Open, view and edit"),
        "folder-open-symbolic",
        None
    ),
    (
        "file.view",
        "view",
        n_!("View"),
        n_!("Open, view and edit"),
        "document-open-symbolic",
        Some("F3")
    ),
    (
        "file.edit",
        "external-editor",
        n_!("Edit"),
        n_!("Open, view and edit"),
        "document-edit-symbolic",
        Some("F4")
    ),
    (
        "file.open-with",
        "open-with-other",
        n_!("Open with other application…"),
        n_!("Open, view and edit"),
        "document-open-symbolic",
        None
    ),
    (
        "file.properties",
        "context-properties",
        n_!("Properties"),
        n_!("Open, view and edit"),
        "document-properties-symbolic",
        None
    ),
    (
        "file.comment",
        "edit-comment",
        n_!("Edit comment…"),
        n_!("Open, view and edit"),
        "chat-message-new-symbolic",
        None
    ),
    (
        "panel.context-menu",
        "context-menu",
        n_!("Show context menu"),
        n_!("Open, view and edit"),
        "view-more-symbolic",
        None
    ),
    (
        "panel.system-menu",
        "system-menu",
        // Translators: the context menu of Windows itself, as Explorer shows it.
        n_!("System menu"),
        n_!("Open, view and edit"),
        "view-more-symbolic",
        None
    ),
    // Archives
    (
        "file.pack",
        "pack",
        n_!("Pack archive"),
        n_!("Archives"),
        "package-x-generic-symbolic",
        None
    ),
    (
        "file.unpack",
        "unpack",
        n_!("Unpack archive"),
        n_!("Archives"),
        "package-x-generic-symbolic",
        None
    ),
    (
        "file.test-archive",
        "test-archive",
        n_!("Test archive"),
        n_!("Archives"),
        "emblem-ok-symbolic",
        None
    ),
    // Splitting and joining files
    (
        "file.split",
        "split",
        n_!("Split file…"),
        n_!("File operations"),
        "edit-cut-symbolic",
        None
    ),
    (
        "file.combine",
        "combine",
        n_!("Combine files…"),
        n_!("File operations"),
        "list-add-symbolic",
        None
    ),
    // Encoding files as text and decoding them
    (
        "file.encode",
        "encode",
        n_!("Encode file…"),
        n_!("File operations"),
        "document-save-symbolic",
        None
    ),
    (
        "file.decode",
        "decode",
        n_!("Decode file…"),
        n_!("File operations"),
        "document-open-symbolic",
        None
    ),
    // Checksums
    (
        "file.checksum-create",
        "checksum-create",
        n_!("Create checksum file…"),
        n_!("Checksums"),
        "document-save-symbolic",
        None
    ),
    (
        "file.checksum-verify",
        "checksum-verify",
        n_!("Verify checksum file…"),
        n_!("Checksums"),
        "emblem-ok-symbolic",
        None
    ),
    // Navigation
    (
        "nav.back",
        "history-back",
        n_!("Back"),
        n_!("Navigation"),
        "go-previous-symbolic",
        None
    ),
    (
        "nav.forward",
        "history-forward",
        n_!("Forward"),
        n_!("Navigation"),
        "go-next-symbolic",
        None
    ),
    (
        "nav.up",
        "parent",
        n_!("Parent folder"),
        n_!("Navigation"),
        "go-up-symbolic",
        None
    ),
    (
        "nav.home",
        "home-directory",
        n_!("Home folder"),
        n_!("Navigation"),
        "go-home-symbolic",
        None
    ),
    (
        "nav.root",
        "root",
        n_!("Root folder"),
        n_!("Navigation"),
        "drive-harddisk-symbolic",
        None
    ),
    (
        "nav.open-as-administrator",
        "open-as-administrator",
        n_!("Open as administrator"),
        n_!("Navigation"),
        "dialog-password-symbolic",
        None
    ),
    (
        "nav.leave-administrator",
        "leave-administrator",
        n_!("Open without administrator rights"),
        n_!("Navigation"),
        "dialog-password-symbolic",
        None
    ),
    (
        "nav.trash",
        "show-trash",
        n_!("Trash"),
        n_!("Navigation"),
        "user-trash-symbolic",
        None
    ),
    (
        "panel.refresh",
        "refresh",
        n_!("Refresh"),
        n_!("Navigation"),
        "view-refresh-symbolic",
        None
    ),
    (
        "nav.edit-path",
        "edit-path",
        n_!("Edit path"),
        n_!("Navigation"),
        "document-edit-symbolic",
        None
    ),
    (
        "network.connect",
        "connect-server",
        n_!("Connect to server…"),
        n_!("Navigation"),
        "network-server-symbolic",
        None
    ),
    (
        "network.locations",
        "network-locations",
        n_!("Manage network locations…"),
        n_!("Navigation"),
        "folder-remote-symbolic",
        None
    ),
    (
        "drive.unmount",
        "unmount-drive",
        n_!("Unmount drive"),
        n_!("Navigation"),
        "drive-removable-media-symbolic",
        None
    ),
    (
        "drive.eject",
        "eject-drive",
        n_!("Eject drive"),
        n_!("Navigation"),
        "media-eject-symbolic",
        None
    ),
    // Tabs
    (
        "panel.new-tab",
        "new-tab",
        n_!("New tab"),
        n_!("Tabs"),
        "tab-new-symbolic",
        None
    ),
    (
        "panel.close-tab",
        "close-tab",
        n_!("Close tab"),
        n_!("Tabs"),
        "window-close-symbolic",
        None
    ),
    (
        "panel.reopen-tab",
        "reopen-tab",
        n_!("Reopen tab"),
        n_!("Tabs"),
        "tab-new-symbolic",
        None
    ),
    (
        "panel.lock-tab",
        "lock-tab",
        n_!("Lock tab"),
        n_!("Tabs"),
        "changes-prevent-symbolic",
        None
    ),
    (
        "panel.lock-tab-roaming",
        "lock-tab-roaming",
        n_!("Lock tab, allow folder changes"),
        n_!("Tabs"),
        "changes-allow-symbolic",
        None
    ),
    (
        "panel.move-tab-new-window",
        "move-tab-new-window",
        n_!("Move tab to new window"),
        n_!("Tabs"),
        "window-new-symbolic",
        None
    ),
    (
        "panel.move-tab-other-window",
        "move-tab-other-window",
        n_!("Move tab to other window"),
        n_!("Tabs"),
        "window-new-symbolic",
        None
    ),
    // Panels
    (
        "panel.swap",
        "swap-panels",
        n_!("Swap panels"),
        n_!("Panels"),
        "object-flip-horizontal-symbolic",
        None
    ),
    (
        "panel.target-source",
        "target-source",
        n_!("Target equals source"),
        n_!("Panels"),
        "go-next-symbolic",
        None
    ),
    (
        "panel.filter",
        "filter",
        n_!("Filter"),
        n_!("Panels"),
        "view-filter-symbolic",
        None
    ),
    (
        "panel.quick-search",
        "search",
        n_!("Quick filter"),
        n_!("Panels"),
        "view-filter-symbolic",
        None
    ),
    (
        "panel.clear-filter",
        "clear-filter",
        n_!("Clear filter"),
        n_!("Panels"),
        "edit-clear-symbolic",
        None
    ),
    (
        "panel.branch-view",
        "branch-view",
        n_!("Branch view"),
        n_!("Panels"),
        "view-list-symbolic",
        None
    ),
    (
        "panel.leave-results",
        "leave-results",
        n_!("Leave results view"),
        n_!("Panels"),
        "go-previous-symbolic",
        None
    ),
    // Selection
    (
        "selection.all",
        "mark-all",
        n_!("Select all"),
        n_!("Selection"),
        "selection-mode-symbolic",
        None
    ),
    (
        "selection.clear",
        "clear-marks",
        n_!("Clear selection"),
        n_!("Selection"),
        "selection-mode-symbolic",
        None
    ),
    (
        "selection.invert",
        "invert-marks",
        n_!("Invert selection"),
        n_!("Selection"),
        "selection-mode-symbolic",
        None
    ),
    (
        "selection.calc-folder-sizes",
        "calc-folder-sizes",
        n_!("Calculate folder sizes"),
        n_!("Selection"),
        "drive-harddisk-symbolic",
        None
    ),
    (
        "selection.mark-mask",
        "mark-mask",
        n_!("Select by mask"),
        n_!("Selection"),
        "selection-mode-symbolic",
        None
    ),
    (
        "selection.unmark-mask",
        "unmark-mask",
        n_!("Unselect by mask"),
        n_!("Selection"),
        "selection-mode-symbolic",
        None
    ),
    (
        "selection.save-file-list",
        "save-file-list",
        n_!("Save file list\u{2026}"),
        n_!("Selection"),
        "document-save-symbolic",
        None
    ),
    (
        "mark.duplicates-but-first",
        "mark-duplicates-but-first",
        n_!("Mark all but the first in each group"),
        n_!("Selection"),
        "selection-mode-symbolic",
        None
    ),
    (
        "mark.duplicates-but-newest",
        "mark-duplicates-but-newest",
        n_!("Mark all but the newest in each group"),
        n_!("Selection"),
        "selection-mode-symbolic",
        None
    ),
    // Search and compare
    (
        "file.search",
        "file-search",
        n_!("Search files"),
        n_!("Search and compare"),
        "system-search-symbolic",
        None
    ),
    (
        "file.find-duplicates",
        "find-duplicates",
        n_!("Find duplicates"),
        n_!("Search and compare"),
        "edit-copy-symbolic",
        None
    ),
    (
        "file.synchronize",
        "synchronize",
        n_!("Synchronize folders"),
        n_!("Search and compare"),
        "folder-sync-symbolic",
        None
    ),
    (
        "file.disk-usage",
        "disk-usage",
        n_!("Disk usage"),
        n_!("Search and compare"),
        "drive-harddisk-symbolic",
        None
    ),
    (
        "file.compare",
        "compare",
        n_!("Compare by content"),
        n_!("Search and compare"),
        "view-dual-symbolic",
        None
    ),
    (
        "panel.compare-dirs",
        "compare-dirs",
        n_!("Compare folders"),
        n_!("Search and compare"),
        "edit-find-replace-symbolic",
        None
    ),
    // Terminal and command line
    (
        "panel.focus-command-line",
        "focus-command-line",
        n_!("Focus command line"),
        n_!("Terminal and command line"),
        "utilities-terminal-symbolic",
        None
    ),
    (
        "panel.insert-name",
        "insert-name",
        n_!("Insert name into command line"),
        n_!("Terminal and command line"),
        "edit-paste-symbolic",
        None
    ),
    (
        "panel.insert-path",
        "insert-path",
        n_!("Insert full path into command line"),
        n_!("Terminal and command line"),
        "edit-paste-symbolic",
        None
    ),
    (
        "show.command-line",
        "show-command-line",
        n_!("Command line"),
        n_!("Terminal and command line"),
        "utilities-terminal-symbolic",
        None
    ),
    (
        "panel.toggle-terminal",
        "toggle-terminal",
        n_!("Terminal"),
        n_!("Terminal and command line"),
        "utilities-terminal-symbolic",
        None
    ),
    (
        "panel.toggle-shell",
        "toggle-shell",
        n_!("Shell (full size)"),
        n_!("Terminal and command line"),
        "utilities-terminal-symbolic",
        None
    ),
    // Display
    (
        "panel.view-brief",
        "brief",
        n_!("Brief view"),
        n_!("Display"),
        "view-list-symbolic",
        None
    ),
    (
        "panel.view-full",
        "full",
        n_!("Full view"),
        n_!("Display"),
        "view-list-symbolic",
        None
    ),
    (
        "panel.view-thumbnails",
        "thumbnails",
        n_!("Thumbnails"),
        n_!("Display"),
        "view-grid-symbolic",
        None
    ),
    (
        "panel.view-miller",
        "miller",
        n_!("Miller columns"),
        n_!("Display"),
        "view-dual-symbolic",
        None
    ),
    (
        "panel.view-custom",
        "custom",
        n_!("Custom view"),
        n_!("Display"),
        "view-list-symbolic",
        None
    ),
    (
        "panel.thumbnails-larger",
        "thumbnails-larger",
        n_!("Larger thumbnails"),
        n_!("Display"),
        "zoom-in-symbolic",
        None
    ),
    (
        "panel.thumbnails-smaller",
        "thumbnails-smaller",
        n_!("Smaller thumbnails"),
        n_!("Display"),
        "zoom-out-symbolic",
        None
    ),
    (
        "panel.thumbnails-reset",
        "thumbnails-reset",
        n_!("Default thumbnail size"),
        n_!("Display"),
        "zoom-fit-best-symbolic",
        None
    ),
    (
        "panel.quick-view",
        "quick-view",
        n_!("Quick view"),
        n_!("Display"),
        "document-preview-symbolic",
        None
    ),
    (
        "panel.sort-name",
        "sort-name",
        n_!("Sort by name"),
        n_!("Display"),
        "view-sort-ascending-symbolic",
        None
    ),
    (
        "panel.sort-ext",
        "sort-ext",
        n_!("Sort by extension"),
        n_!("Display"),
        "view-sort-ascending-symbolic",
        None
    ),
    (
        "panel.sort-size",
        "sort-size",
        n_!("Sort by size"),
        n_!("Display"),
        "view-sort-ascending-symbolic",
        None
    ),
    (
        "panel.sort-date",
        "sort-date",
        n_!("Sort by date"),
        n_!("Display"),
        "view-sort-ascending-symbolic",
        None
    ),
    (
        "panel.toggle-hidden",
        "hidden",
        n_!("Hidden files"),
        n_!("Display"),
        "view-reveal-symbolic",
        None
    ),
    // Window layout
    (
        "show.toolbar",
        "show-toolbar",
        n_!("Toolbar"),
        n_!("Window layout"),
        "open-menu-symbolic",
        None
    ),
    (
        "show.button-bar",
        "show-button-bar",
        n_!("Function-key bar"),
        n_!("Window layout"),
        "open-menu-symbolic",
        None
    ),
    (
        "show.status-bars",
        "show-status-bars",
        n_!("Status bars"),
        n_!("Window layout"),
        "open-menu-symbolic",
        None
    ),
    (
        "show.tab-bars",
        "show-tab-bars",
        n_!("Tab bars"),
        n_!("Window layout"),
        "open-menu-symbolic",
        None
    ),
    (
        "show.only-left",
        "show-only-left",
        n_!("Show only left"),
        n_!("Window layout"),
        "view-list-symbolic",
        None
    ),
    (
        "show.only-right",
        "show-only-right",
        n_!("Show only right"),
        n_!("Window layout"),
        "view-list-symbolic",
        None
    ),
    (
        "show.layout-auto",
        "layout-orientation",
        n_!("Automatic layout"),
        n_!("Window layout"),
        "view-list-symbolic",
        None
    ),
    (
        "show.layout-horizontal",
        "layout-orientation",
        n_!("Horizontal layout"),
        n_!("Window layout"),
        "view-list-symbolic",
        None
    ),
    (
        "show.layout-vertical",
        "layout-orientation",
        n_!("Vertical layout"),
        n_!("Window layout"),
        "view-list-symbolic",
        None
    ),
    // Application
    (
        "show.main-menu",
        "main-menu",
        n_!("Menu"),
        n_!("Application"),
        "open-menu-symbolic",
        Some("F9")
    ),
    (
        "app.command-palette",
        "command-palette",
        n_!("Command palette"),
        n_!("Application"),
        "system-search-symbolic",
        None
    ),
    (
        "app.show-jobs",
        "show-jobs",
        n_!("Show background jobs"),
        n_!("Application"),
        "view-list-symbolic",
        None
    ),
    (
        "app.show-problems",
        "show-problems",
        n_!("Show last problems"),
        n_!("Application"),
        "dialog-warning-symbolic",
        None
    ),
    (
        "app.new-window",
        "new-window",
        n_!("New window"),
        n_!("Application"),
        "window-new-symbolic",
        None
    ),
    (
        "help.contents",
        "help",
        n_!("Help (opens in browser)"),
        n_!("Application"),
        "help-contents-symbolic",
        Some("F1")
    ),
    (
        "help.shortcuts",
        "shortcuts",
        n_!("Keyboard shortcuts"),
        n_!("Application"),
        "preferences-desktop-keyboard-shortcuts-symbolic",
        None
    ),
    (
        "help.tour",
        "tour",
        n_!("Quick tour"),
        n_!("Application"),
        "help-contents-symbolic",
        None
    ),
    (
        "help.preferences",
        "preferences",
        n_!("Preferences"),
        n_!("Application"),
        "preferences-system-symbolic",
        None
    ),
    (
        "app.add-skin",
        "add-skin",
        n_!("Add skin…"),
        n_!("Application"),
        "list-add-symbolic",
        None
    ),
    (
        "app.remove-skin",
        "remove-skin",
        n_!("Remove skin…"),
        n_!("Application"),
        "list-remove-symbolic",
        None
    ),
    (
        "help.diagnostics-folder",
        "open-diagnostics-folder",
        n_!("Open log folder"),
        n_!("Application"),
        "folder-symbolic",
        None
    ),
    (
        "help.check-updates",
        "check-updates",
        n_!("Check for updates…"),
        n_!("Application"),
        "folder-download-symbolic",
        None
    ),
    (
        "help.donate-github",
        "donate-github",
        n_!("Donate with GitHub Sponsors"),
        n_!("Application"),
        "insert-link-symbolic",
        None
    ),
    (
        "help.donate-ko-fi",
        "donate-ko-fi",
        n_!("Donate with Ko-fi"),
        n_!("Application"),
        "insert-link-symbolic",
        None
    ),
    (
        "help.about",
        "about",
        n_!("About lcmd"),
        n_!("Application"),
        "help-about-symbolic",
        None
    ),
    (
        "app.quit",
        "quit",
        n_!("Quit lcmd"),
        n_!("Application"),
        "application-exit-symbolic",
        None
    ),
    // Undo
    (
        "edit.undo",
        "undo",
        n_!("Undo"),
        n_!("File operations"),
        "edit-undo-symbolic",
        None
    ),
    // Encrypted archives: forget the passwords kept in memory.
    (
        "archive.forget-passwords",
        "forget-archive-passwords",
        n_!("Forget archive passwords"),
        n_!("Archives"),
        "dialog-password-symbolic",
        None
    ),
];

fn always_enabled(_: &AppState) -> bool {
    true
}

/// Commands that have a shortcut but no menu, toolbar or button-bar surface.
const SHORTCUT_ONLY: &[(&str, &str, &str, &str)] = &[
    (
        "nav.places-left",
        n_!("Left places"),
        n_!("Navigation"),
        "<Alt>F1",
    ),
    (
        "nav.places-right",
        n_!("Right places"),
        n_!("Navigation"),
        "<Alt>F2",
    ),
    (
        "nav.places-active",
        n_!("Places in active panel"),
        n_!("Navigation"),
        "<Control>d",
    ),
    // No key of its own: Escape cancels while a panel reads, and keeps its
    // other meanings otherwise (see the panel's key routing).
    (
        "nav.cancel-loading",
        n_!("Cancel loading"),
        n_!("Navigation"),
        "",
    ),
    (
        "nav.bookmark-add",
        n_!("Add bookmark"),
        n_!("Navigation"),
        "<Control><Shift>d",
    ),
    // The viewer's own keys: they act in the F3 viewer and in the Quick View
    // while it has the focus (not in the panel, where letters start a quick
    // search), so they have no window action, menu or toolbar entry here.
    (
        "viewer.next-file",
        n_!("Next file in viewer"),
        n_!("Open, view and edit"),
        "n",
    ),
    (
        "viewer.previous-file",
        n_!("Previous file in viewer"),
        n_!("Open, view and edit"),
        "p",
    ),
    // Switches the viewer between the formatted view (re-indented JSON,
    // JSONC and XML) and the text; the same place and the same rules as above.
    (
        "viewer.toggle-formatted",
        n_!("Toggle formatted view in viewer"),
        n_!("Open, view and edit"),
        "5",
    ),
    // Full screen for an image: the same place and the same rules as above.
    (
        "viewer.full-screen",
        n_!("Full screen in viewer"),
        n_!("Open, view and edit"),
        "F11",
    ),
    // The search window's own keys: they act in the Alt+F7 search while it is
    // open, so they have no window action, menu or toolbar entry here.
    (
        "search.focus-name",
        n_!("Go to the file name in search"),
        n_!("Search and compare"),
        "<Alt>n",
    ),
    (
        "search.focus-text",
        n_!("Go to the text in search"),
        n_!("Search and compare"),
        "<Alt>t",
    ),
    (
        "search.focus-folder",
        n_!("Go to the folder in search"),
        n_!("Search and compare"),
        "<Alt>d",
    ),
    (
        "search.filters",
        n_!("Show the search filters"),
        n_!("Search and compare"),
        "<Alt>f",
    ),
    (
        "search.filter-results",
        n_!("Filter the search results"),
        n_!("Search and compare"),
        "<Alt>r",
    ),
    // The keys of the Synchronize window: they act there while it is open.
    (
        "sync.run-compare",
        n_!("Compare the folders in Synchronize"),
        n_!("Search and compare"),
        "<Alt>c",
    ),
    (
        "sync.synchronize",
        n_!("Run the synchronization in Synchronize"),
        n_!("Search and compare"),
        "<Alt>y",
    ),
    (
        "sync.swap",
        n_!("Swap the folders in Synchronize"),
        n_!("Search and compare"),
        "<Control>u",
    ),
    (
        "sync.focus-left",
        n_!("Go to the left folder in Synchronize"),
        n_!("Search and compare"),
        "<Alt>l",
    ),
    (
        "sync.focus-right",
        n_!("Go to the right folder in Synchronize"),
        n_!("Search and compare"),
        "<Alt>r",
    ),
    (
        "sync.options",
        n_!("Show the synchronize options"),
        n_!("Search and compare"),
        "<Alt>o",
    ),
    (
        "sync.show-filter",
        n_!("Choose which results Synchronize shows"),
        n_!("Search and compare"),
        "<Alt>s",
    ),
    (
        "sync.filter-results",
        n_!("Filter the synchronize results by name"),
        n_!("Search and compare"),
        "<Alt>f",
    ),
    (
        "sync.cycle-action",
        n_!("Change the planned action in Synchronize"),
        n_!("Search and compare"),
        "<Control>t",
    ),
    (
        "sync.copy-right",
        n_!("Plan copying to the right in Synchronize"),
        n_!("Search and compare"),
        "<Control>Right",
    ),
    (
        "sync.copy-left",
        n_!("Plan copying to the left in Synchronize"),
        n_!("Search and compare"),
        "<Control>Left",
    ),
    (
        "sync.delete-left",
        n_!("Plan deleting on the left in Synchronize"),
        n_!("Search and compare"),
        "<Alt>Left",
    ),
    (
        "sync.delete-right",
        n_!("Plan deleting on the right in Synchronize"),
        n_!("Search and compare"),
        "<Alt>Right",
    ),
    (
        "sync.skip",
        n_!("Skip the selected rows in Synchronize"),
        n_!("Search and compare"),
        "<Control>0",
    ),
    (
        "sync.default-action",
        n_!("Restore the default action in Synchronize"),
        n_!("Search and compare"),
        "<Control>d",
    ),
    (
        "sync.select-all",
        n_!("Select all synchronize results"),
        n_!("Search and compare"),
        "<Control>a",
    ),
    (
        "sync.select-none",
        n_!("Unselect all synchronize results"),
        n_!("Search and compare"),
        "<Control><Shift>a",
    ),
    (
        "sync.invert",
        n_!("Invert the selection of synchronize results"),
        n_!("Search and compare"),
        "<Control>i",
    ),
    (
        "sync.copy-path",
        n_!("Copy the paths of synchronize results"),
        n_!("Search and compare"),
        "<Control><Shift>c",
    ),
    // The keys of Multi-rename: they act there while it is open.
    (
        "rename.run",
        n_!("Rename in Multi-rename"),
        n_!("File operations"),
        "<Control>Return",
    ),
    (
        "rename.focus-name",
        n_!("Go to the name mask in Multi-rename"),
        n_!("File operations"),
        "<Alt>n",
    ),
    (
        "rename.focus-extension",
        n_!("Go to the extension mask in Multi-rename"),
        n_!("File operations"),
        "<Alt>x",
    ),
    (
        "rename.focus-search",
        n_!("Go to the search field in Multi-rename"),
        n_!("File operations"),
        "<Alt>s",
    ),
    (
        "rename.focus-replace",
        n_!("Go to the replace field in Multi-rename"),
        n_!("File operations"),
        "<Alt>w",
    ),
    (
        "rename.focus-list",
        n_!("Go to the items in Multi-rename"),
        n_!("File operations"),
        "<Alt>i",
    ),
    (
        "rename.presets",
        n_!("Show the Multi-rename presets"),
        n_!("File operations"),
        "<Alt>p",
    ),
    (
        "rename.counter",
        n_!("Show the Multi-rename counter"),
        n_!("File operations"),
        "<Alt>u",
    ),
    (
        "rename.options",
        n_!("Show the Multi-rename options"),
        n_!("File operations"),
        "<Alt>o",
    ),
    (
        "rename.filter",
        n_!("Choose which items Multi-rename lists"),
        n_!("File operations"),
        "<Alt>f",
    ),
    (
        "rename.script-page",
        n_!("Switch between steps and script in Multi-rename"),
        n_!("File operations"),
        "<Alt>c",
    ),
    (
        "rename.add-step",
        n_!("Add a Multi-rename step"),
        n_!("File operations"),
        "<Alt>a",
    ),
    (
        "rename.duplicate-step",
        n_!("Duplicate the Multi-rename step"),
        n_!("File operations"),
        "<Alt>d",
    ),
    (
        "rename.remove-step",
        n_!("Remove the Multi-rename step"),
        n_!("File operations"),
        "<Alt>Delete",
    ),
    (
        "rename.step-up",
        n_!("Move the Multi-rename step up"),
        n_!("File operations"),
        "<Alt><Shift>Up",
    ),
    (
        "rename.step-down",
        n_!("Move the Multi-rename step down"),
        n_!("File operations"),
        "<Alt><Shift>Down",
    ),
    (
        "rename.next-step",
        n_!("Go to the next Multi-rename step"),
        n_!("File operations"),
        "<Control>Page_Down",
    ),
    (
        "rename.previous-step",
        n_!("Go to the previous Multi-rename step"),
        n_!("File operations"),
        "<Control>Page_Up",
    ),
    (
        "rename.item-up",
        n_!("Move the item up in Multi-rename"),
        n_!("File operations"),
        "<Alt>Up",
    ),
    (
        "rename.item-down",
        n_!("Move the item down in Multi-rename"),
        n_!("File operations"),
        "<Alt>Down",
    ),
    (
        "rename.undo-batch",
        n_!("Undo the rename in Multi-rename"),
        n_!("File operations"),
        "<Alt>z",
    ),
    (
        "rename.results",
        n_!("Show what Multi-rename renamed"),
        n_!("File operations"),
        "<Alt>r",
    ),
    // Former "Single panel" menu command, kept so rebound shortcuts still
    // work: shows only the active panel, or returns to both panels.
    (
        "show.single-panel",
        n_!("Show only active panel"),
        n_!("Window layout"),
        "",
    ),
];

/// Registry of implemented commands exposed by these surfaces: the built-in
/// ones and those added at run time ([`crate::dynamic_commands`]).
///
/// Commands are registered grouped by [`CATEGORIES`], in the catalog order
/// within each category, so iteration yields that logical order.
/// Enabled state of actual widgets is controlled by their window actions.
///
/// # Panics
/// Panics if the static command catalog contains duplicate IDs.
#[must_use]
pub fn registry() -> CommandRegistry {
    let mut registry = CommandRegistry::default();
    let dynamic = crate::dynamic_commands::all();
    for category in CATEGORIES {
        for command in COMMANDS
            .iter()
            .filter(|command| command.category_msgid == *category && exists_here(command.id))
        {
            registry
                .register(CommandSpec::new(
                    command.id,
                    command.title(),
                    gettext(category),
                    default_accels(command),
                    always_enabled,
                ))
                .expect("command IDs must be unique");
        }
        for (id, title, _, accelerator) in SHORTCUT_ONLY
            .iter()
            .filter(|(_, _, extra_category, _)| extra_category == category)
        {
            registry
                .register(CommandSpec::new(
                    *id,
                    gettext(title),
                    gettext(category),
                    shortcut_only_accels(id, accelerator),
                    always_enabled,
                ))
                .expect("command IDs must be unique");
        }
        for command in &dynamic {
            if command.category == *category {
                register_dynamic(&mut registry, command);
            }
        }
    }
    // Categories of their own (the default "User commands" among them) come
    // after the built-in ones, in the order of first use, each in one piece.
    let mut own: Vec<&str> = Vec::new();
    for command in &dynamic {
        if !CATEGORIES.contains(&command.category.as_str())
            && !own.contains(&command.category.as_str())
        {
            own.push(&command.category);
        }
    }
    for category in own {
        for command in dynamic
            .iter()
            .filter(|command| command.category == category)
        {
            register_dynamic(&mut registry, command);
        }
    }
    registry
}

fn register_dynamic(registry: &mut CommandRegistry, command: &DynamicCommand) {
    // A run-time id cannot repeat a built-in one (the prefixes differ; a test
    // checks the catalog), so a refused entry is only logged.
    if registry
        .register(CommandSpec::new(
            command.id.clone(),
            command.title.clone(),
            gettext(&command.category),
            command.default_accel.iter().cloned().collect(),
            always_enabled,
        ))
        .is_err()
    {
        eprintln!("Duplicate command id ignored: {}", command.id);
    }
}

/// Effective bindings of every registered command: the user's configured
/// accelerators where set (an empty list disables a command's shortcut),
/// otherwise the registry defaults. Commands without any binding are omitted.
#[must_use]
pub fn effective_accels(
    configured: &std::collections::BTreeMap<String, Vec<String>>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    registry()
        .iter()
        .filter_map(|command| {
            let accelerators = bindings_of(&command.id, &command.default_accels, configured);
            (!accelerators.is_empty()).then(|| (command.id.clone(), accelerators))
        })
        .collect()
}

/// Default keys that came after users could have given them to another
/// command: they step back then, so the users' own shortcuts win.
const YIELDING_DEFAULTS: &[(&str, &str)] = &[
    ("help.preferences", "<Control>comma"),
    ("file.pack", "<Alt><Shift>F5"),
];

/// The bindings of the command `id` with the registry `defaults`: the user's
/// configured ones, else the defaults, without a key of [`YIELDING_DEFAULTS`]
/// that the user's keymap or a command of their own already uses.
#[must_use]
pub fn bindings_of(
    id: &str,
    defaults: &[String],
    configured: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    if let Some(accelerators) = configured.get(id) {
        return accelerators.clone();
    }
    if !YIELDING_DEFAULTS.iter().any(|(known, _)| *known == id) {
        return defaults.to_vec();
    }
    let parse = |key: &str| lcmd_core::Accelerator::parse(key).ok();
    let scope = shortcut_scope(id);
    let taken: Vec<_> = configured
        .iter()
        .filter(|(other, _)| shortcut_scope(other) == scope)
        .flat_map(|(_, keys)| keys.iter().filter_map(|key| parse(key)))
        .chain(
            crate::dynamic_commands::all()
                .iter()
                .filter(|command| !configured.contains_key(&command.id))
                .filter_map(|command| command.default_accel.as_deref().and_then(parse)),
        )
        .collect();
    defaults
        .iter()
        .filter(|key| {
            !YIELDING_DEFAULTS.contains(&(id, key.as_str()))
                || parse(key).is_none_or(|key| !taken.contains(&key))
        })
        .cloned()
        .collect()
}

/// The group of commands within which a shortcut has one meaning. A tool
/// whose keys act only while it is open, when no panel command does, has its
/// own group (`sync.*`, the Synchronize window; `rename.*`, Multi-rename) and
/// may use keys of the panels; everything else shares the unnamed one.
#[must_use]
pub fn shortcut_scope(id: &str) -> &'static str {
    if id.starts_with("sync.") {
        "sync"
    } else if id.starts_with("rename.") {
        "rename"
    } else {
        ""
    }
}

/// The bindings of one shortcut-only command (such as `viewer.next-file`):
/// the user's configured ones, else its defaults. Cheaper than
/// [`effective_accels`], which builds the whole registry (for use on key
/// presses).
#[must_use]
pub fn shortcut_only_bindings(
    id: &str,
    configured: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    if let Some(accelerators) = configured.get(id) {
        return accelerators.clone();
    }
    SHORTCUT_ONLY
        .iter()
        .find(|(known, ..)| *known == id)
        .map(|(id, _, _, accelerator)| shortcut_only_accels(id, accelerator))
        .unwrap_or_default()
}

/// The primary (first) binding of a command, as shown in menus.
#[must_use]
pub fn primary_accel(
    command_id: &str,
    effective: &std::collections::BTreeMap<String, Vec<String>>,
) -> Option<String> {
    effective
        .get(command_id)
        .and_then(|accelerators| accelerators.first())
        .cloned()
}

/// Number of function-key slots (F1 to F10) on the button bar.
pub const FUNCTION_KEY_SLOTS: usize = 10;

/// The F-key number (1 to 10) of a plain, unmodified accelerator.
fn plain_function_key(accelerator: &str) -> Option<usize> {
    let number = accelerator.trim().strip_prefix(['F', 'f'])?;
    if number.starts_with('0') || number.starts_with('+') {
        return None;
    }
    number
        .parse::<usize>()
        .ok()
        .filter(|number| (1..=FUNCTION_KEY_SLOTS).contains(number))
}

/// The command shown in each function-key slot F1 to F10 (index 0 is F1): the
/// first command in registry order that has that plain F-key among its
/// effective bindings. Slots without a command are `None`.
#[must_use]
pub fn function_key_slots(
    configured: &std::collections::BTreeMap<String, Vec<String>>,
) -> [Option<CommandRef>; FUNCTION_KEY_SLOTS] {
    let effective = effective_accels(configured);
    let mut slots: [Option<CommandRef>; FUNCTION_KEY_SLOTS] = std::array::from_fn(|_| None);
    for spec in registry().iter() {
        let Some(command) = lookup(&spec.id) else {
            continue;
        };
        for number in effective
            .get(&spec.id)
            .into_iter()
            .flatten()
            .filter_map(|accelerator| plain_function_key(accelerator))
        {
            slots[number - 1].get_or_insert_with(|| command.clone());
        }
    }
    slots
}

/// Rebuild the function-key bar from the effective keymap: one button per
/// occupied F1 to F10 slot, labelled with the key and the command's short
/// title; empty slots are omitted. Call again when bindings change.
pub fn update_button_bar(
    bar: &adw::WrapBox,
    configured: &std::collections::BTreeMap<String, Vec<String>>,
) {
    while let Some(child) = bar.first_child() {
        bar.remove(&child);
    }
    for (index, command) in function_key_slots(configured).into_iter().enumerate() {
        if let Some(command) = command {
            bar.append(&function_key_button(index + 1, &command));
        }
    }
}

fn function_key_button(number: usize, command: &CommandRef) -> gtk::Button {
    // Translators: a function-key button: the key name (F5) and the short command name.
    let button = gtk::Button::with_label(
        &gettext("F{number} {name}").fill(&[("number", &number), ("name", &command.short_title())]),
    );
    button.set_action_name(Some(&command.action_name()));
    button.set_action_target_value(command.target_variant().as_ref());
    button.set_tooltip_text(Some(&command.title()));
    button.update_property(&[gtk::accessible::Property::Label(&command.title())]);
    button.add_css_class("flat");
    button
}

/// Display the primary binding of each menu item's command as the item's
/// `accel` attribute, recursively through sections and submenus.
///
/// The attribute is display-only: activation stays with the window's own
/// shortcut controller, so no `GtkApplication` accelerators are registered
/// and keys are never handled twice or taken from the terminal or text
/// fields. Items of the side-specific Left/Right menus are skipped because
/// their commands' shortcuts act on the active panel, not on that side.
/// Calling it again replaces (or removes) previously shown accelerators.
pub fn apply_menu_accels(
    model: &gio::MenuModel,
    configured: &std::collections::BTreeMap<String, Vec<String>>,
) {
    let effective = effective_accels(configured);
    apply_accels_to(model, &effective);
}

fn apply_accels_to(
    model: &gio::MenuModel,
    effective: &std::collections::BTreeMap<String, Vec<String>>,
) {
    for index in 0..model.n_items() {
        if model
            .item_attribute_value(index, "panel-side", None)
            .is_none()
        {
            for link in ["submenu", "section"] {
                if let Some(child) = model.item_link(index, link) {
                    apply_accels_to(&child, effective);
                }
            }
        }
        let Some(action) = model
            .item_attribute_value(index, "action", None)
            .and_then(|action| action.str().map(str::to_owned))
        else {
            continue;
        };
        let target = model
            .item_attribute_value(index, "target", None)
            .and_then(|target| target.str().map(str::to_owned));
        let accel = action
            .strip_prefix("win.")
            .and_then(|action| {
                if action == DYNAMIC_ACTION {
                    return target
                        .clone()
                        .filter(|id| crate::dynamic_commands::contains(id));
                }
                COMMANDS
                    .iter()
                    .find(|command| {
                        command.action == action && command.target() == target.as_deref()
                    })
                    .map(|command| command.id.to_owned())
            })
            .and_then(|id| primary_accel(&id, effective))
            .and_then(|accel| {
                // Normalize to GTK syntax; skip anything GTK cannot display.
                gtk::accelerator_parse(&accel)
                    .map(|(key, modifiers)| gtk::accelerator_name(key, modifiers).to_string())
            });
        let current = model
            .item_attribute_value(index, "accel", None)
            .and_then(|accel| accel.str().map(str::to_owned));
        if current == accel {
            continue;
        }
        let Some(menu) = model.downcast_ref::<gio::Menu>() else {
            continue;
        };
        let item = gio::MenuItem::from_model(menu, index);
        item.set_attribute_value("accel", accel.as_ref().map(ToVariant::to_variant).as_ref());
        menu.remove(index);
        menu.insert_item(index, &item);
    }
}

/// Default bindings of a shortcut-only command: its table key plus the
/// alternative from [`EXTRA_DEFAULTS`].
fn shortcut_only_accels(id: &str, accelerator: &str) -> Vec<String> {
    let mut accels = Vec::new();
    if !accelerator.is_empty() {
        accels.push(accelerator.to_owned());
    }
    accels.extend(extra_defaults(id).iter().map(|key| (*key).to_owned()));
    accels
}

/// Second default accelerators for commands whose primary default is grabbed
/// by common desktops before the application sees it. The primary keys stay
/// (they are the classic file-manager keys, and work where nothing grabs
/// them); these alternatives are free in lcmd and, by default, on GNOME and
/// KDE Plasma 6 (their Ctrl+Shift+F-key and Ctrl+bracket keys are unused):
/// - Alt+F1 / Alt+F2: application menu / run dialog (GNOME, KDE);
/// - Alt+F7: move window (GNOME); Alt+F9: minimize window (GNOME);
/// - Alt+F5: restore window size (GNOME grabs it, checked in a VM; KDE does
///   not).
///
/// Pack's is Alt+Shift+F5: Ctrl+Shift+F5 belongs to "Create link…", and
/// neither GNOME, KDE Plasma nor Windows binds Alt+Shift+F5 by default.
const EXTRA_DEFAULTS: &[(&str, &str)] = &[
    // The keypad keys of the file lists, in the Synchronize window too.
    ("sync.select-all", "KP_Add"),
    ("sync.select-none", "KP_Subtract"),
    ("sync.invert", "KP_Multiply"),
    ("rename.run", "<Control>KP_Enter"),
    ("nav.places-left", "<Control>bracketleft"),
    ("nav.places-right", "<Control>bracketright"),
    ("file.search", "<Control><Shift>f"),
    ("file.pack", "<Alt><Shift>F5"),
    ("file.unpack", "<Control><Shift>F9"),
    ("file.rename", "<Shift>F6"),
    ("viewer.next-file", "<Alt>Page_Down"),
    ("viewer.previous-file", "<Alt>Page_Up"),
];

fn extra_defaults(id: &str) -> Vec<&'static str> {
    EXTRA_DEFAULTS
        .iter()
        .filter(|(extra_id, _)| *extra_id == id)
        .map(|(_, key)| *key)
        .collect()
}

fn default_accels(command: &Command) -> Vec<String> {
    let defaults: &[&str] = match command.id {
        "show.main-menu" => &["F9"],
        "help.shortcuts" => &["<Control>question"],
        "app.command-palette" => &["<Control><Shift>p"],
        "app.show-jobs" => &["<Control><Shift>j"],
        "app.new-window" => &["<Control>n"],
        "app.quit" => &["<Control><Shift>q"],
        "help.preferences" => &["<Control>comma"],
        "nav.open" => &["Return"],
        "file.search" => &["<Alt>F7"],
        "file.open-with" => &["<Shift>F3"],
        "file.open-as-document" => &["<Shift>Return"],
        "file.browse-inside" => &["<Control>Page_Down"],
        "file.disk-usage" => &["<Alt><Shift>F7"],
        "panel.compare-dirs" => &["<Shift>F2"],
        "panel.branch-view" => &["<Ctrl>b"],
        "panel.leave-results" => &["Escape"],
        "panel.view-thumbnails" => &["<Control><Shift>F2"],
        "panel.view-miller" => &["<Control><Shift>F3"],
        "panel.thumbnails-larger" => &["<Control>plus", "<Control>equal", "<Control>KP_Add"],
        "panel.thumbnails-smaller" => &["<Control>minus", "<Control>KP_Subtract"],
        "panel.thumbnails-reset" => &["<Control>slash", "<Control>KP_Divide"],
        "file.synchronize" => &["<Control><Shift>y"],
        "panel.quick-view" => &["<Ctrl>q"],
        "panel.toggle-terminal" => &["<Control>grave"],
        "panel.toggle-shell" => &["<Control>o"],
        "panel.focus-command-line" => &["<Control>e"],
        "panel.insert-name" => &["<Control>Return"],
        "panel.insert-path" => &["<Control><Shift>Return"],
        "file.multi-rename" => &["<Control>m"],
        "file.delete-permanent" => &["<Shift>Delete"],
        "file.properties" => &["<Alt>Return"],
        "file.comment" => &["<Alt>z"],
        "panel.context-menu" => &["Menu", "<Shift>F10"],
        "clipboard.copy" => &["<Control>c"],
        "clipboard.cut" => &["<Control>x"],
        "clipboard.paste" => &["<Control>v"],
        "selection.all" => &["<Control>a"],
        "selection.clear" => &["<Control><Shift>a"],
        "selection.calc-folder-sizes" => &["<Alt><Shift>Return"],
        "selection.mark-mask" => &["KP_Add"],
        "selection.unmark-mask" => &["KP_Subtract"],
        "selection.invert" => &["KP_Multiply"],
        "nav.back" => &["<Alt>Left"],
        "nav.forward" => &["<Alt>Right"],
        "nav.up" => &["BackSpace"],
        "nav.home" => &["<Shift>grave"],
        "nav.root" => &["<Control>backslash"],
        "nav.edit-path" => &["<Control>l"],
        "panel.refresh" => &["<Control>r"],
        "panel.new-tab" => &["<Control>t"],
        "panel.close-tab" => &["<Control>w"],
        "panel.reopen-tab" => &["<Control><Shift>t"],
        "panel.lock-tab" => &["<Control><Shift>l"],
        "panel.lock-tab-roaming" => &["<Alt><Shift>l"],
        "panel.move-tab-new-window" => &["<Control><Shift>n"],
        "panel.move-tab-other-window" => &["<Alt><Shift>n"],
        "panel.swap" => &["<Control>u"],
        "panel.target-source" => &["<Control><Shift>u"],
        "panel.quick-search" => &["<Control>s"],
        "panel.filter" => &["<Control>f"],
        "panel.toggle-hidden" => &["<Control>h"],
        "panel.view-brief" => &["<Control>F1"],
        "panel.view-full" => &["<Control>F2"],
        "panel.view-custom" => &["<Control><Shift>F1"],
        "panel.sort-name" => &["<Control>F3"],
        "panel.sort-ext" => &["<Control>F4"],
        "panel.sort-size" => &["<Control>F5"],
        "panel.sort-date" => &["<Control>F6"],
        "show.only-left" => &["<Alt><Shift>F1"],
        "show.only-right" => &["<Alt><Shift>F2"],
        "file.new" => &["<Shift>F4"],
        "file.copy-here" => &["<Shift>F5"],
        "file.link" => &["<Control><Shift>F5"],
        "clipboard.copy-paths" => &["<Control><Shift>c"],
        "clipboard.copy-names" => &["<Control><Alt>c"],
        "file.pack" => &["<Alt>F5"],
        "file.unpack" => &["<Alt>F9"],
        "file.test-archive" => &["<Alt><Shift>F9"],
        "edit.undo" => &["<Control>z"],
        _ => &[],
    };
    let mut accels: Vec<String> = if defaults.is_empty() {
        command
            .function_key
            .into_iter()
            .map(str::to_owned)
            .collect()
    } else {
        defaults
            .iter()
            .map(|accelerator| (*accelerator).to_owned())
            .collect()
    };
    accels.extend(
        extra_defaults(command.id)
            .iter()
            .map(|key| (*key).to_owned()),
    );
    accels
}

/// Resolve canonical command IDs and the short names used by older configs.
#[must_use]
pub fn resolve(id: &str) -> Option<&'static Command> {
    let canonical = match id {
        "back" => "nav.back",
        "forward" => "nav.forward",
        "up" => "nav.up",
        "home" => "nav.home",
        "refresh" => "panel.refresh",
        "new-tab" => "panel.new-tab",
        // "Rename inline" was merged into "Rename".
        "file.rename-inline" | "rename-inline" => "file.rename",
        _ => id,
    };
    COMMANDS.iter().find(|command| command.id == canonical)
}

/// Like [`resolve`], but also finds the commands added at run time
/// ([`crate::dynamic_commands`]).
#[must_use]
pub fn lookup(id: &str) -> Option<CommandRef> {
    resolve(id)
        .map(CommandRef::Builtin)
        .or_else(|| crate::dynamic_commands::get(id).map(CommandRef::Dynamic))
}

/// The English title (the message to translate) of any registered command,
/// including the shortcut-only ones.
#[must_use]
pub fn english_title(id: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .find(|command| command.id == id)
        .map(|command| command.title_msgid)
        .or_else(|| {
            SHORTCUT_ONLY
                .iter()
                .find(|(known, ..)| *known == id)
                .map(|(_, title, ..)| *title)
        })
}

/// Widgets are unparented; callers place them in the appropriate slots.
pub struct CommandSurfaces {
    pub menu_model: gio::MenuModel,
    pub toolbar: gtk::Box,
    /// Wraps onto a second line in a narrow window, so that no key is cut off.
    pub button_bar: adw::WrapBox,
}

impl CommandSurfaces {
    /// Create an unparented header menu button backed by the same menu model.
    #[must_use]
    pub fn header_menu_button(&self) -> gtk::MenuButton {
        let button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Main menu")
            .menu_model(&self.menu_model)
            .build();
        button.update_property(&[gtk::accessible::Property::Label("Main menu")]);
        button
    }
}

/// Create all surfaces. Window actions must be installed before presentation.
///
/// # Errors
/// Returns an error if the menu resource is unavailable or malformed.
pub fn build(config: &Config) -> Result<CommandSurfaces, String> {
    let builder = gtk::Builder::new();
    builder
        .add_from_resource(MENU_RESOURCE)
        .map_err(|error| format!("Cannot load menu resource: {error}"))?;
    let menu_model = builder
        .object::<gio::Menu>("main_menu")
        .ok_or_else(|| "Menu resource has no main_menu model".to_owned())?;
    for (id, side) in [("left_menu", "left"), ("right_menu", "right")] {
        let submenu = builder
            .object::<gio::MenuModel>(id)
            .ok_or_else(|| format!("Menu resource has no {id} model"))?;
        let index = (0..menu_model.n_items())
            .find(|&index| menu_model.item_link(index, "submenu").as_ref() == Some(&submenu))
            .ok_or_else(|| format!("{id} is not a top-level submenu"))?;
        let item = gio::MenuItem::from_model(&menu_model, index);
        item.set_attribute_value("panel-side", Some(&side.to_variant()));
        menu_model.remove(index);
        menu_model.insert_item(index, &item);
    }
    tag_only_side_items(menu_model.upcast_ref());
    if cfg!(windows) {
        name_the_recycle_bin(menu_model.upcast_ref());
    }
    tag_user_commands_section(&builder, &menu_model);
    refresh_user_menu(menu_model.upcast_ref());
    apply_menu_accels(menu_model.upcast_ref(), &config.keymap.bindings);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    toolbar.add_css_class("toolbar");
    toolbar.add_css_class(lcmd_core::appearance::skin::css::TOOLBAR_CLASS);
    for id in &config.toolbar {
        if id == "view-mode" {
            toolbar.append(&view_mode_button());
        } else if !exists_here(id)
            || lcmd_core::is_dynamic_id(id) && !crate::dynamic_commands::contains(id)
        {
            // A removed command: the entry stays in the configuration, so the
            // button returns with the command, but nothing is shown now.
        } else {
            toolbar.append(&command_button(id));
        }
    }
    let button_bar = adw::WrapBox::new();
    button_bar.set_child_spacing(2);
    button_bar.add_css_class("toolbar");
    button_bar.add_css_class(lcmd_core::appearance::skin::css::FUNCTION_KEYS_CLASS);
    update_button_bar(&button_bar, &config.keymap.bindings);
    Ok(CommandSurfaces {
        menu_model: menu_model.upcast(),
        toolbar,
        button_bar,
    })
}

/// Item attribute that marks the section holding the "User commands" submenu.
const USER_SECTION: &str = "user-commands";

/// Marks the (empty) section of the menu resource that
/// [`refresh_user_menu`] fills, so it can be found again in the model.
fn tag_user_commands_section(builder: &gtk::Builder, root: &gio::Menu) {
    if let Some(section) = builder.object::<gio::MenuModel>("user_commands_section") {
        mark_user_section(root, &section);
    }
}

fn mark_user_section(model: &gio::Menu, section: &gio::MenuModel) -> bool {
    for index in 0..model.n_items() {
        if model.item_link(index, "section").as_ref() == Some(section) {
            let item = gio::MenuItem::from_model(model, index);
            item.set_attribute_value(USER_SECTION, Some(&true.to_variant()));
            model.remove(index);
            model.insert_item(index, &item);
            return true;
        }
        for link in ["submenu", "section"] {
            if let Some(child) = model
                .item_link(index, link)
                .and_then(|child| child.downcast::<gio::Menu>().ok())
                && mark_user_section(&child, section)
            {
                return true;
            }
        }
    }
    false
}

fn find_user_section(model: &gio::MenuModel) -> Option<gio::Menu> {
    for index in 0..model.n_items() {
        if model
            .item_attribute_value(index, USER_SECTION, None)
            .is_some()
        {
            return model
                .item_link(index, "section")
                .and_then(|section| section.downcast::<gio::Menu>().ok());
        }
        for link in ["submenu", "section"] {
            if let Some(found) = model
                .item_link(index, link)
                .and_then(|child| find_user_section(&child))
            {
                return Some(found);
            }
        }
    }
    None
}

/// Rebuilds the "User commands" submenu of the main menu from the commands
/// added at run time; the submenu is absent while there are none. Call
/// [`apply_menu_accels`] afterwards to show their shortcuts.
pub fn refresh_user_menu(model: &gio::MenuModel) {
    let Some(section) = find_user_section(model) else {
        return;
    };
    section.remove_all();
    let commands = crate::dynamic_commands::all();
    for (prefix, label) in [
        ("user.", gettext("User commands")),
        ("plugin.", gettext("Plugins")),
    ] {
        let submenu = gio::Menu::new();
        for command in commands.iter().filter(|c| c.id.starts_with(prefix)) {
            let item = gio::MenuItem::new(
                // A single underscore would start a mnemonic.
                Some(&command.title.replace('_', "__")),
                None,
            );
            item.set_action_and_target_value(
                Some(&format!("win.{DYNAMIC_ACTION}")),
                Some(&command.id.to_variant()),
            );
            submenu.append_item(&item);
        }
        if submenu.n_items() > 0 {
            section.append_submenu(Some(&label), &submenu);
        }
    }
}

/// Lists the custom views `(id, name)` by name in the View section of the Left
/// and Right menus, in place of the "Custom view" item of the menu resource.
/// With no custom view that item stays: it says that none is configured.
pub fn refresh_view_menu(model: &gio::MenuModel, custom: &[(String, String)]) {
    for index in 0..model.n_items() {
        for link in ["submenu", "section"] {
            if let Some(child) = model.item_link(index, link) {
                refresh_view_menu(&child, custom);
            }
        }
    }
    let Some(menu) = model.downcast_ref::<gio::Menu>() else {
        return;
    };
    let text = |index, attribute| {
        menu.item_attribute_value(index, attribute, None)
            .and_then(|value| value.str().map(str::to_owned))
    };
    // The action of the section and where its custom entries begin.
    let mut found = None;
    for index in (0..menu.n_items()).rev() {
        let Some(action) = text(index, "action")
            .filter(|action| matches!(action.as_str(), "win.left-view" | "win.right-view"))
        else {
            continue;
        };
        if text(index, "target").is_some_and(|target| lcmd_core::is_custom_view(&target)) {
            menu.remove(index);
            found = Some((action, index));
        }
    }
    let Some((action, position)) = found else {
        return;
    };
    let placeholder = [("custom".to_owned(), gettext("Custom view"))];
    let entries = if custom.is_empty() {
        &placeholder[..]
    } else {
        custom
    };
    for (position, (id, name)) in (position..).zip(entries) {
        // A single underscore would start a mnemonic.
        let item = gio::MenuItem::new(Some(&name.replace('_', "__")), None);
        item.set_action_and_target_value(Some(&action), Some(&id.to_variant()));
        menu.insert_item(position, &item);
    }
}

/// Mark the "Show only left/right" items so their labels can follow the
/// panel orientation.
fn tag_only_side_items(model: &gio::MenuModel) {
    let Some(menu) = model.downcast_ref::<gio::Menu>() else {
        return;
    };
    for index in 0..menu.n_items() {
        for link in ["submenu", "section"] {
            if let Some(child) = menu.item_link(index, link) {
                tag_only_side_items(&child);
            }
        }
        let action = menu
            .item_attribute_value(index, "action", None)
            .and_then(|value| value.str().map(str::to_owned));
        let side = match action.as_deref() {
            Some("win.show-only-left") => "left",
            Some("win.show-only-right") => "right",
            _ => continue,
        };
        let item = gio::MenuItem::from_model(menu, index);
        item.set_attribute_value("only-side", Some(&side.to_variant()));
        menu.remove(index);
        menu.insert_item(index, &item);
    }
}

/// The labels of the menu resource that name the trash, again through our own
/// lookup, which gives them the words of Windows; `GtkBuilder`'s does not.
fn name_the_recycle_bin(model: &gio::MenuModel) {
    let Some(menu) = model.downcast_ref::<gio::Menu>() else {
        return;
    };
    for index in 0..menu.n_items() {
        for link in ["submenu", "section"] {
            if let Some(child) = menu.item_link(index, link) {
                name_the_recycle_bin(&child);
            }
        }
        let action = menu
            .item_attribute_value(index, "action", None)
            .and_then(|value| value.str().map(str::to_owned));
        let label = match action.as_deref() {
            Some("win.empty-trash") => gettext("Empty trash"),
            Some("win.show-trash") => gettext("Trash"),
            _ => continue,
        };
        let item = gio::MenuItem::from_model(menu, index);
        item.set_label(Some(&label));
        menu.remove(index);
        menu.insert_item(index, &item);
    }
}

/// Update labels from the actual paned orientation, including responsive changes.
///
/// # Panics
/// Panics if passed a model other than the mutable main menu returned by [`build`].
pub fn update_panel_menu_labels(model: &gio::MenuModel, orientation: gtk::Orientation) {
    let menu = model
        .downcast_ref::<gio::Menu>()
        .expect("main menu is mutable");
    for index in 0..menu.n_items() {
        if let Some(side) = menu.item_attribute_value(index, "only-side", None) {
            let label = match (side.str(), orientation) {
                // Translators: menu item for the upper one of two panels, one above the other.
                (Some("left"), gtk::Orientation::Vertical) => gettext("Show only top"),
                (Some("left"), _) => gettext("Show only left"),
                // Translators: menu item for the lower one of two panels, one above the other.
                (Some("right"), gtk::Orientation::Vertical) => gettext("Show only bottom"),
                _ => gettext("Show only right"),
            };
            let item = gio::MenuItem::from_model(menu, index);
            item.set_label(Some(&label));
            menu.remove(index);
            menu.insert_item(index, &item);
            continue;
        }
        let Some(side) = menu.item_attribute_value(index, "panel-side", None) else {
            for link in ["submenu", "section"] {
                if let Some(child) = menu.item_link(index, link) {
                    update_panel_menu_labels(&child, orientation);
                }
            }
            continue;
        };
        let label = match (side.str(), orientation) {
            // Translators: menu of the upper panel (the panels are one above the other).
            (Some("left"), gtk::Orientation::Vertical) => gettext("Top"),
            (Some("left"), _) => gettext("Left"),
            // Translators: menu of the lower panel (the panels are one above the other).
            (Some("right"), gtk::Orientation::Vertical) => gettext("Bottom"),
            (Some("right"), _) => gettext("Right"),
            _ => unreachable!("panel-side is assigned by build"),
        };
        let item = gio::MenuItem::from_model(menu, index);
        item.set_label(Some(&label));
        menu.remove(index);
        menu.insert_item(index, &item);
    }
}

/// The view modes of the toolbar's "View mode" button, in the order of the
/// Left and Right menus.
const VIEW_MODE_COMMANDS: [&str; 5] = [
    "panel.view-brief",
    "panel.view-full",
    "panel.view-thumbnails",
    "panel.view-miller",
    "panel.view-custom",
];

fn view_mode_button() -> gtk::MenuButton {
    let menu = gio::Menu::new();
    for id in VIEW_MODE_COMMANDS {
        // The IDs are part of the static command catalog above.
        let command = resolve(id).expect("view mode command exists");
        menu.append(
            Some(&command.title()),
            Some(&format!("win.{}", command.action)),
        );
    }
    let button = gtk::MenuButton::builder()
        .icon_name("view-list-symbolic")
        .tooltip_text(gettext("View mode"))
        .menu_model(&menu)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&gettext("View mode"))]);
    button.add_css_class("flat");
    button
}

fn command_button(id: &str) -> gtk::Button {
    if let Some(command) = lookup(id) {
        let button = gtk::Button::from_icon_name(command.icon());
        button.set_action_name(Some(&command.action_name()));
        button.set_action_target_value(command.target_variant().as_ref());
        button.set_tooltip_text(Some(&command.title()));
        button.update_property(&[gtk::accessible::Property::Label(&command.title())]);
        button.add_css_class("flat");
        return button;
    }
    eprintln!("Unknown configured command: {id}");
    let label = id;
    let button = gtk::Button::with_label(label);
    button.set_tooltip_text(Some(label));
    button.set_sensitive(false);
    button.add_css_class("flat");
    button
}
