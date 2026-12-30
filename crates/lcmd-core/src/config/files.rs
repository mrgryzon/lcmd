//! Which file of the configuration folder holds which setting.
//!
//! The application keeps one [`Config`](super::Config) in memory; on disk it
//! is split over several small files so that users can back up and share the
//! part they care about (their "dot files"):
//!
//! | File | Holds |
//! |---|---|
//! | `settings.toml` | universal behaviour: shortcuts, toolbar, view modes, colour rules, columns, rename presets |
//! | `desktop.toml` | depends on the OS or desktop: terminal and editor commands, associations, fonts, icon themes, notifications |
//! | `machine.toml` | this computer: bookmarks, network locations, buffer sizes and limits |
//! | `secrets.toml` | encrypted passwords of saved network locations and of plugins |
//! | `state.toml` (state folder) | what the app remembers: last dialog choices, panel ratio |
//!
//! [`SECTIONS`] is the one table that decides the file of every key. To add a
//! setting, put its section (or, for a section that mixes categories, its
//! field) in the table; a test fails for a key without an entry.

use std::collections::BTreeMap;

use toml::{Table, Value};

use super::plugin_settings;

/// The files the configuration is split over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConfigFile {
    /// Universal settings, safe to share between computers.
    Settings,
    /// Settings that depend on the operating system or desktop environment.
    Desktop,
    /// Settings of this computer only.
    Machine,
    /// Encrypted passwords; never shared.
    Secrets,
    /// Remembered values (in the state folder); safe to delete.
    State,
}

impl ConfigFile {
    /// Every file, in the order they are read.
    pub const ALL: [Self; 5] = [
        Self::Settings,
        Self::Desktop,
        Self::Machine,
        Self::Secrets,
        Self::State,
    ];

    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Settings => "settings.toml",
            Self::Desktop => "desktop.toml",
            Self::Machine => "machine.toml",
            Self::Secrets => "secrets.toml",
            Self::State => "state.toml",
        }
    }

    /// The comment at the top of the file.
    #[must_use]
    pub const fn header(self) -> &'static str {
        match self {
            Self::Settings => {
                "# lcmd settings that are the same on every computer: shortcuts, toolbar,\n\
                 # view modes, color rules, columns and behavior.\n\
                 # Safe to back up and to share between computers.\n"
            }
            Self::Desktop => {
                "# lcmd settings that depend on the operating system or desktop: terminal and\n\
                 # editor commands, associations, fonts and notifications.\n\
                 # Safe to back up; share it only between similar systems.\n"
            }
            Self::Machine => {
                "# lcmd settings of this computer: bookmarks, network locations, buffer sizes\n\
                 # and limits. Back it up, but do not share it with other computers.\n"
            }
            Self::Secrets => {
                "# lcmd passwords of saved network locations and of plugins, encrypted with\n\
                 # the key in credentials.key. Private: never share or publish this file.\n"
            }
            Self::State => {
                "# lcmd remembered values (last dialog choices, panel sizes).\n\
                 # Changed by the program, not by you; safe to delete.\n"
            }
        }
    }
}

/// The category of one top-level key of the configuration.
pub struct Section {
    pub name: &'static str,
    /// The file of the whole section, and of its fields not listed below.
    pub file: ConfigFile,
    /// Fields that go to another file (or, in a mixed section, every field):
    /// when this is not empty every field of the section needs an entry.
    pub fields: &'static [(&'static str, ConfigFile)],
}

use ConfigFile::{Desktop, Machine, Settings, State};

const fn whole(name: &'static str, file: ConfigFile) -> Section {
    Section {
        name,
        file,
        fields: &[],
    }
}

