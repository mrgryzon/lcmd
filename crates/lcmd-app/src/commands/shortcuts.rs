use std::collections::BTreeMap;

use gtk::prelude::*;
use lcmd_core::{Location, Mask, Msg, Side, SortKey};
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext};
use crate::window::{LcmdWindow, ThumbnailSizeChange};

type ShortcutGroups = Vec<(String, Vec<(String, String)>)>;

/// Groups bindings for the Shortcuts screen: categories in
/// [`lcmd_app::command_surfaces::CATEGORIES`] order and commands in registry
/// order (logical, not alphabetical). Each binding of a command is listed.
fn shortcut_groups(
    registry: &lcmd_core::CommandRegistry,
    configured: &BTreeMap<String, Vec<String>>,
) -> ShortcutGroups {
    let mut groups = Vec::<(String, Vec<(String, String)>)>::new();
    for command in registry.iter() {
        let accelerators = lcmd_app::command_surfaces::bindings_of(
            &command.id,
            &command.default_accels,
            configured,
        );
        if accelerators.is_empty() {
            continue;
        }
        // The keys of the Multi-rename window get a group of their own: they
        // would make "File operations" taller than the screen.
        let category = if command.id.starts_with("rename.") {
            gettext("Multi-rename")
        } else {
            command.category.clone()
        };
        let index = groups
            .iter()
            .position(|(known, _)| *known == category)
            .unwrap_or_else(|| {
                groups.push((category.clone(), Vec::new()));
                groups.len() - 1
            });
        for (position, accelerator) in accelerators.iter().enumerate() {
            // Shift+F6 does exactly what F2 does; say that the second row is
            // another key, not another command.
            let title = if command.id == "file.rename" && position > 0 {
                // Translators: second row of the Rename command in the
                // Keyboard shortcuts window: another key for the same command.
                gettext("Rename (second shortcut)")
            } else {
                command.title.clone()
            };
            groups[index].1.push((title, accelerator.clone()));
        }
    }
    let rank = |category: &str| {
        lcmd_app::command_surfaces::CATEGORIES
            .iter()
            .position(|known| gettext(known) == category)
            .unwrap_or(usize::MAX)
    };
    groups.sort_by_key(|(category, _)| rank(category));
    groups
}

/// The most rows a group of the Shortcuts screen has: a longer category goes on
/// in further groups, as a group cannot break across the two columns.
const SHORTCUTS_GROUP_ROWS: usize = 14;

/// The margin at both sides of the columns of the Shortcuts screen.
const SHORTCUTS_MARGIN: i32 = 4;

/// The groups as the Shortcuts screen shows them.
fn split_groups(groups: &ShortcutGroups) -> ShortcutGroups {
    groups
        .iter()
        .flat_map(|(title, rows)| {
            rows.chunks(SHORTCUTS_GROUP_ROWS)
                .enumerate()
                .map(move |(part, rows)| {
                    let title = if part == 0 {
                        title.clone()
                    } else {
                        // Translators: the title of the next part of a long
                        // group of keyboard shortcuts; {group} is its title.
                        gettext("{group} (continued)").fill(&[("group", title)])
                    };
                    (title, rows.to_vec())
                })
        })
        .collect()
}

// GtkShortcutsWindow is deprecated since GTK 4.18; its replacement
// (`AdwShortcutsDialog`) needs libadwaita 1.8, above the minimum.
#[allow(deprecated)]
fn build_shortcuts_window(
    groups: &ShortcutGroups,
    parent: &impl IsA<gtk::Window>,
) -> gtk::ShortcutsWindow {
    // GtkShortcutsSection lays its groups out in two columns. It reverses the
    // page order when it reflows more than one page, so keep everything on one
    // page, which scrolls.
    let section = gtk::ShortcutsSection::builder()
        .section_name("shortcuts")
        .title(gettext("Keyboard shortcuts"))
        .max_height(u32::MAX / 2)
        .build();
    // Narrow side margins, so that both columns fit a screen 1024 wide.
    section.set_margin_start(SHORTCUTS_MARGIN);
    section.set_margin_end(SHORTCUTS_MARGIN);
    for (title, commands) in &split_groups(groups) {
        let group = gtk::ShortcutsGroup::builder().title(title).build();
        for (command, accelerator) in commands {
            let shortcut = gtk::ShortcutsShortcut::builder()
                .title(command)
                .accelerator(accelerator)
                .build();
            crate::a11y::label(&shortcut, command);
            group.add_shortcut(&shortcut);
        }
        section.add_group(&group);
    }
    let dialog = gtk::ShortcutsWindow::builder()
        .modal(true)
        .section_name("shortcuts")
        .title(gettext("Keyboard shortcuts"))
        .transient_for(parent)
        .build();
    dialog.add_section(&section);
    scroll_shortcuts_window(&dialog, parent.as_ref());
    dialog
}

/// `GtkShortcutsWindow` is as large as its contents and does not scroll: puts the
/// contents into a scrolled window that is at most as large as the window the
/// shortcuts are shown over, so that the screen holds it.
#[allow(deprecated)]
fn scroll_shortcuts_window(dialog: &gtk::ShortcutsWindow, parent: &gtk::Window) {
    let Some(contents) = dialog.child() else {
        return;
    };
    dialog.set_child(None::<&gtk::Widget>);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .focusable(true)
        .child(&contents)
        .build();
    // Room for the header bar above; never too small to be of use.
    scrolled.set_max_content_height((parent.height() - 80).max(240));
    scrolled.set_max_content_width(parent.width().max(360));
    crate::a11y::label(&scrolled, &gettext("Keyboard shortcuts"));
    dialog.set_child(Some(&scrolled));
    // The list scrolls by keyboard wherever the focus is; the search field
    // does not use these keys.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (across, down) = (scrolled.hadjustment(), scrolled.vadjustment());
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let page = down.page_increment();
        let (adjustment, step) = match key {
            _ if !modifiers.is_empty() => return glib::Propagation::Proceed,
            gtk::gdk::Key::Up => (&down, -40.0),
            gtk::gdk::Key::Down => (&down, 40.0),
            gtk::gdk::Key::Page_Up => (&down, -page),
            gtk::gdk::Key::Page_Down => (&down, page),
            gtk::gdk::Key::Left => (&across, -40.0),
            gtk::gdk::Key::Right => (&across, 40.0),
            _ => return glib::Propagation::Proceed,
        };
        // Left and Right move the cursor while the search text is typed.
        if adjustment.upper() <= adjustment.page_size() {
            return glib::Propagation::Proceed;
        }
        adjustment.set_value(adjustment.value() + step);
        glib::Propagation::Stop
    });
    dialog.add_controller(keys);
}

fn present_shortcuts(window: &LcmdWindow, groups: &ShortcutGroups) {
    build_shortcuts_window(groups, window).present();
}

fn editing_text(window: &LcmdWindow) -> bool {
    gtk::prelude::GtkWindowExt::focus(window).is_some_and(|widget| {
        widget.is::<gtk::Editable>()
            && widget
                .downcast_ref::<gtk::EditableLabel>()
                .is_none_or(gtk::EditableLabel::is_editing)
    })
}

/// A Super binding with the spellings under which GTK may see the Windows
/// key: GDK reports it as Super, Meta or Hyper (or Super with one of them)
/// depending on the keyboard layout and the display server, and a trigger
/// only matches the exact modifier state. Other triggers are returned as is.
fn with_super_aliases(trigger: &str) -> Vec<String> {
    let canonical = lcmd_core::Accelerator::parse(trigger)
        .ok()
        .filter(|parsed| parsed.modifiers.contains(lcmd_core::Modifiers::SUPER))
        .map(|parsed| parsed.to_string());
    let Some(canonical) = canonical else {
        return vec![trigger.to_owned()];
    };
    [
        "<Super>",
        "<Super><Meta>",
        "<Meta>",
        "<Hyper>",
        "<Super><Hyper>",
    ]
    .iter()
    .map(|spelling| canonical.replace("<Super>", spelling))
    .collect()
}

