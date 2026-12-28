//! The viewer providers of the plugins that are on, which the viewer, Quick
//! View and the thumbnails ask. Nothing here starts a plugin.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use lcmd_core::plugin_viewer::PluginViewers;
use lcmd_core::plugins::PluginHost;

static VIEWERS: LazyLock<Arc<PluginViewers>> = LazyLock::new(|| {
    Arc::new(PluginViewers::new(Some(Arc::new(
        lcmd_gio::guess_mime_type,
    ))))
});

/// The providers that are on.
pub(crate) fn viewers() -> &'static Arc<PluginViewers> {
    &VIEWERS
}

/// Takes the providers of the plugins of `on`.
pub(super) fn set_enabled(host: Arc<PluginHost>, on: &BTreeSet<String>) {
    VIEWERS.set_enabled(host, on);
}

/// Forgets them (the application ends).
pub(super) fn clear() {
    VIEWERS.clear();
}
