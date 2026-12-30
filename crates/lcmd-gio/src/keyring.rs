//! The system keyring backend for saved network passwords.
//!
//! On Linux this is the freedesktop Secret Service (GNOME Keyring, `KWallet`,
//! `KeePassXC`, …) through the pure-Rust [`oo7`] crate. Inside a Flatpak
//! sandbox `oo7` instead keeps an encrypted keyring file in the app's data
//! directory, unlocked with a key from the secret portal
//! (`org.freedesktop.portal.Secret`), so no D-Bus permission for the host's
//! Secret Service is needed. Elsewhere the keyring is never available.
//!
//! Connecting asks the service only what is there: it never creates a keyring
//! and never unlocks one, so it opens no desktop prompt. A default keyring that
//! does not exist yet (a new account, or one that logs in automatically) is
//! created, with the desktop's own question, when the first secret is saved.
//!
//! Items are labelled `lcmd: <location name>` and carry the attributes
//! `application = io.github.mrgryzon.lcmd` and `location-id = <id>`.
//!
//! Every call blocks until the keyring answers or a timeout passes: call it
//! from a worker thread, never from the GTK main loop.

use std::time::Duration;

use lcmd_core::network::{Backend, CredentialError, CredentialStore, Secret};

/// The application attribute of every item lcmd creates.
pub const APPLICATION_ATTRIBUTE: &str = "io.github.mrgryzon.lcmd";

/// How long to wait for a keyring to answer at all.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// How long one operation may take; it can include an unlock prompt.
pub const OPERATION_TIMEOUT: Duration = Duration::from_secs(120);

/// Whether a keyring can exist on this system at all: the freedesktop Secret
/// Service or the secret portal, both of Linux. Elsewhere passwords belong in
/// the settings file, and nothing about a missing keyring needs saying.
#[must_use]
pub const fn possible() -> bool {
    cfg!(target_os = "linux")
}

/// A connected system keyring. Cheap to clone; clones share the connection.
#[derive(Clone)]
pub struct KeyringStore {
    #[cfg(target_os = "linux")]
    backend: std::sync::Arc<Backing>,
    timeout: Duration,
}

impl std::fmt::Debug for KeyringStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("KeyringStore")
    }
}

/// Where the secrets are.
#[cfg(target_os = "linux")]
enum Backing {
    /// The Secret Service of the session.
    Service(oo7::dbus::Service),
    /// In a Flatpak sandbox: oo7's keyring file, whose key the secret portal
    /// gives. It is opened on first use, as asking the portal for the key can
    /// bring up the desktop's keyring prompt.
    Sandbox(std::sync::Mutex<Option<std::sync::Arc<oo7::Keyring>>>),
}

#[cfg(target_os = "linux")]
fn keyring_error(error: &oo7::Error) -> CredentialError {
    use oo7::dbus::{Error, ServiceError};
    match error {
        oo7::Error::DBus(Error::Dismissed) => CredentialError::Cancelled,
        oo7::Error::DBus(Error::Service(ServiceError::IsLocked(_))) => CredentialError::Locked,
        // oo7's messages describe the D-Bus or file failure, never the secret.
        _ => CredentialError::Keyring(error.to_string()),
    }
}

#[cfg(target_os = "linux")]
fn service_error(error: oo7::dbus::Error) -> CredentialError {
    keyring_error(&oo7::Error::from(error))
}

/// Whether `error` says that there is no keyring to talk to at all (no Secret
/// Service on the session bus, or no bus), and not that one refused or that its
/// question was cancelled.
#[cfg(target_os = "linux")]
fn no_keyring(error: &oo7::Error) -> bool {
    let text = format!("{error:?}");
    [
        "ServiceUnknown",
        "NameHasNoOwner",
        "InputOutput",
        "Address(",
    ]
    .iter()
    .any(|name| text.contains(name))
}

#[cfg(target_os = "linux")]
fn with_timeout<T>(
    timeout: Duration,
    future: impl std::future::Future<Output = Result<T, CredentialError>>,
) -> Result<T, CredentialError> {
    futures_lite::future::block_on(futures_lite::future::or(future, async move {
        async_io::Timer::after(timeout).await;
        Err(CredentialError::Timeout)
    }))
}