/// Triggers of a window action. Actions backed by a registered command use
/// the effective binding (user configuration, else registry default), so an
/// empty configured list disables them; other actions use their fixed key.
fn triggers_for(
    name: &str,
    trigger: &str,
    effective: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    if let Some(id) = command_id(name) {
        return effective.get(id).cloned().unwrap_or_default();
    }
    if trigger.is_empty() {
        Vec::new()
    } else {
        vec![trigger.to_owned()]
    }
}

/// Window actions with their fixed keys. For command-backed actions the key
/// mirrors the registry default (checked by a unit test) and the effective
/// keymap binding is what gets installed.
const ACTIONS: &[(&str, &str)] = &[
    ("switch-panel", "Tab"),
    ("show-only-left", "<Alt><Shift>F1"),
    ("show-only-right", "<Alt><Shift>F2"),
    ("single-panel", ""),
    ("clear-filter", ""),
    ("up", "Up"),
    ("down", "Down"),
    ("page-up", "Page_Up"),
    ("page-down", "Page_Down"),
    ("home", "Home"),
    ("end", "End"),
    ("open", "Return"),
    ("enter-archive", "<Control>Page_Down"),
    ("leave-archive", "<Control>Page_Up"),
    ("view", "F3"),
    ("quick-view", "<Control>q"),
    ("toggle-terminal", "<Control>grave"),
    ("toggle-shell", "<Control>o"),
    ("focus-command-line", "<Control>e"),
    ("insert-name", "<Control>Return"),
    ("insert-path", "<Control><Shift>Return"),
    ("external-editor", "F4"),
    ("open-with-other", "<Shift>F3"),
    ("open-as-document", "<Shift>Return"),
    ("open-as-administrator", ""),
    ("leave-administrator", ""),
    ("context-properties", "<Alt>Return"),
    ("edit-comment", "<Alt>z"),
    ("context-menu", "Menu"),
    ("system-menu", ""),
    ("clipboard-copy", "<Control>c"),
    ("clipboard-cut", "<Control>x"),
    ("clipboard-paste", "<Control>v"),
    ("copy-names", "<Control><Alt>c"),
    ("copy-paths", "<Control><Shift>c"),
    ("copy-file-list", ""),
    ("save-file-list", ""),
    ("parent", "BackSpace"),
    ("history-back", "<Alt>Left"),
    ("history-forward", "<Alt>Right"),
    ("edit-path", "<Control>l"),
    ("places-left", "<Alt>F1"),
    ("places-right", "<Alt>F2"),
    ("places-active", "<Control>d"),
    ("bookmark-add", "<Control><Shift>d"),
    ("refresh", "<Control>r"),
    ("cancel-loading", ""),
    ("root", "<Control>backslash"),
    ("home-directory", "<Shift>grave"),
    ("show-trash", ""),
    ("swap-panels", "<Control>u"),
    ("target-source", "<Control><Shift>u"),
    ("main-menu", "F9"),
    ("help", "F1"),
    ("shortcuts", "<Control>question"),
    ("tour", ""),
    ("open-diagnostics-folder", ""),
    ("check-updates", ""),
    ("donate-github", ""),
    ("donate-ko-fi", ""),
    ("preferences", "<Control>comma"),
    ("add-skin", ""),
    ("remove-skin", ""),
    ("command-palette", "<Control><Shift>p"),
    ("show-jobs", "<Control><Shift>j"),
    ("show-problems", ""),
    ("new-window", "<Control>n"),
    ("quit", "<Control><Shift>q"),
    ("ratio-decrease", "<Control><Shift>Left"),
    ("ratio-increase", "<Control><Shift>Right"),
    ("new-tab", "<Control>t"),
    ("close-tab", "<Control>w"),
    ("next-tab", "<Control>Tab"),
    ("previous-tab", "<Control><Shift>Tab"),
    ("reopen-tab", "<Control><Shift>t"),
    ("lock-tab", "<Control><Shift>l"),
    ("lock-tab-roaming", "<Alt><Shift>l"),
    ("move-tab-new-window", "<Control><Shift>n"),
    ("move-tab-other-window", "<Alt><Shift>n"),
    ("tab-1", "<Control>1"),
    ("tab-2", "<Control>2"),
    ("tab-3", "<Control>3"),
    ("tab-4", "<Control>4"),
    ("tab-5", "<Control>5"),
    ("tab-6", "<Control>6"),
    ("tab-7", "<Control>7"),
    ("tab-8", "<Control>8"),
    ("tab-9", "<Control>9"),
    ("mark", "space"),
    ("mark-insert", "Insert"),
    ("range-up", "<Shift>Up"),
    ("range-down", "<Shift>Down"),
    ("range-home", "<Shift>Home"),
    ("range-end", "<Shift>End"),
    ("range-page-up", "<Shift>Page_Up"),
    ("range-page-down", "<Shift>Page_Down"),
    ("mark-all", "<Control>a"),
    ("clear-marks", "<Control><Shift>a"),
    ("calc-folder-sizes", "<Alt><Shift>Return"),
    ("mark-mask", "KP_Add"),
    ("unmark-mask", "KP_Subtract"),
    ("invert-marks", "KP_Multiply"),
    ("filter", "<Control>f"),
    ("hidden", "<Control>h"),
    ("search", "<Control>s"),
    ("file-search", "<Alt>F7"),
    ("disk-usage", "<Alt><Shift>F7"),
    ("branch-view", "<Control>b"),
    ("leave-results", "Escape"),
    ("synchronize", "<Control><Shift>y"),
    ("compare", ""),
    ("compare-dirs", "<Shift>F2"),
    ("brief", "<Control>F1"),
    ("full", "<Control>F2"),
    ("thumbnails", "<Control><Shift>F2"),
    ("miller", "<Control><Shift>F3"),
    ("thumbnails-larger", "<Control>plus"),
    ("thumbnails-smaller", "<Control>minus"),
    ("thumbnails-reset", "<Control>slash"),
    ("custom", "<Control><Shift>F1"),
    ("sort-name", "<Control>F3"),
    ("sort-ext", "<Control>F4"),
    ("sort-size", "<Control>F5"),
    ("sort-date", "<Control>F6"),
    ("copy", "F5"),
    ("copy-here", "<Shift>F5"),
    ("move", "F6"),
    ("copy-options", ""),
    ("move-options", ""),
    ("rename", "F2"),
    ("multi-rename", "<Control>m"),
    ("multi-rename-undo", ""),
    ("mkdir", "F7"),
    ("new-file", "<Shift>F4"),
    ("new-disk-image", ""),
    ("link", "<Control><Shift>F5"),
    ("delete", "F8"),
    ("delete-key", "Delete"),
    ("delete-permanent", "<Shift>Delete"),
    ("restore", ""),
    ("empty-trash", ""),
    ("pack", "<Alt>F5"),
    ("unpack", "<Alt>F9"),
    ("test-archive", "<Alt><Shift>F9"),
    ("split", ""),
    ("combine", ""),
    ("encode", ""),
    ("decode", ""),
    ("checksum-create", ""),
    ("checksum-verify", ""),
    ("find-duplicates", ""),
    ("mark-duplicates-but-first", ""),
    ("mark-duplicates-but-newest", ""),
    ("connect-server", ""),
    ("network-locations", ""),
    ("unmount-drive", ""),
    ("eject-drive", ""),
    ("undo", "<Control>z"),
    ("forget-archive-passwords", ""),
];

