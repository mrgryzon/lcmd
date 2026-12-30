//! Cloud object stores (S3 and compatible, Azure Blob Storage) in the app.
//!
//! One [`CloudVfs`] serves the whole process (it owns a small runtime); every
//! window's registry routes the `s3:`, `azure:`, `az:`, `adls:` and `azfiles:`
//! schemes to it.
//! Before a saved location is opened its bucket or container is configured
//! with the location's settings and secret: the secret comes from the
//! credential store (keyring or encrypted settings, see [`crate::network::credentials`])
//! or is asked for, and is handed to the backend only. A bucket nobody
//! configured is reached anonymously (public data).
//!
//! The backend blocks: checks run with `gio::spawn_blocking`, listings and
//! jobs on their own worker threads, never on the main loop.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use gtk::prelude::*;
use lcmd_cloud::{CloudConfig, CloudVfs, Timeouts};
use lcmd_core::network::{
    CloudProvider, CloudUri, CredentialMode, Lookup, NetworkLocation, Secret,
    SessionCloudConnection,
};
use lcmd_core::{CancelToken, Location, Msg, Session, Side, VfsRegistry};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

static BACKEND: OnceLock<Option<CloudVfs>> = OnceLock::new();

/// The process-wide backend (`None` when its runtime could not start).
pub fn backend() -> Option<&'static CloudVfs> {
    BACKEND.get_or_init(|| CloudVfs::new().ok()).as_ref()
}

/// Whether cloud locations can be opened.
pub fn available() -> bool {
    backend().is_some()
}

/// Routes the cloud schemes of `registry` to the shared backend.
pub fn install(registry: &VfsRegistry) {
    if let Some(backend) = backend() {
        let vfs: Arc<dyn lcmd_core::Vfs> = Arc::new(backend.clone());
        for scheme in CloudVfs::schemes() {
            registry.register_scheme(scheme, vfs.clone());
        }
    }
}

/// Whether `text` is a cloud location URI lcmd can open (no credentials, no
/// query, a bucket or container).
pub fn valid_uri(text: &str) -> bool {
    available() && CloudUri::parse(text).is_ok()
}

/// `text` (a relative path typed in the address bar) resolved against the
/// cloud folder `base`; `..` stops at the bucket or container, or at the
/// account level when the account is browsed there (then the first name is a
/// bucket or container).
pub fn resolve_relative(base: &str, text: &str) -> Option<String> {
    let uri = CloudUri::parse(base).ok()?;
    let account_level =
        uri.is_account_root() || lcmd_core::network::is_cloud_account_browsable(&uri);
    // The names below the top `..` may reach.
    let mut parts: Vec<String> = Vec::new();
    if account_level && !uri.container.is_empty() {
        parts.push(uri.container.clone());
    }
    if !uri.key.is_empty() {
        parts.extend(uri.key.split('/').map(str::to_owned));
    }
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name.to_owned()),
        }
    }
    let resolved = if account_level {
        let Some((first, rest)) = parts.split_first() else {
            return Some(uri.account_root().to_uri());
        };
        let mut bucket = uri.account_root().child(first)?;
        bucket.key = rest.join("/");
        bucket
    } else {
        let mut bucket = uri;
        bucket.key = parts.join("/");
        bucket
    };
    resolved.validate().ok()?;
    Some(resolved.to_uri())
}

/// The saved location `uri` belongs to: in the same bucket or container, the
/// one whose folder holds `uri` (the longest), else one of its account level,
/// else any of that bucket.
pub fn saved_location_for(locations: &[NetworkLocation], uri: &str) -> Option<NetworkLocation> {
    let target = CloudUri::parse(uri).ok()?;
    let mut best: Option<(usize, &NetworkLocation)> = None;
    for location in locations {
        let Some(saved) = location.cloud() else {
            continue;
        };
        let score = if saved.is_account_root() {
            if saved.account_root() != target.account_root() {
                continue;
            }
            1
        } else {
            if target.is_account_root() || saved.store_id() != target.store_id() {
                continue;
            }
            let within = saved.key.is_empty()
                || target.key == saved.key
                || target
                    .key
                    .strip_prefix(&saved.key)
                    .is_some_and(|rest| rest.starts_with('/'));
            if within { saved.key.len() + 2 } else { 0 }
        };
        if best.is_none_or(|(current, _)| score > current) {
            best = Some((score, location));
        }
    }
    best.map(|(_, location)| location.clone())
}

/// A connection of this run, or of the session it started from.
struct Known {
    connection: SessionCloudConnection,
    /// The id of the saved location it was made from.
    saved: Option<String>,
}

thread_local! {
    /// The connections by their address, for the session.
    static KNOWN: RefCell<BTreeMap<String, Known>> = const { RefCell::new(BTreeMap::new()) };
}

