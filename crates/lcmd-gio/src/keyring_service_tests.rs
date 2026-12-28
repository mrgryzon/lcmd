//! What the keyring asks of a Secret Service, against a stand-in on a private
//! D-Bus session that counts the calls and has no one to answer its prompts:
//! every one of them is cancelled.

// The interfaces are methods of the stand-in's objects, and the macro that
// serves them names what it does not use with an underscore.
#![allow(clippy::unused_self, clippy::used_underscore_binding)]

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use lcmd_core::network::{CredentialError, CredentialStore, Secret};
use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use super::KeyringStore;

const CHILD: &str = "LCMD_KEYRING_SERVICE_TEST_CHILD";
const COLLECTION: &str = "/org/freedesktop/secrets/collection/default";
const ITEM: &str = "/org/freedesktop/secrets/collection/default/1";
const PROMPT: &str = "/org/freedesktop/secrets/prompt/1";

#[derive(Default)]
struct State {
    /// A default keyring exists, locked and holding one item.
    exists: AtomicBool,
    /// `ReadAlias` takes this long, in milliseconds.
    slow: AtomicU32,
    created: AtomicU32,
    unlocked: AtomicU32,
    deleted: AtomicU32,
}

fn path(path: &str) -> OwnedObjectPath {
    ObjectPath::try_from(path).unwrap().into()
}

struct Service(Arc<State>);

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    fn open_session(
        &self,
        algorithm: &str,
        _input: Variant<'_>,
    ) -> zbus::fdo::Result<(OwnedVariant, OwnedObjectPath)> {
        if algorithm != "plain" {
            return Err(zbus::fdo::Error::NotSupported("plain only".to_owned()));
        }
        let output = OwnedVariant::try_from(Variant::from("")).unwrap();
        Ok((output, path("/org/freedesktop/secrets/session/1")))
    }

    async fn read_alias(&self, _name: &str) -> OwnedObjectPath {
        let slow = self.0.slow.load(Ordering::SeqCst);
        async_io::Timer::after(Duration::from_millis(u64::from(slow))).await;
        if self.0.exists.load(Ordering::SeqCst) {
            path(COLLECTION)
        } else {
            path("/")
        }
    }

    fn create_collection(
        &self,
        _properties: HashMap<String, OwnedVariant>,
        _alias: &str,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        self.0.created.fetch_add(1, Ordering::SeqCst);
        (path("/"), path(PROMPT))
    }

    fn unlock(&self, _objects: Vec<OwnedObjectPath>) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        self.0.unlocked.fetch_add(1, Ordering::SeqCst);
        (Vec::new(), path(PROMPT))
    }
}

struct Prompt;

#[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
impl Prompt {
    async fn prompt(
        &self,
        _window_id: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        Self::completed(&emitter, true, Variant::from("")).await?;
        Ok(())
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &SignalEmitter<'_>,
        dismissed: bool,
        result: Variant<'_>,
    ) -> zbus::Result<()>;
}

struct Collection;

#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    #[zbus(property)]
    fn locked(&self) -> bool {
        true
    }

    fn search_items(&self, _attributes: HashMap<String, String>) -> Vec<OwnedObjectPath> {
        vec![path(ITEM)]
    }
}

struct Item(Arc<State>);

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    #[zbus(property)]
    fn locked(&self) -> bool {
        true
    }

    fn delete(&self) -> OwnedObjectPath {
        self.0.deleted.fetch_add(1, Ordering::SeqCst);
        path("/")
    }
}

#[test]
#[ignore = "starts a private D-Bus session with dbus-run-session"]
fn keyring_asks_the_user_only_to_save_or_remove() {
    if std::env::var_os(CHILD).is_some() {
        child_checks();
        return;
    }
    let status = Command::new("dbus-run-session")
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args([
            "keyring::service_tests::keyring_asks_the_user_only_to_save_or_remove",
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
    let state = Arc::new(State::default());
    let service = futures_lite::future::block_on(async {
        zbus::connection::Builder::session()
            .name("org.freedesktop.secrets")
            .serve_at("/org/freedesktop/secrets", Service(state.clone()))
            .serve_at(PROMPT, Prompt)
            .serve_at(COLLECTION, Collection)
            .serve_at(ITEM, Item(state.clone()))
            .build()
            .await
    })
    .unwrap();
    let count = |counter: &AtomicU32| counter.load(Ordering::SeqCst);
    let connect = || KeyringStore::connect(Duration::from_secs(5)).unwrap();

    // No keyring yet: it is there to use, and nothing creates it.
    let mut store = connect();
    assert!(!store.contains("a").unwrap());
    assert!(store.get("a").unwrap().is_none());
    store.delete("a").unwrap();
    assert_eq!(count(&state.created), 0);
    // Saving does, and the cancelled question is said to be that.
    assert!(matches!(
        store.set("a", "lcmd: test", &Secret::new("secret")),
        Err(CredentialError::Cancelled)
    ));
    assert_eq!(count(&state.created), 1);
    assert_eq!(count(&state.unlocked), 0);

    // A locked keyring: connecting and looking do not unlock it.
    state.exists.store(true, Ordering::SeqCst);
    let mut store = connect();
    assert!(store.contains("a").unwrap());
    assert_eq!(count(&state.unlocked), 0);
    // Removing does, and removes nothing when that is cancelled.
    assert!(matches!(store.delete("a"), Err(CredentialError::Cancelled)));
    assert_eq!(count(&state.unlocked), 1);
    assert_eq!(count(&state.deleted), 0);

    // A service that is slow to answer is a timeout, not a missing keyring.
    state.slow.store(2000, Ordering::SeqCst);
    assert!(matches!(
        KeyringStore::connect(Duration::from_millis(200)),
        Err(CredentialError::Timeout)
    ));
    drop(service);
}
