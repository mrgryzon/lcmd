use super::*;
use std::collections::HashSet;

#[test]
fn catalog_and_registry_agree_and_have_unique_action_targets() {
    // The whole catalog, with what only Windows offers.
    offer_update_check_for_test();
    offer_system_menu_for_test();
    let registry = registry();
    let mut actions = HashSet::new();
    assert_eq!(
        registry.iter().count(),
        COMMANDS.len() + SHORTCUT_ONLY.len()
    );
    for command in COMMANDS {
        assert!(registry.get(command.id).is_some());
        assert!(
            actions.insert((command.action, command.target())),
            "duplicate action {}",
            command.action
        );
        assert_eq!(resolve(command.id).unwrap().action, command.action);
    }
}

#[test]
fn no_default_accelerator_is_shared_between_commands() {
    // One meaning per key in each group of commands that are active together.
    let mut seen = Vec::<(&str, lcmd_core::Accelerator, String)>::new();
    for command in registry().iter() {
        for key in &command.default_accels {
            let parsed = lcmd_core::Accelerator::parse(key)
                .unwrap_or_else(|error| panic!("{key}: {error:?}"));
            let scope = shortcut_scope(&command.id);
            if let Some((.., other)) = seen
                .iter()
                .find(|(of, known, _)| *of == scope && *known == parsed)
            {
                panic!("{key} is the default of {other} and {}", command.id);
            }
            seen.push((scope, parsed, command.id.clone()));
        }
    }
}

#[test]
fn places_in_active_panel_takes_ctrl_d_and_bookmarks_move() {
    let registry = registry();
    let places = registry.get("nav.places-active").unwrap();
    assert_eq!(places.title, "Places in active panel");
    assert_eq!(places.default_accels, ["<Control>d"]);
    let bookmark = registry.get("nav.bookmark-add").unwrap();
    assert_eq!(bookmark.default_accels, ["<Control><Shift>d"]);
    assert_eq!(
        places.category,
        registry.get("nav.places-left").unwrap().category
    );
}

#[test]
fn desktop_colliding_defaults_have_an_alternative() {
    let registry = registry();
    for (id, keys) in [
        ("nav.places-left", ["<Alt>F1", "<Control>bracketleft"]),
        ("nav.places-right", ["<Alt>F2", "<Control>bracketright"]),
        ("file.search", ["<Alt>F7", "<Control><Shift>f"]),
        ("file.pack", ["<Alt>F5", "<Alt><Shift>F5"]),
        ("file.unpack", ["<Alt>F9", "<Control><Shift>F9"]),
    ] {
        assert_eq!(registry.get(id).unwrap().default_accels, keys, "{id}");
    }
    // Pack's is not Ctrl+Shift+F5, which belongs to "Create link…", and no
    // other command has it.
    let users: Vec<_> = registry
        .iter()
        .filter(|command| {
            command
                .default_accels
                .iter()
                .any(|key| key == "<Alt><Shift>F5")
        })
        .map(|command| command.id.clone())
        .collect();
    assert_eq!(users, ["file.pack"]);
    // It steps back for a command the user gave it to; Alt+F5 stays.
    let taken = std::collections::BTreeMap::from([(
        "file.link".to_owned(),
        vec!["<Shift><Alt>F5".to_owned()],
    )]);
    assert_eq!(effective_accels(&taken)["file.pack"], ["<Alt>F5"]);
    assert_eq!(
        registry.get("file.link").unwrap().default_accels,
        ["<Control><Shift>F5"]
    );
    // A customised keymap replaces both defaults; others keep both.
    let configured =
        std::collections::BTreeMap::from([("file.search".to_owned(), vec!["<Alt>F3".to_owned()])]);
    let effective = effective_accels(&configured);
    assert_eq!(effective["file.pack"], ["<Alt>F5", "<Alt><Shift>F5"]);
    assert_eq!(effective["file.search"], ["<Alt>F3"]);
    assert_eq!(effective["file.unpack"], ["<Alt>F9", "<Control><Shift>F9"]);
    assert_eq!(
        primary_accel("file.unpack", &effective).as_deref(),
        Some("<Alt>F9")
    );
}

