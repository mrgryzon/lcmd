//! The viewer providers of plugins (`kind = "viewer"`,
//! `docs/PLUGIN_PROTOCOL.md`): which of them take a file, and what they show of
//! it.
//!
//! [`PluginViewers`] knows the providers that are on, from their manifests and
//! without starting anything. [`read`] asks a plugin, on the thread that
//! calls; everything it sends is checked and limited there.

pub mod read;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::{Arc, PoisonError, RwLock};

use crate::plugins::protocol::viewer::ViewerType;
use crate::plugins::{PluginHost, clean_text};
use crate::vfs::archive::plugin::MimeGuess;

pub use crate::plugins::protocol::viewer::Give;

/// What the remembered view of a provider starts with.
pub const KEY_PREFIX: &str = "plugin.";
/// The most views of plugins offered for one file.
pub const MAX_VIEWS: usize = 3;
/// How much of the start and end of a file the signatures look at.
pub use crate::plugins::protocol::archive::{HEAD_BYTES, TAIL_BYTES};

/// A table `kind = "viewer"` of a plugin that is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    /// The id of the plugin.
    pub plugin: String,
    /// The version of the plugin, part of the key of its thumbnails.
    pub version: String,
    /// The plugin's name, safe to show.
    pub plugin_name: String,
    /// The name of the table in the language of lcmd.
    pub name: String,
    pub table: ViewerType,
}

impl Provider {
    /// The name under which its view is remembered.
    #[must_use]
    pub fn key(&self) -> String {
        format!("{KEY_PREFIX}{}.{}", self.plugin, self.table.id)
    }

    #[must_use]
    pub fn is_picture(&self) -> bool {
        self.table.is_picture()
    }
}

#[derive(Default)]
struct State {
    host: Option<Arc<PluginHost>>,
    providers: Arc<Vec<Provider>>,
}

/// The viewer providers that are on.
#[derive(Default)]
pub struct PluginViewers {
    state: RwLock<State>,
    mime: Option<MimeGuess>,
}

impl PluginViewers {
    #[must_use]
    pub fn new(mime: Option<MimeGuess>) -> Self {
        Self {
            state: RwLock::default(),
            mime,
        }
    }

    /// Takes the providers of the plugins of `ids` (those that are on) from
    /// the manifests. Starts none.
    pub fn set_enabled(&self, host: Arc<PluginHost>, ids: &BTreeSet<String>) {
        let language = host.language().to_owned();
        let mut providers: Vec<Provider> = host
            .plugins()
            .into_iter()
            .filter(|plugin| ids.contains(&plugin.id))
            .flat_map(|plugin| {
                let plugin_name = clean_text(&plugin.name(&language));
                let manifest = plugin.manifest.as_ref().ok();
                let version = manifest.map(|manifest| manifest.version.clone());
                let tables = manifest
                    .map(crate::plugins::protocol::Manifest::viewer_types)
                    .unwrap_or_default();
                let language = language.clone();
                tables.into_iter().map(move |table| Provider {
                    plugin: plugin.id.clone(),
                    version: version.clone().unwrap_or_default(),
                    plugin_name: plugin_name.clone(),
                    name: clean_text(table.name_in(&language)),
                    table,
                })
            })
            .collect();
        providers.sort_by(|a, b| a.plugin.cmp(&b.plugin));
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        state.host = Some(host);
        state.providers = Arc::new(providers);
    }

    /// Forgets all providers.
    pub fn clear(&self) {
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        *state = State::default();
    }

    #[must_use]
    pub fn providers(&self) -> Arc<Vec<Provider>> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&state.providers)
    }

    /// The host to ask `provider` with; `None` when its plugin was turned off
    /// meanwhile.
    #[must_use]
    pub fn host_of(&self, provider: &Provider) -> Option<Arc<PluginHost>> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        state
            .providers
            .iter()
            .any(|known| known.plugin == provider.plugin && known.table.id == provider.table.id)
            .then(|| state.host.clone())
            .flatten()
    }

    /// Whether any provider has signatures, so that the start and end of a
    /// file are worth reading.
    #[must_use]
    pub fn has_signatures(&self) -> bool {
        self.providers()
            .iter()
            .any(|provider| !provider.table.signatures.is_empty())
    }

    /// The providers for a file with this name and these first and last bytes,
    /// at most [`MAX_VIEWS`].
    #[must_use]
    pub fn matching(&self, name: &str, head: &[u8], tail: &[u8]) -> Vec<Provider> {
        let providers = self.providers();
        if providers.is_empty() {
            return Vec::new();
        }
        let named = name.to_lowercase();
        let mime = self.mime.as_ref().and_then(|guess| guess(name, head));
        providers
            .iter()
            .filter(|provider| {
                let table = &provider.table;
                table
                    .suffixes
                    .iter()
                    .any(|suffix| named.len() > suffix.len() && named.ends_with(suffix))
                    || mime
                        .as_ref()
                        .is_some_and(|mime| table.mime_types.contains(mime))
                    || table
                        .signatures
                        .iter()
                        .any(|signature| signature.matches(head, tail))
            })
            .take(MAX_VIEWS)
            .cloned()
            .collect()
    }

    /// The provider of pictures for a file, told by its name only.
    #[must_use]
    pub fn picture_for_name(&self, name: &str) -> Option<Provider> {
        self.matching(name, &[], &[])
            .into_iter()
            .find(Provider::is_picture)
    }

    /// The provider that makes thumbnails of a file, told by its name only.
    #[must_use]
    pub fn thumbnail_for_name(&self, name: &str) -> Option<Provider> {
        self.matching(name, &[], &[])
            .into_iter()
            .find(|provider| provider.table.thumbnails)
    }
}