/// How the address of a cloud folder is reached.
enum Way {
    Location(Box<NetworkLocation>),
    /// The session had it, but its server cannot be told (a damaged value);
    /// the root it was remembered for.
    Unknown(CloudUri),
}

/// The bucket or container of `uri` itself (the account, at its level).
fn root_of(uri: &CloudUri) -> CloudUri {
    let mut root = uri.clone();
    root.key.clear();
    root
}

/// The remembered connection for `uri`: of its bucket or container, else of
/// its account. One made from a saved location that still exists is left
/// out, as the location says more.
fn known_for(locations: &[NetworkLocation], uri: &CloudUri) -> Option<SessionCloudConnection> {
    KNOWN.with_borrow(|known| {
        let found = known
            .get(&root_of(uri).to_uri())
            .or_else(|| known.get(&uri.account_root().to_uri()))?;
        let still_saved = found
            .saved
            .as_ref()
            .is_some_and(|id| locations.iter().any(|location| location.id == *id));
        (!still_saved).then(|| found.connection.clone())
    })
}

/// How `uri` is reached: by the saved location that fits it, or as the
/// session remembers a connection that was not saved.
fn way_to(locations: &[NetworkLocation], uri: &str) -> Option<Way> {
    let target = CloudUri::parse(uri).ok()?;
    let saved = saved_location_for(locations, uri);
    let Some(known) = known_for(locations, &target) else {
        return saved.map(|location| Way::Location(Box::new(location)));
    };
    let remembered = CloudUri::parse(&known.address).ok()?;
    if let Some(location) = saved {
        // A location of this very bucket says more than its whole account.
        let closer = remembered.is_account_root()
            && location
                .cloud()
                .is_some_and(|cloud| !cloud.is_account_root());
        if closer || known.same_server(&location) {
            return Some(Way::Location(Box::new(location)));
        }
    }
    Some(match known.location() {
        Some(location) => Way::Location(Box::new(location)),
        None => Way::Unknown(remembered),
    })
}

/// Forgets what this process knows about connections, as a new one.
#[cfg(test)]
pub(crate) fn forget_remembered() {
    KNOWN.with_borrow_mut(BTreeMap::clear);
    SAVED.with_borrow_mut(BTreeMap::clear);
}

thread_local! {
    /// What the saved locations of each bucket, container or account said
    /// when they were last looked at.
    static SAVED: RefCell<BTreeMap<String, Vec<SessionCloudConnection>>> =
        const { RefCell::new(BTreeMap::new()) };
}

/// What the backend is told about: the bucket or container of `uri`, or the
/// whole account where one configuration serves all of it.
fn served(uri: &CloudUri) -> CloudUri {
    if uri.provider.is_hierarchical() {
        uri.account_root()
    } else {
        root_of(uri)
    }
}

fn needs_nothing(mode: CredentialMode) -> bool {
    matches!(
        mode,
        CredentialMode::Anonymous | CredentialMode::Environment
    )
}

fn has_endpoint(connections: &[SessionCloudConnection]) -> bool {
    connections
        .iter()
        .any(|connection| connection.damaged || connection.endpoint.is_some())
}

/// Connects `location` to `cloud` when that needs no question, else keeps the
/// address back until it is signed in.
fn connect_or_hold(
    backend: &CloudVfs,
    cloud: &CloudUri,
    location: Option<&NetworkLocation>,
    timeouts: Timeouts,
) {
    let connected = location.is_some_and(|location| {
        needs_nothing(location.credential)
            && backend
                .configure(cloud, &CloudConfig::from_location(location, None, timeouts))
                .is_ok()
    });
    if !connected {
        backend.hold(cloud);
    }
}