#[test]
fn defaults_map_to_expected_actions_without_conflating_searches() {
    for (id, action) in [
        ("help.contents", "help"),
        ("show.main-menu", "main-menu"),
        ("help.shortcuts", "shortcuts"),
        ("back", "history-back"),
        ("forward", "history-forward"),
        ("up", "parent"),
        ("home", "home-directory"),
        ("refresh", "refresh"),
        ("new-tab", "new-tab"),
        ("file.view", "view"),
        ("panel.quick-view", "quick-view"),
        ("file.edit", "external-editor"),
        ("file.copy", "copy"),
        ("file.move", "move"),
        ("file.mkdir", "mkdir"),
        ("file.delete", "delete"),
    ] {
        assert_eq!(resolve(id).unwrap().action, action);
    }
    // One Rename command: F2 and Shift+F6; the old ids resolve to it.
    for old in ["file.rename-inline", "rename-inline", "file.rename"] {
        assert_eq!(resolve(old).unwrap().id, "file.rename", "{old}");
    }
    assert_eq!(resolve("file.rename").unwrap().action, "rename");
    assert!(COMMANDS.iter().all(|c| c.action != "rename-inline"));
    assert!(registry().get("file.rename-inline").is_none());
    assert_eq!(
        registry().get("file.rename").unwrap().default_accels,
        ["F2", "<Shift>F6"]
    );
    let effective = effective_accels(&std::collections::BTreeMap::new());
    assert_eq!(
        primary_accel("file.rename", &effective).as_deref(),
        Some("F2")
    );
    assert_eq!(resolve("file.search").unwrap().action, "file-search");
    assert_eq!(resolve("file.disk-usage").unwrap().action, "disk-usage");
    assert_eq!(
        registry().get("file.disk-usage").unwrap().default_accels,
        ["<Alt><Shift>F7"]
    );
    assert_eq!(resolve("panel.branch-view").unwrap().action, "branch-view");
    assert_eq!(resolve("panel.quick-search").unwrap().action, "search");
    let config = Config::default();
    assert!(config.toolbar.contains(&"panel.quick-search".to_owned()));
    assert_eq!(config.button_bar.first().unwrap(), "help.contents");
    assert_eq!(config.button_bar.last().unwrap(), "show.main-menu");
    let registry = registry();
    assert_eq!(registry.get("file.view").unwrap().default_accels, ["F3"]);
    assert_eq!(
        registry.get("panel.quick-view").unwrap().default_accels,
        ["<Ctrl>q"]
    );
    assert_eq!(
        registry.get("panel.branch-view").unwrap().default_accels,
        ["<Ctrl>b"]
    );
    assert_eq!(
        registry.get("help.contents").unwrap().default_accels,
        ["F1"]
    );
    assert_eq!(
        registry.get("help.shortcuts").unwrap().default_accels,
        ["<Control>question"]
    );
    assert_eq!(
        registry.get("show.main-menu").unwrap().default_accels,
        ["F9"]
    );
    assert_eq!(
        registry
            .get("panel.toggle-terminal")
            .unwrap()
            .default_accels,
        ["<Control>grave"]
    );
    assert_eq!(
        registry.get("panel.toggle-shell").unwrap().default_accels,
        ["<Control>o"]
    );
    assert_eq!(
        registry
            .get("panel.focus-command-line")
            .unwrap()
            .default_accels,
        ["<Control>e"]
    );
}

#[test]
fn compare_commands_have_their_actions_and_keys() {
    for (id, action, keys) in [
        ("file.compare", "compare", Vec::<&str>::new()),
        ("panel.compare-dirs", "compare-dirs", vec!["<Shift>F2"]),
    ] {
        assert_eq!(resolve(id).unwrap().action, action);
        assert_eq!(resolve(id).unwrap().category(), "Search and compare");
        assert_eq!(registry().get(id).unwrap().default_accels, keys, "{id}");
    }
}

#[test]
fn quick_commands_have_their_actions_and_keys() {
    for (id, action, keys) in [
        ("file.new", "new-file", vec!["<Shift>F4"]),
        ("file.link", "link", vec!["<Control><Shift>F5"]),
        (
            "clipboard.copy-paths",
            "copy-paths",
            vec!["<Control><Shift>c"],
        ),
        (
            "clipboard.copy-names",
            "copy-names",
            vec!["<Control><Alt>c"],
        ),
        // No default shortcut: both open a dialog and are rarely repeated.
        ("clipboard.copy-file-list", "copy-file-list", vec![]),
        ("selection.save-file-list", "save-file-list", vec![]),
    ] {
        assert_eq!(resolve(id).unwrap().action, action);
        assert_eq!(registry().get(id).unwrap().default_accels, keys, "{id}");
    }
}