/// The table of categories. Keys not listed (unknown, from a newer version)
/// go to `settings.toml`.
pub const SECTIONS: &[Section] = &[
    Section {
        name: "general",
        file: Settings,
        fields: &[
            ("editor_cmd", Desktop),
            ("confirm_delete", Settings),
            ("use_trash", Settings),
            ("show_hidden", Settings),
            ("show_parent_entry", Settings),
            ("size_units", Settings),
            ("date_format", Settings),
            ("extension_display", Settings),
            ("quick_filter_mode", Settings),
            ("space_moves_cursor", Settings),
            ("space_action", Settings),
            ("right_click", Desktop),
            ("notifications", Desktop),
            ("own_file_manager_dbus", Desktop),
            ("restore_all_windows", Settings),
            ("automount_removable", Desktop),
            ("native_input", Machine),
            ("diagnostic_log", Machine),
            ("tour_shown", State),
        ],
    },
    whole("interface", Settings),
    Section {
        name: "updates",
        file: Desktop,
        fields: &[
            ("check_automatically", Desktop),
            ("channel", Desktop),
            ("last_check", State),
            ("announced", State),
        ],
    },
    Section {
        name: "appearance",
        file: Settings,
        fields: &[
            ("skin", Desktop),
            ("theme", Settings),
            ("row_density", Settings),
            ("layout_density", Settings),
            ("icon_size", Settings),
            ("thumbnail_size", Settings),
            ("mark_color", Settings),
            ("file_icon_theme", Desktop),
            ("windows_file_icons", Desktop),
            ("interface_icon_theme", Desktop),
            ("accent_color", Settings),
            ("show_toolbar", Settings),
            ("show_button_bar", Settings),
            ("show_command_line", Settings),
            ("show_status_bars", Settings),
            ("show_tab_bars", Settings),
            ("hide_inactive_cursor", Settings),
            ("fonts", Desktop),
        ],
    },
    Section {
        name: "layout",
        file: Settings,
        fields: &[
            ("orientation", Settings),
            ("panel_ratio", State),
            ("visible_panels", Settings),
            ("auto_single_panel", Settings),
            ("auto_single_panel_width", Settings),
            ("single_panel", Settings),
        ],
    },
    whole("panels", Settings),
    whole("view_modes", Settings),
    whole("keymap", Settings),
    whole("command_palette", Settings),
    whole("toolbar", Settings),
    whole("button_bar", Settings),
    Section {
        name: "file_ops",
        file: Settings,
        fields: &[
            ("confirm_copy", Settings),
            ("confirm_move", Settings),
            ("conflict_policy", Settings),
            ("buffer_size_kib", Machine),
            ("max_parallel_jobs", Machine),
            ("verify_after_copy", Settings),
            ("follow_symlinks", Settings),
            ("native_copy", Machine),
            ("admin_copy_owner", Settings),
            ("sync_follow_links", State),
            ("unpack_own_folder", State),
        ],
    },
    Section {
        name: "archives",
        file: Settings,
        fields: &[
            ("enabled", Settings),
            ("enter_to_browse", Settings),
            ("confirm_open", Settings),
            ("thumbnails", Settings),
            ("max_preview_bytes", Machine),
            ("max_entry_bytes", Machine),
            ("max_total_bytes", Machine),
            ("max_compression_ratio", Machine),
            ("max_entries", Machine),
            ("max_nested_depth", Machine),
            ("zip_name_encoding", Settings),
        ],
    },
    whole("comments", Settings),
    whole("viewer", Settings),
    whole("search", Settings),
    whole("tool_windows", Settings),
    Section {
        name: "network",
        file: Machine,
        fields: &[
            ("connect_timeout_seconds", Machine),
            ("credential_storage", Machine),
            ("locations", Machine),
            ("sftp_builtin", Machine),
            ("ftp_builtin", Machine),
            ("add_key_to_agent", Machine),
            ("agent_key_lifetime", Machine),
            ("agent_key_confirm", Machine),
        ],
    },
    whole("places", Machine),
    Section {
        name: "terminal",
        file: Desktop,
        fields: &[
            ("command", Desktop),
            ("arguments", Desktop),
            ("follow_active_directory", Settings),
            ("height", State),
            ("shell", Desktop),
            ("external_command", Desktop),
            ("keep_command_line_focus", Settings),
            ("command_line_output", Settings),
            ("color_scheme", Settings),
        ],
    },
    whole("associations", Desktop),
    whole("programs", Desktop),
    whole("color_rules", Settings),
    whole("custom_columns", Settings),
    whole("user_commands", Settings),
    whole("patterns", Settings),
    whole("pack", State),
    whole("rename", Settings),
    whole("disk_usage", State),
    whole("mark_conditions", State),
    whole("file_list", State),
    whole("encode", State),
    whole("view_memory", State),
    whole(PLUGINS, Machine),
    whole("plugin_settings", Settings),
    whole("plugin_settings_here", Machine),
    whole(PLUGIN_PASSWORDS, Machine),
    whole("plugin_answers", State),
];

/// The section of the trusted plugins. It counts only in its own file: a
/// `settings.toml` taken from another computer must not turn a plugin on.
pub(crate) const PLUGINS: &str = "plugins";

/// Which passwords of plugins' settings are in the keyring; the encrypted ones are
/// in `secrets.toml`, under [`PLUGINS`]: older versions take no notice of that key
/// there, while they move one they do not know to `settings.toml`.
const PLUGIN_PASSWORDS: &str = "plugin_passwords";