/// Applies the saved locations to the backend, at the start and whenever they
/// change: an address of a location with an endpoint of its own never goes to
/// another server, whatever leads to it (a typed target, a job of the queue).
/// It is connected at once or held back until someone signs in. Locations at
/// the provider's own service connect as ever.
fn sync_saved(locations: &[NetworkLocation], timeouts: Timeouts) {
    let Some(backend) = backend() else {
        return;
    };
    let mut now: BTreeMap<String, (CloudUri, Vec<SessionCloudConnection>)> = BTreeMap::new();
    for location in locations {
        let (Some(uri), Some(connection)) =
            (location.cloud(), SessionCloudConnection::of(location))
        else {
            continue;
        };
        let cloud = served(&uri);
        let (_, group) = now
            .entry(cloud.to_uri())
            .or_insert_with(|| (cloud, Vec::new()));
        if !group.contains(&connection) {
            group.push(connection);
        }
    }
    let before = SAVED.with_borrow_mut(|saved| {
        std::mem::replace(
            saved,
            now.iter()
                .map(|(key, (_, group))| (key.clone(), group.clone()))
                .collect(),
        )
    });
    // A deleted location leaves its address held, but not the whole of S3.
    for (key, group) in &before {
        if let Ok(cloud) = CloudUri::parse(key)
            && !now.contains_key(key)
        {
            backend.set_apart(&cloud, false);
            if cloud.is_account_root() && cloud.provider == CloudProvider::S3 && has_endpoint(group)
            {
                backend.unhold(&cloud);
            }
        }
    }
    for (key, (cloud, group)) in &now {
        // The locations of the whole account this bucket or container is in.
        let account = now
            .get(&cloud.account_root().to_uri())
            .map(|(_, account)| account.as_slice())
            .filter(|account| !cloud.is_account_root() && has_endpoint(account));
        // One that reaches the same server as its account is covered by it.
        let covered = account.is_some_and(|account| {
            group.iter().all(|own| {
                account.iter().any(|other| {
                    (&own.endpoint, &own.region, own.path_style)
                        == (&other.endpoint, &other.region, other.path_style)
                })
            })
        });
        backend.set_apart(
            cloud,
            !covered && (account.is_some() || has_endpoint(group)),
        );
        let old = before.get(key);
        let unchanged = old.is_some_and(|old| {
            old.len() == group.len() && group.iter().all(|connection| old.contains(connection))
        });
        if unchanged {
            continue;
        }
        // What this run connected by itself and no location describes any
        // more is forgotten with the change.
        let matches_saved = |known: &Known| {
            group
                .iter()
                .any(|connection| known.connection.same_server(&location_of(connection)))
        };
        let as_saved = KNOWN.with_borrow_mut(|known| {
            if old.is_some() && known.get(key).is_some_and(|known| !matches_saved(known)) {
                known.remove(key);
                return false;
            }
            known.get(key).is_some_and(matches_saved)
        });
        if backend.is_configured(cloud) && (old.is_none() || as_saved) {
            continue;
        }
        if !has_endpoint(group) {
            // The endpoint was taken away: the provider's own service again.
            if old.is_some_and(|old| has_endpoint(old)) {
                backend.forget(cloud);
                backend.unhold(cloud);
            }
            continue;
        }
        let first = &group[0];
        let location = group
            .iter()
            .all(|connection| first.same_server(&location_of(connection)))
            .then(|| first.location())
            .flatten();
        let asks = !location
            .as_ref()
            .is_some_and(|location| needs_nothing(location.credential));
        if covered && asks {
            // The account's hold or configuration stands for it.
            backend.forget(cloud);
            backend.unhold(cloud);
            continue;
        }
        connect_or_hold(backend, cloud, location.as_ref(), timeouts);
    }
}

/// `connection` as a location, to compare it with others.
fn location_of(connection: &SessionCloudConnection) -> NetworkLocation {
    NetworkLocation {
        uri: connection.address.clone(),
        endpoint: connection.endpoint.clone(),
        region: connection.region.clone(),
        path_style: connection.path_style,
        credential: connection.credential,
        ..NetworkLocation::default()
    }
}

/// The saved locations changed (added, edited, removed, imported).
pub fn locations_changed(locations: &[NetworkLocation], connect_timeout_seconds: u32) {
    sync_saved(
        locations,
        Timeouts::with_connect_seconds(connect_timeout_seconds),
    );
}

/// Before the first window lists anything: takes in the saved locations and
/// the connections the restored session remembers, so that no address goes to
/// another server than its own (the provider's, without signing in).
pub fn prepare(
    session: Option<&Session>,
    locations: &[NetworkLocation],
    connect_timeout_seconds: u32,
) {
    let Some(backend) = backend() else {
        return;
    };
    let timeouts = Timeouts::with_connect_seconds(connect_timeout_seconds);
    sync_saved(locations, timeouts);
    let Some(session) = session else {
        return;
    };
    KNOWN.with_borrow_mut(|known| {
        for connection in &session.cloud_connections {
            known.insert(
                connection.address.clone(),
                Known {
                    connection: connection.clone(),
                    saved: None,
                },
            );
        }
    });
    for uri in session.remote_uris() {
        match way_to(locations, uri) {
            // Only what is remembered: the saved locations are done.
            Some(Way::Location(location)) if location.id.is_empty() => {
                if let Some(cloud) = location.cloud() {
                    connect_or_hold(backend, &served(&cloud), Some(&location), timeouts);
                }
            }
            Some(Way::Unknown(root)) => backend.hold(&served(&root)),
            _ => {}
        }
    }
}

