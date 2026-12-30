//! The saved settings of plugins and the last answers of their commands' forms, as the
//! host and the jobs get them: a copy of the configuration, replaced after a change.

use std::collections::BTreeSet;
use std::sync::Arc;

use lcmd_core::Config;
use lcmd_core::plugins::{AnswerMemory, SavedPluginSettings};

use crate::window::LcmdWindow;

thread_local! {
    static SAVED: Arc<SavedPluginSettings> = {
        let key_path = crate::network::credentials::key_path();
        Arc::new(SavedPluginSettings::new(Arc::new(move |saved, plugin, key| {
            crate::network::credentials::lookup_setting_blocking(
                saved, plugin, key, key_path.clone(),
            )
        })))
    };
    static ANSWERS: Arc<AnswerMemory> = Arc::default();
}

/// What the host asks for settings and their passwords.
pub(super) fn saved() -> Arc<SavedPluginSettings> {
    SAVED.with(Arc::clone)
}

/// The last answers, for the jobs.
pub(crate) fn answers() -> Arc<AnswerMemory> {
    ANSWERS.with(Arc::clone)
}

/// Takes the settings and answers of a changed configuration; returns the
/// plugins whose settings or passwords are others now.
pub(super) fn configure(config: &Config) -> BTreeSet<String> {
    answers().load(&config.plugin_answers);
    saved().replace(config)
}

/// Writes the answers the user gave to the configuration, once a command has ended.
pub(crate) fn keep_answers(window: &LcmdWindow) {
    if let Some(changed) = answers().take_changed()
        && let Err(message) = window.save_config_setting("plugin_answers", &changed)
    {
        window.show_setting_error(&message);
    }
}