/// Sections that older versions do not know and so move to `settings.toml` when
/// they save.
const MOVED_BY_OLDER: [&str; 3] = ["plugin_settings_here", PLUGIN_PASSWORDS, "plugin_answers"];

/// Whether an older version has moved a section out of its file: the files are to be
/// saved again, as what is in `settings.toml` may be shared between computers.
pub(crate) fn has_moved(file: ConfigFile, table: &Table) -> bool {
    MOVED_BY_OLDER
        .iter()
        .any(|key| table.contains_key(*key) && file_for(&[key]) != file)
}

fn section(name: &str) -> Option<&'static Section> {
    SECTIONS.iter().find(|section| section.name == name)
}

/// The file of the key at `path` (`["terminal"]`, `["terminal", "shell"]`).
/// Keys without an entry go to `settings.toml`.
#[must_use]
pub fn file_for(path: &[&str]) -> ConfigFile {
    let Some(section) = path.first().and_then(|name| section(name)) else {
        return ConfigFile::Settings;
    };
    path.get(1)
        .and_then(|field| section.fields.iter().find(|(name, _)| name == field))
        .map_or(section.file, |(_, file)| *file)
}

/// Whether the key has an explicit entry in the table (used by the coverage test).
#[cfg(test)]
fn is_mapped(path: &[&str]) -> bool {
    let Some(section) = path.first().and_then(|name| section(name)) else {
        return false;
    };
    match path.get(1) {
        Some(field) if !section.fields.is_empty() => {
            section.fields.iter().any(|(name, _)| name == field)
        }
        _ => true,
    }
}

fn is_mixed(name: &str) -> bool {
    section(name).is_some_and(|section| !section.fields.is_empty())
}

/// The key of a saved password in `secrets.toml`.
const SECRETS_TABLE: &str = "locations";

/// Distributes a serialized configuration over the files. Every returned
/// table carries the `version`; empty files are included.
#[must_use]
pub fn split(document: &Table) -> BTreeMap<ConfigFile, Table> {
    let mut files: BTreeMap<ConfigFile, Table> = ConfigFile::ALL
        .into_iter()
        .map(|file| (file, Table::new()))
        .collect();
    let mut secrets = Table::new();
    for (key, value) in document {
        if key == "version" {
            for table in files.values_mut() {
                table.insert(key.clone(), value.clone());
            }
            continue;
        }
        let value = match key.as_str() {
            "network" => take_secrets(value, &mut secrets),
            PLUGIN_PASSWORDS => {
                let mut value = value.clone();
                let sealed = plugin_settings::take_sealed(&mut value);
                if !sealed.is_empty() {
                    files
                        .entry(ConfigFile::Secrets)
                        .or_default()
                        .insert(PLUGINS.to_owned(), Value::Table(sealed));
                }
                if value.as_table().is_some_and(Table::is_empty) {
                    continue;
                }
                value
            }
            _ => value.clone(),
        };
        match value {
            Value::Table(fields) if is_mixed(key) => {
                for (field, field_value) in fields {
                    let target = files.entry(file_for(&[key, &field])).or_default();
                    let entry = target
                        .entry(key.clone())
                        .or_insert_with(|| Value::Table(Table::new()));
                    if let Some(table) = entry.as_table_mut() {
                        table.insert(field, field_value);
                    }
                }
            }
            other => {
                files
                    .entry(file_for(&[key]))
                    .or_default()
                    .insert(key.clone(), other);
            }
        }
    }
    if !secrets.is_empty() {
        files
            .entry(ConfigFile::Secrets)
            .or_default()
            .insert(SECRETS_TABLE.to_owned(), Value::Table(secrets));
    }
    files
}

/// The passwords of a location that a plugin asks for with a key.
const KEYED: &str = "keyed_passwords";

/// Removes the encrypted passwords of every saved location from the document
/// (they go to `secrets.toml`, keyed by the location id, and `<id>/<slot>`).
fn take_secrets(network: &Value, secrets: &mut Table) -> Value {
    let mut network = network.clone();
    if let Some(locations) = network.get_mut("locations").and_then(Value::as_array_mut) {
        for location in locations {
            let Some(entry) = location.as_table_mut() else {
                continue;
            };
            let id = entry.get("id").and_then(Value::as_str).map(str::to_owned);
            let Some(id) = id else {
                continue;
            };
            if let Some(secret) = entry.remove("secret") {
                secrets.insert(id.clone(), secret);
            }
            let Some(keyed) = entry.get_mut(KEYED).and_then(Value::as_table_mut) else {
                continue;
            };
            for (slot, value) in std::mem::take(keyed) {
                if value.as_str().is_some_and(crate::network::is_sealed) {
                    secrets.insert(format!("{id}/{slot}"), value);
                } else {
                    keyed.insert(slot, value);
                }
            }
            if keyed.is_empty() {
                entry.remove(KEYED);
            }
        }
    }
    network
}

