//! Plugins (`lcmd-plugin-host`, re-exported here) with what this system adds:
//! the folders they are found in, and ending the programs a plugin started
//! together with it. The protocol is `docs/PLUGIN_PROTOCOL.md`.
//!
//! A plugin is started only when its id is in the list of those the user has
//! turned on ([`PluginArchives::set_enabled`], [`PluginFileSystems::set_enabled`]);
//! the app fills both from [`crate::PluginsConfig::turned_on`].

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;

pub use lcmd_plugin_host::*;

pub use crate::vfs::archive::plugin::{MimeGuess, PluginArchiveOptions, PluginArchives};
pub use crate::vfs::plugin::{
    AnswerMemory, AskChoice, ChoiceQuestion, Connected, FormQuestion, GivenPassword,
    PasswordQuestion, PluginConnection, PluginFileSystem, PluginFileSystemOptions,
    PluginFileSystems, PluginPlace, Questions, SavedPassword, check_settings, field_at_fault,
    form_passwords, merge_settings, needs_connect,
};
pub use settings::{RememberedParts, SavedPluginSettings, SettingPasswordLookup, remembered_parts};

mod settings;

use super::PlatformServices as _;
use crate::script::user::process::Tree;

impl ProcessTree for Tree {
    fn kill(&self) {
        self.kill_group();
    }
}

/// Puts a plugin's process group (Unix) or a new job object (Windows) under
/// lcmd's control. On Windows the job also ends with lcmd, however that ends.
fn adopt_tree(child: &Child) -> Box<dyn ProcessTree> {
    Box::new(Tree::new(child))
}

/// The options of a host on this system, for the plugins in
/// [`standard_folders`].
#[must_use]
pub fn host_options(language: &str) -> HostOptions {
    let mut options = HostOptions::new(standard_folders(), crate::VERSION);
    language.clone_into(&mut options.language);
    options.adopt_tree = Some(adopt_tree);
    options
}

/// The archive types of the plugins of `host`, none of which is turned on yet.
/// `mime_type` guesses the MIME type of a file from its name and first bytes,
/// for plugins that go by that. The formats go to
/// [`crate::vfs::VfsRegistry::set_plugin_formats`].
#[must_use]
pub fn archives(host: Arc<PluginHost>, mime_type: Option<MimeGuess>) -> PluginArchives {
    let options = PluginArchiveOptions {
        mime_type,
        free_space: Some(Arc::new(free_bytes)),
    };
    PluginArchives::new(host, options)
}

fn free_bytes(folder: &std::path::Path) -> Option<u64> {
    super::BasicPlatform
        .free_space(&crate::Location::local(folder))
        .ok()
        .map(|space| space.available)
}

/// The places of the plugins of `host`, none of which is turned on yet.
/// `saved_password` looks into the keyring. Its [`PluginFileSystems::vfs`] goes to
/// [`crate::vfs::VfsRegistry::register_scheme`] with [`crate::vfs::plugin::SCHEME`].
#[must_use]
pub fn file_systems(
    host: Arc<PluginHost>,
    saved_password: Option<SavedPassword>,
) -> PluginFileSystems {
    let options = PluginFileSystemOptions {
        free_space: Some(Arc::new(free_bytes)),
        saved_password,
    };
    PluginFileSystems::new(host, options)
}

/// The user's plugin folder, then those of the system. They need not exist.
#[must_use]
pub fn standard_folders() -> Vec<PluginFolder> {
    let user = crate::config::portable::subdir("plugins").or_else(|| {
        // `$XDG_DATA_HOME`, `%APPDATA%`.
        directories::BaseDirs::new().map(|dirs| dirs.data_dir().join("lcmd").join("plugins"))
    });
    #[cfg(windows)]
    let system = std::env::current_exe()
        .ok()
        // `bin\lcmd.exe` next to `share`.
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share")))
        .into_iter()
        .collect();
    #[cfg(not(windows))]
    let system = data_folders(std::env::var_os("XDG_DATA_DIRS"));
    folders(user, system)
}

/// The folders of `XDG_DATA_DIRS` (the standard ones when it is not set);
/// relative ones do not count.
#[cfg_attr(windows, allow(dead_code))]
fn data_folders(value: Option<OsString>) -> Vec<PathBuf> {
    let value = value
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::env::split_paths(&value)
        .filter(|path| path.is_absolute())
        .collect()
}

fn folders(user: Option<PathBuf>, system: Vec<PathBuf>) -> Vec<PluginFolder> {
    let user = user.map(|path| PluginFolder {
        path,
        origin: Origin::User,
    });
    let system = system.into_iter().map(|path| PluginFolder {
        path: path.join("lcmd").join("plugins"),
        origin: Origin::System,
    });
    user.into_iter().chain(system).collect()
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn the_user_comes_first_and_relative_folders_are_left_out() {
        let paths = |value: Option<&str>| -> Vec<String> {
            folders(
                Some("/home/u/.local/share/lcmd/plugins".into()),
                data_folders(value.map(Into::into)),
            )
            .into_iter()
            .map(|folder| format!("{:?} {}", folder.origin, folder.path.display()))
            .collect()
        };
        let user = "User /home/u/.local/share/lcmd/plugins";
        for value in [None, Some("")] {
            assert_eq!(
                paths(value),
                [
                    user,
                    "System /usr/local/share/lcmd/plugins",
                    "System /usr/share/lcmd/plugins"
                ]
            );
        }
        assert_eq!(
            paths(Some("/app/share:share::.")),
            [user, "System /app/share/lcmd/plugins"]
        );
    }
}
