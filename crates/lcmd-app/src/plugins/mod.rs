//! The plugins of the application: one host for all windows, made only when a
//! plugin is turned on or the Preferences page asks for it, and the plugins
//! the user has turned on in every file system registry. The page is
//! `settings/plugins_page.rs`; which plugins are on is
//! [`lcmd_core::PluginsConfig`].
//!
//! The places of plugins that are file systems are in [`places`], with the
//! form of a connection in [`form`], which also builds the form that a command
//! shows. The fields that metadata plugins give
//! files are in [`fields`], the viewers of files in [`viewers`].
//!
//! Nothing here starts a plugin: that happens when one of its archives is read
//! or one of its places opened.

pub(crate) mod commands;
pub(crate) mod fields;
pub(crate) mod form;
mod form_dialog;
pub(crate) mod places;
pub(crate) mod settings;
pub(crate) mod viewers;

#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use gtk::prelude::*;
use lcmd_core::network::NetworkLocation;
use lcmd_core::plugins::{
    FoundPlugin, PluginArchives, PluginFileSystem, PluginFileSystems, PluginHost, Status,
    clean_text,
};
use lcmd_core::plugins::{PluginSettings as _, RememberedParts, remembered_parts};
use lcmd_core::vfs::plugin::{SCHEME, plugin_of};
use lcmd_core::{Config, Location, Msg, PluginsConfig, Side, VfsRegistry};