/// Combines the files into one document. A key is taken from the file it
/// belongs in; a key found only in another file is still honoured. The
/// version is the highest of the files (1 when none has one).
#[must_use]
pub fn merge(files: &[(ConfigFile, Table)]) -> Table {
    let mut result = Table::new();
    let mut version: Option<i64> = None;
    let mut secrets = Table::new();
    let mut plugin_secrets = Table::new();
    for (file, table) in files {
        for (key, value) in table {
            if key == "version" {
                version = version.max(value.as_integer());
                continue;
            }
            if key == PLUGINS && *file == ConfigFile::Secrets {
                if let Some(table) = value.as_table() {
                    plugin_secrets.extend(table.clone());
                }
                continue;
            }
            if key == PLUGINS && *file != ConfigFile::Machine {
                continue;
            }
            if key == SECRETS_TABLE && *file == ConfigFile::Secrets {
                if let Some(table) = value.as_table() {
                    secrets.extend(table.clone());
                }
                continue;
            }
            match value {
                Value::Table(fields) if is_mixed(key) => {
                    for (field, field_value) in fields {
                        let home = file_for(&[key, field]) == *file;
                        let target = result
                            .entry(key.clone())
                            .or_insert_with(|| Value::Table(Table::new()));
                        if let Some(target) = target.as_table_mut()
                            && (home || !target.contains_key(field))
                        {
                            target.insert(field.clone(), field_value.clone());
                        }
                    }
                }
                _ => {
                    if file_for(&[key]) == *file || !result.contains_key(key) {
                        result.insert(key.clone(), value.clone());
                    }
                }
            }
        }
    }
    if !secrets.is_empty() {
        put_secrets(&mut result, &secrets);
    }
    if !plugin_secrets.is_empty() {
        let passwords = result
            .entry(PLUGIN_PASSWORDS)
            .or_insert_with(|| Value::Table(Table::new()));
        plugin_settings::put_sealed(passwords, plugin_secrets);
    }
    result.insert("version".to_owned(), Value::Integer(version.unwrap_or(1)));
    result
}

