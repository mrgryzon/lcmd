//! The fields of e-mail messages: what is opened for them, and how often.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use lcmd_core::plugin_fields::messages::{DATE, SENDER, SUBJECT};
use lcmd_core::plugin_fields::{FieldReader, FieldRequest, FieldStore, FieldValue};
use lcmd_core::plugins::{HostOptions, PluginHost};
use lcmd_core::script::ScriptEngine;
use lcmd_core::vfs::{ReadSeek, UnsupportedVfs, Vfs, VfsCaps, WriteOpts};
use lcmd_core::{
    Attrs, CancelToken, CustomColumnConfig, CustomColumns, Entry, EntryKind, Location, Properties,
    SortKey, SortSpec, VfsError, VfsRegistry,
};

/// A server that counts the files it opens.
#[derive(Default)]
struct Server {
    files: Mutex<HashMap<String, Vec<u8>>>,
    opened: Mutex<Vec<String>>,
    /// While set, opening waits.
    held: AtomicBool,
    open_now: AtomicUsize,
    most: AtomicUsize,
}

impl Server {
    fn opened(&self) -> Vec<String> {
        self.opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Counting(Arc<Server>);

impl Vfs for Counting {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::empty()
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        UnsupportedVfs.read_dir(location, cancel, sink)
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        UnsupportedVfs.stat(location)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let server = &self.0;
        let name = location.to_string();
        server
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name.clone());
        let now = server.open_now.fetch_add(1, Ordering::SeqCst) + 1;
        server.most.fetch_max(now, Ordering::SeqCst);
        while server.held.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        server.open_now.fetch_sub(1, Ordering::SeqCst);
        let files = server.files.lock().unwrap_or_else(PoisonError::into_inner);
        let data = files.get(&name).cloned().ok_or(VfsError::Unsupported)?;
        Ok(Box::new(Cursor::new(data)))
    }

    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        UnsupportedVfs.open_write(location, opts)
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        UnsupportedVfs.create_dir(location)
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        UnsupportedVfs.remove(location, recursive)
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        UnsupportedVfs.rename(from, to)
    }
}

struct Fixture {
    server: Arc<Server>,
    reader: FieldReader,
}

fn fixture() -> Fixture {
    let server = Arc::new(Server::default());
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme("count", Arc::new(Counting(Arc::clone(&server))));
    let host = Arc::new(PluginHost::new(HostOptions::new(Vec::new(), "1.0.0")));
    let reader = FieldReader::new(host, Arc::new(FieldStore::default()));
    reader.set_files(registry);
    Fixture { server, reader }
}

fn entry(folder: &str, name: &str) -> Arc<Entry> {
    Arc::new(Entry {
        name: OsString::from(name),
        location: Location::Remote {
            uri: format!("count://host/{folder}/{name}"),
        },
        kind: EntryKind::File,
        size: Some(100),
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    })
}

impl Fixture {
    /// A message of `sender` on the server, sent in minute `minute`.
    fn message(&self, name: &str, sender: &str, minute: u8) -> Arc<Entry> {
        let entry = entry("Maildir/cur", name);
        let text = format!(
            "From: {sender} <x@example.org>\nSubject: s {sender}\n\
             Date: Tue, 14 Nov 2023 22:{minute:02}:00 +0000\n\nbody\n"
        );
        self.server
            .files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(entry.location.to_string(), text.into_bytes());
        entry
    }

    fn ask(&self, entry: &Arc<Entry>, key: &str) -> Option<FieldRequest> {
        self.reader.request(entry, &[key.to_owned()], false)
    }

    fn text(&self, entry: &Arc<Entry>, key: &str) -> Option<String> {
        match self.reader.store().value(entry, key)? {
            FieldValue::Text(text) => Some(text.to_string()),
            _ => None,
        }
    }
}

fn wait(what: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < Duration::from_secs(10), "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn done(requests: &[FieldRequest]) {
    wait("answers", || requests.iter().all(FieldRequest::is_done));
}

#[test]
fn each_message_asked_for_is_read_once() {
    let fixture = fixture();
    let ann = fixture.message("1700000000.M1.host:2,", "Ann", 1);
    let bob = fixture.message("1700000001.M2.host:2,", "Bob", 2);
    let other = fixture.message("1700000002.M3.host:2,", "Cy", 3);
    assert_eq!(fixture.server.opened().len(), 0);

    // One request is for all fields, whichever it names.
    let requests = vec![
        fixture.ask(&ann, SENDER).unwrap(),
        fixture.ask(&ann, DATE).unwrap(),
        fixture.ask(&bob, SUBJECT).unwrap(),
    ];
    done(&requests);
    assert_eq!(fixture.server.opened().len(), 2);
    assert_eq!(fixture.text(&ann, SENDER).as_deref(), Some("Ann"));
    assert_eq!(fixture.text(&bob, SUBJECT).as_deref(), Some("s Bob"));
    assert_eq!(fixture.text(&other, SENDER), None);
    let sent = UNIX_EPOCH + Duration::from_mins(28_333_321);
    assert_eq!(
        fixture.reader.store().value(&ann, DATE),
        Some(FieldValue::Date(sent))
    );
    assert!(fixture.ask(&ann, SUBJECT).is_none());

    // Marked as read: the same message under another name.
    let flagged = entry("Maildir/cur", "1700000000.M1.host:2,S");
    assert!(fixture.ask(&flagged, SENDER).is_none());
    assert_eq!(fixture.text(&flagged, SENDER).as_deref(), Some("Ann"));
    // Another size: read again.
    let mut changed = (*ann).clone();
    changed.size = Some(101);
    done(&[fixture.ask(&Arc::new(changed), SENDER).unwrap()]);
    assert_eq!(fixture.server.opened().len(), 3);
}