#[allow(clippy::too_many_lines)]
pub fn install(window: &LcmdWindow, configured: &std::collections::BTreeMap<String, Vec<String>>) {
    let shortcuts = shortcut_groups(&lcmd_app::command_surfaces::registry(), configured);
    super::dynamic_run::install_action(window);
    let about = gio::SimpleAction::new("about", None);
    let weak = window.downgrade();
    about.connect_activate(move |_, _| {
        if let Some(window) = weak.upgrade() {
            crate::window::about::dialog().present(Some(&window));
        }
    });
    window.add_action(&about);
    let controller = gtk::ShortcutController::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let effective = lcmd_app::command_surfaces::effective_accels(configured);
    for &(name, trigger) in ACTIONS {
        if name == "check-updates" && !lcmd_app::command_surfaces::update_check_offered()
            || name == "system-menu" && !lcmd_app::command_surfaces::system_menu_offered()
        {
            continue;
        }
        let triggers = triggers_for(name, trigger, &effective);
        let action = gio::SimpleAction::new(name, None);
        let weak = window.downgrade();
        let shortcuts = shortcuts.clone();
        action.connect_activate(move |_, _| {
            if let Some(window) = weak.upgrade() {
                // The action is disabled while denied, so this only guards a
                // stale state; shortcuts are explained in the callback below.
                if window.refuse_denied_action(name) {
                    return;
                }
                crate::diagnostics::command(name);
                match name {
                    "help" => crate::window::help::open_guide(&window),
                    "shortcuts" => present_shortcuts(&window, &shortcuts),
                    "tour" => crate::window::quick_tour::start(&window),
                    "open-diagnostics-folder" => crate::diagnostics::open_folder(&window),
                    "check-updates" => crate::window::updates::check_now(&window),
                    "donate-github" => {
                        crate::window::about::open_address(
                            &window,
                            crate::window::about::GITHUB_SPONSORS,
                        );
                    }
                    "donate-ko-fi" => {
                        crate::window::about::open_address(&window, crate::window::about::KO_FI);
                    }
                    "add-skin" => crate::appearance::skin_add::add_skin(&window),
                    "remove-skin" => crate::appearance::skin_add::remove_skin(&window),
                    "command-palette" => crate::commands::command_palette::open(&window),
                    "show-jobs" => window.operations().show_background_jobs(),
                    "show-problems" => window.operations().show_last_problems(),
                    "quit" => crate::window::quit::request(&window),
                    "new-window" => {
                        crate::window::new_window::open(
                            &window,
                            &crate::launch::open::Initial::default(),
                        );
                    }
                    "single-panel" => window.toggle_only_panel(window.active()),
                    "switch-panel"
                        if crate::viewer::viewer_integration::quick_view_side(&window)
                            .is_some() =>
                    {
                        // With a Quick View shown, Tab goes into the preview
                        // (the side of the Quick View would otherwise jump to
                        // the panel just left) and back to the panel.
                        if crate::viewer::viewer_integration::quick_view_has_focus(&window) {
                            crate::viewer::viewer_integration::leave_quick_view(&window);
                        } else {
                            crate::viewer::viewer_integration::focus_quick_view(&window);
                        }
                    }
                    "switch-panel" => {
                        // A hidden panel cannot be activated with Tab.
                        if window.layout().shown_side().is_none() {
                            window.dispatch(Msg::SwitchActive);
                        }
                        let panel = window.panel(window.active());
                        if panel.is_brief() {
                            panel.grid().grab_focus();
                        } else {
                            panel.view().grab_focus();
                        }
                    }
                    "up" if window.panel(window.active()).is_brief() => {
                        window.move_in_grid(lcmd_core::grid_nav::GridMove::Up, false);
                    }
                    "down" if window.panel(window.active()).is_brief() => {
                        window.move_in_grid(lcmd_core::grid_nav::GridMove::Down, false);
                    }
                    "up" => window.move_selection(-1, false),
                    "down" => window.move_selection(1, false),
                    "page-up" => window.move_selection(-15, false),
                    "page-down" => window.move_selection(15, false),
                    "home" => window.move_selection(0, true),
                    "end" => window.move_selection(i64::MAX, true),
                    "open" => window.activate_selected(),
                    "enter-archive" => window.enter_archive(),
                    "leave-archive" | "parent" => crate::tools::usage_view::go_parent(&window),
                    "view" => crate::viewer::viewer_integration::open_viewer(&window),
                    "quick-view" => crate::viewer::viewer_integration::toggle_quick_view(&window),
                    "toggle-terminal" => window.toggle_terminal(),
                    "toggle-shell" => window.toggle_shell(),
                    "focus-command-line" => window.focus_command_line(),
                    "insert-name" => window.insert_into_command_line(false),
                    "insert-path" => window.insert_into_command_line(true),
                    "external-editor" => window.interactions().activate("external-editor"),
                    "open-with-other" => crate::launch::open_with::open_chooser(&window),
                    "open-as-document" => window.open_as_document(),
                    "open-as-administrator" => crate::elevate::open_active(&window),
                    "leave-administrator" => crate::elevate::leave_active(&window),
                    "context-properties" => window.interactions().activate("context-properties"),
                    "edit-comment" => window.edit_comment(),
                    "context-menu" => window.show_context_menu_at_cursor(),
                    "system-menu" => window.show_system_menu_at_cursor(),
                    "clipboard-copy" => window.interactions().activate("clipboard-copy"),
                    "clipboard-cut" => window.interactions().activate("clipboard-cut"),
                    "clipboard-paste" => window.interactions().activate("clipboard-paste"),
                    "copy-names" => window.interactions().activate("copy-names"),
                    "copy-paths" => window.interactions().activate("copy-paths"),
                    "copy-file-list" => crate::tools::file_list_ui::open(
                        &window,
                        crate::tools::file_list_ui::Target::Clipboard,
                    ),
                    "save-file-list" => crate::tools::file_list_ui::open(
                        &window,
                        crate::tools::file_list_ui::Target::File,
                    ),
                    "history-back" => window.dispatch(Msg::HistoryBack),
                    "history-forward" => window.dispatch(Msg::HistoryForward),
                    "edit-path" => window.edit_path(),
                    "places-left" => window.show_places_for(Side::Left),
                    "places-right" => window.show_places_for(Side::Right),
                    "places-active" => window.show_places_for(window.active()),
                    "bookmark-add" => window.add_bookmark(),
                    "cancel-loading" => {
                        window.cancel_loading();
                    }
                    "refresh" => {
                        // The result of a duplicate search is checked again, not searched again.
                        if crate::tools::duplicates_view::is_results(
                            &window.location(window.active()),
                        ) {
                            crate::tools::duplicates_view::refresh(&window, window.active());
                        } else {
                            window.dispatch(Msg::Refresh);
                        }
                    }
                    "root" => {
                        let location = window.location(window.active());
                        if let Location::Local(path) = location {
                            let root = path.ancestors().last().unwrap_or(&path);
                            window.dispatch(Msg::Navigate(Location::local(root)));
                        }
                    }
                    "home-directory" => {
                        window.dispatch(Msg::Navigate(Location::local(glib::home_dir())));
                    }
                    "show-trash" => window.dispatch(Msg::Navigate(lcmd_core::trash::root())),
                    "swap-panels" => window.dispatch(Msg::SwapPanels),
                    "target-source" => {
                        // In a disk usage panel the other panel shows the real
                        // content of the item under the cursor instead.
                        if !crate::tools::usage_view::show_in_other_panel(&window) {
                            window.dispatch(Msg::TargetEqualsSource);
                        }
                    }
                    "main-menu" => window.show_main_menu(),
                    "ratio-decrease" => window.layout().adjust_ratio(-0.05),
                    "ratio-increase" => window.layout().adjust_ratio(0.05),
                    "new-tab" => window.dispatch(Msg::OpenTab),
                    "close-tab" => {
                        let side = window.active();
                        let tab_id = window.state_snapshot().panel(side).active_tab().id;
                        window.close_tab_or_explain(side, tab_id);
                    }
                    "lock-tab" => window.toggle_tab_lock(lcmd_core::TabLock::Fixed),
                    "lock-tab-roaming" => window.toggle_tab_lock(lcmd_core::TabLock::Roaming),
                    "move-tab-new-window" => {
                        window.move_active_tab_to_new_window();
                    }
                    "move-tab-other-window" => {
                        let side = window.active();
                        let tab_id = window.state_snapshot().panel(side).active_tab().id;
                        window.move_tab_to_other_window(side, tab_id);
                    }
                    "next-tab" | "previous-tab" => {
                        let side = window.active();
                        let state = window.state_snapshot();
                        let panel = state.panel(side);
                        let count = panel.tabs.len();
                        if count > 1 {
                            let index = if name == "next-tab" {
                                (panel.active_tab + 1) % count
                            } else {
                                panel.active_tab.checked_sub(1).unwrap_or(count - 1)
                            };
                            window.dispatch(Msg::SelectTab { side, index });
                        }
                    }
                    "reopen-tab" => window.dispatch(Msg::ReopenClosedTab),
                    "tab-1" | "tab-2" | "tab-3" | "tab-4" | "tab-5" | "tab-6" | "tab-7"
                    | "tab-8" | "tab-9" => {
                        if let Some(index) = name
                            .strip_prefix("tab-")
                            .and_then(|digit| digit.parse::<usize>().ok())
                            .and_then(|index| index.checked_sub(1))
                        {
                            window.dispatch(Msg::SelectTab {
                                side: window.active(),
                                index,
                            });
                        }
                    }
                    "mark" | "mark-insert" => {
                        let general = window.config_snapshot().general;
                        let size_only = name == "mark"
                            && general.space_action == lcmd_core::SpaceAction::SizeOnly;
                        if let Some(entry) = window.panel(window.active()).selected_entry() {
                            if !size_only {
                                window.dispatch(Msg::ToggleMarkEntry(entry.key()));
                            }
                            if name == "mark" {
                                window.start_folder_size(&entry);
                            }
                        }
                        if name == "mark-insert" || general.space_moves_cursor {
                            window.move_selection(1, false);
                        }
                    }
                    "calc-folder-sizes" => window.calculate_folder_sizes(),
                    "range-up" => window.toggle_marks_and_move(-1),
                    "range-down" => window.toggle_marks_and_move(1),
                    "range-home" => window.mark_and_jump(i64::MIN, true),
                    "range-end" => window.mark_and_jump(i64::MAX, true),
                    "range-page-up" => window.mark_and_jump(-15, false),
                    "range-page-down" => window.mark_and_jump(15, false),
                    "mark-all" => window.dispatch(Msg::MarkMask {
                        mask: Mask::default(),
                        marked: true,
                    }),
                    "clear-marks" => window.dispatch(Msg::ClearMarks),
                    "mark-mask" => window.text_dialog("Select by pattern", "mark"),
                    "unmark-mask" => window.text_dialog("Unselect by pattern", "unmark"),
                    "invert-marks" => window.dispatch(Msg::InvertMarks),
                    "filter" => window.text_dialog("Filter by pattern", "filter"),
                    "hidden" => window.dispatch(Msg::ToggleHidden),
                    "search" => window.toggle_quick_filter(),
                    "clear-filter" => window.clear_filters(window.active()),
                    "file-search" => crate::search::search_window::open(&window),
                    "disk-usage" => {
                        // Like the branch view: again inside a usage view leaves it.
                        if crate::tools::usage_view::is_usage(&window.location(window.active())) {
                            crate::panel::results_view::leave(&window, window.active());
                        } else {
                            crate::tools::usage_view::open_dialog(&window);
                        }
                    }
                    "leave-results" => crate::panel::results_view::leave(&window, window.active()),
                    "branch-view" => crate::tools::branch_view::open(&window),
                    "synchronize" => crate::sync_window::open(&window),
                    "compare" => window.compare_by_content(),
                    "compare-dirs" => window.compare_directories(),
                    "brief" => window.dispatch(Msg::SetViewMode("brief".into())),
                    "full" => window.dispatch(Msg::SetViewMode("full".into())),
                    "thumbnails" => window.dispatch(Msg::SetViewMode("thumbnails".into())),
                    "miller" => window.dispatch(Msg::SetViewMode("miller".into())),
                    "thumbnails-larger" => {
                        window.change_thumbnail_size(ThumbnailSizeChange::Larger);
                    }
                    "thumbnails-smaller" => {
                        window.change_thumbnail_size(ThumbnailSizeChange::Smaller);
                    }
                    "thumbnails-reset" => {
                        window.change_thumbnail_size(ThumbnailSizeChange::Reset);
                    }
                    "custom" => window.custom_view(),
                    "sort-name" => window.sort_by(SortKey::Name),
                    "sort-ext" => window.sort_by(SortKey::Ext),
                    "sort-size" => window.sort_by(SortKey::Size),
                    "sort-date" => window.sort_by(SortKey::Date),
                    "copy" => window.operations().transfer(false),
                    "copy-here" => window.operations().copy_here(),
                    "move" => window.operations().transfer(true),
                    "copy-options" => window.operations().transfer_with_options(false),
                    "move-options" => window.operations().transfer_with_options(true),
                    "rename" => window.operations().rename(),
                    "multi-rename" => window.operations().multi_rename(),
                    "multi-rename-undo" => window.operations().undo_multi_rename(),
                    "mkdir" => window.operations().mkdir(),
                    "new-file" => window.operations().new_file(),
                    "new-disk-image" => window.operations().new_disk_image(),
                    "link" => window.operations().link(),
                    "delete" | "delete-key" => window.operations().delete(false),
                    "delete-permanent" => window.operations().delete(true),
                    "restore" => window.operations().restore(),
                    "empty-trash" => window.operations().empty_trash(),
                    "pack" => window.operations().pack(),
                    "unpack" => window.operations().unpack(),
                    "test-archive" => window.operations().test_archive(),
                    "split" => window.operations().split_file(),
                    "combine" => window.operations().combine_files(),
                    "encode" => window.operations().encode_files(),
                    "decode" => window.operations().decode_files(),
                    "checksum-create" => window.operations().checksum_create(),
                    "checksum-verify" => window.operations().checksum_verify(),
                    "find-duplicates" => window.operations().find_duplicates(),
                    "mark-duplicates-but-first" => {
                        crate::tools::duplicates_view::mark(
                            &window,
                            lcmd_core::duplicates::Keep::First,
                        );
                    }
                    "mark-duplicates-but-newest" => {
                        crate::tools::duplicates_view::mark(
                            &window,
                            lcmd_core::duplicates::Keep::Newest,
                        );
                    }
                    "connect-server" => {
                        crate::network::present(&window, window.active(), None);
                    }
                    "network-locations" => crate::network::net_locations::open(&window),
                    "unmount-drive" => crate::places::drives::command(&window, false),
                    "eject-drive" => crate::places::drives::command(&window, true),
                    "undo" => window.undo_newest(),
                    "forget-archive-passwords" => window.forget_archive_passwords(),
                    _ => {}
                }
            }
        });
        // The stateful show-only actions are installed by the layout setup,
        // Preferences by its own module; only their shortcuts are added here.
        // This runs again after every change of the shortcuts, so an action
        // added here would replace theirs.
        // Network commands exist only where GVfs has a network backend or
        // cloud storage is available.
        let network = matches!(name, "connect-server" | "network-locations");
        if !matches!(name, "show-only-left" | "show-only-right" | "preferences")
            && (!network || crate::network::places_available())
        {
            if name == "open-diagnostics-folder" {
                action.set_enabled(crate::diagnostics::folder_available());
            }
            window.add_action(&action);
        }
        for trigger in triggers
            .iter()
            .flat_map(|trigger| with_super_aliases(trigger))
        {
            let weak = window.downgrade();
            let callback = gtk::CallbackAction::new(move |_, _| {
                let Some(window) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                // Quit works everywhere: over dialogs, the menu and tools shown
                // in the window. Only a shortcut being recorded takes its keys.
                if name == "quit" {
                    if crate::window::quit::recording_shortcut(&window) {
                        return glib::Propagation::Proceed;
                    }
                    gio::prelude::ActionGroupExt::activate_action(&window, name, None);
                    return glib::Propagation::Stop;
                }
                if window.main_menu_has_focus() || window.dialog_is_open() {
                    return glib::Propagation::Proceed;
                }
                // A tool shown in the window owns the keys; only Alt+F7 again
                // focuses an inline search.
                if crate::window::inline_host::any_active(&window) {
                    if name == "file-search"
                        && crate::window::inline_host::top_id(&window) == Some("search")
                    {
                        crate::search::search_window::open(&window);
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
                let preview_focused =
                    crate::viewer::viewer_integration::quick_view_has_focus(&window);
                // Terminal toggles and the palette also work from the terminal
                // (VTE would otherwise consume Ctrl+O), text fields and
                // previews.
                let everywhere =
                    matches!(name, "toggle-terminal" | "toggle-shell" | "command-palette");
                if (!everywhere && (window.terminal_has_focus() || window.shell_fullscreen()))
                    || (!everywhere
                        && editing_text(&window)
                        && name != "edit-path"
                        && !(name == "search" && window.quick_filter_has_focus())
                        && !preview_focused)
                    || (name != "quick-view"
                        && name != "switch-panel"
                        && !everywhere
                        && preview_focused)
                {
                    return glib::Propagation::Proceed;
                }
                // Esc: cancels a running usage scan, else leaves a results view;
                // anywhere else it keeps its other meanings.
                if name == "leave-results" {
                    return if crate::panel::results_view::escape_applies(&window)
                        && crate::panel::results_view::escape(&window)
                    {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    };
                }
                // A denied command's action is disabled (so its menu items are
                // insensitive), which would swallow the key silently: explain.
                if window.refuse_denied_action(name) {
                    return glib::Propagation::Stop;
                }
                gio::prelude::ActionGroupExt::activate_action(&window, name, None);
                glib::Propagation::Stop
            });
            controller.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(&trigger),
                Some(callback),
            ));
        }
    }
    add_dynamic_shortcuts(window, &controller, &effective);
    let quit_keys: Vec<String> = triggers_for("quit", "<Control><Shift>q", &effective)
        .iter()
        .flat_map(|trigger| with_super_aliases(trigger))
        .collect();
    crate::window::quit::set_keys(&quit_keys);
    window.replace_shortcut_controller(controller);
    if window.quick_search_installed() {
        return;
    }
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let last = std::cell::Cell::new(None::<std::time::Instant>);
    let weak = window.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(window) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if window.main_menu_has_focus()
            || window.dialog_is_open()
            || crate::window::inline_host::any_active(&window)
        {
            return glib::Propagation::Proceed;
        }
        // An open inline name editor owns Escape, Up and Down.
        if [Side::Left, Side::Right]
            .into_iter()
            .any(|side| window.panel(side).handle_editor_key(key, modifiers))
        {
            return glib::Propagation::Stop;
        }
        if key == gtk::gdk::Key::Escape
            && window
                .state_snapshot()
                .active_tab()
                .filter
                .quick_filter
                .enabled()
            && (!editing_text(&window) || window.quick_filter_has_focus())
            && !window.terminal_has_focus()
            && !crate::viewer::viewer_integration::quick_view_has_focus(&window)
        {
            window.close_quick_filter();
            return glib::Propagation::Stop;
        }
        // In the Quick View, Escape and Shift+Tab (the way Tab came) return to
        // the panel; Tab itself is the "switch-panel" command.
        // (An open menu of the preview closes itself on Escape.)
        if crate::viewer::viewer_integration::quick_view_has_focus(&window)
            && gtk::prelude::GtkWindowExt::focus(&window)
                .is_none_or(|focus| focus.ancestor(gtk::Popover::static_type()).is_none())
            && (key == gtk::gdk::Key::ISO_Left_Tab
                || (key == gtk::gdk::Key::Escape
                    && !modifiers.intersects(
                        gtk::gdk::ModifierType::CONTROL_MASK
                            | gtk::gdk::ModifierType::ALT_MASK
                            | gtk::gdk::ModifierType::SUPER_MASK
                            | gtk::gdk::ModifierType::SHIFT_MASK,
                    )))
        {
            if key == gtk::gdk::Key::Escape {
                crate::viewer::viewer_integration::clear_quick_view_selection(&window);
            }
            crate::viewer::viewer_integration::leave_quick_view(&window);
            return glib::Propagation::Stop;
        }
        // The key of the formatted view works in the Quick View too.
        if crate::viewer::viewer_integration::quick_view_has_focus(&window)
            && !editing_text(&window)
            && crate::viewer::viewer_integration::toggle_formatted_quick_view(
                &window, key, modifiers,
            )
        {
            return glib::Propagation::Stop;
        }
        // The keys for the next and previous file work in the Quick View too.
        if crate::viewer::viewer_integration::quick_view_has_focus(&window)
            && !editing_text(&window)
            && crate::viewer::viewer_integration::step_quick_view(&window, key, modifiers)
        {
            return glib::Propagation::Stop;
        }
        if editing_text(&window)
            || window.terminal_has_focus()
            || window.shell_fullscreen()
            || crate::viewer::viewer_integration::quick_view_has_focus(&window)
            || modifiers.intersects(
                gtk::gdk::ModifierType::CONTROL_MASK
                    | gtk::gdk::ModifierType::ALT_MASK
                    | gtk::gdk::ModifierType::SUPER_MASK,
            )
        {
            return glib::Propagation::Proceed;
        }
        let Some(character) = key
            .to_unicode()
            // Names hold `_` and `-` as often as dots; the keypad's minus
            // unmarks by mask.
            .filter(|c| {
                c.is_alphanumeric()
                    || matches!(c, '.' | '_')
                    || (*c == '-' && key != gtk::gdk::Key::KP_Subtract)
            })
        else {
            return glib::Propagation::Proceed;
        };
        let now = std::time::Instant::now();
        let reset = last.get().is_none_or(|previous| {
            now.duration_since(previous) > std::time::Duration::from_secs(2)
        });
        last.set(Some(now));
        window.quick_search(character, reset);
        glib::Propagation::Stop
    });
    window.add_controller(keys);
    window.mark_quick_search_installed();
}