#[test]
fn copy_here_is_shift_f5_and_link_keeps_control_shift_f5() {
    let command = resolve("file.copy-here").unwrap();
    assert_eq!(command.action, "copy-here");
    assert_eq!(command.title(), "Copy here");
    assert_eq!(command.category(), "File operations");
    assert_eq!(
        registry().get("file.copy-here").unwrap().default_accels,
        ["<Shift>F5"]
    );
    assert_eq!(
        registry().get("file.link").unwrap().default_accels,
        ["<Control><Shift>F5"]
    );
    assert_eq!(registry().get("file.copy").unwrap().default_accels, ["F5"]);
    // No other command starts on Shift+F5.
    let users: Vec<_> = registry()
        .iter()
        .filter(|command| {
            command
                .default_accels
                .iter()
                .any(|accel| accel == "<Shift>F5")
        })
        .map(|command| command.id.clone())
        .collect();
    assert_eq!(users, ["file.copy-here"]);
}

#[test]
fn thumbnail_size_commands_have_their_actions_and_keys() {
    for (id, action, keys) in [
        (
            "panel.thumbnails-larger",
            "thumbnails-larger",
            vec!["<Control>plus", "<Control>equal", "<Control>KP_Add"],
        ),
        (
            "panel.thumbnails-smaller",
            "thumbnails-smaller",
            vec!["<Control>minus", "<Control>KP_Subtract"],
        ),
        (
            "panel.thumbnails-reset",
            "thumbnails-reset",
            vec!["<Control>slash", "<Control>KP_Divide"],
        ),
    ] {
        assert_eq!(resolve(id).unwrap().action, action);
        assert_eq!(registry().get(id).unwrap().default_accels, keys, "{id}");
    }
    // The keypad plus and minus alone still mark and unmark by mask.
    let registry = registry();
    assert_eq!(
        registry.get("selection.mark-mask").unwrap().default_accels,
        ["KP_Add"]
    );
    assert_eq!(
        registry
            .get("selection.unmark-mask")
            .unwrap()
            .default_accels,
        ["KP_Subtract"]
    );
}

#[test]
fn browse_inside_is_a_rebindable_command_with_the_old_key() {
    let command = resolve("file.browse-inside").unwrap();
    assert_eq!(command.action, "enter-archive");
    assert_eq!(command.title(), "Browse inside");
    assert_eq!(command.icon, "folder-open-symbolic");
    assert_eq!(
        registry().get("file.browse-inside").unwrap().default_accels,
        ["<Control>Page_Down"]
    );
    // Rebinding replaces the default; the window action is installed from the
    // effective keymap, not from a fixed key.
    let configured = effective_accels(&std::collections::BTreeMap::from([(
        "file.browse-inside".to_owned(),
        vec!["<Alt>j".to_owned()],
    )]));
    assert_eq!(configured["file.browse-inside"], ["<Alt>j"]);
}

#[test]
fn context_menu_command_has_menu_key_and_shift_f10() {
    let command = resolve("panel.context-menu").unwrap();
    assert_eq!(command.action, "context-menu");
    assert_eq!(
        registry().get("panel.context-menu").unwrap().default_accels,
        ["Menu", "<Shift>F10"]
    );
}

#[test]
fn default_keymap_has_no_f10_menu_binding() {
    let registry = registry();
    for command in registry.iter() {
        assert!(
            !command.default_accels.iter().any(|key| key == "F10"),
            "{} is bound to F10",
            command.id
        );
    }
    let effective = effective_accels(&std::collections::BTreeMap::new());
    assert_eq!(effective["show.main-menu"], ["F9"]);
}

#[test]
fn every_command_has_a_known_category() {
    for command in registry().iter() {
        assert!(
            CATEGORIES.contains(&command.category.as_str()),
            "{} has unknown category {}",
            command.id,
            command.category
        );
    }
    for category in CATEGORIES {
        assert!(
            registry()
                .iter()
                .any(|command| command.category == *category),
            "empty category {category}"
        );
    }
}

