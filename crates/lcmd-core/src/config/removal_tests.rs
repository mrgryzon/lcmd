#![allow(clippy::field_reassign_with_default)]

use super::*;

fn owner_none(_: &Config, _: &str, _: &str) -> Option<String> {
    None
}

fn restore_with(
    removal: &Removal,
    config: &mut Config,
    owner: &dyn Fn(&Config, &str, &str) -> Option<String>,
) -> Restored {
    removal.restore(
        config,
        &RestoreContext {
            shortcut_owner: owner,
            same_command: &|a, b| a == b,
            free_name: &|name, taken| {
                let mut candidate = format!("{name} (restored)");
                let mut number = 2;
                while taken(&candidate) {
                    candidate = format!("{name} (restored {number})");
                    number += 1;
                }
                candidate
            },
        },
    )
}

fn restore(removal: &Removal, config: &mut Config) -> Restored {
    restore_with(removal, config, &owner_none)
}

fn bookmark(location: &str) -> BookmarkConfig {
    BookmarkConfig {
        location: location.to_owned(),
        label: String::new(),
    }
}

fn locations(config: &Config) -> Vec<&str> {
    config
        .places
        .bookmarks
        .iter()
        .map(|bookmark| bookmark.location.as_str())
        .collect()
}

#[test]
fn a_bookmark_comes_back_at_its_place_and_keeps_later_changes() {
    let mut config = Config::default();
    config.places.bookmarks = ["/a", "/b", "/c"].map(bookmark).to_vec();
    let removed = remove_bookmark(&mut config, 1).unwrap();
    assert_eq!(locations(&config), ["/a", "/c"]);
    config.places.bookmarks.push(bookmark("/d"));
    config.places.bookmarks[0].label = "A".to_owned();
    let restored = restore(&removed, &mut config);
    assert_eq!((restored.index, restored.notes), (1, Vec::new()));
    assert_eq!(locations(&config), ["/a", "/b", "/c", "/d"]);
    assert_eq!(config.places.bookmarks[0].label, "A");
}

#[test]
fn a_bookmark_added_again_is_not_doubled() {
    let mut config = Config::default();
    config.places.bookmarks = vec![bookmark("/a")];
    let removed = remove_bookmark(&mut config, 0).unwrap();
    config.places.bookmarks.push(bookmark("/a"));
    assert_eq!(restore(&removed, &mut config).notes, [Note::AlreadyThere]);
    assert_eq!(locations(&config), ["/a"]);
}

#[test]
fn two_removals_undone_newest_first_give_the_old_order() {
    let mut config = Config::default();
    config.places.bookmarks = ["/a", "/b", "/c"].map(bookmark).to_vec();
    let first = remove_bookmark(&mut config, 0).unwrap();
    let second = remove_bookmark(&mut config, 0).unwrap();
    restore(&second, &mut config);
    restore(&first, &mut config);
    assert_eq!(locations(&config), ["/a", "/b", "/c"]);
}

#[test]
fn a_shorter_list_gets_the_entry_at_its_end() {
    let mut config = Config::default();
    config.color_rules = ["*.a", "*.b", "*.c"]
        .map(|mask| ColorRuleConfig {
            mask: mask.to_owned(),
            ..ColorRuleConfig::default()
        })
        .to_vec();
    let removed = remove_color_rule(&mut config, 2).unwrap();
    config.color_rules.clear();
    assert_eq!(restore(&removed, &mut config).index, 0);
    assert_eq!(config.color_rules[0].mask, "*.c");
}

#[test]
fn a_launch_rule_and_a_toolbar_button_keep_their_places() {
    let mut config = Config::default();
    config.programs.rules = vec![LaunchRule::default(); 2];
    config.programs.rules[0].mask = "*.sh".to_owned();
    let rules = config.programs.rules.clone();
    let removed = remove_launch_rule(&mut config, 0).unwrap();
    restore(&removed, &mut config);
    assert_eq!(config.programs.rules, rules);

    let toolbar = config.toolbar.clone();
    let removed = remove_toolbar_button(&mut config, 2).unwrap();
    restore(&removed, &mut config);
    assert_eq!(config.toolbar, toolbar);
    let removed = remove_toolbar_button(&mut config, 2).unwrap();
    config.toolbar.push(toolbar[2].clone());
    assert_eq!(restore(&removed, &mut config).notes, [Note::AlreadyThere]);
    assert_eq!(config.toolbar.len(), toolbar.len());
}