/// Shortcuts of the commands added at run time: each activates the one
/// action of these commands with the command id. The same windows and
/// focus states that keep the keys of built-in commands apart apply.
fn add_dynamic_shortcuts(
    window: &LcmdWindow,
    controller: &gtk::ShortcutController,
    effective: &BTreeMap<String, Vec<String>>,
) {
    for command in lcmd_app::dynamic_commands::all() {
        let Some(triggers) = effective.get(&command.id) else {
            continue;
        };
        for trigger in triggers
            .iter()
            .flat_map(|trigger| with_super_aliases(trigger))
        {
            let weak = window.downgrade();
            let id = command.id.clone();
            let callback = gtk::CallbackAction::new(move |_, _| {
                let Some(window) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if window.main_menu_has_focus()
                    || window.dialog_is_open()
                    || crate::window::inline_host::any_active(&window)
                    || window.terminal_has_focus()
                    || window.shell_fullscreen()
                    || editing_text(&window)
                    || crate::viewer::viewer_integration::quick_view_has_focus(&window)
                {
                    return glib::Propagation::Proceed;
                }
                gio::prelude::ActionGroupExt::activate_action(
                    &window,
                    lcmd_app::command_surfaces::DYNAMIC_ACTION,
                    Some(&id.to_variant()),
                );
                glib::Propagation::Stop
            });
            controller.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(&trigger),
                Some(callback),
            ));
        }
    }
}