fn put_secrets(document: &mut Table, secrets: &Table) {
    let Some(locations) = document
        .get_mut("network")
        .and_then(|network| network.get_mut("locations"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for location in locations {
        let Some(entry) = location.as_table_mut() else {
            continue;
        };
        let Some(id) = entry.get("id").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        if let (Some(secret), false) = (secrets.get(&id), entry.contains_key("secret")) {
            entry.insert("secret".to_owned(), secret.clone());
        }
        for (name, secret) in secrets {
            let Some(slot) = crate::network::slot_of(&id, name) else {
                continue;
            };
            let keyed = entry
                .entry(KEYED)
                .or_insert_with(|| Value::Table(Table::new()));
            if let Some(keyed) = keyed.as_table_mut()
                && !keyed.contains_key(slot)
            {
                keyed.insert(slot.to_owned(), secret.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn serialized(config: &Config) -> Table {
        match Value::try_from(config).unwrap() {
            Value::Table(table) => table,
            other => panic!("not a table: {other:?}"),
        }
    }

    #[test]
    fn every_schema_key_has_a_category() {
        let default = serialized(&Config::default());
        let mut missing = Vec::new();
        for (key, value) in &default {
            if key == "version" {
                continue;
            }
            if !is_mapped(&[key]) {
                missing.push(key.clone());
                continue;
            }
            if let Value::Table(fields) = value
                && is_mixed(key)
            {
                for field in fields.keys() {
                    if !is_mapped(&[key, field]) {
                        missing.push(format!("{key}.{field}"));
                    }
                }
            }
        }
        assert!(
            missing.is_empty(),
            "add these keys to SECTIONS in config/files.rs: {missing:?}"
        );
    }

    #[test]
    fn mixed_section_entries_name_real_fields() {
        let default = serialized(&Config::default());
        for section in SECTIONS.iter().filter(|section| !section.fields.is_empty()) {
            let table = default[section.name].as_table().unwrap();
            for (field, _) in section.fields {
                // `single_panel` is only written when set.
                assert!(
                    table.contains_key(*field) || *field == "single_panel",
                    "{}.{field} is not a field of the configuration",
                    section.name
                );
            }
        }
    }

    #[test]
    fn encrypted_passwords_with_a_key_go_to_the_secrets_as_well() {
        let slot = |digit: &str| digit.repeat(64);
        let mut location =
            crate::network::NetworkLocation::new("Work", "lcmd-plugin://files.test.box/").unwrap();
        location.secret = Some("v1:own".to_owned());
        location.keyed_passwords = [("a", "v1:keyed"), ("b", "keyring")]
            .map(|(digit, value)| (slot(digit), value.to_owned()))
            .into();
        let mut sealed_only = location.clone();
        sealed_only.id = "0".repeat(32);
        sealed_only.keyed_passwords.remove(&slot("b"));
        let mut config = Config::default();
        config.network.locations = vec![location.clone(), sealed_only];
        let files = split(&serialized(&config));
        let machine = files[&ConfigFile::Machine].to_string();
        assert!(!machine.contains("v1:"), "{machine}");
        assert!(machine.contains(&slot("b")) && !machine.contains(&slot("a")));
        let secrets = files[&ConfigFile::Secrets][SECRETS_TABLE]
            .as_table()
            .unwrap();
        assert_eq!(secrets.len(), 4);
        assert_eq!(
            secrets[&format!("{}/{}", location.id, slot("a"))].as_str(),
            Some("v1:keyed")
        );
        let merged = merge(&files.into_iter().collect::<Vec<_>>());
        let read: Config = Value::Table(merged).try_into().unwrap();
        assert_eq!(read.network.locations, config.network.locations);
    }

    #[test]
    fn keys_land_in_their_category() {
        let files = split(&serialized(&Config::default()));
        let has = |file: ConfigFile, path: &[&str]| {
            let mut value = Some(Value::Table(files[&file].clone()));
            for segment in path {
                value = value.and_then(|value| value.get(segment).cloned());
            }
            value.is_some()
        };
        assert!(has(ConfigFile::Settings, &["keymap"]));
        assert!(has(ConfigFile::Settings, &["appearance", "theme"]));
        assert!(!has(ConfigFile::Settings, &["appearance", "fonts"]));
        assert!(has(ConfigFile::Desktop, &["appearance", "fonts"]));
        assert!(has(ConfigFile::Desktop, &["appearance", "file_icon_theme"]));
        assert!(has(
            ConfigFile::Desktop,
            &["appearance", "interface_icon_theme"]
        ));
        assert!(has(ConfigFile::Settings, &["appearance", "accent_color"]));
        assert!(has(ConfigFile::Desktop, &["terminal", "shell"]));
        assert!(has(ConfigFile::Machine, &["places"]));
        assert!(has(ConfigFile::Machine, &["file_ops", "buffer_size_kib"]));
        assert!(has(ConfigFile::State, &["pack"]));
        assert!(has(ConfigFile::State, &["layout", "panel_ratio"]));
        assert!(!has(ConfigFile::Settings, &["pack"]));
        for table in files.values() {
            assert!(table.contains_key("version"));
        }
    }

    #[test]
    fn split_then_merge_is_lossless_for_the_default_and_unknown_keys() {
        let mut config = Config::default();
        config
            .extra
            .insert("future_root".to_owned(), Value::Integer(7));
        config
            .terminal
            .extra
            .insert("future_terminal".to_owned(), Value::Boolean(true));
        config
            .layout
            .extra
            .insert("future_layout".to_owned(), Value::Boolean(true));
        let document = serialized(&config);
        let files: Vec<_> = split(&document).into_iter().collect();
        let merged = merge(&files);
        assert_eq!(merged, document);
        let back: Config = Value::Table(merged).try_into().unwrap();
        assert_eq!(back, config);
    }

    #[test]
    fn a_key_in_the_wrong_file_is_honoured_but_the_right_file_wins() {
        let settings: Table = toml::from_str("version = 5\n[terminal]\nshell = \"/bin/zsh\"\n[appearance.fonts.viewer]\nfamily = \"Misplaced\"\n").unwrap();
        let desktop: Table =
            toml::from_str("version = 5\n[terminal]\nshell = \"/bin/fish\"\n").unwrap();
        let merged = merge(&[
            (ConfigFile::Settings, settings),
            (ConfigFile::Desktop, desktop),
        ]);
        assert_eq!(merged["terminal"]["shell"].as_str(), Some("/bin/fish"));
        assert_eq!(
            merged["appearance"]["fonts"]["viewer"]["family"].as_str(),
            Some("Misplaced")
        );
    }
}