#[test]
fn a_saved_pattern_whose_name_is_taken_gets_another() {
    let mut config = Config::default();
    let name = config.patterns.saved[0].name.clone();
    let count = config.patterns.saved.len();
    let removed = remove_saved_pattern(&mut config, 0).unwrap();
    config.patterns.saved.push(SavedPattern {
        name: name.clone(),
        ..SavedPattern::default()
    });
    let restored = restore(&removed, &mut config);
    assert_eq!(restored.name, format!("{name} (restored)"));
    assert_eq!(config.patterns.saved[0].name, restored.name);
    assert_eq!(config.patterns.saved.len(), count + 1);
    assert!(matches!(restored.notes[..], [Note::Renamed { .. }]));
}

fn keys(keys: &[&str]) -> Vec<String> {
    keys.iter().map(|key| (*key).to_owned()).collect()
}

#[test]
fn default_shortcuts_come_back_as_defaults() {
    let mut config = Config::default();
    let removed = remove_shortcuts(&mut config, "file.copy", &keys(&["F5"])).unwrap();
    assert_eq!(config.keymap.bindings["file.copy"], Vec::<String>::new());
    assert_eq!(restore(&removed, &mut config).notes, []);
    assert!(!config.keymap.bindings.contains_key("file.copy"));
    assert_eq!(remove_shortcuts(&mut config, "file.copy", &[]), None);
}

#[test]
fn a_taken_shortcut_is_left_to_its_new_command() {
    let mut config = Config::default();
    config
        .keymap
        .bindings
        .insert("file.copy".to_owned(), keys(&["F5", "F12"]));
    let removed = remove_shortcuts(&mut config, "file.copy", &keys(&["F5", "F12"])).unwrap();
    let owner = |_: &Config, _: &str, key: &str| (key == "F12").then(|| "Move".to_owned());
    let restored = restore_with(&removed, &mut config, &owner);
    assert_eq!(config.keymap.bindings["file.copy"], keys(&["F5"]));
    assert_eq!(
        restored.notes,
        [Note::ShortcutTaken {
            key: "F12".to_owned(),
            owner: "Move".to_owned()
        }]
    );
}

#[test]
fn shortcuts_given_meanwhile_are_kept() {
    let mut config = Config::default();
    let removed = remove_shortcuts(&mut config, "file.copy", &keys(&["F5"])).unwrap();
    config
        .keymap
        .bindings
        .insert("file.copy".to_owned(), keys(&["F11"]));
    assert_eq!(
        restore(&removed, &mut config).notes,
        [Note::ShortcutsChanged]
    );
    assert_eq!(config.keymap.bindings["file.copy"], keys(&["F11"]));
}

fn command(id: &str) -> UserCommandConfig {
    UserCommandConfig {
        id: id.to_owned(),
        title: id.to_uppercase(),
        ..UserCommandConfig::default()
    }
}

#[test]
fn a_user_command_keeps_its_references_and_loses_a_taken_key() {
    let mut config = Config::default();
    config.user_commands = vec![command("a"), command("b")];
    config.toolbar.push("user.a".to_owned());
    config
        .keymap
        .bindings
        .insert("user.a".to_owned(), keys(&["<Control>e"]));
    let before = config.clone();
    let removed = remove_user_command(&mut config, 0).unwrap();
    assert_eq!(config.keymap.bindings, before.keymap.bindings);
    assert_eq!(config.toolbar, before.toolbar);
    restore(&removed, &mut config);
    assert_eq!(config, before);

    let removed = remove_user_command(&mut config, 0).unwrap();
    let owner = |_: &Config, _: &str, _: &str| Some("Edit".to_owned());
    let restored = restore_with(&removed, &mut config, &owner);
    assert!(matches!(restored.notes[..], [Note::ShortcutTaken { .. }]));
    assert_eq!(config.keymap.bindings["user.a"], Vec::<String>::new());
    assert_eq!(config.user_commands, before.user_commands);
}