fn command_id(action: &str) -> Option<&'static str> {
    match action {
        "places-left" => return Some("nav.places-left"),
        "places-right" => return Some("nav.places-right"),
        "places-active" => return Some("nav.places-active"),
        "bookmark-add" => return Some("nav.bookmark-add"),
        "cancel-loading" => return Some("nav.cancel-loading"),
        "single-panel" => return Some("show.single-panel"),
        _ => {}
    }
    lcmd_app::command_surfaces::COMMANDS
        .iter()
        .find(|command| command.action == action)
        .map(|command| command.id)
}

#[cfg(test)]
mod tests {
    use super::{command_id, shortcut_groups, triggers_for};
    use crate::tests::patience::PATIENCE;
    use lcmd_app::command_surfaces::effective_accels;
    use std::collections::BTreeMap;

    #[test]
    fn help_and_branch_shortcuts_use_registered_commands() {
        assert_eq!(command_id("help"), Some("help.contents"));
        assert_eq!(command_id("main-menu"), Some("show.main-menu"));
        assert_eq!(command_id("shortcuts"), Some("help.shortcuts"));
        assert_eq!(command_id("branch-view"), Some("panel.branch-view"));
        assert_eq!(command_id("leave-results"), Some("panel.leave-results"));
        assert_eq!(command_id("mark-all"), Some("selection.all"));
        assert_eq!(command_id("thumbnails"), Some("panel.view-thumbnails"));
        assert_eq!(command_id("places-left"), Some("nav.places-left"));
        assert_eq!(command_id("places-right"), Some("nav.places-right"));
        assert_eq!(command_id("places-active"), Some("nav.places-active"));
        assert_eq!(command_id("bookmark-add"), Some("nav.bookmark-add"));
    }