#[test]
fn what_is_no_message_by_its_name_is_not_opened() {
    let fixture = fixture();
    let mut folder = (*entry("Maildir/cur", "a.eml")).clone();
    folder.kind = EntryKind::Dir;
    for other in [
        entry("Maildir/cur", "a.txt"),
        entry("Maildir/tmp", "1700000000.M1.host"),
        Arc::new(folder),
    ] {
        assert!(fixture.ask(&other, SENDER).is_none(), "{}", other.location);
    }
    assert_eq!(fixture.server.opened().len(), 0);
}

#[test]
fn a_file_that_cannot_be_read_is_asked_for_again() {
    let fixture = fixture();
    let gone = entry("Maildir/cur", "gone.eml");
    done(&[fixture.ask(&gone, SENDER).unwrap()]);
    assert_eq!(fixture.text(&gone, SENDER), None);
    assert!(fixture.ask(&gone, SENDER).is_some());
}

#[test]
fn requests_given_up_are_not_read_and_a_server_is_asked_for_two() {
    let fixture = fixture();
    fixture.server.held.store(true, Ordering::SeqCst);
    let entries: Vec<_> = (0..20)
        .map(|number| fixture.message(&format!("{number}.eml"), "Ann", 0))
        .collect();
    let requests: Vec<_> = entries
        .iter()
        .map(|entry| fixture.ask(entry, SENDER).unwrap())
        .collect();
    wait("two reads", || fixture.server.opened().len() == 2);
    drop(requests);
    fixture.server.held.store(false, Ordering::SeqCst);
    // A later one is read, after what was given up would have been.
    done(&[fixture.ask(&entries[19], SENDER).unwrap()]);
    assert_eq!(fixture.server.opened().len(), 3);
    assert_eq!(fixture.server.most.load(Ordering::SeqCst), 2);
}

#[test]
fn local_messages_are_read_without_a_registry() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.eml");
    std::fs::write(&path, "From: Ann <a@b>\n\n").unwrap();
    let host = Arc::new(PluginHost::new(HostOptions::new(Vec::new(), "1.0.0")));
    let reader = FieldReader::new(host, Arc::new(FieldStore::default()));
    let mut local = (*entry("x", "a.eml")).clone();
    local.location = Location::Local(path);
    let local = Arc::new(local);
    done(&[reader.request(&local, &[SENDER.to_owned()], true).unwrap()]);
    assert_eq!(
        reader.store().value(&local, SENDER),
        Some(FieldValue::Text("Ann".into()))
    );
}

#[test]
fn the_columns_are_built_in_and_sort_by_what_was_read() {
    let fixture = fixture();
    let engine = ScriptEngine::with_values(
        lcmd_core::script::ScriptLimits::default(),
        Arc::new(lcmd_core::script::Utc),
        Arc::clone(fixture.reader.store()),
    );
    let columns = CustomColumns::build(
        &engine,
        &[CustomColumnConfig {
            id: "mail:sender".to_owned(),
            template: "{name}".to_owned(),
            ..CustomColumnConfig::default()
        }],
    );
    // A column of the user cannot take their place, nor are they among its own.
    assert_eq!(columns.problems().len(), 1);
    assert_eq!(columns.iter().count(), 0);
    let date = columns.get_view("custom:mail:date").unwrap();
    assert!(date.is_builtin());
    assert_eq!(date.plugin_field(), Some(DATE));

    let late = fixture.message("a.eml", "Ann", 30);
    let early = fixture.message("b.eml", "Bob", 10);
    let none = entry("Maildir/cur", "c.txt");
    let mut entries = vec![Arc::clone(&late), Arc::clone(&early), none];
    let order = |entries: &[Arc<Entry>]| {
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };

    // Another order opens nothing.
    SortSpec::default().sort_with(&mut entries, &columns);
    assert_eq!(fixture.server.opened().len(), 0);

    let requests: Vec<_> = entries
        .iter()
        .filter_map(|entry| fixture.ask(entry, DATE))
        .collect();
    done(&requests);
    let mut spec = SortSpec {
        key: SortKey::Custom("mail:date".to_owned()),
        ..SortSpec::default()
    };
    spec.sort_with(&mut entries, &columns);
    assert_eq!(order(&entries), ["c.txt", "b.eml", "a.eml"]);
    spec.ascending = false;
    spec.sort_with(&mut entries, &columns);
    assert_eq!(order(&entries), ["a.eml", "b.eml", "c.txt"]);
    let opened: BTreeSet<_> = fixture.server.opened().into_iter().collect();
    assert_eq!((opened.len(), fixture.server.opened().len()), (2, 2));

    let template = lcmd_core::script::Template::compile(
        &engine,
        r#"{entry["mail.sender"]}: {entry["mail.subject"]}"#,
    )
    .unwrap();
    assert_eq!(template.render(&late).unwrap(), "Ann: s Ann");
}