/// Whether the portal that gives a sandboxed app the key of its keyring file is
/// there. Reading its version asks the user nothing.
#[cfg(target_os = "linux")]
async fn secret_portal(connection: &oo7::zbus::Connection) -> bool {
    let reply = connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.portal.Secret", "version"),
        )
        .await;
    reply.is_ok()
}

/// Whether the sandbox has a keyring file: without one nothing is saved, and
/// nothing needs the portal to find that out.
#[cfg(target_os = "linux")]
fn sandbox_keyring_exists() -> bool {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".local/share"))
        });
    data.is_some_and(|data| {
        let keyrings = data.join("keyrings");
        // oo7's file, in its old and its current place.
        ["default.keyring", "v1/default.keyring"]
            .iter()
            .any(|name| keyrings.join(name).exists())
    })
}

#[cfg(target_os = "linux")]
async fn connect_backing() -> Result<Backing, oo7::Error> {
    let connection = oo7::zbus::connection::Builder::session()
        // A call may wait for the user's answer.
        .method_timeout(OPERATION_TIMEOUT)
        .build()
        .await
        .map_err(oo7::dbus::Error::from)?;
    if oo7::ashpd::is_sandboxed() && secret_portal(&connection).await {
        return Ok(Backing::Sandbox(std::sync::Mutex::default()));
    }
    let service = oo7::dbus::Service::new_with_connection(&connection).await?;
    // Asks whether there is a default keyring, and leaves it at that.
    service
        .with_alias(oo7::dbus::Service::DEFAULT_COLLECTION)
        .await?;
    Ok(Backing::Service(service))
}