    #[test]
    fn help_and_menu_bindings_can_be_replaced_or_disabled() {
        let defaults = effective_accels(&BTreeMap::new());
        assert_eq!(triggers_for("help", "F1", &defaults), ["F1"]);
        assert_eq!(triggers_for("main-menu", "F9", &defaults), ["F9"]);
        assert_eq!(
            triggers_for("shortcuts", "<Control>question", &defaults),
            ["<Control>question"]
        );
        assert_eq!(triggers_for("switch-panel", "Tab", &defaults), ["Tab"]);
        let configured = effective_accels(&BTreeMap::from([
            ("help.contents".to_owned(), Vec::new()),
            ("help.shortcuts".to_owned(), vec!["F2".to_owned()]),
            ("show.main-menu".to_owned(), vec!["F12".to_owned()]),
        ]));
        assert_eq!(triggers_for("help", "F1", &configured), [] as [String; 0]);
        assert_eq!(triggers_for("shortcuts", "", &configured), ["F2"]);
        assert_eq!(triggers_for("main-menu", "F9", &configured), ["F12"]);
    }

    #[test]
    fn f10_is_not_bound_by_default() {
        let defaults = effective_accels(&BTreeMap::new());
        for &(name, trigger) in super::ACTIONS {
            assert!(
                !triggers_for(name, trigger, &defaults)
                    .iter()
                    .any(|key| key == "F10"),
                "{name} is bound to F10"
            );
        }
        // A user keymap that deliberately saved F10 keeps working.
        let configured = effective_accels(&BTreeMap::from([(
            "show.main-menu".to_owned(),
            vec!["F9".to_owned(), "F10".to_owned()],
        )]));
        assert_eq!(triggers_for("main-menu", "F9", &configured), ["F9", "F10"]);
    }

    #[test]
    fn super_triggers_get_meta_and_hyper_spellings() {
        assert_eq!(
            super::with_super_aliases("<Ctrl><Super>Left"),
            [
                "<Ctrl><Super>Left",
                "<Ctrl><Super><Meta>Left",
                "<Ctrl><Meta>Left",
                "<Ctrl><Hyper>Left",
                "<Ctrl><Super><Hyper>Left"
            ]
        );
        assert_eq!(super::with_super_aliases("<Meta>e")[0], "<Super>e");
        assert_eq!(super::with_super_aliases("<Ctrl>e"), ["<Ctrl>e"]);
    }