/// What `session` has to remember about the cloud connections of its
/// addresses that no saved location describes.
pub fn remembered(session: &Session, locations: &[NetworkLocation]) -> Vec<SessionCloudConnection> {
    let mut found = BTreeMap::new();
    for uri in session.remote_uris() {
        let Ok(target) = CloudUri::parse(uri) else {
            continue;
        };
        let Some(known) = known_for(locations, &target) else {
            continue;
        };
        let saved = locations.iter().any(|location| {
            location
                .cloud()
                .is_some_and(|cloud| root_of(&cloud).to_uri() == known.address)
                && known.same_server(location)
        });
        // The provider's own service without signing in is what an address
        // means by itself, unless its account is connected elsewhere.
        let plain = SessionCloudConnection {
            address: known.address.clone(),
            credential: CredentialMode::Anonymous,
            ..SessionCloudConnection::default()
        };
        let account = target.account_root().to_uri();
        let by_itself = known == plain
            && (known.address == account || !KNOWN.with_borrow(|all| all.contains_key(&account)));
        if !saved && !by_itself {
            found.insert(known.address.clone(), known);
        }
    }
    found.into_values().collect()
}

fn timeouts(window: &LcmdWindow) -> Timeouts {
    Timeouts::with_connect_seconds(window.config_snapshot().network.connect_timeout_seconds)
}

/// Configures the bucket or container of `location` with its settings and
/// secret. `entered` is a secret the user just typed (the connect dialog);
/// otherwise a location that uses keys looks its secret up, asking for it when
/// none is saved or the location asks every time. `done` gets `Err` with a
/// sentence, or `Err(None)` when the user cancelled.
pub fn configure(
    window: &LcmdWindow,
    location: &NetworkLocation,
    entered: Option<Secret>,
    done: impl FnOnce(Result<(), Option<String>>) + 'static,
) {
    let Some(backend) = backend() else {
        done(Err(Some(gettext("Cloud storage is not available."))));
        return;
    };
    let Some(uri) = location.cloud() else {
        done(Err(Some(gettext(
            "The address is not a cloud storage location.",
        ))));
        return;
    };
    let timeouts = timeouts(window);
    let saved = window
        .config_snapshot()
        .network
        .locations
        .iter()
        .any(|saved| saved.id == location.id)
        .then(|| location.id.clone());
    let apply = {
        let location = location.clone();
        // `key_id`: typed with the secret, for a location without one.
        move |secret: Option<Secret>, key_id: Option<String>| -> Result<(), Option<String>> {
            let mut location = location.clone();
            location.username = key_id.or(location.username);
            let config = CloudConfig::from_location(&location, secret, timeouts);
            backend
                .configure(&uri, &config)
                .map_err(|error| Some(error.to_string()))?;
            if let Some(connection) = SessionCloudConnection::of(&location) {
                KNOWN.with_borrow_mut(|known| {
                    known.insert(
                        connection.address.clone(),
                        Known {
                            connection,
                            saved: saved.clone(),
                        },
                    );
                });
            }
            Ok(())
        }
    };
    let needs_secret = matches!(
        location.credential,
        CredentialMode::Ask | CredentialMode::Stored
    );
    if !needs_secret || entered.is_some() {
        done(apply(entered, None));
        return;
    }
    let window = window.clone();
    let location = location.clone();
    glib::spawn_future_local(async move {
        let mut notice = None;
        if location.credential == CredentialMode::Stored {
            match crate::network::credentials::lookup(&location).await {
                Lookup::Found { secret, .. } => {
                    done(apply(Some(secret), None));
                    return;
                }
                Lookup::Missing => {}
                Lookup::Unreadable(error) => {
                    notice = Some(crate::network::credentials::describe(&error));
                }
            }
        }
        // A secret typed earlier in this run: ask the service whether that
        // is why the location is asked about again.
        let configured = location
            .cloud()
            .filter(|uri| self::backend().is_some_and(|backend| backend.is_configured(uri)));
        if notice.is_none()
            && let Some(uri) = configured
            && check(&uri)
                .await
                .is_err_and(|failure| failure.summary == lcmd_cloud::refused_secret())
        {
            notice = Some(gettext("The server did not accept the secret."));
        }
        ask_secret(
            &window,
            &location,
            notice.as_deref(),
            move |typed| match typed {
                Some((key_id, secret)) => done(apply(Some(secret), key_id)),
                None => done(Err(None)),
            },
        );
    });
}

/// Lists the root of the bucket or container of `uri` on a worker thread:
/// `Err` with the reason when it does not exist or the credentials fail.
pub async fn check(uri: &CloudUri) -> Result<(), Failure> {
    let Some(backend) = backend() else {
        return Err(Failure::new(gettext("Cloud storage is not available.")));
    };
    let uri = uri.clone();
    gio::spawn_blocking(move || backend.check(&uri, &CancelToken::default()))
        .await
        .unwrap_or_else(|_| {
            Err(lcmd_core::VfsError::Io {
                location: String::new(),
                source: std::io::Error::other("the check stopped unexpectedly"),
            })
        })
        .map_err(|error| Failure {
            summary: describe(&error),
            detail: lcmd_cloud::detail_of(&error).map(str::to_owned),
        })
}