#[test]
fn registry_lists_commands_grouped_by_category_in_logical_order() {
    let registry = registry();
    let ids: Vec<_> = registry.iter().map(|command| command.id.as_str()).collect();
    let position = |id: &str| ids.iter().position(|known| *known == id).unwrap();
    assert!(position("file.copy") < position("file.move"));
    assert!(position("file.move") < position("file.delete-permanent"));
    assert!(position("file.delete-permanent") < position("clipboard.copy"));
    assert!(position("nav.edit-path") < position("nav.places-left"));
    assert!(position("nav.places-right") < position("nav.places-active"));
    assert!(position("nav.places-active") < position("nav.bookmark-add"));
    assert!(position("nav.bookmark-add") < position("panel.new-tab"));
    assert_eq!(ids.last(), Some(&"app.quit"));
    let mut seen = Vec::new();
    for command in registry.iter() {
        if seen.last() != Some(&command.category) {
            assert!(
                !seen.contains(&command.category),
                "category {} is split",
                command.category
            );
            seen.push(command.category.clone());
        }
    }
    assert_eq!(seen, CATEGORIES);
}

#[test]
fn shortcuts_screen_key_is_bound_and_configurable() {
    let effective = effective_accels(&std::collections::BTreeMap::new());
    assert_eq!(
        primary_accel("help.shortcuts", &effective).as_deref(),
        Some("<Control>question")
    );
    let configured =
        std::collections::BTreeMap::from([("help.shortcuts".to_owned(), vec!["F12".to_owned()])]);
    assert_eq!(
        primary_accel("help.shortcuts", &effective_accels(&configured)).as_deref(),
        Some("F12")
    );
}

#[test]
fn menu_accel_helper_picks_the_first_binding() {
    let configured = std::collections::BTreeMap::from([
        (
            "file.copy".to_owned(),
            vec!["F12".to_owned(), "<Control>F12".to_owned()],
        ),
        ("file.view".to_owned(), Vec::new()),
    ]);
    let effective = effective_accels(&configured);
    assert_eq!(
        primary_accel("file.copy", &effective).as_deref(),
        Some("F12")
    );
    assert_eq!(primary_accel("file.view", &effective), None);
    assert_eq!(primary_accel("help.about", &effective), None);
    assert_eq!(
        primary_accel("file.move", &effective).as_deref(),
        Some("F6")
    );
}

fn slot_ids(bindings: &[(&str, &[&str])]) -> Vec<Option<&'static str>> {
    let configured = bindings
        .iter()
        .map(|(id, keys)| {
            (
                (*id).to_owned(),
                keys.iter().map(|key| (*key).to_owned()).collect(),
            )
        })
        .collect();
    function_key_slots(&configured)
        .into_iter()
        .map(|slot| slot.map(|command| command.builtin().expect("built-in command").id))
        .collect()
}

#[test]
fn default_function_key_slots_match_the_classic_bar() {
    assert_eq!(
        slot_ids(&[]),
        [
            Some("help.contents"),
            Some("file.rename"),
            Some("file.view"),
            Some("file.edit"),
            Some("file.copy"),
            Some("file.move"),
            Some("file.mkdir"),
            Some("file.delete"),
            Some("show.main-menu"),
            None,
        ]
    );
    let labels: Vec<_> = function_key_slots(&std::collections::BTreeMap::new())
        .into_iter()
        .flatten()
        .map(|command| command.short_title())
        .collect();
    assert_eq!(
        labels,
        [
            "Help",
            "Rename",
            "View",
            "Edit",
            "Copy",
            "Move",
            "New folder",
            "Delete",
            "Menu"
        ]
    );
}

#[test]
fn rebinding_a_command_vacates_its_slot_without_adding_one() {
    let slots = slot_ids(&[("file.copy", &["F12"])]);
    assert_eq!(slots[4], None);
    assert_eq!(slots.iter().flatten().count(), 8);
    assert!(!slots.contains(&Some("file.copy")));
}

#[test]
fn binding_a_key_to_another_command_shows_that_command() {
    let slots = slot_ids(&[
        ("help.about", &["F2"]),
        ("file.rename", &[]),
        ("file.copy", &[]),
    ]);
    assert_eq!(slots[1], Some("help.about"));
    assert_eq!(slots[4], None);
    let slots = slot_ids(&[("help.about", &["F10", "<Control>F10"])]);
    assert_eq!(slots[9], Some("help.about"));
    assert_eq!(resolve("help.about").unwrap().short_title(), "About");
}

#[test]
fn conflicting_function_key_bindings_pick_the_first_in_registry_order() {
    // file.copy is registered before help.about (File operations first).
    let slots = slot_ids(&[("help.about", &["F5"])]);
    assert_eq!(slots[4], Some("file.copy"));
    // Modified keys and non-slot keys never occupy a slot.
    let slots = slot_ids(&[("help.about", &["<Control>F2", "F11", "F0", "F01"])]);
    assert_eq!(slots[1], Some("file.rename"));
    assert!(!slots.contains(&Some("help.about")));
}

