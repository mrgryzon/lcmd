use crate::i18n::Fill;
use thiserror::Error;

pub const CURRENT_CONFIG_VERSION: u32 = 7;

#[derive(Debug, Error)]
pub enum MigrationError {
    #[error("{}", crate::i18n::gettext("configuration root must be a TOML table"))]
    InvalidRoot,
    #[error("{}", crate::i18n::gettext("unsupported configuration version {version}").fill(&[("version", .0)]))]
    UnsupportedVersion(u32),
    #[error(
        "{}",
        crate::i18n::gettext("no secure random numbers are available for location ids")
    )]
    Random,
}

/// Upgrades a configuration document in place while leaving unrelated keys intact.
pub fn migrate(document: &mut toml::Value) -> Result<(), MigrationError> {
    let table = document.as_table_mut().ok_or(MigrationError::InvalidRoot)?;
    let mut version = table
        .get("version")
        .and_then(toml::Value::as_integer)
        .unwrap_or(1);

    if version > i64::from(CURRENT_CONFIG_VERSION) || version < 1 {
        return Err(MigrationError::UnsupportedVersion(
            u32::try_from(version).unwrap_or_default(),
        ));
    }

    while version < i64::from(CURRENT_CONFIG_VERSION) {
        match version {
            1 => {
                migrate_v1_to_v2(document)?;
                version = 2;
            }
            2 => {
                migrate_v2_to_v3(document)?;
                version = 3;
            }
            3 => {
                migrate_v3_to_v4(document)?;
                version = 4;
            }
            4 => {
                migrate_v4_to_v5(document);
                version = 5;
            }
            5 => {
                migrate_v5_to_v6(document);
                version = 6;
            }
            6 => {
                migrate_v6_to_v7(document);
                version = 7;
            }
            other => {
                return Err(MigrationError::UnsupportedVersion(
                    u32::try_from(other).unwrap_or_default(),
                ));
            }
        }
    }
    document
        .as_table_mut()
        .ok_or(MigrationError::InvalidRoot)?
        .insert(
            "version".to_owned(),
            toml::Value::Integer(i64::from(CURRENT_CONFIG_VERSION)),
        );
    Ok(())
}

/// The appearance settings got the value "From the skin" (`skin`), their new
/// default. Every saved file held the old defaults written out, so exactly
/// those values become `skin`; anything else was chosen by the user and stays.
/// Fonts need nothing: their old default, an empty family, now means "From the
/// skin".
fn migrate_v6_to_v7(document: &mut toml::Value) {
    const OLD_DEFAULTS: [(&str, &str); 6] = [
        ("theme", "system"),
        ("accent_color", "system"),
        ("mark_color", "#3584e4"),
        ("layout_density", "regular"),
        ("file_icon_theme", ""),
        ("interface_icon_theme", ""),
    ];
    let Some(appearance) = document
        .get_mut("appearance")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    for (key, old) in OLD_DEFAULTS {
        let written = appearance.get(key).and_then(toml::Value::as_str);
        if written.is_some_and(|value| value.eq_ignore_ascii_case(old)) {
            appearance.insert(
                key.to_owned(),
                toml::Value::String(crate::config::FROM_SKIN.to_owned()),
            );
        }
    }
}

/// Browsing archives lost its fixed size caps: `archives.max_entry_bytes`
/// and `archives.max_total_bytes` are optional caps now, 0 (none) by
/// default. Every saved file held the old defaults (1 GiB and 4 GiB, written
/// out with the rest of the configuration), so exactly those values become 0;
/// any other value was chosen by the user and stays a cap.
fn migrate_v5_to_v6(document: &mut toml::Value) {
    const OLD_DEFAULTS: [(&str, i64); 2] = [
        ("max_entry_bytes", 1024 * 1024 * 1024),
        ("max_total_bytes", 4 * 1024 * 1024 * 1024),
    ];
    let Some(archives) = document
        .get_mut("archives")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    for (key, old) in OLD_DEFAULTS {
        if archives.get(key).and_then(toml::Value::as_integer) == Some(old) {
            archives.insert(key.to_owned(), toml::Value::Integer(0));
        }
    }
}