impl KeyringStore {
    /// Connects to the keyring, failing with `Timeout` when nothing answers
    /// within `timeout` and `Unavailable` where there is no keyring. Blocks.
    ///
    /// # Errors
    ///
    /// `Unavailable` when there is no keyring at all; `Timeout`, or `Keyring`
    /// with the backend's message, when one is there and did not open.
    pub fn connect(timeout: Duration) -> Result<Self, CredentialError> {
        #[cfg(target_os = "linux")]
        {
            let backend = with_timeout(timeout, async {
                connect_backing().await.map_err(|error| {
                    if no_keyring(&error) {
                        CredentialError::Unavailable
                    } else {
                        keyring_error(&error)
                    }
                })
            })?;
            Ok(Self {
                backend: std::sync::Arc::new(backend),
                timeout: OPERATION_TIMEOUT,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = timeout;
            Err(CredentialError::Unavailable)
        }
    }

    /// Sets the time one operation may take (tests use short ones).
    #[must_use]
    pub fn with_operation_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Whether a secret is saved for `id`. The secret is not read, a locked
    /// keyring is not unlocked and no keyring is created. Blocks.
    ///
    /// # Errors
    ///
    /// As [`CredentialStore::get`].
    pub fn contains(&self, id: &str) -> Result<bool, CredentialError> {
        #[cfg(target_os = "linux")]
        {
            with_timeout(self.timeout, async {
                Ok(match &*self.backend {
                    Backing::Service(service) => match default_collection(service).await? {
                        Some(collection) => !collection
                            .search_items(&attributes(id))
                            .await
                            .map_err(service_error)?
                            .is_empty(),
                        None => false,
                    },
                    Backing::Sandbox(file) if sandbox_keyring_exists() => !sandboxed(file)
                        .await?
                        .search_items(&attributes(id))
                        .await
                        .map_err(|error| keyring_error(&error))?
                        .is_empty(),
                    Backing::Sandbox(_) => false,
                })
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = id;
            Err(CredentialError::Unavailable)
        }
    }
}

/// The default collection, if there is one already.
#[cfg(target_os = "linux")]
async fn default_collection(
    service: &oo7::dbus::Service,
) -> Result<Option<oo7::dbus::Collection>, CredentialError> {
    service
        .with_alias(oo7::dbus::Service::DEFAULT_COLLECTION)
        .await
        .map_err(service_error)
}

/// Unlocks `collection` if it is locked, with the desktop's prompt.
#[cfg(target_os = "linux")]
async fn unlock(collection: &oo7::dbus::Collection) -> Result<(), CredentialError> {
    if collection.is_locked().await.map_err(service_error)? {
        collection.unlock(None).await.map_err(service_error)?;
    }
    Ok(())
}

/// The keyring file of the sandbox, opened the first time.
#[cfg(target_os = "linux")]
async fn sandboxed(
    file: &std::sync::Mutex<Option<std::sync::Arc<oo7::Keyring>>>,
) -> Result<std::sync::Arc<oo7::Keyring>, CredentialError> {
    let lock = || {
        file.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some(keyring) = lock().clone() {
        return Ok(keyring);
    }
    let keyring = std::sync::Arc::new(
        oo7::Keyring::sandboxed()
            .await
            .map_err(|error| keyring_error(&error))?,
    );
    Ok(lock().get_or_insert(keyring).clone())
}

#[cfg(target_os = "linux")]
fn attributes(id: &str) -> [(&'static str, &str); 2] {
    [("application", APPLICATION_ATTRIBUTE), ("location-id", id)]
}

#[cfg(target_os = "linux")]
fn text_of(secret: &oo7::Secret) -> Result<Secret, CredentialError> {
    std::str::from_utf8(secret.as_bytes())
        .map(Secret::new)
        .map_err(|_| CredentialError::Keyring("the saved password is not text".to_owned()))
}

#[cfg(target_os = "linux")]
impl CredentialStore for KeyringStore {
    fn backend(&self) -> Backend {
        Backend::Keyring
    }

    fn contains(&self, id: &str) -> Result<bool, CredentialError> {
        // The method of the type, which does not read the secret.
        Self::contains(self, id)
    }

    fn get(&self, id: &str) -> Result<Option<Secret>, CredentialError> {
        with_timeout(self.timeout, async {
            match &*self.backend {
                Backing::Service(service) => {
                    let Some(collection) = default_collection(service).await? else {
                        return Ok(None);
                    };
                    unlock(&collection).await?;
                    let items = collection
                        .search_items(&attributes(id))
                        .await
                        .map_err(service_error)?;
                    let Some(item) = items.first() else {
                        return Ok(None);
                    };
                    if item.is_locked().await.map_err(service_error)? {
                        item.unlock(None).await.map_err(service_error)?;
                    }
                    text_of(&item.secret().await.map_err(service_error)?).map(Some)
                }
                Backing::Sandbox(file) => {
                    if !sandbox_keyring_exists() {
                        return Ok(None);
                    }
                    let keyring = sandboxed(file).await?;
                    let items = keyring
                        .search_items(&attributes(id))
                        .await
                        .map_err(|error| keyring_error(&error))?;
                    let Some(item) = items.first() else {
                        return Ok(None);
                    };
                    let secret = item.secret().await.map_err(|error| keyring_error(&error))?;
                    text_of(&secret).map(Some)
                }
            }
        })
    }

    fn set(&mut self, id: &str, label: &str, secret: &Secret) -> Result<(), CredentialError> {
        with_timeout(self.timeout, async {
            let secret = oo7::Secret::text(secret.expose());
            match &*self.backend {
                Backing::Service(service) => {
                    // Creates the default keyring if there is none yet.
                    let collection = service.default_collection().await.map_err(service_error)?;
                    unlock(&collection).await?;
                    collection
                        .create_item(label, &attributes(id), secret, true, None)
                        .await
                        .map(drop)
                        .map_err(service_error)
                }
                Backing::Sandbox(file) => sandboxed(file)
                    .await?
                    .create_item(label, &attributes(id), secret, true)
                    .await
                    .map_err(|error| keyring_error(&error)),
            }
        })
    }

    fn delete(&mut self, id: &str) -> Result<(), CredentialError> {
        with_timeout(self.timeout, async {
            match &*self.backend {
                Backing::Service(service) => {
                    let Some(collection) = default_collection(service).await? else {
                        return Ok(());
                    };
                    let items = collection
                        .search_items(&attributes(id))
                        .await
                        .map_err(service_error)?;
                    if items.is_empty() {
                        return Ok(());
                    }
                    // A locked item cannot be deleted.
                    unlock(&collection).await?;
                    for item in items {
                        if item.is_locked().await.map_err(service_error)? {
                            item.unlock(None).await.map_err(service_error)?;
                        }
                        item.delete(None).await.map_err(service_error)?;
                    }
                    Ok(())
                }
                Backing::Sandbox(file) => {
                    if !sandbox_keyring_exists() {
                        return Ok(());
                    }
                    sandboxed(file)
                        .await?
                        .delete(&attributes(id))
                        .await
                        .map_err(|error| keyring_error(&error))
                }
            }
        })
    }
}

#[cfg(not(target_os = "linux"))]
impl CredentialStore for KeyringStore {
    fn backend(&self) -> Backend {
        Backend::Keyring
    }

    fn contains(&self, id: &str) -> Result<bool, CredentialError> {
        // The method of the type, which does not read the secret.
        Self::contains(self, id)
    }

    fn get(&self, _id: &str) -> Result<Option<Secret>, CredentialError> {
        Err(CredentialError::Unavailable)
    }

    fn set(&mut self, _id: &str, _label: &str, _secret: &Secret) -> Result<(), CredentialError> {
        Err(CredentialError::Unavailable)
    }

    fn delete(&mut self, _id: &str) -> Result<(), CredentialError> {
        Err(CredentialError::Unavailable)
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "keyring_service_tests.rs"]
mod service_tests;

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    const CHILD: &str = "LCMD_KEYRING_TEST_CHILD";

    /// Runs the keyring checks in a child process on a PRIVATE D-Bus session
    /// (`dbus-run-session`), never on the developer's. On that bus there is
    /// no Secret Service unless `gnome-keyring-daemon` is installed; the child
    /// then starts one with a throwaway home and checks a real round trip.
    /// Without it, the child checks that connecting fails quickly (the app's
    /// fallback to the encrypted settings file depends on that).
    #[test]
    #[ignore = "starts a private D-Bus session with dbus-run-session"]
    fn keyring_on_a_private_session_bus() {
        if std::env::var_os(CHILD).is_some() {
            child_checks();
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let status = Command::new("dbus-run-session")
            .arg("--")
            .arg(exe)
            .args([
                "keyring::tests::keyring_on_a_private_session_bus",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .expect("dbus-run-session");
        assert!(status.success(), "child failed: {status}");
    }

    fn child_checks() {
        let home = tempfile_dir();
        let daemon = Command::new("gnome-keyring-daemon")
            .args(["--foreground", "--unlock", "--components=secrets"])
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_RUNTIME_DIR", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn();
        let Ok(mut daemon) = daemon else {
            eprintln!("keyring: no gnome-keyring-daemon; checking the fallback path only");
            let started = std::time::Instant::now();
            let result = KeyringStore::connect(Duration::from_secs(2));
            assert!(
                matches!(result, Err(CredentialError::Unavailable)),
                "no keyring on a private bus"
            );
            assert!(started.elapsed() < Duration::from_secs(5));
            eprintln!(
                "keyring: unavailable after {:?}: {}",
                started.elapsed(),
                result
                    .err()
                    .map(|error| error.to_string())
                    .unwrap_or_default()
            );
            return;
        };
        if let Some(mut stdin) = daemon.stdin.take() {
            use std::io::Write;
            let _ = stdin.write_all(b"lcmd-test-login");
        }
        std::thread::sleep(Duration::from_secs(1));
        let outcome = std::panic::catch_unwind(|| {
            let mut store = KeyringStore::connect(Duration::from_secs(5))
                .unwrap()
                .with_operation_timeout(Duration::from_secs(10));
            let id = lcmd_core::network::new_location_id().unwrap();
            store
                .set(&id, "lcmd: keyring test", &Secret::new("round-trip"))
                .unwrap();
            assert_eq!(store.get(&id).unwrap().unwrap().expose(), "round-trip");
            assert!(store.contains(&id).unwrap());
            store
                .set(&id, "lcmd: keyring test", &Secret::new("replaced"))
                .unwrap();
            assert_eq!(store.get(&id).unwrap().unwrap().expose(), "replaced");
            store.delete(&id).unwrap();
            assert!(store.get(&id).unwrap().is_none());
            assert!(!store.contains(&id).unwrap());
            eprintln!("keyring: round trip through gnome-keyring-daemon passed");
        });
        let _ = daemon.kill();
        let _ = daemon.wait();
        let _ = std::fs::remove_dir_all(&home);
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "lcmd-keyring-test-{}",
            lcmd_core::network::new_location_id().unwrap()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }
}