#[test]
fn viewer_toggle_formatted_command_has_key_5_and_follows_the_keymap() {
    let registry = registry();
    let command = registry.get("viewer.toggle-formatted").unwrap();
    assert_eq!(command.default_accels, ["5"]);
    assert_eq!(
        command.category,
        registry.get("file.view").unwrap().category
    );
    assert_eq!(
        shortcut_only_bindings(
            "viewer.toggle-formatted",
            &std::collections::BTreeMap::new()
        ),
        ["5"]
    );
    let configured = std::collections::BTreeMap::from([(
        "viewer.toggle-formatted".to_owned(),
        vec!["<Alt>f".to_owned()],
    )]);
    assert_eq!(
        shortcut_only_bindings("viewer.toggle-formatted", &configured),
        ["<Alt>f"]
    );
}

#[test]
fn viewer_step_commands_have_two_default_keys_and_follow_the_keymap() {
    let registry = registry();
    for (id, keys) in [
        ("viewer.next-file", ["n", "<Alt>Page_Down"]),
        ("viewer.previous-file", ["p", "<Alt>Page_Up"]),
    ] {
        assert_eq!(registry.get(id).unwrap().default_accels, keys, "{id}");
        assert_eq!(
            shortcut_only_bindings(id, &std::collections::BTreeMap::new()),
            keys,
            "{id}"
        );
    }
    let configured = std::collections::BTreeMap::from([
        ("viewer.next-file".to_owned(), vec!["<Alt>n".to_owned()]),
        ("viewer.previous-file".to_owned(), Vec::new()),
    ]);
    assert_eq!(
        shortcut_only_bindings("viewer.next-file", &configured),
        ["<Alt>n"]
    );
    assert_eq!(
        shortcut_only_bindings("viewer.previous-file", &configured),
        Vec::<String>::new()
    );
    assert_eq!(
        shortcut_only_bindings("no.such-command", &configured),
        Vec::<String>::new()
    );
    // They are plain registry commands for the keyboard editor and the
    // Shortcuts screen, in the category of the viewer commands.
    assert_eq!(
        registry.get("viewer.next-file").unwrap().category,
        registry.get("file.view").unwrap().category
    );
}

#[test]
fn built_in_ids_never_look_like_run_time_ids() {
    for command in COMMANDS {
        assert!(!lcmd_core::is_dynamic_id(command.id), "{}", command.id);
    }
    for (id, ..) in SHORTCUT_ONLY {
        assert!(!lcmd_core::is_dynamic_id(id), "{id}");
    }
    // The default category is not a built-in one: it exists only while a
    // command uses it.
    assert!(!CATEGORIES.contains(&lcmd_core::DEFAULT_DYNAMIC_CATEGORY));
}

