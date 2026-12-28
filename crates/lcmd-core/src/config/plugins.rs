//! Which plugins the user has allowed to run (`machine.toml`, `[plugins]`).
//!
//! Trust names the id of a plugin **and** its folder: a plugin with the same id
//! in another folder is not on. A new version of the plugin in the same folder
//! stays on: whoever can write into the folder can change the program without
//! changing the manifest, so asking again for another version would protect
//! nothing (and a system plugin is updated by the package manager).

use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

use crate::plugins::FoundPlugin;

/// The most entries read from the file.
const MAX_TRUSTED: usize = 1000;

/// The plugins the user has allowed.
///
/// A value of the wrong form, as a hand-edited file may hold, is left out: it
/// turns nothing on and does not make the rest of the configuration unreadable.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PluginsConfig {
    pub trusted: Vec<TrustedPlugin>,
}

/// A plugin the user has allowed once, and whether it is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TrustedPlugin {
    pub id: String,
    /// The plugin's folder, as it was found.
    pub folder: String,
    pub on: bool,
}

impl<'de> Deserialize<'de> for PluginsConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = toml::Value::deserialize(deserializer)?;
        let trusted = value
            .get("trusted")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .take(MAX_TRUSTED)
            .filter_map(|entry| {
                let text = |key| entry.get(key).and_then(toml::Value::as_str);
                Some(TrustedPlugin {
                    id: text("id")?.to_owned(),
                    folder: text("folder")?.to_owned(),
                    on: entry.get("on").and_then(toml::Value::as_bool) == Some(true),
                })
            })
            .collect();
        Ok(Self { trusted })
    }
}

impl PluginsConfig {
    /// Whether any plugin is to run, so far as the configuration says.
    #[must_use]
    pub fn any_on(&self) -> bool {
        self.trusted.iter().any(|entry| entry.on)
    }

    /// The entry of `plugin`: of its id and of its folder.
    fn entry(&self, plugin: &FoundPlugin) -> Option<&TrustedPlugin> {
        self.trusted
            .iter()
            .find(|entry| entry.id == plugin.id && Path::new(&entry.folder) == plugin.folder)
    }

    /// Whether the user has allowed `plugin` before, on or not.
    #[must_use]
    pub fn is_trusted(&self, plugin: &FoundPlugin) -> bool {
        self.entry(plugin).is_some()
    }

    /// Whether `plugin` is to run.
    #[must_use]
    pub fn is_on(&self, plugin: &FoundPlugin) -> bool {
        self.entry(plugin).is_some_and(|entry| entry.on)
    }