/// Why a cloud storage check failed: a sentence, and the technical details
/// (HTTP status, the service's error code and message, the connection
/// problem; no secrets) for the expandable part of the form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub summary: String,
    pub detail: Option<String>,
}

impl Failure {
    pub fn new(summary: String) -> Self {
        Self {
            summary,
            detail: None,
        }
    }
}

/// The sentence of a backend error (its message without the location prefix).
pub fn describe(error: &lcmd_core::VfsError) -> String {
    match error {
        lcmd_core::VfsError::Io { source, .. } => source.to_string(),
        other => other.to_string(),
    }
}

fn navigate(window: &LcmdWindow, side: Side, uri: &str) {
    window.dispatch(Msg::SwitchActiveTo(side));
    window.dispatch(Msg::Navigate(Location::Remote {
        uri: uri.to_owned(),
    }));
}

fn report(window: &LcmdWindow, name: &str, error: Option<String>) {
    if let Some(message) = error {
        // Translators: {name} is a location name, {message} the reason.
        window.show_setting_error(
            &gettext("{name}: {message}").fill(&[("name", &name), ("message", &message)]),
        );
    }
}

/// Configures a saved cloud location and opens it in `side`'s panel.
pub fn connect(window: &LcmdWindow, side: Side, location: &NetworkLocation) {
    let weak = window.downgrade();
    let uri = location
        .cloud()
        .map_or_else(|| location.uri.clone(), |cloud| cloud.to_uri());
    let name = location.display_name();
    configure(window, location, None, move |result| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(()) => navigate(&window, side, &uri),
            Err(error) => report(&window, &name, error),
        }
    });
}

/// Opens a typed or restored cloud URI: with the saved location of its bucket
/// (or the way the session remembers) when it is not configured yet, else
/// directly (configured or anonymous).
pub fn open_uri(window: &LcmdWindow, side: Side, uri: &str) {
    let Some(backend) = backend() else {
        return;
    };
    let canonical = CloudUri::parse(uri).map_or_else(|_| uri.to_owned(), |cloud| cloud.to_uri());
    let way = way_to(&window.config_snapshot().network.locations, uri);
    match way {
        Some(Way::Location(location))
            if !location
                .cloud()
                .is_some_and(|cloud| backend.is_configured(&cloud)) =>
        {
            let weak = window.downgrade();
            let name = location.display_name();
            configure(window, &location, None, move |result| {
                let Some(window) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(()) => navigate(&window, side, &canonical),
                    Err(error) => report(&window, &name, error),
                }
            });
        }
        _ => navigate(window, side, &canonical),
    }
}

/// Whether [`open_uri`] would first set up the saved location of `uri`'s
/// bucket: until then nothing should ask the service about it.
pub fn needs_login(window: &LcmdWindow, uri: &str) -> bool {
    let Some(backend) = backend() else {
        return false;
    };
    match way_to(&window.config_snapshot().network.locations, uri) {
        Some(Way::Location(location)) => !location
            .cloud()
            .is_some_and(|cloud| backend.is_configured(&cloud)),
        _ => false,
    }
}

/// The Retry button of a panel showing a cloud location: configures its saved
/// or remembered location again (the secret may have changed, a restored
/// session never had it), then runs `done`. When the server of a remembered
/// one cannot be told, the Connect dialog opens. `false` when nothing is known
/// about the location (the caller just refreshes).
pub fn reconnect(window: &LcmdWindow, side: Side, done: impl FnOnce() + 'static) -> bool {
    let Location::Remote { uri } = window.location(side) else {
        return false;
    };
    if !valid_uri(&uri) {
        return false;
    }
    let location = match way_to(&window.config_snapshot().network.locations, &uri) {
        Some(Way::Location(location)) => location,
        Some(Way::Unknown(_)) => {
            crate::network::present(window, side, Some(&uri));
            return true;
        }
        // Held, and its location is gone: only the dialog leads on.
        None if CloudUri::parse(&uri).is_ok_and(|cloud| {
            backend().is_some_and(|backend| {
                backend.is_held(&served(&cloud)) || backend.is_held(&cloud.account_root())
            })
        }) =>
        {
            crate::network::present(window, side, Some(&uri));
            return true;
        }
        None => return false,
    };
    let weak = window.downgrade();
    let name = location.display_name();
    configure(window, &location, None, move |result| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(()) => done(),
            Err(error) => report(&window, &name, error),
        }
    });
    true
}