#[test]
fn a_user_command_whose_id_is_taken_comes_back_under_another() {
    let mut config = Config::default();
    config.user_commands = vec![command("a")];
    let removed = remove_user_command(&mut config, 0).unwrap();
    config.user_commands.push(command("a"));
    let restored = restore(&removed, &mut config);
    assert_ne!(restored.name, "a");
    assert_eq!(config.user_commands[0].id, restored.name);
    assert_eq!(config.user_commands[1], command("a"));
    assert!(matches!(
        restored.notes[..],
        [Note::NewId { .. }, Note::SameName(_)]
    ));
}

fn mode(id: &str, name: &str) -> ViewModeConfig {
    ViewModeConfig {
        id: id.to_owned(),
        name: name.to_owned(),
        ..ViewModeConfig::default()
    }
}

#[test]
fn a_view_mode_comes_back_under_a_free_id() {
    let mut config = Config::default();
    config.view_modes.push(mode("custom-1", "Mine"));
    let before = config.view_modes.clone();
    let removed = remove_view_mode(&mut config, "custom-1").unwrap();
    restore(&removed, &mut config);
    assert_eq!(config.view_modes, before);

    let removed = remove_view_mode(&mut config, "custom-1").unwrap();
    config.view_modes.push(mode("custom-1", "Other"));
    let restored = restore(&removed, &mut config);
    assert_eq!(restored.name, "custom-2");
    assert_eq!(config.view_modes[1].name, "Mine");
    assert_eq!(config.view_modes[2].name, "Other");
}

#[test]
fn a_custom_column_comes_back_into_its_views() {
    let mut config = Config::default();
    config.custom_columns = vec![CustomColumnConfig {
        id: "owner".to_owned(),
        title: "Owner".to_owned(),
        ..CustomColumnConfig::default()
    }];
    let shown = ColumnConfig {
        id: custom_column_view_id("owner"),
        width: 77,
        ..ColumnConfig::default()
    };
    config.view_modes[0].columns.insert(1, shown);
    let before = config.clone();
    let removed = remove_custom_column(&mut config, 0).unwrap();
    assert_eq!(removed.keys(), ["view_modes", "custom_columns"]);
    assert_eq!(
        config.view_modes[0].columns.len(),
        before.view_modes[0].columns.len() - 1
    );
    // A width changed meanwhile stays.
    config.view_modes[0].columns[0].width = 123;
    restore(&removed, &mut config);
    assert_eq!(
        config.view_modes[0].columns[1],
        before.view_modes[0].columns[1]
    );
    assert_eq!(config.view_modes[0].columns[0].width, 123);
    assert_eq!(config.custom_columns, before.custom_columns);

    let removed = remove_custom_column(&mut config, 0).unwrap();
    config.custom_columns = before.custom_columns.clone();
    let restored = restore(&removed, &mut config);
    assert_ne!(restored.name, "owner");
    let view_id = custom_column_view_id(&restored.name);
    assert_eq!(config.view_modes[0].columns[1].id, view_id);
}

#[test]
fn presets_and_scripts_come_back_at_their_places() {
    let mut config = Config::default();
    let script = |name: &str| RenameScript {
        name: name.to_owned(),
        source: "name".to_owned(),
        ..RenameScript::default()
    };
    config.rename.scripts = vec![script("one"), script("two")];
    config.rename.presets = vec![RenamePreset {
        name: "p".to_owned(),
        script_name: Some("one".to_owned()),
        ..RenamePreset::default()
    }];
    let before = config.rename.clone();
    let removed = remove_rename_script(&mut config, "one").unwrap();
    restore(&removed, &mut config);
    assert_eq!(config.rename, before);
    let removed = remove_rename_preset(&mut config, "p").unwrap();
    restore(&removed, &mut config);
    assert_eq!(config.rename, before);
}

#[test]
fn a_network_location_comes_back_whole() {
    let mut config = Config::default();
    let location = |id: &str| NetworkLocation {
        id: id.to_owned(),
        uri: format!("sftp://{id}.example/"),
        trusted_certificate: Some("abc".to_owned()),
        ..NetworkLocation::default()
    };
    config.network.locations = vec![location("a"), location("b")];
    let before = config.network.locations.clone();
    let removed = remove_network_location(&mut config, "a").unwrap();
    assert_eq!(config.network.locations.len(), 1);
    restore(&removed, &mut config);
    assert_eq!(config.network.locations, before);
}
