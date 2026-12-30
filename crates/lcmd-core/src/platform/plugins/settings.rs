//! The saved settings of plugins as the host asks for them
//! ([`HostOptions::settings`](lcmd_plugin_host::HostOptions::settings)).

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use lcmd_plugin_host::PluginSettings;
use lcmd_plugin_host::protocol::form::{Field, Values};
use lcmd_plugin_host::protocol::{ErrorCode, ErrorReply, Manifest};

use crate::Config;
use crate::config::plugin_settings::{changed_plugins, values_of};
use crate::config::{PluginPasswords, PluginSettingsConfig};
use crate::network::Lookup;
use crate::secret::Password;
use crate::vfs::CancelToken;

/// Finds the password of a setting (plugin, key):
/// [`plugin_passwords::lookup`](crate::network::plugin_passwords::lookup) with the
/// keyring of the app. Called on a thread that may wait.
pub type SettingPasswordLookup = Arc<dyn Fn(&PluginPasswords, &str, &str) -> Lookup + Send + Sync>;

/// The settings as of the last change of the configuration. A request takes what is
/// there when it is sent, and nothing is locked while a plugin or a keyring works.
pub struct SavedPluginSettings {
    current: RwLock<Arc<Snapshot>>,
    password: SettingPasswordLookup,
}

#[derive(Debug, Default)]
struct Snapshot {
    settings: PluginSettingsConfig,
    here: PluginSettingsConfig,
    passwords: PluginPasswords,
}

impl Snapshot {
    fn of(config: &Config) -> Self {
        Self {
            settings: config.plugin_settings.clone(),
            here: config.plugin_settings_here.clone(),
            passwords: config.plugin_passwords.clone(),
        }
    }

    fn parts(
        &self,
    ) -> (
        &PluginSettingsConfig,
        &PluginSettingsConfig,
        &PluginPasswords,
    ) {
        (&self.settings, &self.here, &self.passwords)
    }
}

impl fmt::Debug for SavedPluginSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SavedPluginSettings")
            .field("current", &self.current())
            .finish_non_exhaustive()
    }
}

impl SavedPluginSettings {
    /// Without any settings before the first [`Self::replace`].
    #[must_use]
    pub fn new(password: SettingPasswordLookup) -> Self {
        Self {
            current: RwLock::default(),
            password,
        }
    }

    /// Takes the settings of a changed configuration, and returns the plugins whose
    /// settings or passwords are others now: what is remembered of them is out of date
    /// ([`remembered_parts`]).
    pub fn replace(&self, config: &Config) -> BTreeSet<String> {
        let new = Arc::new(Snapshot::of(config));
        let old = std::mem::replace(
            &mut *self.current.write().unwrap_or_else(PoisonError::into_inner),
            Arc::clone(&new),
        );
        changed_plugins(old.parts(), new.parts())
    }

    fn current(&self) -> Arc<Snapshot> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }
}

impl PluginSettings for SavedPluginSettings {
    fn values(&self, plugin: &str, fields: &[Field]) -> Values {
        let current = self.current();
        values_of(&current.settings, &current.here, plugin, fields)
    }

    fn password(&self, plugin: &str, key: &str, _: &CancelToken) -> Result<Password, ErrorReply> {
        let current = self.current();
        match (self.password)(&current.passwords, plugin, key) {
            Lookup::Found { secret, .. } => Ok(Password::new(secret.expose())),
            // Why it cannot be read is no concern of the plugin: its settings page
            // is where the user sets it again.
            Lookup::Missing | Lookup::Unreadable(_) => Err(ErrorReply::new(
                ErrorCode::PasswordRequired,
                "no password is saved",
            )),
        }
    }
}

/// What lcmd remembers of a plugin and has to read again after a change of its
/// settings ([`remembered_parts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RememberedParts {
    /// Values of its columns.
    pub columns: bool,
    /// Its views of files.
    pub views: bool,
    /// Listings of its places.
    pub places: bool,
    /// Listings of archives it reads.
    pub archives: bool,
}

/// What a plugin with this manifest may show differently after a change of its
/// settings.
#[must_use]
pub fn remembered_parts(manifest: &Manifest) -> RememberedParts {
    RememberedParts {
        columns: !manifest.metadata_types().is_empty(),
        views: !manifest.viewer_types().is_empty(),
        places: !manifest.file_systems().is_empty(),
        archives: !manifest.archive_types().is_empty(),
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