/// Configures the saved or remembered locations of the cloud folders the panels show after
/// a restart (their secrets are not in the session), then reloads them.
/// Locations that ask every time are left for the Retry button.
pub fn restore(window: &LcmdWindow) {
    for side in [Side::Left, Side::Right] {
        let Location::Remote { uri } = window.location(side) else {
            continue;
        };
        if !valid_uri(&uri) {
            continue;
        }
        let Some(Way::Location(location)) =
            way_to(&window.config_snapshot().network.locations, &uri)
        else {
            continue;
        };
        if location.credential == CredentialMode::Ask
            || backend()
                .zip(location.cloud())
                .is_some_and(|(backend, cloud)| backend.is_configured(&cloud))
        {
            continue;
        }
        let weak = window.downgrade();
        configure(window, &location, None, move |result| {
            if let (Ok(()), Some(window)) = (result, weak.upgrade())
                && window.location(side) == (Location::Remote { uri: uri.clone() })
            {
                window.dispatch(Msg::SwitchActiveTo(side));
                window.dispatch(Msg::Refresh);
            }
        });
    }
}

/// Configures `location` and lists its bucket or container once, for "Test
/// connection" and the connect dialog. `done` gets a [`Failure`] either way
/// (`Err(None)`: cancelled).
pub fn test(
    window: &LcmdWindow,
    location: &NetworkLocation,
    entered: Option<Secret>,
    done: impl FnOnce(Result<(), Option<Failure>>) + 'static,
) {
    let Some(uri) = location.cloud() else {
        done(Err(Some(Failure::new(gettext(
            "The address is not a cloud storage location.",
        )))));
        return;
    };
    configure(window, location, entered, move |result| match result {
        Ok(()) => {
            glib::spawn_future_local(async move {
                done(check(&uri).await.map_err(Some));
            });
        }
        Err(error) => done(Err(error.map(Failure::new))),
    });
}