#[test]
fn run_time_commands_join_the_registry_and_leave_it() {
    let built_in = registry().iter().count();
    crate::dynamic_commands::add(
        DynamicCommand::new("user.one", "One")
            .with_category("Tabs")
            .with_default_accel("<Control><Alt>1"),
    )
    .unwrap();
    crate::dynamic_commands::add(DynamicCommand::new("plugin.two", "Two").with_category("Mine"))
        .unwrap();
    crate::dynamic_commands::add(DynamicCommand::new("user.three", "Three")).unwrap();

    let registry = registry();
    assert_eq!(registry.iter().count(), built_in + 3);
    let ids: Vec<_> = registry.iter().map(|command| command.id.as_str()).collect();
    let position = |id| ids.iter().position(|known| *known == id).unwrap();
    // Within its category after the built-in commands; a category of its own
    // after all built-in ones.
    let specs: Vec<_> = registry.iter().collect();
    let last_tab = specs
        .iter()
        .rposition(|command| command.category == "Tabs" && !command.id.starts_with("user."))
        .unwrap();
    assert_eq!(position("user.one"), last_tab + 1);
    assert!(position("plugin.two") < position("user.three"));
    assert!(position("user.three") > last_tab);
    assert_eq!(registry.get("user.one").unwrap().title, "One");
    assert_eq!(registry.get("plugin.two").unwrap().category, "Mine");
    assert_eq!(
        registry.get("user.three").unwrap().category,
        gettext("User commands")
    );

    // Accelerators: the default, unless the configuration says otherwise.
    let none = std::collections::BTreeMap::new();
    assert_eq!(
        effective_accels(&none)["user.one"],
        ["<Control><Alt>1".to_owned()]
    );
    assert!(!effective_accels(&none).contains_key("user.three"));
    let configured = std::collections::BTreeMap::from([
        ("user.one".to_owned(), Vec::new()),
        ("user.three".to_owned(), vec!["F10".to_owned()]),
        ("user.gone".to_owned(), vec!["F9".to_owned()]),
    ]);
    let effective = effective_accels(&configured);
    assert!(!effective.contains_key("user.one"), "unbound by the user");
    assert!(
        !effective.contains_key("user.gone"),
        "not registered: not live"
    );
    assert_eq!(effective["user.three"], ["F10".to_owned()]);

    // The function-key bar takes a run-time command bound to a plain F-key.
    let slots = function_key_slots(&configured);
    assert_eq!(slots[9].as_ref().map(CommandRef::id), Some("user.three"));
    assert_eq!(slots[9].as_ref().unwrap().short_title(), "Three");

    // lookup finds both kinds; resolve only the built-in ones.
    assert!(lookup("user.one").unwrap().is_dynamic());
    assert!(!lookup("file.copy").unwrap().is_dynamic());
    assert!(resolve("user.one").is_none());
    assert_eq!(lookup("user.one").unwrap().action(), DYNAMIC_ACTION);
    assert_eq!(
        lookup("user.one").unwrap().target().as_deref(),
        Some("user.one")
    );

    crate::dynamic_commands::update(DynamicCommand::new("user.one", "Uno")).unwrap();
    assert_eq!(lookup("user.one").unwrap().title(), "Uno");
    for id in ["user.one", "plugin.two", "user.three"] {
        assert!(crate::dynamic_commands::remove(id));
    }
    assert_eq!(super::registry().iter().count(), built_in);
    assert!(lookup("user.one").is_none());
    // The configuration is not touched: the key comes back with the id.
    crate::dynamic_commands::add(DynamicCommand::new("user.three", "Three")).unwrap();
    assert_eq!(
        effective_accels(&configured)["user.three"],
        ["F10".to_owned()]
    );
    assert!(crate::dynamic_commands::remove("user.three"));
}

#[test]
fn preferences_has_control_comma_unless_the_user_uses_it() {
    let comma = vec!["<Control>comma".to_owned()];
    assert_eq!(
        registry().get("help.preferences").unwrap().default_accels,
        comma
    );
    let none = std::collections::BTreeMap::new();
    assert_eq!(effective_accels(&none)["help.preferences"], comma);
    // The user's own shortcut wins, however the modifier is spelled.
    let own = std::collections::BTreeMap::from([(
        "file.search".to_owned(),
        vec!["<Ctrl>comma".to_owned()],
    )]);
    let effective = effective_accels(&own);
    assert!(!effective.contains_key("help.preferences"));
    assert_eq!(effective["file.search"], ["<Ctrl>comma"]);
    // A key of the Synchronize window's own group is another meaning.
    let elsewhere = std::collections::BTreeMap::from([(
        "sync.run".to_owned(),
        vec!["<Control>comma".to_owned()],
    )]);
    assert_eq!(effective_accels(&elsewhere)["help.preferences"], comma);
    // Bound by the user to Preferences: theirs, as for every command.
    let moved = std::collections::BTreeMap::from([("help.preferences".to_owned(), Vec::new())]);
    assert!(!effective_accels(&moved).contains_key("help.preferences"));
}

/// The toolbar's "View mode" button offers every view mode there is (the
/// thumbnails were left out of it).
#[test]
fn view_mode_button_offers_every_view() {
    let views: Vec<&str> = COMMANDS
        .iter()
        .map(|command| command.id)
        .filter(|id| id.starts_with("panel.view-"))
        .collect();
    assert_eq!(VIEW_MODE_COMMANDS.to_vec(), views);
}

#[cfg(not(windows))]
#[test]
fn the_system_menu_is_a_command_only_where_there_is_one() {
    let listed = || registry().get("panel.system-menu").is_some();
    assert!(!listed());
    offer_system_menu_for_test();
    assert!(listed());
}

#[cfg(not(windows))]
#[test]
fn the_update_check_is_a_command_only_where_it_is_offered() {
    let listed = || registry().get("help.check-updates").is_some();
    assert!(!listed());
    offer_update_check_for_test();
    assert!(listed());
}