use crate::i18n::{Fill as _, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

#[derive(Default)]
struct State {
    archives: Option<Rc<PluginArchives>>,
    /// Made with `archives`, on the same host.
    systems: Option<PluginFileSystems>,
    /// The saved places of plugins and the largest temporary copy, as of the
    /// last change of the configuration.
    locations: Vec<NetworkLocation>,
    copy_limit: Option<u64>,
    /// The ids of the plugins that are on.
    on: BTreeSet<String>,
    /// The registries of the windows and of the jobs.
    registries: Vec<Weak<VfsRegistry>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    /// What shows the plugins and is to be told of changes; `false`: gone.
    static VIEWS: RefCell<Vec<Rc<dyn Fn() -> bool>>> = const { RefCell::new(Vec::new()) };
}

/// The plugins found, after looking for them again, and the state of each.
pub(crate) fn found(config: &PluginsConfig) -> Vec<(FoundPlugin, Status)> {
    let archives = archives(config);
    let host = archives.host();
    host.plugins()
        .into_iter()
        .map(|plugin| {
            let status = host.status(&plugin.id);
            (plugin, status)
        })
        .collect()
}

/// Fills the custom columns of all windows again.
fn refresh_columns() {
    for window in crate::window::session_windows::open_windows() {
        window.refresh_field_columns();
    }
}

/// Lets a plugin that failed too often be started again.
pub(crate) fn retry(id: &str) {
    if let Some(archives) = STATE.with_borrow(|state| state.archives.clone()) {
        archives.host().retry(id);
        // What failed may work now.
        fields::store().clear();
        refresh_columns();
    }
    refresh_views();
}

/// The interface language as plugins get it: `pl`, `pt_BR`; `en` for none.
pub(crate) fn language() -> String {
    let language = lcmd_core::i18n::language().unwrap_or_default();
    match language.split(['.', '@']).next().unwrap_or_default() {
        "" | "C" | "POSIX" => "en".to_owned(),
        language => language.to_owned(),
    }
}

/// The host, made by the first call. Making it looks for plugins and starts
/// none; `config` says which of them are on.
fn archives(config: &PluginsConfig) -> Rc<PluginArchives> {
    if let Some(archives) = STATE.with_borrow(|state| state.archives.clone()) {
        return archives;
    }
    let mut options = lcmd_core::plugins::host_options(&language());
    options.settings = Some(settings::saved());
    // Commands show their forms ([`form_dialog`]).
    options.forms = true;
    let host = Arc::new(PluginHost::new(options));
    let archives = Rc::new(lcmd_core::plugins::archives(
        Arc::clone(&host),
        Some(Arc::new(lcmd_gio::guess_mime_type)),
    ));
    let systems = lcmd_core::plugins::file_systems(host, Some(places::saved_password()));
    let on = turned_on(&archives, config);
    archives.set_enabled(on.iter().cloned());
    systems.set_enabled(on.iter().cloned());
    fields::start(Arc::clone(archives.host()), &on);
    viewers::set_enabled(Arc::clone(archives.host()), &on);
    STATE.with_borrow_mut(|state| {
        state.on = on;
        state.archives = Some(Rc::clone(&archives));
        state.systems = Some(systems.clone());
    });
    push_configuration();
    update_registries(&archives);
    sync_commands(&archives);
    archives
}

fn sync_commands(archives: &PluginArchives) {
    let on = STATE.with_borrow(|state| state.on.clone());
    commands::sync(archives.host(), &on);
}

/// The ids of the plugins that are on.
fn turned_on(archives: &PluginArchives, config: &PluginsConfig) -> BTreeSet<String> {
    let found = archives.host().plugins();
    config.turned_on(&found).map(str::to_owned).collect()
}

/// The file systems of the plugins, making the host if need be.
pub(crate) fn systems(config: &PluginsConfig) -> PluginFileSystems {
    archives(config);
    // Made together with the archives.
    made_systems().expect("made with the host")
}

/// The file systems, when the host was made.
pub(crate) fn made_systems() -> Option<PluginFileSystems> {
    STATE.with_borrow(|state| state.systems.clone())
}

/// The file systems of the plugins that are on. Starts none, and without a
/// plugin that is on does nothing.
pub(crate) fn available(config: &PluginsConfig) -> Vec<PluginFileSystem> {
    if !config.any_on() {
        return Vec::new();
    }
    systems(config).available()
}

/// Tells the file systems the saved places and the copy limit.
fn push_configuration() {
    let (systems, locations, limit) = STATE.with_borrow(|state| {
        (
            state.systems.clone(),
            state.locations.clone(),
            state.copy_limit,
        )
    });
    places::set_saved(&locations);
    let Some(systems) = systems else {
        places::set_names(&locations, &[]);
        return;
    };
    systems.set_connections(
        locations
            .iter()
            .filter_map(NetworkLocation::plugin_connection),
    );
    systems.set_copy_limit(limit);
    places::set_names(&locations, &systems.available());
}

/// Takes the saved places, the copy limit and what is saved for plugins from a changed
/// configuration.
/// With a saved place of a plugin the host is made (to say why it cannot be
/// opened), without one and with no plugin on nothing happens.
pub(crate) fn configure(config: &Config) {
    let changed = settings::configure(config);
    let locations: Vec<NetworkLocation> = config
        .network
        .locations
        .iter()
        .filter(|location| location.plugin_place().is_some())
        .cloned()
        .collect();
    let needed = !locations.is_empty();
    STATE.with_borrow_mut(|state| {
        state.locations = locations;
        state.copy_limit = Some(config.archives.max_entry_bytes).filter(|limit| *limit > 0);
    });
    if needed && made_systems().is_none() {
        archives(&config.plugins);
    } else {
        push_configuration();
    }
    if !changed.is_empty() {
        read_again(&changed);
        tell_settings_views(&changed);
    }
}

/// What shows the settings of plugins, told which of them changed.
type SettingsView = Rc<dyn Fn(&BTreeSet<String>) -> bool>;

thread_local! {
    static SETTINGS_VIEWS: RefCell<Vec<SettingsView>> = RefCell::default();
}

/// Registers what shows settings of plugins; it is called after every change of
/// them until it returns `false`.
pub(crate) fn watch_settings(view: SettingsView) {
    SETTINGS_VIEWS.with_borrow_mut(|views| views.push(view));
}

fn tell_settings_views(changed: &BTreeSet<String>) {
    let views = SETTINGS_VIEWS.with_borrow(Clone::clone);
    let gone: Vec<SettingsView> = views.into_iter().filter(|view| !view(changed)).collect();
    SETTINGS_VIEWS.with_borrow_mut(|views| {
        views.retain(|view| !gone.iter().any(|other| Rc::ptr_eq(view, other)));
    });
}

/// Reads again what depends on the settings of the plugins `changed`: what they
/// show may be another now. Nothing is started but for what is shown.
fn read_again(changed: &BTreeSet<String>) {
    let Some((archives, on)) = STATE.with_borrow(|state| {
        let on: BTreeSet<String> = state.on.intersection(changed).cloned().collect();
        state.archives.clone().map(|archives| (archives, on))
    }) else {
        return;
    };
    let mut parts = RememberedParts::default();
    for plugin in archives.host().plugins() {
        if let Ok(manifest) = &plugin.manifest
            && on.contains(&plugin.id)
        {
            let of = remembered_parts(manifest);
            parts.columns |= of.columns;
            parts.views |= of.views;
            parts.places |= of.places;
            parts.archives |= of.archives;
        }
    }
    // New formats come with nothing remembered of what their plugins listed.
    if parts.archives {
        update_registries(&archives);
    }
    if parts.columns {
        fields::store().clear();
        refresh_columns();
    }
    if parts.views {
        for window in crate::window::session_windows::open_windows() {
            window.panel(Side::Left).refresh_thumbnail_size();
            window.panel(Side::Right).refresh_thumbnail_size();
            crate::viewer::viewer_integration::refresh_quick_view(&window);
        }
    }
    let mut tabs = Vec::new();
    if parts.places {
        for tab in tabs_at_places(&on) {
            tabs.push((tab.window, tab.side, tab.tab_id));
        }
    }
    if parts.archives {
        for tab in tabs_inside(&on) {
            tabs.push((tab.window, tab.side, tab.tab_id));
        }
    }
    for (window, side, tab_id) in tabs {
        window.dispatch(Msg::RefreshTab { side, tab_id });
    }
}

/// What stands for the saved settings of `plugin` in the key of what is kept of
/// its results; empty when nothing is saved.
pub(crate) fn settings_mark(plugin: &str) -> String {
    let Some(archives) = STATE.with_borrow(|state| state.archives.clone()) else {
        return String::new();
    };
    let found = archives.host().plugins();
    let Some(Ok(manifest)) = found
        .iter()
        .find(|found| found.id == plugin)
        .map(|found| &found.manifest)
    else {
        return String::new();
    };
    let values = settings::saved().values(plugin, &manifest.settings.fields);
    if values.is_empty() {
        return String::new();
    }
    serde_json::to_string(&values).unwrap_or_default()
}

fn registries() -> Vec<Arc<VfsRegistry>> {
    STATE.with_borrow_mut(|state| {
        state
            .registries
            .retain(|registry| registry.strong_count() > 0);
        state.registries.iter().filter_map(Weak::upgrade).collect()
    })
}

fn update_registries(archives: &PluginArchives) {
    let formats = archives.formats();
    let systems = made_systems();
    for registry in registries() {
        registry.set_plugin_formats(formats.clone());
        if let Some(systems) = &systems {
            registry.register_scheme(SCHEME, systems.vfs());
        }
    }
}

/// Gives a new registry the archive types and places of the plugins that are
/// on, now and after every change. With none on and no saved place of one,
/// nothing else happens.
pub(crate) fn attach(registry: &Arc<VfsRegistry>, config: &Config) {
    STATE.with_borrow_mut(|state| state.registries.push(Arc::downgrade(registry)));
    configure(config);
    let made = STATE.with_borrow(|state| state.archives.clone());
    let archives = match made {
        Some(archives) => archives,
        None if config.plugins.any_on() => archives(&config.plugins),
        None => return,
    };
    update_registries(&archives);
}

/// Applies `config` (a changed configuration, or other plugins found) in all
/// windows: panels inside an archive of a plugin that is off now leave it.
pub(crate) fn apply(config: &PluginsConfig) {
    let made = STATE.with_borrow(|state| state.archives.clone());
    if made.is_none() && !config.any_on() {
        refresh_views();
        return;
    }
    let archives = archives(config);
    let on = turned_on(&archives, config);
    let off: BTreeSet<String> =
        STATE.with_borrow(|state| state.on.difference(&on).cloned().collect());
    // Before the registries change: they know what reads what.
    let places = tabs_at_places(&off);
    let mut leaving = tabs_inside(&off);
    // A tab that leaves its place leaves the archive in it with it.
    leaving.retain(|inside| {
        !places
            .iter()
            .any(|place| place.window == inside.window && place.tab_id == inside.tab_id)
    });
    // Before the processes are stopped: the jobs end as cancelled.
    if let Some(window) = crate::window::session_windows::open_windows().first()
        && let Some(operations) = window.try_operations()
    {
        operations.cancel_plugin_commands(&off);
    }
    archives.set_enabled(on.iter().cloned());
    if let Some(systems) = made_systems() {
        systems.set_enabled(on.iter().cloned());
    }
    fields::set_enabled(&on);
    viewers::set_enabled(Arc::clone(archives.host()), &on);
    STATE.with_borrow_mut(|state| state.on = on);
    push_configuration();
    update_registries(&archives);
    refresh_columns();
    leave_places(&archives, places, &off);
    leave(&archives, leaving);
    sync_commands(&archives);
    for window in crate::window::session_windows::open_windows() {
        crate::viewer::viewer_integration::refresh_quick_view(&window);
    }
    refresh_views();
}

/// A tab that shows a place of the plugin `plugin`.
struct AtPlace {
    window: LcmdWindow,
    side: Side,
    tab_id: u64,
    plugin: String,
}

fn tabs_at_places(plugins: &BTreeSet<String>) -> Vec<AtPlace> {
    let mut at = Vec::new();
    if plugins.is_empty() {
        return at;
    }
    for window in crate::window::session_windows::open_windows() {
        for side in [Side::Left, Side::Right] {
            let tabs: Vec<(u64, Location)> = window.with_state(|state| {
                state
                    .panel(side)
                    .tabs
                    .iter()
                    .map(|tab| (tab.id, tab.location.clone()))
                    .collect()
            });
            for (tab_id, location) in tabs {
                if let Some(plugin) = plugin_of(&location).filter(|plugin| plugins.contains(plugin))
                {
                    at.push(AtPlace {
                        window: window.clone(),
                        side,
                        tab_id,
                        plugin,
                    });
                }
            }
        }
    }
    at
}

fn leave_places(archives: &PluginArchives, at: Vec<AtPlace>, off: &BTreeSet<String>) {
    let found = archives.host().plugins();
    let mut told: Vec<(LcmdWindow, String)> = Vec::new();
    for tab in at {
        tab.window.dispatch(Msg::LeavePlace {
            side: tab.side,
            tab_id: tab.tab_id,
            plugins: off.clone(),
            home: Location::local(glib::home_dir()),
        });
        if told.contains(&(tab.window.clone(), tab.plugin.clone())) {
            continue;
        }
        let name = plugin_name(&found, &tab.plugin);
        tab.window.notify(Notice::new(
            // Translators: {plugin} is the name of a plugin.
            gettext("The plugin “{plugin}” is off now, so lcmd left its folder")
                .fill(&[("plugin", &name)]),
        ));
        told.push((tab.window, tab.plugin));
    }
}

fn plugin_name(found: &[FoundPlugin], id: &str) -> String {
    found.iter().find(|plugin| plugin.id == id).map_or_else(
        || id.to_owned(),
        |plugin| clean_text(&plugin.name(&language())),
    )
}

/// A tab that shows the inside of an archive of the plugin `plugin`.
struct Inside {
    window: LcmdWindow,
    side: Side,
    tab_id: u64,
    /// The outermost archive the plugin reads.
    container: Location,
    plugin: String,
}

fn tabs_inside(plugins: &BTreeSet<String>) -> Vec<Inside> {
    let mut inside = Vec::new();
    if plugins.is_empty() {
        return inside;
    }
    for window in crate::window::session_windows::open_windows() {
        let archives = window.registry().archives();
        for side in [Side::Left, Side::Right] {
            let tabs: Vec<(u64, Location, Option<String>)> = window.with_state(|state| {
                state
                    .panel(side)
                    .tabs
                    .iter()
                    .map(|tab| {
                        let kind = tab
                            .fs_info
                            .as_ref()
                            .map(|info| info.kind.as_str().to_owned());
                        (tab.id, tab.location.clone(), kind)
                    })
                    .collect()
            });
            for (tab_id, location, kind) in tabs {
                let mut found = None;
                let mut level = &location;
                let mut deepest = true;
                while let Location::Archive { container, .. } = level {
                    // What the listing on show said, in case the index is gone
                    // and the name says nothing.
                    let shown = kind.as_deref().filter(|_| deepest).and_then(|kind| {
                        let rest = kind.strip_prefix("archive/plugin/")?;
                        rest.split_once('/').map(|(plugin, _)| plugin.to_owned())
                    });
                    if let Some(plugin) = shown
                        .or_else(|| archives.plugin_reading(container))
                        .filter(|plugin| plugins.contains(plugin))
                    {
                        found = Some((container.as_ref().clone(), plugin));
                    }
                    deepest = false;
                    level = container;
                }
                if let Some((container, plugin)) = found {
                    inside.push(Inside {
                        window: window.clone(),
                        side,
                        tab_id,
                        container,
                        plugin,
                    });
                }
            }
        }
    }
    inside
}

fn leave(archives: &PluginArchives, inside: Vec<Inside>) {
    let found = archives.host().plugins();
    let mut told: Vec<(LcmdWindow, String)> = Vec::new();
    for tab in inside {
        tab.window.dispatch(Msg::LeaveArchive {
            side: tab.side,
            tab_id: tab.tab_id,
            container: tab.container,
        });
        if told.contains(&(tab.window.clone(), tab.plugin.clone())) {
            continue;
        }
        let name = plugin_name(&found, &tab.plugin);
        tab.window.notify(Notice::new(
            // Translators: {plugin} is the name of a plugin.
            gettext("The plugin “{plugin}” is off now, so lcmd left its archive")
                .fill(&[("plugin", &name)]),
        ));
        told.push((tab.window, tab.plugin));
    }
}

/// Looks for plugins again. One that has changed is stopped.
pub(crate) fn rescan(config: &PluginsConfig) {
    let Some(made) = STATE.with_borrow(|state| state.archives.clone()) else {
        archives(config);
        refresh_views();
        return;
    };
    let before = made.host().plugins();
    made.host().rescan();
    if made.host().plugins() == before {
        refresh_views();
    } else {
        apply(config);
    }
}

/// Registers what shows the plugins; it is called after every change until it
/// returns `false`.
pub(crate) fn watch(view: Rc<dyn Fn() -> bool>) {
    VIEWS.with_borrow_mut(|views| views.push(view));
}

fn refresh_views() {
    let views = VIEWS.with_borrow(Clone::clone);
    let gone: Vec<Rc<dyn Fn() -> bool>> = views.into_iter().filter(|view| !view()).collect();
    VIEWS.with_borrow_mut(|views| {
        views.retain(|view| !gone.iter().any(|other| Rc::ptr_eq(view, other)));
    });
}

/// Ends all plugins, before the application ends: no plugin is used any more,
/// the copies made for them are deleted and their processes are gone when this
/// returns (at once unless one does not react; a few seconds at most then,
/// with the windows out of sight).
pub(crate) fn shutdown() {
    let Some(archives) = STATE.with_borrow(|state| state.archives.clone()) else {
        return;
    };
    for registry in registries() {
        registry.set_plugin_formats(Vec::new());
        registry.unregister_scheme(SCHEME);
    }
    fields::set_enabled(&BTreeSet::new());
    viewers::clear();
    let host = archives.host();
    if host
        .plugins()
        .iter()
        .any(|plugin| host.status(&plugin.id).running)
    {
        for window in crate::window::session_windows::open_windows() {
            window.set_visible(false);
        }
        if let Some(display) = gtk::gdk::Display::default() {
            display.flush();
        }
    }
    host.shutdown();
}

/// The host, when one was made.
#[cfg(test)]
pub(crate) fn test_host() -> Option<Arc<PluginHost>> {
    STATE.with_borrow(|state| {
        state
            .archives
            .as_ref()
            .map(|archives| Arc::clone(archives.host()))
    })
}