    /// The ids of the plugins of `found` that are to run.
    pub fn turned_on<'a>(&self, found: &'a [FoundPlugin]) -> impl Iterator<Item = &'a str> {
        found
            .iter()
            .filter(|plugin| self.is_on(plugin))
            .map(|plugin| plugin.id.as_str())
    }

    /// Allows `plugin` and turns it on; what was allowed for its id before is
    /// forgotten. `false`, and no change, when its folder cannot be written
    /// into the file (a path that is not Unicode).
    pub fn turn_on(&mut self, plugin: &FoundPlugin) -> bool {
        let Some(folder) = plugin.folder.to_str() else {
            return false;
        };
        self.trusted.retain(|entry| entry.id != plugin.id);
        self.trusted.push(TrustedPlugin {
            id: plugin.id.clone(),
            folder: folder.to_owned(),
            on: true,
        });
        true
    }

    /// Takes back that the plugin `id` was allowed: it is off, and turning it
    /// on asks again.
    pub fn forget(&mut self, id: &str) {
        self.trusted.retain(|entry| entry.id != id);
    }

    /// Turns the plugin `id` off; it stays allowed.
    pub fn turn_off(&mut self, id: &str) {
        for entry in self.trusted.iter_mut().filter(|entry| entry.id == id) {
            entry.on = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{Origin, Problem};
    use crate::{Config, ConfigStore};

    fn found(id: &str, folder: &str) -> FoundPlugin {
        FoundPlugin {
            id: id.to_owned(),
            folder: folder.into(),
            origin: Origin::User,
            manifest: Err(Problem::OtherSystem),
        }
    }

    #[test]
    fn trust_is_for_the_id_and_the_folder() {
        let mut plugins = PluginsConfig::default();
        let system = found("notes", "/usr/share/lcmd/plugins/notes");
        let user = found("notes", "/home/u/.local/share/lcmd/plugins/notes");
        assert!(!plugins.is_trusted(&system) && !plugins.any_on());
        assert!(plugins.turn_on(&system));
        assert!(plugins.is_on(&system));
        assert!(!plugins.is_on(&user) && !plugins.is_trusted(&user));
        assert!(!plugins.is_on(&found("other", "/usr/share/lcmd/plugins/notes")));
        assert_eq!(
            plugins.turned_on(&[user.clone(), found("x", "/x")]).count(),
            0
        );
        plugins.turn_off("notes");
        assert!(!plugins.is_on(&system) && plugins.is_trusted(&system));
        assert!(plugins.turn_on(&user));
        assert_eq!(plugins.trusted.len(), 1);
        assert!(!plugins.is_trusted(&system));
        plugins.forget("other");
        assert!(plugins.is_on(&user));
        plugins.forget("notes");
        assert!(!plugins.is_on(&user) && !plugins.is_trusted(&user) && !plugins.any_on());
    }

    #[test]
    fn hand_edited_values_turn_nothing_on_and_lose_nothing_else() {
        for text in [
            "plugins = 5",
            "plugins = \"all\"",
            "[plugins]\ntrusted = true",
            "[plugins]\ntrusted = [1, \"a\", {}, { id = 3, folder = \"/a\", on = true }]",
            "[plugins]\ntrusted = [{ id = \"a\", on = true }]",
            "[plugins]\ntrusted = [{ id = \"a\", folder = \"/a\", on = \"yes\" }]",
        ] {
            let config: Config =
                toml::from_str(&format!("{text}\n[general]\nshow_hidden = false")).unwrap();
            assert!(!config.plugins.any_on(), "{text}");
            assert!(!config.general.show_hidden, "{text}");
        }
    }

    #[test]
    fn trust_is_kept_in_machine_toml_and_counts_only_there() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::open_at(directory.path()).unwrap();
        let mut plugins = PluginsConfig::default();
        assert!(plugins.turn_on(&found("notes", "/p/notes")));
        store.set("plugins.trusted", &plugins.trusted).unwrap();
        store.save().unwrap();
        let file = |name: &str| std::fs::read_to_string(directory.path().join(name)).unwrap();
        assert!(file("machine.toml").contains("/p/notes"));
        assert!(!file("settings.toml").contains("plugins"));
        let store = ConfigStore::open_at(directory.path()).unwrap();
        assert_eq!(store.config().plugins, plugins);

        // The same text in the file that is shared between computers.
        let taken = file("machine.toml");
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("settings.toml"), &taken).unwrap();
        let store = ConfigStore::open_at(other.path()).unwrap();
        assert!(!store.config().plugins.any_on());
        // And in the single file of older versions.
        let legacy = tempfile::tempdir().unwrap();
        std::fs::write(legacy.path().join("lcmd.toml"), &taken).unwrap();
        let store = ConfigStore::open_at(legacy.path()).unwrap();
        assert_eq!(store.config().plugins, PluginsConfig::default());
    }

    #[test]
    fn a_configuration_without_the_section_has_no_plugins() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("settings.toml"),
            "version = 6\n[general]\nshow_hidden = false\n",
        )
        .unwrap();
        let store = ConfigStore::open_at(directory.path()).unwrap();
        assert_eq!(store.config().plugins, PluginsConfig::default());
        assert!(!store.config().general.show_hidden);
    }
}