/// "Rename inline" (`file.rename-inline`, F2) and "Rename" (`file.rename`,
/// Shift+F6) became one command, `file.rename`, with both keys by default.
///
/// - `keymap.bindings`: a customised `file.rename-inline` list moves to
///   `file.rename`; when both were customised the lists are merged without
///   duplicates (inline keys first). A customised `file.rename` alone keeps
///   F2, which still renamed before, in front of its keys.
/// - `toolbar` and `button_bar`: the old id becomes `file.rename`, without a
///   second copy when the list already had it.
fn migrate_v4_to_v5(document: &mut toml::Value) {
    const OLD: &str = "file.rename-inline";
    const NEW: &str = "file.rename";
    let Some(root) = document.as_table_mut() else {
        return;
    };
    if let Some(bindings) = root
        .get_mut("keymap")
        .and_then(toml::Value::as_table_mut)
        .and_then(|keymap| keymap.get_mut("bindings"))
        .and_then(toml::Value::as_table_mut)
    {
        let strings = |value: &toml::Value| -> Vec<toml::Value> {
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter(|key| key.is_str())
                .cloned()
                .collect()
        };
        if let Some(old) = bindings.remove(OLD) {
            let mut keys = strings(&old);
            for key in bindings.get(NEW).map(strings).unwrap_or_default() {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            bindings.insert(NEW.to_owned(), toml::Value::Array(keys));
        } else if let Some(new) = bindings.get(NEW) {
            let mut keys = vec![toml::Value::String("F2".to_owned())];
            for key in strings(new) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            bindings.insert(NEW.to_owned(), toml::Value::Array(keys));
        }
    }
    for list in ["toolbar", "button_bar"] {
        let Some(items) = root.get_mut(list).and_then(toml::Value::as_array_mut) else {
            continue;
        };
        let mut seen = false;
        items.retain_mut(|item| {
            if matches!(item.as_str(), Some(OLD | NEW)) {
                let keep = !seen;
                seen = true;
                *item = toml::Value::String(NEW.to_owned());
                keep
            } else {
                true
            }
        });
    }
}

/// `network.bookmarks` (bare server URIs) become `[[network.locations]]`
/// that ask for the password, named after host and path. Existing locations
/// stay first; a bookmark whose URI is already a location is dropped.
fn migrate_v3_to_v4(document: &mut toml::Value) -> Result<(), MigrationError> {
    let root = document.as_table_mut().ok_or(MigrationError::InvalidRoot)?;
    let Some(network) = root.get_mut("network").and_then(toml::Value::as_table_mut) else {
        return Ok(());
    };
    let Some(bookmarks) = network.remove("bookmarks") else {
        return Ok(());
    };
    let uris: Vec<String> = bookmarks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();
    let locations = network
        .entry("locations".to_owned())
        .or_insert_with(|| toml::Value::Array(Vec::new()));
    let Some(locations) = locations.as_array_mut() else {
        return Ok(());
    };
    for uri in uris {
        let known = locations
            .iter()
            .any(|location| location.get("uri").and_then(toml::Value::as_str) == Some(&uri));
        if known || uri.is_empty() {
            continue;
        }
        let name = crate::network::ServerAddress::parse(&uri)
            .map_or_else(|_| uri.clone(), |address| address.default_name());
        let id = crate::network::new_location_id().map_err(|_| MigrationError::Random)?;
        let mut location = toml::map::Map::new();
        location.insert("id".to_owned(), toml::Value::String(id));
        location.insert("name".to_owned(), toml::Value::String(name));
        location.insert("uri".to_owned(), toml::Value::String(uri));
        location.insert(
            "credential".to_owned(),
            toml::Value::String(crate::network::CredentialMode::Ask.as_str().to_owned()),
        );
        locations.push(toml::Value::Table(location));
    }
    Ok(())
}

fn migrate_v2_to_v3(document: &mut toml::Value) -> Result<(), MigrationError> {
    const OLD_DEFAULT: [&str; 6] = [
        "file.view",
        "file.edit",
        "file.copy",
        "file.move",
        "file.mkdir",
        "file.delete",
    ];
    let root = document.as_table_mut().ok_or(MigrationError::InvalidRoot)?;
    let Some(bar) = root
        .get_mut("button_bar")
        .and_then(toml::Value::as_array_mut)
    else {
        return Ok(());
    };
    if bar.len() == OLD_DEFAULT.len()
        && bar
            .iter()
            .zip(OLD_DEFAULT)
            .all(|(item, id)| item.as_str() == Some(id))
    {
        bar.insert(0, toml::Value::String("help.contents".to_owned()));
        bar.push(toml::Value::String("show.main-menu".to_owned()));
    }
    Ok(())
}

fn migrate_v1_to_v2(document: &mut toml::Value) -> Result<(), MigrationError> {
    let root = document.as_table_mut().ok_or(MigrationError::InvalidRoot)?;
    let legacy = root.remove("ui");
    if let Some(legacy) = legacy.and_then(|value| value.as_table().cloned()) {
        let appearance = root
            .entry("appearance".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if let Some(appearance) = appearance.as_table_mut() {
            if !appearance.contains_key("show_toolbar")
                && let Some(show_toolbar) = legacy.get("show_toolbar")
            {
                appearance.insert("show_toolbar".to_owned(), show_toolbar.clone());
            }
            for (key, value) in legacy {
                if key != "show_toolbar" {
                    appearance.entry(key).or_insert(value.clone());
                }
            }
        } else {
            root.insert("ui".to_owned(), toml::Value::Table(legacy));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_defaults_become_from_the_skin_and_choices_stay() {
        let mut document: toml::Value = toml::from_str(
            "version = 6\n[appearance]\ntheme = 'system'\naccent_color = 'system'\n\
             mark_color = '#3584E4'\nlayout_density = 'regular'\nfile_icon_theme = ''\n\
             interface_icon_theme = ''\nrow_density = 'compact'\n",
        )
        .unwrap();
        migrate(&mut document).unwrap();
        let config: crate::Config = document.try_into().unwrap();
        let defaults = crate::AppearanceConfig {
            row_density: "compact".to_owned(),
            ..crate::AppearanceConfig::default()
        };
        assert_eq!(config.appearance, defaults);

        let mut chosen: toml::Value = toml::from_str(
            "version = 6\n[appearance]\ntheme = 'dark'\naccent_color = 'teal'\n\
             mark_color = '#ff0000'\nlayout_density = 'compact'\nfile_icon_theme = 'Papirus'\n\
             interface_icon_theme = 'Breeze'\n[appearance.fonts.viewer]\nfamily = 'Inter'\n",
        )
        .unwrap();
        migrate(&mut chosen).unwrap();
        let config: crate::Config = chosen.try_into().unwrap();
        let appearance = config.appearance;
        assert_eq!(appearance.theme, "dark");
        assert_eq!(appearance.accent_color, "teal");
        assert_eq!(appearance.mark_color, "#ff0000");
        assert_eq!(appearance.layout_density, "compact");
        assert_eq!(appearance.file_icon_theme, "Papirus");
        assert_eq!(appearance.interface_icon_theme, "Breeze");
        assert_eq!(appearance.fonts.viewer.family, "Inter");
        assert_eq!(appearance.skin, "desktop");
    }

    #[test]
    fn fictional_v1_document_migrates_to_current_version() {
        let mut document: toml::Value = toml::from_str(
            r#"
version = 1
future_setting = "keep"
[ui]
show_toolbar = false
legacy_extra = "preserve"
"#,
        )
        .unwrap();

        migrate(&mut document).unwrap();

        assert_eq!(
            document["version"].as_integer(),
            Some(i64::from(CURRENT_CONFIG_VERSION))
        );
        assert_eq!(
            document["appearance"]["show_toolbar"].as_bool(),
            Some(false)
        );
        assert_eq!(
            document["appearance"]["legacy_extra"].as_str(),
            Some("preserve")
        );
        assert_eq!(document["future_setting"].as_str(), Some("keep"));
        assert!(document.get("ui").is_none());
    }

    #[test]
    fn network_bookmarks_become_locations_that_ask_for_the_password() {
        let mut document: toml::Value = toml::from_str(
            r#"
version = 3
[network]
connect_timeout_seconds = 12
bookmarks = ["sftp://nas.local/srv/share/", "smb://office/docs", "sftp://dup/", "not a uri", 7]
[[network.locations]]
id = "0123456789abcdef0123456789abcdef"
name = "Existing"
uri = "sftp://dup/"
"#,
        )
        .unwrap();
        migrate(&mut document).unwrap();
        assert_eq!(
            document["version"].as_integer(),
            Some(i64::from(CURRENT_CONFIG_VERSION))
        );
        assert!(document["network"].get("bookmarks").is_none());
        assert_eq!(
            document["network"]["connect_timeout_seconds"].as_integer(),
            Some(12)
        );
        let config: crate::Config = document.try_into().unwrap();
        let locations = &config.network.locations;
        let summary: Vec<_> = locations
            .iter()
            .map(|location| (location.name.as_str(), location.uri.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("Existing", "sftp://dup/"),
                ("nas.local/srv/share", "sftp://nas.local/srv/share/"),
                ("office/docs", "smb://office/docs"),
                ("not a uri", "not a uri"),
            ]
        );
        assert!(locations.iter().all(|location| {
            location.credential == crate::network::CredentialMode::Ask
                && location.secret.is_none()
                && location.username.is_none()
        }));
        let ids: std::collections::BTreeSet<_> = locations
            .iter()
            .map(|location| location.id.as_str())
            .collect();
        assert_eq!(ids.len(), locations.len());
        assert!(ids.iter().all(|id| id.len() == 32));
    }

    #[test]
    fn version_3_without_network_bookmarks_migrates_cleanly() {
        let mut document: toml::Value =
            toml::from_str("version = 3\n[network]\ncache_ttl_seconds = 5\n").unwrap();
        migrate(&mut document).unwrap();
        assert!(document["network"].get("locations").is_none());
        let mut empty: toml::Value = toml::from_str("version = 3\n").unwrap();
        migrate(&mut empty).unwrap();
        assert_eq!(
            empty["version"].as_integer(),
            Some(i64::from(CURRENT_CONFIG_VERSION))
        );
    }

    fn rename_keys(toml_text: &str) -> (Option<Vec<String>>, toml::Value) {
        let mut document: toml::Value = toml::from_str(toml_text).unwrap();
        migrate(&mut document).unwrap();
        assert_eq!(
            document["version"].as_integer(),
            Some(i64::from(CURRENT_CONFIG_VERSION))
        );
        let keys = document
            .get("keymap")
            .and_then(|keymap| keymap.get("bindings"))
            .and_then(|bindings| bindings.get("file.rename"))
            .map(|keys| {
                keys.as_array()
                    .unwrap()
                    .iter()
                    .map(|key| key.as_str().unwrap().to_owned())
                    .collect()
            });
        assert!(
            document
                .get("keymap")
                .and_then(|keymap| keymap.get("bindings"))
                .and_then(|bindings| bindings.get("file.rename-inline"))
                .is_none()
        );
        (keys, document)
    }

    #[test]
    fn customised_rename_inline_keys_move_to_rename() {
        let (keys, _) =
            rename_keys("version = 4\n[keymap.bindings]\n'file.rename-inline' = ['<Control>r']\n");
        assert_eq!(keys.unwrap(), ["<Control>r"]);
        let (disabled, _) =
            rename_keys("version = 4\n[keymap.bindings]\n'file.rename-inline' = []\n");
        assert_eq!(disabled.unwrap(), Vec::<String>::new());
    }

    #[test]
    fn both_rename_commands_customised_merge_without_duplicates() {
        let (keys, _) = rename_keys(
            "version = 4\n[keymap.bindings]\n'file.rename-inline' = ['F3', 'F4']\n'file.rename' = ['F4', 'F5']\n",
        );
        assert_eq!(keys.unwrap(), ["F3", "F4", "F5"]);
    }

    #[test]
    fn customised_rename_alone_keeps_f2() {
        let (keys, _) =
            rename_keys("version = 4\n[keymap.bindings]\n'file.rename' = ['<Control>r']\n");
        assert_eq!(keys.unwrap(), ["F2", "<Control>r"]);
        let (none, _) = rename_keys("version = 4\n[keymap.bindings]\n'file.copy' = ['F9']\n");
        assert!(none.is_none());
    }

    #[test]
    fn toolbar_and_button_bar_use_the_merged_rename_id() {
        let (_, document) = rename_keys(
            "version = 4\ntoolbar = ['file.rename-inline', 'back', 'file.rename']\nbutton_bar = ['file.copy', 'file.rename-inline']\n",
        );
        let list = |name: &str| -> Vec<String> {
            document[name]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item.as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(list("toolbar"), ["file.rename", "back"]);
        assert_eq!(list("button_bar"), ["file.copy", "file.rename"]);
    }

    #[test]
    fn old_default_browse_caps_become_no_cap_and_custom_ones_stay() {
        let mut old: toml::Value = toml::from_str(
            "version = 5\n[archives]\nmax_entry_bytes = 1073741824\nmax_total_bytes = 4294967296\nmax_compression_ratio = 1000\n",
        )
        .unwrap();
        migrate(&mut old).unwrap();
        assert_eq!(
            old["version"].as_integer(),
            Some(i64::from(CURRENT_CONFIG_VERSION))
        );
        let config: crate::Config = old.try_into().unwrap();
        assert_eq!(config.archives.entry_cap(), None);
        assert_eq!(config.archives.total_cap(), None);
        assert_eq!(config.archives.max_compression_ratio, 1000);

        let mut custom: toml::Value = toml::from_str(
            "version = 5\n[archives]\nmax_entry_bytes = 2147483648\nmax_total_bytes = 1073741824\n",
        )
        .unwrap();
        migrate(&mut custom).unwrap();
        let config: crate::Config = custom.try_into().unwrap();
        assert_eq!(config.archives.entry_cap(), Some(2_147_483_648));
        // 1 GiB was the default of the entry cap, not of the total: kept.
        assert_eq!(config.archives.total_cap(), Some(1_073_741_824));

        // Already migrated (version 6): an explicit 1 GiB cap is the user's.
        let mut current: toml::Value =
            toml::from_str("version = 6\n[archives]\nmax_entry_bytes = 1073741824\n").unwrap();
        migrate(&mut current).unwrap();
        let config: crate::Config = current.try_into().unwrap();
        assert_eq!(config.archives.entry_cap(), Some(1_073_741_824));

        // From an older version too, and without an archives section.
        let mut older: toml::Value =
            toml::from_str("version = 2\n[archives]\nmax_total_bytes = 4294967296\n").unwrap();
        migrate(&mut older).unwrap();
        assert_eq!(older["archives"]["max_total_bytes"].as_integer(), Some(0));
        let mut bare: toml::Value = toml::from_str("version = 5\n").unwrap();
        migrate(&mut bare).unwrap();
        assert!(bare.get("archives").is_none());
    }
}