    #[test]
    fn fixed_keys_of_command_actions_mirror_registry_defaults() {
        // With the commands only Windows offers.
        lcmd_app::command_surfaces::offer_update_check_for_test();
        lcmd_app::command_surfaces::offer_system_menu_for_test();
        let registry = lcmd_app::command_surfaces::registry();
        for &(name, trigger) in super::ACTIONS {
            if let Some(id) = command_id(name) {
                let defaults = &registry.get(id).unwrap().default_accels;
                let parse = |key: &str| lcmd_core::Accelerator::parse(key).ok();
                assert_eq!(
                    defaults.first().and_then(|key| parse(key)),
                    parse(trigger),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn shortcuts_screen_has_a_default_binding() {
        let defaults = effective_accels(&BTreeMap::new());
        assert_eq!(
            triggers_for("shortcuts", "<Control>question", &defaults),
            ["<Control>question"]
        );
        let groups = shortcut_groups(&lcmd_app::command_surfaces::registry(), &BTreeMap::new());
        let application = groups
            .iter()
            .find(|(category, _)| category == "Application")
            .map(|(_, commands)| commands)
            .unwrap();
        assert!(application.contains(&(
            "Keyboard shortcuts".to_owned(),
            "<Control>question".to_owned()
        )));
        assert!(application.contains(&("Menu".to_owned(), "F9".to_owned())));
        assert!(!application.iter().any(|(_, key)| key == "F10"));
    }

    #[test]
    fn shortcuts_screen_lists_both_default_keys_of_colliding_commands() {
        let groups = shortcut_groups(&lcmd_app::command_surfaces::registry(), &BTreeMap::new());
        let rows: Vec<_> = groups.iter().flat_map(|(_, rows)| rows).collect();
        for (title, key) in [
            ("Left places", "<Alt>F1"),
            ("Left places", "<Control>bracketleft"),
            ("Right places", "<Alt>F2"),
            ("Right places", "<Control>bracketright"),
            ("Search", "<Alt>F7"),
            ("Search", "<Control><Shift>f"),
            ("Unpack", "<Alt>F9"),
            ("Unpack", "<Control><Shift>F9"),
            ("Pack", "<Alt>F5"),
            ("Pack", "<Alt><Shift>F5"),
        ] {
            assert!(
                rows.iter().any(|(t, k)| t.starts_with(title) && k == key),
                "{title} {key}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn shortcut_groups_follow_category_and_logical_order() {
        let groups = shortcut_groups(&lcmd_app::command_surfaces::registry(), &BTreeMap::new());
        let categories: Vec<_> = groups
            .iter()
            .map(|(category, _)| category.as_str())
            .collect();
        let known = lcmd_app::command_surfaces::CATEGORIES;
        // The keys of Multi-rename follow the categories of the registry.
        assert_eq!(categories.last(), Some(&"Multi-rename"), "{categories:?}");
        let mut ranks = categories[..categories.len() - 1]
            .iter()
            .map(|category| known.iter().position(|known| known == category).unwrap());
        let mut previous = ranks.next().unwrap();
        for rank in ranks {
            assert!(rank > previous, "{categories:?}");
            previous = rank;
        }
        let titles = |category: &str| -> Vec<String> {
            groups
                .iter()
                .find(|(name, _)| name == category)
                .unwrap()
                .1
                .iter()
                .map(|(title, _)| title.clone())
                .collect()
        };
        assert_eq!(
            titles("File operations"),
            [
                "Copy",
                "Copy here",
                "Move",
                // One row per key: F2 and Shift+F6.
                "Rename",
                "Rename (second shortcut)",
                "Multi-rename",
                "New folder",
                "New file…",
                "Create link…",
                "Delete",
                "Delete permanently",
                "Undo"
            ]
        );
        assert_eq!(
            titles("Multi-rename"),
            [
                "Rename in Multi-rename",
                "Rename in Multi-rename",
                "Go to the name mask in Multi-rename",
                "Go to the extension mask in Multi-rename",
                "Go to the search field in Multi-rename",
                "Go to the replace field in Multi-rename",
                "Go to the items in Multi-rename",
                "Show the Multi-rename presets",
                "Show the Multi-rename counter",
                "Show the Multi-rename options",
                "Choose which items Multi-rename lists",
                "Switch between steps and script in Multi-rename",
                "Add a Multi-rename step",
                "Duplicate the Multi-rename step",
                "Remove the Multi-rename step",
                "Move the Multi-rename step up",
                "Move the Multi-rename step down",
                "Go to the next Multi-rename step",
                "Go to the previous Multi-rename step",
                "Move the item up in Multi-rename",
                "Move the item down in Multi-rename",
                "Undo the rename in Multi-rename",
                "Show what Multi-rename renamed"
            ]
        );
        assert_eq!(
            titles("Clipboard"),
            [
                "Copy to clipboard",
                "Cut to clipboard",
                "Paste",
                "Copy names",
                "Copy full paths"
            ]
        );
        assert_eq!(
            titles("Archives"),
            [
                "Pack archive",
                "Pack archive",
                "Unpack archive",
                "Unpack archive",
                "Test archive"
            ]
        );
        assert_eq!(
            titles("Application"),
            [
                "Menu",
                "Command palette",
                "Show background jobs",
                "New window",
                "Help (opens in browser)",
                "Keyboard shortcuts",
                "Preferences",
                "Quit lcmd"
            ]
        );
        assert_eq!(titles("Navigation").last().unwrap(), "Add bookmark");
    }

    #[test]
    #[ignore = "requires a graphical display"]
    #[allow(deprecated)]
    fn generated_shortcuts_window_has_named_section_and_parent() {
        gtk::init().unwrap();
        let parent = gtk::Window::new();
        let groups = shortcut_groups(&lcmd_app::command_surfaces::registry(), &BTreeMap::new());
        let dialog = super::build_shortcuts_window(&groups, &parent);
        assert_eq!(
            gtk::prelude::GtkWindowExt::title(&dialog).as_deref(),
            Some("Keyboard shortcuts")
        );
        assert_eq!(dialog.section_name().as_deref(), Some("shortcuts"));
        assert_eq!(
            gtk::prelude::GtkWindowExt::transient_for(&dialog).as_ref(),
            Some(&parent)
        );
    }

    #[test]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn places_shortcuts_target_panel_and_honor_overrides() {
        use gio::prelude::*;
        use gtk::prelude::*;
        use lcmd_core::{AppState, Config, Location, Msg, Side};
        use std::{
            cell::RefCell,
            rc::Rc,
            time::{Duration, Instant},
        };

        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.placesshortcuttest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let density = std::env::var("LCMD_PLACES_DENSITY").ok();
        let store = density.as_ref().map(|_| {
            let directory =
                std::env::temp_dir().join(format!("lcmd-places-density-{}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            lcmd_core::ConfigStore::open(Some(&directory)).unwrap()
        });
        let config = store
            .as_ref()
            .map_or_else(Config::default, |store| store.config().clone());
        let window = crate::window::LcmdWindow::new(
            &app,
            AppState::new(Location::local("/tmp"), Location::local("/tmp")),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(store)),
            },
        );
        window.present();
        let wait = |what: &str, condition: &dyn Fn() -> bool| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + PATIENCE;
            // Evaluated once per round: it may stop holding again.
            while !condition() {
                if Instant::now() < deadline {
                    while context.pending() {
                        context.iteration(false);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let focus = gtk::prelude::GtkWindowExt::focus(&window).map(|focus| {
                    let mut chain = Vec::new();
                    let mut widget = Some(focus);
                    while let Some(current) = widget {
                        chain.push(current.type_().name().to_owned());
                        widget = current.parent();
                    }
                    chain.join(" < ")
                });
                panic!("timed out waiting for {what} (focus: {focus:?})");
            }
        };
        wait("the window to map", &|| window.is_mapped());
        if let Some(density) = &density {
            window
                .save_config_setting("appearance.layout_density", density)
                .unwrap();
        }
        let activate_trigger = |trigger: &str| {
            let expected = gtk::ShortcutTrigger::parse_string(trigger)
                .unwrap()
                .to_string();
            let controllers = window.observe_controllers();
            for index in 0..controllers.n_items() {
                if let Some(controller) = controllers
                    .item(index)
                    .and_downcast::<gtk::ShortcutController>()
                {
                    for index in 0..controller.n_items() {
                        let shortcut = controller
                            .item(index)
                            .and_downcast::<gtk::Shortcut>()
                            .unwrap();
                        if shortcut
                            .trigger()
                            .is_some_and(|trigger| trigger.to_string() == expected)
                        {
                            return shortcut.action().unwrap().activate(
                                gtk::ShortcutActionFlags::empty(),
                                &window,
                                None,
                            );
                        }
                    }
                }
            }
            false
        };
        for (side, trigger) in [
            (Side::Left, "<Alt>F1"),
            (Side::Right, "<Alt>F2"),
            (Side::Left, "<Control>bracketleft"),
            (Side::Right, "<Control>bracketright"),
        ] {
            window.dispatch(Msg::SwitchActiveTo(side.other()));
            window.panel(side.other()).view().grab_focus();
            assert!(activate_trigger(trigger));
            let popup = window.places_popover_for(side);
            wait("the Places popup to open", &|| popup.is_mapped());
            assert!(!window.places_popover_for(side.other()).is_mapped());
            assert_eq!(window.active(), side.other());
            assert!(popup.is_ancestor(window.panel(side)));
            let focus = gtk::prelude::GtkWindowExt::focus(&window).unwrap();
            assert!(focus == popup || focus.is_ancestor(&popup));
            popup.popdown();
            wait("the Places popup to close", &|| !popup.is_mapped());
        }
        // Keyboard use of the menu: real key events through XTEST.
        let press = |keys: &[&str]| {
            let status = crate::tests::test_input::command("send_keys")
                .args(keys)
                .status()
                .expect("python3");
            assert!(status.success(), "key injection failed");
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let rows_of = |popup: &gtk::Popover| {
            let mut rows = Vec::new();
            let mut stack = vec![popup.clone().upcast::<gtk::Widget>()];
            while let Some(widget) = stack.pop() {
                if let Ok(row) = widget.clone().downcast::<gtk::ListBoxRow>()
                    && row.is_activatable()
                {
                    rows.push(row);
                }
                let mut child = widget.last_child();
                while let Some(current) = child {
                    child = current.prev_sibling();
                    stack.push(current);
                }
            }
            rows
        };
        let focused_row = || {
            gtk::prelude::GtkWindowExt::focus(&window)
                .and_then(|focus| {
                    focus
                        .ancestor(gtk::ListBoxRow::static_type())
                        .or(Some(focus))
                })
                .and_then(|widget| widget.downcast::<gtk::ListBoxRow>().ok())
        };
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window.panel(Side::Left).view().grab_focus();
        press(&["Alt_L+F2"]);
        let popup = window.places_popover_for(Side::Right);
        wait("the Places popup to open by Alt+F2", &|| popup.is_mapped());
        wait("a focused row in Places", &|| focused_row().is_some());
        let rows = rows_of(&popup);
        assert!(rows.len() >= 2, "Places needs at least two entries");
        for row in rows.iter().filter(|row| !row.has_css_class("places-add")) {
            assert!(
                !crate::places::navigation::row_location(row).is_empty(),
                "Places entry without a location"
            );
        }
        // The row of the panel's folder has the focus; Home goes to the first.
        assert!(focused_row().is_some(), "a row has focus on opening");
        press(&["Home"]);
        let first = focused_row().unwrap();
        assert_eq!(first, rows[0], "Home goes to the first entry");
        press(&["Down"]);
        let second = focused_row().expect("Down keeps focus on an entry");
        assert_eq!(second, rows[1]);
        let target = crate::places::navigation::row_location(&second);
        // Optional screenshot of the open menu with keyboard focus visible.
        if let (Some(dir), Some(display)) = (
            std::env::var_os("LCMD_PLACES_SHOT_DIR"),
            std::env::var_os("DISPLAY"),
        ) {
            press(&[]);
            let path = std::path::PathBuf::from(dir).join(format!(
                "places{}.png",
                std::env::var("LCMD_PLACES_SHOT_TAG").unwrap_or_default()
            ));
            let status = std::process::Command::new("import")
                .arg("-display")
                .arg(display)
                .args(["-window", "root"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
        }
        press(&["Return"]);
        wait("the right panel to open the chosen place", &|| {
            window.location(Side::Right) == Location::local(&target)
        });
        assert!(!popup.is_mapped());
        assert_eq!(window.active(), Side::Right);
        assert_eq!(window.location(Side::Left), Location::local("/tmp"));
        // Escape closes the menu and returns focus to the panel.
        window.dispatch(Msg::SwitchActiveTo(Side::Right));
        window.panel(Side::Right).view().grab_focus();
        press(&["Alt_L+F1"]);
        let popup = window.places_popover_for(Side::Left);
        wait("the Places popup to open again", &|| popup.is_mapped());
        wait("a focused row in Places again", &|| focused_row().is_some());
        press(&["Escape"]);
        wait("the Places popup to close by Escape", &|| {
            !popup.is_mapped()
        });
        let focus = gtk::prelude::GtkWindowExt::focus(&window).unwrap();
        assert!(
            focus.is_ancestor(window.panel(Side::Left)) && !focus.is_ancestor(&popup),
            "focus returns to the left panel after Escape"
        );
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window.set_visible_panels("left");
        assert!(activate_trigger("<Alt>F2"));
        wait("the right Places popup to open", &|| {
            window.places_popover_for(Side::Right).is_mapped()
        });
        assert_eq!(window.active(), Side::Right);
        window.places_popover_for(Side::Right).popdown();
        window.set_visible_panels("both");
        crate::viewer::viewer_integration::toggle_panel_quick_view(&window, Side::Left);
        assert!(activate_trigger("<Alt>F1"));
        wait("the left Places popup to open", &|| {
            window.places_popover_for(Side::Left).is_mapped()
        });
        assert_eq!(
            crate::viewer::viewer_integration::quick_view_side(&window),
            None
        );
        window.places_popover_for(Side::Left).popdown();
        let configured = BTreeMap::from([
            ("nav.places-left".to_owned(), vec!["<Alt>F3".to_owned()]),
            ("nav.places-right".to_owned(), Vec::new()),
        ]);
        super::install(&window, &configured);
        assert!(!activate_trigger("<Alt>F1"));
        assert!(!activate_trigger("<Alt>F2"));
        assert!(activate_trigger("<Alt>F3"));
        wait("the left Places popup to open again", &|| {
            window.places_popover_for(Side::Left).is_mapped()
        });
        window.places_popover_for(Side::Left).popdown();
        window.close();
    }

    /// The `accel` attribute of the (non side-specific) menu item for
    /// `action`: `Err` if the menu has no such item.
    fn menu_item_accel(model: &gio::MenuModel, action: &str) -> Result<Option<String>, ()> {
        use gio::prelude::*;
        for index in 0..model.n_items() {
            if model
                .item_attribute_value(index, "action", None)
                .is_some_and(|value| value.str() == Some(action))
            {
                return Ok(model
                    .item_attribute_value(index, "accel", None)
                    .and_then(|value| value.str().map(str::to_owned)));
            }
            if model
                .item_attribute_value(index, "panel-side", None)
                .is_some()
            {
                continue;
            }
            for link in ["submenu", "section"] {
                if let Some(Ok(found)) = model
                    .item_link(index, link)
                    .map(|child| menu_item_accel(&child, action))
                {
                    return Ok(found);
                }
            }
        }
        Err(())
    }

    #[test]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    fn menu_accels_and_shortcuts_follow_live_keymap_changes() {
        use gio::prelude::*;
        use gtk::prelude::*;
        use gtk::subclass::prelude::ObjectSubclassIsExt;
        use lcmd_core::{AppState, Config, ConfigStore, Location};
        use std::{cell::RefCell, rc::Rc};

        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.menuacceltest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::current_dir()
            .unwrap()
            .join(format!("target/menu-accel-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let store = ConfigStore::open(Some(&directory)).unwrap();
        let window = crate::window::LcmdWindow::new(
            &app,
            AppState::new(Location::local(&directory), Location::local(&directory)),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: Config::default(),
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        // The application's own shortcuts. GTK's built-in
        // "gtk-window-menubar-accel" controller also lists F10, but it only
        // opens a GtkPopoverMenuBar, which this window does not have.
        let triggers = || {
            let mut triggers = Vec::new();
            let controllers = window.observe_controllers();
            for index in 0..controllers.n_items() {
                if let Some(controller) = controllers
                    .item(index)
                    .and_downcast::<gtk::ShortcutController>()
                    .filter(|controller| {
                        !controller
                            .name()
                            .is_some_and(|name| name.starts_with("gtk-"))
                    })
                {
                    for index in 0..controller.n_items() {
                        let shortcut = controller.item(index).and_downcast::<gtk::Shortcut>();
                        if let Some(trigger) = shortcut.and_then(|shortcut| shortcut.trigger()) {
                            triggers.push(trigger.to_string());
                        }
                    }
                }
            }
            triggers
        };
        let menu = || window.imp().main_menu_button.menu_model().unwrap();
        let accel = |action: &str| menu_item_accel(&menu(), action).expect("action is in the menu");
        let parsed = |key: &str| gtk::ShortcutTrigger::parse_string(key).unwrap().to_string();
        assert!(triggers().contains(&parsed("F9")));
        assert!(!triggers().contains(&parsed("F10")));
        assert!(triggers().contains(&parsed("<Control>question")));
        assert_eq!(accel("win.copy").as_deref(), Some("F5"));
        assert_eq!(accel("win.shortcuts").as_deref(), Some("<Control>question"));

        window
            .save_config_setting(
                "keymap.bindings",
                &BTreeMap::from([
                    (
                        "file.copy".to_owned(),
                        vec!["F12".to_owned(), "<Control>F12".to_owned()],
                    ),
                    ("file.view".to_owned(), Vec::<String>::new()),
                ]),
            )
            .unwrap();
        assert_eq!(accel("win.copy").as_deref(), Some("F12"));
        assert_eq!(accel("win.view"), None);
        assert!(triggers().contains(&parsed("F12")));
        assert!(triggers().contains(&parsed("<Control>F12")));
        assert!(!triggers().contains(&parsed("F5")));
        assert!(!triggers().contains(&parsed("F3")));
        window.close();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn function_key_bar_follows_live_keymap_changes() {
        use gio::prelude::*;
        use gtk::prelude::*;
        use lcmd_core::{AppState, Config, ConfigStore, Location};
        use std::{cell::RefCell, rc::Rc};

        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.fkeybartest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::current_dir()
            .unwrap()
            .join(format!("target/fkey-bar-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let store = ConfigStore::open(Some(&directory)).unwrap();
        let window = crate::window::LcmdWindow::new(
            &app,
            AppState::new(Location::local(&directory), Location::local(&directory)),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: Config::default(),
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        let buttons = || {
            let bar = window.function_key_bar().expect("function-key bar");
            let mut buttons = Vec::new();
            let mut child = bar.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                buttons.push(widget.downcast::<gtk::Button>().unwrap());
            }
            buttons
        };
        let labels = || {
            buttons()
                .iter()
                .map(|button| button.label().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let default_labels = [
            "F1 Help",
            "F2 Rename",
            "F3 View",
            "F4 Edit",
            "F5 Copy",
            "F6 Move",
            "F7 New folder",
            "F8 Delete",
            "F9 Menu",
        ];
        assert_eq!(labels(), default_labels);

        // Same save path as the Keyboard page of Preferences.
        window
            .save_config_setting(
                "keymap.bindings",
                &BTreeMap::from([("file.copy".to_owned(), vec!["F12".to_owned()])]),
            )
            .unwrap();
        let rebound = labels();
        assert!(!rebound.iter().any(|label| label.contains("Copy")));
        assert_eq!(rebound.len(), 8);
        assert!(!rebound.contains(&"F5 Copy".to_owned()));
        assert!(!rebound.contains(&"F12 Copy".to_owned()));

        // Another command on F5: the slot shows it and clicking runs it.
        window
            .save_config_setting(
                "keymap.bindings",
                &BTreeMap::from([
                    ("file.copy".to_owned(), vec!["F12".to_owned()]),
                    ("help.about".to_owned(), vec!["F5".to_owned()]),
                ]),
            )
            .unwrap();
        let labels_now = labels();
        assert!(
            labels_now.contains(&"F5 About".to_owned()),
            "{labels_now:?}"
        );
        let about = buttons()
            .into_iter()
            .find(|button| button.label().as_deref() == Some("F5 About"))
            .unwrap();
        assert_eq!(about.action_name().as_deref(), Some("win.about"));
        assert!(about.is_sensitive());
        let seen = Rc::new(std::cell::Cell::new(false));
        let observed = seen.clone();
        let action = window.lookup_action("about").expect("about action");
        let simple = action.downcast_ref::<gio::SimpleAction>().unwrap().clone();
        // Replace the handler by observing activation without opening a dialog.
        let handler = simple.connect_activate(move |_, _| observed.set(true));
        simple.set_enabled(true);
        about.emit_clicked();
        simple.disconnect(handler);
        assert!(seen.get(), "clicking the F5 slot did not run the command");

        window
            .save_config_setting("keymap.bindings", &BTreeMap::<String, Vec<String>>::new())
            .unwrap();
        assert_eq!(labels(), default_labels);
        window.close();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