/// Asks for the secret of `location` (once; it is not saved here).
fn ask_secret(
    window: &LcmdWindow,
    location: &NetworkLocation,
    notice: Option<&str>,
    done: impl FnOnce(Option<(Option<String>, Secret)>) + 'static,
) {
    let provider = location.cloud().map(|cloud| cloud.provider);
    let azure = provider.is_some_and(CloudProvider::has_account);
    // A connection the session remembers has no key id.
    let key_id = (provider == Some(CloudProvider::S3) && location.username.is_none()).then(|| {
        let entry = gtk::Entry::new();
        let label = gettext("Access key ID");
        entry.set_placeholder_text(Some(&label));
        entry.update_property(&[gtk::accessible::Property::Label(&label)]);
        entry.set_activates_default(true);
        entry
    });
    // Translators: {name} is the name of a saved cloud storage location.
    let body = gettext("Enter the secret of “{name}” to connect.")
        .fill(&[("name", &location.display_name())]);
    let alert = crate::dialogs::question_dialog::QuestionDialog::new(
        Some(&gettext("Secret required")),
        Some(&body),
    );
    let entry = gtk::PasswordEntry::new();
    entry.set_show_peek_icon(true);
    let label = if azure {
        gettext("Account key or SAS token")
    } else {
        gettext("Secret access key")
    };
    entry.set_placeholder_text(Some(&label));
    entry.update_property(&[gtk::accessible::Property::Label(&label)]);
    entry.set_activates_default(true);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if let Some(notice) = notice {
        content.append(&crate::network::login_warning(notice));
    }
    if let Some(key_id) = &key_id {
        content.append(key_id);
    }
    content.append(&entry);
    alert.set_extra_child(Some(&content));
    alert.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("connect", &gettext("Connect")),
    ]);
    alert.set_response_appearance("connect", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("connect"));
    alert.set_close_response("cancel");
    let done = Rc::new(RefCell::new(Some(done)));
    let field = entry.clone();
    let id_field = key_id.clone();
    alert.connect_response(None, move |_, response| {
        let id = id_field
            .as_ref()
            .map(|field| field.text().trim().to_owned());
        let typed =
            (response == "connect" && !field.text().is_empty() && id.as_deref() != Some(""))
                .then(|| (id, Secret::new(field.text().as_str())));
        field.set_text("");
        if let Some(done) = done.borrow_mut().take() {
            done(typed);
        }
    });
    match &key_id {
        Some(key_id) => crate::dialogs::dialog_defaults::initial_focus(&alert, key_id),
        None => crate::dialogs::dialog_defaults::initial_focus(&alert, &entry),
    }
    alert.present(Some(window));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(name: &str, uri: &str) -> NetworkLocation {
        NetworkLocation {
            id: name.to_owned(),
            name: name.to_owned(),
            uri: uri.to_owned(),
            ..NetworkLocation::default()
        }
    }

    #[test]
    fn relative_paths_resolve_within_the_bucket() {
        assert_eq!(
            resolve_relative("s3://bucket/a/b", "c/d").as_deref(),
            Some("s3://bucket/a/b/c/d")
        );
        assert_eq!(
            resolve_relative("s3://bucket/a/b", "../../../x").as_deref(),
            Some("s3://bucket/x")
        );
        assert_eq!(
            resolve_relative("azure://acct/data/", "..").as_deref(),
            Some("azure://acct/data/")
        );
        assert_eq!(resolve_relative("sftp://host/a", "b"), None);
        // The account level: the first name is a bucket.
        assert_eq!(
            resolve_relative("s3:///", "photos/a").as_deref(),
            Some("s3://photos/a")
        );
        assert_eq!(resolve_relative("s3:///", "..").as_deref(), Some("s3:///"));
        let browsed = CloudUri::parse("azure://resolvetest/").unwrap();
        lcmd_core::network::set_cloud_account_browsable(&browsed, true);
        assert_eq!(
            resolve_relative("azure://resolvetest/data/a", "../../other").as_deref(),
            Some("azure://resolvetest/other/")
        );
        assert_eq!(
            resolve_relative("azure://resolvetest/data/", "..").as_deref(),
            Some("azure://resolvetest/")
        );
        lcmd_core::network::set_cloud_account_browsable(&browsed, false);
    }

    #[test]
    fn uris_find_the_saved_location_of_their_bucket() {
        let locations = [
            saved("ftp", "ftp://bucket/"),
            saved("root", "s3://bucket/"),
            saved("photos", "s3://bucket/photos"),
            saved("other", "s3://other/"),
            saved("blob", "azure://acct/data/"),
        ];
        let found = |uri: &str| saved_location_for(&locations, uri).map(|location| location.name);
        assert_eq!(found("s3://bucket/photos/2026").as_deref(), Some("photos"));
        assert_eq!(found("s3://bucket/photos").as_deref(), Some("photos"));
        assert_eq!(found("s3://bucket/photos-old").as_deref(), Some("root"));
        assert_eq!(found("s3://other/x").as_deref(), Some("other"));
        assert_eq!(found("az://acct/data/x").as_deref(), Some("blob"));
        assert_eq!(found("s3://unknown/"), None);
        assert_eq!(found("sftp://bucket/"), None);
        let with_account = [
            saved("account", "azure://acct/"),
            saved("blob", "azure://acct/data/"),
        ];
        let found_in =
            |uri: &str| saved_location_for(&with_account, uri).map(|location| location.name);
        assert_eq!(found_in("azure://acct/data/x").as_deref(), Some("blob"));
        assert_eq!(found_in("azure://acct/other/x").as_deref(), Some("account"));
        assert_eq!(found_in("azure://acct/").as_deref(), Some("account"));
        assert_eq!(found_in("azure://elsewhere/data/"), None);
        let only_deep = [saved("deep", "s3://bucket/a/b")];
        assert_eq!(
            saved_location_for(&only_deep, "s3://bucket/c").map(|location| location.name),
            Some("deep".to_owned())
        );
    }

    fn session_showing(uris: &[&str]) -> Session {
        let mut session = Session::default();
        session.recent_locations = uris
            .iter()
            .map(|uri| {
                lcmd_core::SessionLocation::from_location(&Location::Remote {
                    uri: (*uri).to_owned(),
                })
            })
            .collect();
        session
    }

    fn listing(uri: &str) -> Result<(), lcmd_core::VfsError> {
        use lcmd_core::Vfs as _;
        backend().unwrap().read_dir(
            &Location::Remote {
                uri: uri.to_owned(),
            },
            &CancelToken::default(),
            &mut |_| {},
        )
    }

    #[test]
    fn a_session_without_endpoints_keeps_saved_ones_from_the_providers_server() {
        let mut location = saved("kept", "s3://kept-back/");
        location.endpoint = Some("http://127.0.0.1:9".to_owned());
        location.credential = CredentialMode::Ask;
        let session = session_showing(&["s3://kept-back/folder"]);
        prepare(Some(&session), std::slice::from_ref(&location), 1);
        assert!(listing("s3://kept-back/").unwrap_err().is_unconnected());
        // The saved location says it all: nothing to remember.
        assert_eq!(remembered(&session, &[location]), []);
    }

    #[test]
    fn remembered_connections_wait_for_their_sign_in_or_say_they_cannot() {
        let mut session = session_showing(&["s3://unsaved-bucket/a", "s3://broken-bucket/"]);
        let mut location = saved("", "s3://unsaved-bucket/");
        location.endpoint = Some("http://127.0.0.1:9".to_owned());
        let mut broken = SessionCloudConnection::of(&saved("", "s3://broken-bucket/")).unwrap();
        broken.damaged = true;
        session.cloud_connections = vec![
            broken,
            SessionCloudConnection::of(&location).unwrap(),
            SessionCloudConnection::of(&saved("", "s3://not-shown/")).unwrap(),
        ];
        prepare(Some(&session), &[], 1);
        for uri in ["s3://unsaved-bucket/", "s3://broken-bucket/"] {
            assert!(listing(uri).unwrap_err().is_unconnected(), "{uri}");
        }
        assert!(matches!(
            way_to(&[], "s3://broken-bucket/x"),
            Some(Way::Unknown(_))
        ));
        // Only what the session still shows is remembered again.
        let kept = remembered(&session, &[]);
        assert_eq!(
            kept.iter().map(|c| c.address.as_str()).collect::<Vec<_>>(),
            ["s3://broken-bucket/", "s3://unsaved-bucket/"]
        );
    }

    fn at(name: &str, uri: &str, endpoint: &str, credential: CredentialMode) -> NetworkLocation {
        NetworkLocation {
            endpoint: (!endpoint.is_empty()).then(|| endpoint.to_owned()),
            credential,
            ..saved(name, uri)
        }
    }

    fn held(uri: &str) -> bool {
        listing(uri).is_err_and(|error| error.is_unconnected())
    }

    fn configured(uri: &str) -> bool {
        backend()
            .unwrap()
            .is_configured(&CloudUri::parse(uri).unwrap())
    }

    const NOWHERE: &str = "http://127.0.0.1:9";

    #[test]
    fn saved_locations_with_an_endpoint_are_held_as_they_are_added_and_edited() {
        // Without any session.
        let ask = at("a", "s3://sync-ask/", NOWHERE, CredentialMode::Ask);
        let open = at("o", "s3://sync-open/", NOWHERE, CredentialMode::Anonymous);
        prepare(None, &[ask.clone(), open.clone()], 1);
        assert!(held("s3://sync-ask/folder"));
        assert!(configured("s3://sync-open/") && !held("s3://sync-ask-other/x/"));

        // Added while running.
        let added = at("n", "s3://sync-added/", NOWHERE, CredentialMode::Stored);
        locations_changed(&[ask.clone(), open.clone(), added.clone()], 1);
        assert!(held("s3://sync-added/"));

        // Signed in: saving the locations again keeps it connected.
        let cloud = added.cloud().unwrap();
        backend()
            .unwrap()
            .configure(
                &cloud,
                &CloudConfig::from_location(&added, None, Timeouts::default()),
            )
            .unwrap();
        locations_changed(&[ask.clone(), open.clone(), added.clone()], 1);
        assert!(configured("s3://sync-added/"));
        // Another endpoint: the connection to the old one is dropped.
        let mut moved = added;
        moved.endpoint = Some("http://127.0.0.1:10".to_owned());
        locations_changed(&[ask.clone(), open.clone(), moved.clone()], 1);
        assert!(held("s3://sync-added/"));
        // Without an endpoint it is the provider's again, as ever.
        moved.endpoint = None;
        locations_changed(&[ask, open, moved], 1);
        let provider = CloudUri::parse("s3://sync-added/").unwrap();
        assert!(!backend().unwrap().is_held(&provider));
        // A deleted location leaves its bucket held.
        locations_changed(&[], 1);
        assert!(held("s3://sync-ask/"));
    }

    #[test]
    fn an_account_and_its_buckets_do_not_block_each_other() {
        let account = at("all", "azure://syncacct/", NOWHERE, CredentialMode::Ask);
        let same = at(
            "same",
            "azure://syncacct/same/",
            NOWHERE,
            CredentialMode::Ask,
        );
        let own = at(
            "own",
            "azure://syncacct/own/",
            "http://127.0.0.1:10",
            CredentialMode::Anonymous,
        );
        let plain = at("plain", "azure://syncacct/plain/", "", CredentialMode::Ask);
        prepare(None, &[account.clone(), same, own, plain], 1);
        assert!(held("azure://syncacct/same/"));
        assert!(held("azure://syncacct/elsewhere/"));
        // Its own endpoint and no question: connected whatever the account does.
        assert!(configured("azure://syncacct/own/"));
        // The provider's own service, as ever.
        let plain = CloudUri::parse("azure://syncacct/plain/").unwrap();
        assert!(!backend().unwrap().is_held(&plain) && !configured("azure://syncacct/plain/"));
        // Connecting the account covers the bucket with the same server only.
        backend()
            .unwrap()
            .configure(
                &account.cloud().unwrap(),
                &CloudConfig::from_location(&account, None, Timeouts::default()),
            )
            .unwrap();
        assert!(configured("azure://syncacct/same/"));
        assert!(!configured("azure://syncacct/plain/"));
    }
}
