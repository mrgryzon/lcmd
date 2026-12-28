//! File systems of plugins, from the place to the job, with real processes: the test
//! plugins in Rust (`test_plugin/places.rs`, which describes the places) and in
//! Python.

#[path = "../../lcmd-core/tests/support/read_only_conformance.rs"]
mod read_only;
// Not every test file uses all of it.
#[allow(dead_code)]
mod support;
// Its macro makes one test of each check; here they share a plugin.
#[allow(unused_macros, unused_imports)]
#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod writable;

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcmd_core::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use lcmd_core::ops::Delete;
use lcmd_core::plugins::{
    ChoiceQuestion, GivenPassword, HostOptions, PasswordQuestion, PluginConnection,
    PluginFileSystemOptions, PluginFileSystems, PluginHost, PluginPlace, Questions,
};
use lcmd_core::vfs::VfsRegistry;
use lcmd_core::vfs::plugin::{SCHEME, needs_connect};
use lcmd_core::{
    BasicPlatform, CancelToken, ConflictPolicy, Copy, Entry, Location, Move, Password,
    ReadOnlyFolders, Vfs, VfsCaps, VfsError, WriteOpts,
};
use serde_json::{Value, json};
use support::{Fixture, Folder, PATIENCE, PYTHON, REMOVE_NOTE, RUST, eventually, folder};

/// The writable file systems of the test plugins, one for each way of reading and
/// writing (`tests/support/mod.rs`).
const WRITABLE: [&str; 4] = ["files", "stream", "serial", "path"];
const ALL: [&str; 5] = ["files", "stream", "serial", "path", "parts"];

const SECRET: &str = "correct horse";

/// The saved passwords, by key.
type Saved = BTreeMap<Option<String>, Password>;

struct World {
    systems: PluginFileSystems,
    registry: Arc<VfsRegistry>,
    vfs: Arc<dyn Vfs>,
    id: &'static str,
    files: Folder,
    saved: Arc<Mutex<Saved>>,
    connections: Mutex<Vec<PluginConnection>>,
    fixture: Fixture,
}

impl World {
    /// The plugin `id`, not turned on.
    fn off(id: &'static str, change: impl FnOnce(&mut HostOptions)) -> Option<Self> {
        let fixture = Fixture::new();
        if id == RUST {
            fixture.rust(&[]);
        } else if !fixture.python() {
            return None;
        }
        let mut options = fixture.options();
        options.times.pause = Duration::from_millis(1);
        options.times.pause_limit = Duration::from_millis(1);
        options.failure_limit = 1000;
        change(&mut options);
        let saved: Arc<Mutex<Saved>> = Arc::default();
        let lookup = Arc::clone(&saved);
        let systems = PluginFileSystems::new(
            Arc::new(PluginHost::new(options)),
            PluginFileSystemOptions {
                free_space: None,
                saved_password: Some(Arc::new(move |_, key| {
                    lookup.lock().unwrap().get(&key.map(str::to_owned)).cloned()
                })),
            },
        );
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme(SCHEME, systems.vfs());
        let files = folder();
        std::fs::create_dir(files.path.join("root")).unwrap();
        Some(Self {
            vfs: systems.vfs(),
            systems,
            registry,
            id,
            files,
            saved,
            connections: Mutex::default(),
            fixture,
        })
    }

    fn with(id: &'static str, change: impl FnOnce(&mut HostOptions)) -> Option<Self> {
        let world = Self::off(id, change)?;
        world.systems.set_enabled([id.to_owned()]);
        Some(world)
    }

    /// One for each plugin that can run.
    fn both() -> impl Iterator<Item = Self> {
        [RUST, PYTHON]
            .into_iter()
            .filter_map(|id| Self::with(id, |_| {}))
    }

    /// One that gives up soon on a plugin that hangs.
    fn hasty() -> impl Iterator<Item = Self> {
        [RUST, PYTHON].into_iter().filter_map(|id| {
            Self::with(id, |options| {
                options.times.reply = Duration::from_millis(500);
                options.times.cancel = Duration::from_millis(100);
            })
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.files.path.join(name)
    }

    /// A file in the folder that all connections show.
    fn put(&self, name: &str, contents: impl AsRef<[u8]>) {
        std::fs::write(self.path("root").join(name), contents).unwrap();
    }

    fn get(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.path("root").join(name)).unwrap()
    }

    /// Saves a connection to the folder; its root.
    fn connection(&self, scheme: &str, id: &str, settings: Value) -> Location {
        let mut all: BTreeMap<String, Value> = BTreeMap::from([
            ("root".into(), json!(self.path("root"))),
            ("log".into(), json!(self.path("log"))),
        ]);
        let Value::Object(settings) = settings else {
            panic!("{settings}");
        };
        all.extend(settings);
        let mut connections = self.connections.lock().unwrap();
        connections.retain(|saved| saved.id != id);
        connections.push(PluginConnection {
            id: id.into(),
            name: format!("Place {id}"),
            plugin: self.id.into(),
            scheme: scheme.into(),
            settings: all,
            answers: BTreeMap::new(),
        });
        self.systems.set_connections(connections.iter().cloned());
        Location::Remote {
            uri: PluginPlace::root(self.id, scheme, Some(id)).to_uri(),
        }
    }

    fn faulty(&self, scheme: &str, fault: &str) -> Location {
        self.connection(scheme, "faulty", json!({ "fault": fault }))
    }

    fn list(&self, location: &Location) -> Result<Vec<Entry>, VfsError> {
        self.list_with(location, &CancelToken::default())
    }

    fn list_with(&self, folder: &Location, cancel: &CancelToken) -> Result<Vec<Entry>, VfsError> {
        let mut all = Vec::new();
        self.vfs
            .read_dir(folder, cancel, &mut |chunk| all.extend(chunk))?;
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    fn names(&self, location: &Location) -> Vec<String> {
        let entries = self.list(location).unwrap();
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn read(&self, location: &Location) -> Result<Vec<u8>, VfsError> {
        self.read_with(location, &CancelToken::default())
    }

    fn read_with(&self, location: &Location, cancel: &CancelToken) -> Result<Vec<u8>, VfsError> {
        let mut reader = self.vfs.open_read_with_cancel(location, cancel)?;
        let mut contents = Vec::new();
        reader
            .read_to_end(&mut contents)
            .map_err(|error| VfsError::from_io(location, error))?;
        Ok(contents)
    }

    fn write(&self, location: &Location, contents: &[u8]) -> Result<(), VfsError> {
        let mut writer = self.vfs.open_write(location, WriteOpts)?;
        writer
            .write_all(contents)
            .and_then(|()| writer.flush())
            .map_err(|error| VfsError::from_io(location, error))
    }

    /// Saves the password without a key.
    fn save_password(&self, password: &str) {
        let mut saved = self.saved.lock().unwrap();
        saved.insert(None, Password::new(password));
    }

    fn is_running(&self) -> bool {
        self.systems.host().status(self.id).running
    }

    /// What the plugin was asked, in order: `+method path` and `-method path`.
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn asked(&self, line: &str) -> bool {
        self.log().iter().any(|logged| logged == line)
    }

    /// Runs a job and cancels it once `ready`.
    fn cancelled_job(&self, operation: impl Operation + 'static, ready: impl Fn() -> bool) {
        let manager =
            JobManager::with_services(1, Arc::clone(&self.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        eventually("the plugin is at work", ready);
        manager.cancel(id);
        loop {
            match receiver.recv_timeout(PATIENCE) {
                Ok(JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                }) if event == id => {
                    assert_eq!(outcome, Outcome::Cancelled, "{:?}", self.log());
                    return;
                }
                Ok(_) => {}
                Err(error) => panic!("cancelling does not end the job: {error}; {:?}", self.log()),
            }
        }
    }

    /// Runs a job; `answers` are those to its questions, in order.
    fn job(
        &self,
        operation: impl Operation + 'static,
        answers: &[Answer],
    ) -> (Outcome, Vec<JobQuestion>) {
        let manager =
            JobManager::with_services(1, Arc::clone(&self.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        let mut asked = Vec::new();
        let mut last = None;
        loop {
            let Ok(event) = receiver.recv_timeout(PATIENCE) else {
                panic!("nothing after {last:?}; the plugin: {:?}", self.log());
            };
            last = Some(format!("{event:?}"));
            match event {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return (outcome, asked),
                JobEvent::Question {
                    question, reply, ..
                } => {
                    let answer = answers.get(asked.len()).cloned().unwrap_or(Answer::Abort);
                    asked.push(question);
                    reply.send(answer).unwrap();
                }
                _ => {}
            }
        }
    }
}

fn child(folder: &Location, name: &str) -> Location {
    let mut place = PluginPlace::of(folder).unwrap();
    for name in name.split('/') {
        place = place.child(name);
    }
    Location::Remote {
        uri: place.to_uri(),
    }
}

/// Answers questions from a list, and remembers them.
#[derive(Default)]
struct User {
    passwords: Mutex<Vec<&'static str>>,
    /// The passwords the user wants kept.
    remember: Vec<&'static str>,
    choice: Option<&'static str>,
    asked: Mutex<Vec<PasswordQuestion>>,
    chosen: Mutex<Vec<ChoiceQuestion>>,
}

impl User {
    fn typing(passwords: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            passwords: Mutex::new(passwords.iter().rev().copied().collect()),
            ..Self::default()
        })
    }

    fn remembering(passwords: &[&'static str], remember: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            passwords: Mutex::new(passwords.iter().rev().copied().collect()),
            remember: remember.to_vec(),
            ..Self::default()
        })
    }

    fn choosing(choice: &'static str) -> Arc<Self> {
        Arc::new(Self {
            choice: Some(choice),
            ..Self::default()
        })
    }
}

impl Questions for User {
    fn password(&self, question: &PasswordQuestion, _: &CancelToken) -> Option<GivenPassword> {
        self.asked.lock().unwrap().push(question.clone());
        let typed = self.passwords.lock().unwrap().pop()?;
        Some(GivenPassword {
            password: Password::new(typed),
            remember: self.remember.contains(&typed),
        })
    }

    fn choose(&self, question: &ChoiceQuestion, _: &CancelToken) -> Option<String> {
        self.chosen.lock().unwrap().push(question.clone());
        self.choice.map(str::to_owned)
    }
}

struct Base(Location);

impl writable::Root for Base {
    fn location(&self, name: &str) -> Location {
        child(&self.0, name)
    }

    fn root_location(&self) -> Location {
        self.0.clone()
    }
}

#[test]
fn conformance_of_places_that_can_be_changed() {
    for world in World::both() {
        for scheme in WRITABLE {
            for (number, check) in [
                writable::capabilities_and_directory_operations
                    as fn(&dyn Vfs, &dyn writable::Root),
                writable::file_io_and_listing,
                writable::rename_and_remove,
                writable::errors_and_cancellation,
                writable::info_and_properties,
            ]
            .into_iter()
            .enumerate()
            {
                let name = format!("{scheme}{number}");
                std::fs::create_dir(world.path(&name)).unwrap();
                let root = world.connection(scheme, &name, json!({ "root": world.path(&name) }));
                check(&*world.vfs, &Base(root));
            }
        }
    }
}

#[test]
fn conformance_of_places_that_can_only_be_read() {
    for world in World::both() {
        world.put("report.txt", "file system conformance data");
        std::fs::create_dir(world.path("root/folder")).unwrap();
        world.put("folder/ünï %2F #.txt", "x");
        let root = world.connection("parts", "a", json!({}));
        let file = child(&root, "report.txt");
        read_only::read_only_info_and_properties(&*world.vfs, &root);
        read_only::read_only_file_io(&*world.vfs, &file, b"file system conformance data");
        read_only::read_only_refuses_writes(&*world.vfs, &file, &child(&root, "new.txt"));
        read_only::read_only_errors_and_cancellation(
            &*world.vfs,
            &root,
            &file,
            &child(&root, "missing"),
        );
        assert_eq!(world.names(&child(&root, "folder")), ["ünï %2F #.txt"]);
    }
}

#[test]
fn nothing_runs_unless_the_user_turned_it_on() {
    for id in [RUST, PYTHON] {
        let Some(world) = World::off(id, |_| {}) else {
            continue;
        };
        world.put("x", "text");
        let root = world.connection("files", "a", json!({}));
        let file = child(&root, "x");
        for ids in [vec![], vec!["other".to_owned()]] {
            world.systems.set_enabled(ids);
            assert_eq!(world.systems.available(), []);
            for error in [
                world.list(&root).unwrap_err(),
                world.vfs.stat(&file).unwrap_err(),
                world.read(&file).unwrap_err(),
                world.write(&file, b"no").unwrap_err(),
                world
                    .systems
                    .connect(&root, User::typing(&[]), &CancelToken::default())
                    .unwrap_err(),
            ] {
                assert!(error.to_string().contains("turned off"), "{error}");
                assert!(!needs_connect(&error));
            }
            // What the place is can be said without the plugin.
            assert_eq!(world.vfs.info(&root).label, "Test files");
            assert!(!world.is_running());
        }

        world.systems.set_enabled([id.to_owned()]);
        let available = world.systems.available();
        let labels: Vec<_> = available.iter().map(|found| &*found.label).collect();
        assert_eq!(labels.len(), 7);
        assert_eq!(labels[6], "Own list");
        assert_eq!(available[0].spec.fields.len(), 7);
        // Nor for places of others, and those that are gone.
        for uri in [
            "lcmd-plugin://a@files.not.installed/".to_owned(),
            format!("lcmd-plugin://b@files.{id}/"),
            format!("lcmd-plugin://a@stream.{id}/"),
            format!("lcmd-plugin://a@other.{id}/"),
            format!("lcmd-plugin://files.{id}/"),
            "lcmd-plugin://%zz/".to_owned(),
        ] {
            assert!(
                world.list(&Location::Remote { uri: uri.clone() }).is_err(),
                "{uri}"
            );
        }
        assert!(!world.is_running());
        assert_eq!(world.read(&file).unwrap(), b"text");
        assert!(world.is_running());
        world.systems.set_enabled([]);
        eventually("the plugin has ended", || !world.is_running());
        assert!(world.list(&root).is_err());
        assert!(!world.is_running());
    }
}

#[test]
fn a_place_without_a_form_lists_what_the_plugin_has() {
    for world in World::both() {
        let own = world.fixture.path().join(world.id).join("own");
        std::fs::create_dir_all(own.join("Server")).unwrap();
        std::fs::write(own.join("Server/x"), "text").unwrap();
        std::fs::write(
            own.join("Server/.entries.json"),
            r#"{"entries":[{"name":"x"}],"limit":true}"#,
        )
        .unwrap();
        let root = Location::Remote {
            uri: PluginPlace::root(world.id, "own", None).to_uri(),
        };
        assert_eq!(world.names(&root), ["Server"]);
        let server = child(&root, "Server");
        assert_eq!(world.names(&server), ["x"]);
        assert_eq!(world.read(&child(&server, "x")).unwrap(), b"text");
    }
}

#[test]
fn a_folder_can_allow_less() {
    for world in World::both() {
        world.put(
            ".entries.json",
            r#"{"entries":[{"name":"x","folder":true}],"limit":true}"#,
        );
        let root = world.connection("files", "a", json!({}));
        let inside = child(&root, "x/y");
        assert!(world.vfs.info(&inside).allows(VfsCaps::WRITE));
        world.list(&root).unwrap();
        for location in [&root, &inside] {
            let info = world.vfs.info(location);
            assert!(info.allows(VfsCaps::REMOVE));
            assert!(!info.allows(VfsCaps::WRITE));
            assert!(!info.allows(VfsCaps::CREATE_DIR));
        }
        // Refused before the job starts.
        let local = world.path("local");
        std::fs::write(&local, "x").unwrap();
        let (outcome, _) = world.job(Copy::new(vec![Location::local(&local)], root.clone()), &[]);
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(!world.log().iter().any(|line| line.contains("write")));
        // Other connections are not affected, and it can change.
        let other = world.connection("files", "b", json!({}));
        assert!(world.vfs.info(&other).allows(VfsCaps::WRITE));
        world.put(".entries.json", r#"{"entries":[]}"#);
        world.list(&root).unwrap();
        assert!(world.vfs.info(&inside).allows(VfsCaps::WRITE));
    }
}

#[test]
fn hostile_listings() {
    for world in World::both() {
        let root = world.connection("files", "a", json!({}));
        let show = |entries: Value| {
            world.put(".entries.json", json!({ "entries": entries }).to_string());
            world.list(&root)
        };
        for name in ["", ".", "..", "a/b", "/", "../x", "a\0b", &"x".repeat(1025)] {
            let error = show(json!([{ "name": "good" }, { "name": name }]))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("name that is not allowed"),
                "{name}: {error}"
            );
            // The error does not repeat it.
            assert!(!error.contains(&"x".repeat(100)));
        }
        // Strange, but names of files all the same.
        let odd = [
            "a\\b",
            "\u{1b}[31m",
            "line\nbreak",
            "\u{202e}gnp.exe",
            " ",
            "a%2Fb",
            "...",
        ];
        let found = show(odd.iter().map(|name| json!({ "name": name })).collect()).unwrap();
        assert_eq!(found.len(), odd.len());
        for entry in found {
            let place = PluginPlace::of(&entry.location).unwrap();
            assert_eq!(place.path, [entry.name.to_str().unwrap()]);
        }
        let entries = show(json!([
            { "name": "twice", "size": 1 },
            { "name": "twice", "folder": true },
            { "name": "times", "modified": 1e300, "created": -1e300, "mode": 0xffff_ffff_u32,
              "attributes": 0xffff_ffff_u32, "size": u64::MAX },
            { "name": "link", "link": "/etc/passwd\u{1b}", "folder": true, "broken": true },
        ]))
        .unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].modified, None);
        assert_eq!(entries[1].attrs.unix_mode, Some(0o7777));
        assert_eq!(entries[1].size, Some(u64::MAX));
        assert!(!entries[0].is_dir());
        assert!(!entries[2].is_dir());
    }
    // Without the helper: other types than the specification has.
    let world = World::with(PYTHON, |_| {});
    if let Some(world) = world {
        let root = world.connection("files", "a", json!({}));
        for entry in [
            json!({ "name": 5 }),
            json!({ "size": 5 }),
            json!({ "name": "x", "size": -1 }),
            json!({ "name": "x", "size": 1.5 }),
            json!("x"),
        ] {
            world.put(".entries.json", json!({ "entries": [entry] }).to_string());
            assert!(world.list(&root).is_err(), "{entry}");
        }
    }
}

#[test]
fn a_listing_without_end_is_given_up_and_can_be_cancelled() {
    let world = World::with(RUST, |_| {}).unwrap();
    for fault in ["list:endless", "list:empty"] {
        let error = world.list(&world.faulty("files", fault)).unwrap_err();
        assert!(error.to_string().contains("too many entries"), "{error}");
    }
    for world in World::both() {
        let root = world.faulty("files", "list:endless");
        let cancel = CancelToken::default();
        let mut found = 0;
        let result = world.vfs.read_dir(&root, &cancel, &mut |batch| {
            found += batch.len();
            cancel.cancel();
        });
        assert!(matches!(result, Err(VfsError::Cancelled)));
        assert!(found > 0);
    }
}

#[test]
fn entries_are_shown_while_they_come() {
    for world in World::hasty() {
        world.put("x", "text");
        let root = world.faulty("files", "list:middle");
        let mut found = 0;
        let result = world
            .vfs
            .read_dir(&root, &CancelToken::default(), &mut |batch| {
                found += batch.len();
            });
        assert!(result.is_err());
        assert_eq!(found, 1);
        // And started again for the next request.
        let good = world.connection("files", "a", json!({}));
        assert_eq!(world.names(&good), ["x"]);
    }
}

#[test]
fn a_folder_can_be_listed_from_within_a_listing() {
    for world in World::both() {
        std::fs::create_dir_all(world.path("root/a/b")).unwrap();
        world.put("a/b/x", "text");
        for scheme in ALL {
            let root = world.connection(scheme, "a", json!({}));
            let mut found = Vec::new();
            let cancel = CancelToken::default();
            let mut inner = |batch: Vec<Entry>| {
                for entry in batch {
                    world
                        .vfs
                        .read_dir(&entry.location, &cancel, &mut |batch| {
                            for entry in batch {
                                found.extend(world.names(&entry.location));
                            }
                        })
                        .unwrap();
                }
            };
            world.vfs.read_dir(&root, &cancel, &mut inner).unwrap();
            assert_eq!(found, ["x"], "{scheme}");
        }
    }
}

#[test]
fn files_of_every_length() {
    for world in World::both() {
        let large: Vec<u8> = (0_u32..700_000).flat_map(u32::to_le_bytes).collect();
        for scheme in ALL {
            let root = world.connection(scheme, scheme, json!({}));
            for (name, contents) in [("empty", &[][..]), ("small", b"text"), ("large", &large)] {
                let file = child(&root, name);
                if scheme == "parts" {
                    world.put(name, contents);
                } else {
                    let _ = std::fs::remove_file(world.path("root").join(name));
                    world.write(&file, contents).unwrap();
                    assert!(world.get(name) == contents, "{scheme} {name}");
                    // Again, over the one that is there.
                    world.write(&file, contents).unwrap();
                    assert!(world.get(name) == contents, "{scheme} {name}");
                }
                assert!(world.read(&file).unwrap() == contents, "{scheme} {name}");
            }
            let file = child(&root, "large");
            let mut reader = world.vfs.open_read(&file).unwrap();
            let mut four = [0; 4];
            for number in [0_u32, 1, 400_000, 399_999, 699_999, 2] {
                reader.seek(SeekFrom::Start(u64::from(number) * 4)).unwrap();
                reader.read_exact(&mut four).unwrap();
                assert_eq!(u32::from_le_bytes(four), number, "{scheme}");
            }
            assert_eq!(reader.seek(SeekFrom::End(-4)).unwrap(), 2_799_996);
            reader.read_exact(&mut four).unwrap();
            assert_eq!(reader.read(&mut four).unwrap(), 0);
            assert!(reader.seek(SeekFrom::Current(-3_000_000)).is_err());
        }
    }
}

#[test]
fn a_size_that_is_only_estimated() {
    for world in World::both() {
        world.put("x", "more than one byte");
        for scheme in ALL {
            for fault in ["stat:estimated", "stat:unknown"] {
                let root = world.faulty(scheme, fault);
                let file = child(&root, "x");
                assert_eq!(world.read(&file).unwrap(), b"more than one byte");
                let mut reader = world.vfs.open_read(&file).unwrap();
                assert_eq!(reader.seek(SeekFrom::End(-4)).unwrap(), 14);
                let mut text = String::new();
                reader.read_to_string(&mut text).unwrap();
                assert_eq!(text, "byte");
            }
        }
    }
}

#[test]
fn a_part_is_never_taken_for_the_file() {
    for world in World::hasty() {
        world.put("x", "0123456789");
        for scheme in ALL {
            for what in [
                "short", "long", "lie", "middle", "stop", "crash", "fail", "lost",
            ] {
                // Each takes as long as a plugin may be silent.
                if what == "stop" && !matches!(scheme, "files" | "stream") {
                    continue;
                }
                let root = world.faulty(scheme, &format!("read:{what}"));
                let file = child(&root, "x");
                assert!(world.read(&file).is_err(), "{scheme} {what}");
                // Nor does a job leave one.
                let target = world.path("copied");
                std::fs::create_dir(&target).unwrap();
                let copy = Copy::new(vec![file], Location::local(&target));
                let (outcome, _) = world.job(copy, &[Answer::Abort]);
                assert_ne!(outcome, Outcome::Ok, "{scheme} {what}");
                assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
                std::fs::remove_dir(&target).unwrap();
            }
        }
    }
}

#[test]
fn a_write_that_fails_says_so() {
    for world in World::hasty() {
        for scheme in WRITABLE {
            for what in ["middle", "short", "crash", "hang", "fail", "lost"] {
                world.put("x", "old");
                let root = world.faulty(scheme, &format!("write:{what}"));
                assert!(
                    world.write(&child(&root, "x"), b"0123456789").is_err(),
                    "{scheme} {what}"
                );
                assert_eq!(world.get("x"), b"old");
            }
            // One that is not completed changes nothing either.
            let root = world.connection(scheme, "a", json!({}));
            let mut writer = world.vfs.open_write(&child(&root, "x"), WriteOpts).unwrap();
            writer.write_all(&vec![1; 200_000]).unwrap();
            drop(writer);
            world.list(&root).unwrap();
            assert_eq!(world.get("x"), b"old", "{scheme}");
        }
    }
}

#[test]
fn appending_and_creating() {
    for world in World::both() {
        for scheme in WRITABLE {
            world.put("x", "0123456789");
            let root = world.connection(scheme, "a", json!({}));
            let file = child(&root, "x");
            assert!(world.vfs.supports_append(&file));
            let mut writer = world.vfs.open_append(&file, 4).unwrap();
            writer.write_all(b"abc").unwrap();
            writer.flush().unwrap();
            assert_eq!(world.get("x"), b"0123abc");

            assert!(matches!(
                world.vfs.create_file(&file),
                Err(VfsError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::AlreadyExists
            ));
            assert_eq!(world.get("x"), b"0123abc");
            world.vfs.create_file(&child(&root, "new")).unwrap();
            assert_eq!(world.get("new"), b"");
            std::fs::remove_file(world.path("root/new")).unwrap();
            let space = world.systems.free_space(&root, &CancelToken::default());
            assert_eq!(space.unwrap().available, 1000);
        }
        let root = world.connection("parts", "a", json!({}));
        assert!(!world.vfs.supports_append(&child(&root, "x")));
        assert!(matches!(
            world.systems.free_space(&root, &CancelToken::default()),
            Err(VfsError::Unsupported)
        ));
    }
}

#[test]
fn jobs_copy_move_and_delete() {
    for world in World::both() {
        for scheme in WRITABLE {
            let source = world.path("source");
            std::fs::create_dir_all(source.join("inner/empty")).unwrap();
            std::fs::write(source.join("a.txt"), "first").unwrap();
            std::fs::write(source.join("inner/b.txt"), "second").unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            let file = std::fs::File::options()
                .append(true)
                .open(source.join("a.txt"))
                .unwrap();
            file.set_modified(time).unwrap();
            drop(file);

            let root = world.connection(scheme, "a", json!({}));
            let copy = Copy::new(vec![Location::local(&source)], root.clone());
            assert_eq!(world.job(copy, &[]).0, Outcome::Ok, "{scheme}");
            assert_eq!(world.get("source/inner/b.txt"), b"second");
            let entry = world.vfs.stat(&child(&root, "source/a.txt")).unwrap();
            assert_eq!(entry.modified, Some(time));

            // Over files that are there, which stay whole until then.
            std::fs::write(source.join("a.txt"), "other").unwrap();
            let mut copy = Copy::new(vec![Location::local(&source)], root.clone());
            copy.options.conflict_policy = ConflictPolicy::Overwrite;
            assert_eq!(world.job(copy, &[]).0, Outcome::Ok, "{scheme}");
            assert_eq!(world.get("source/a.txt"), b"other");
            assert_eq!(world.names(&child(&root, "source")), ["a.txt", "inner"]);

            // Within the place.
            let folder = child(&root, "folder");
            world.vfs.create_dir(&folder).unwrap();
            let copy = Copy::new(vec![child(&root, "source")], folder.clone());
            assert_eq!(world.job(copy, &[]).0, Outcome::Ok, "{scheme}");
            assert_eq!(world.get("folder/source/inner/b.txt"), b"second");
            let moved = Move::new(vec![child(&root, "source/a.txt")], folder.clone());
            assert_eq!(world.job(moved, &[]).0, Outcome::Ok, "{scheme}");
            assert_eq!(world.get("folder/a.txt"), b"other");
            assert!(!world.path("root/source/a.txt").exists());

            // Out again.
            let target = world.path("target");
            std::fs::create_dir(&target).unwrap();
            let moved = Move::new(vec![folder.clone()], Location::local(&target));
            assert_eq!(world.job(moved, &[]).0, Outcome::Ok, "{scheme}");
            assert_eq!(
                std::fs::read(target.join("folder/a.txt")).unwrap(),
                b"other"
            );
            assert!(target.join("folder/source/inner/empty").is_dir());

            let delete = Delete::new(vec![child(&root, "source")]);
            assert_eq!(world.job(delete, &[]).0, Outcome::Ok, "{scheme}");
            assert_eq!(world.names(&root), [""; 0]);
            std::fs::remove_dir_all(&target).unwrap();
            std::fs::remove_dir_all(&source).unwrap();
        }
    }
}

#[test]
fn moving_out_a_folder_with_a_bad_name_keeps_it() {
    for world in World::both() {
        std::fs::create_dir(world.path("root/folder")).unwrap();
        world.put("folder/x", "text");
        world.put(
            "folder/.entries.json",
            r#"{"entries":[{"name":"x","size":4},{"name":"a/b"}]}"#,
        );
        let root = world.connection("files", "a", json!({}));
        let target = world.path("target");
        std::fs::create_dir(&target).unwrap();
        for operation in [true, false] {
            let folder = vec![child(&root, "folder")];
            let (outcome, _) = if operation {
                world.job(Move::new(folder, Location::local(&target)), &[])
            } else {
                world.job(Delete::new(folder), &[])
            };
            assert_ne!(outcome, Outcome::Ok);
            assert_eq!(world.get("folder/x"), b"text");
        }
    }
}

#[test]
#[cfg(unix)]
fn a_link_is_removed_and_not_what_it_leads_to() {
    for world in World::both() {
        std::fs::create_dir(world.path("outside")).unwrap();
        std::fs::write(world.path("outside/x"), "text").unwrap();
        std::fs::create_dir(world.path("root/folder")).unwrap();
        for link in ["link", "folder/link"] {
            std::os::unix::fs::symlink(world.path("outside"), world.path("root").join(link))
                .unwrap();
        }
        let root = world.connection("files", "a", json!({}));
        let delete = Delete::new(vec![child(&root, "link"), child(&root, "folder")]);
        assert_eq!(world.job(delete, &[]).0, Outcome::Ok);
        assert_eq!(world.names(&root), [""; 0]);
        assert!(world.path("outside/x").exists());
    }
}

#[test]
fn a_lost_connection_is_offered_to_retry() {
    for world in World::both() {
        world.put("x", "text");
        let root = world.faulty("files", "stat:lost");
        let error = world.vfs.stat(&child(&root, "x")).unwrap_err();
        let VfsError::Io { source, .. } = &error else {
            panic!("{error}");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::ConnectionAborted);
        assert!(!needs_connect(&error));

        let root = world.faulty("files", "read:lost");
        let copy = Copy::new(vec![child(&root, "x")], Location::local(&world.files.path));
        let (outcome, asked) = world.job(copy, &[Answer::Retry, Answer::Abort]);
        assert_ne!(outcome, Outcome::Ok);
        assert!(
            matches!(
                asked[..],
                [
                    JobQuestion::Error {
                        can_retry: true,
                        ..
                    },
                    JobQuestion::Error { .. }
                ]
            ),
            "{asked:?}"
        );
    }
}

#[test]
fn a_plugin_that_ends_starts_again() {
    for world in World::both() {
        world.put("x", "text");
        for scheme in ALL {
            let good = world.connection(scheme, "a", json!({}));
            let bad = world.connection(scheme, "b", json!({ "fault": "stat:crash" }));
            assert_eq!(world.read(&child(&good, "x")).unwrap(), b"text");
            assert!(world.vfs.stat(&child(&bad, "x")).is_err());
            assert_eq!(world.read(&child(&good, "x")).unwrap(), b"text");
            // Also in the middle of a file that is read in parts, or copied already.
            let mut reader = world.vfs.open_read(&child(&good, "x")).unwrap();
            world.systems.host().stop(world.id);
            let mut text = String::new();
            let result = reader.read_to_string(&mut text);
            if scheme != "stream" {
                result.unwrap();
                assert_eq!(text, "text");
            }
        }
    }
}

#[test]
fn hanging_and_cancelling() {
    for world in World::hasty() {
        world.put("x", "text");
        for scheme in ALL {
            // Silence is given up.
            let root = world.faulty(scheme, "stat:hang");
            assert!(world.vfs.stat(&child(&root, "x")).is_err());
        }
    }
    for id in [RUST, PYTHON] {
        let Some(world) = World::with(id, |options| {
            options.times.cancel = Duration::from_millis(100);
        }) else {
            continue;
        };
        world.put("x", "text");
        for scheme in ALL {
            for (fault, line) in [("list", "+list /"), ("read", "+read /x")] {
                let _ = std::fs::remove_file(world.path("log"));
                let root = world.faulty(scheme, &format!("{fault}:hang"));
                let cancel = CancelToken::default();
                std::thread::scope(|scope| {
                    let work = scope.spawn(|| match fault {
                        "list" => world.list_with(&root, &cancel).map(drop),
                        _ => world.read_with(&child(&root, "x"), &cancel).map(drop),
                    });
                    eventually("the plugin is at work", || world.asked(line));
                    cancel.cancel();
                    assert!(work.join().unwrap().is_err(), "{scheme} {fault}");
                });
                let good = world.connection(scheme, "a", json!({}));
                assert_eq!(world.read(&child(&good, "x")).unwrap(), b"text");
            }
        }
    }
}

#[test]
fn cancelling_an_upload_tells_the_plugin_and_keeps_the_source() {
    for world in World::both() {
        let source = world.path("source.txt");
        std::fs::write(&source, "all of the text").unwrap();
        for scheme in WRITABLE {
            // "partial" leaves a part, "stored" all of the file; neither plugin
            // answers before it is told of the cancel.
            for (fault, part) in [("partial", &b"all"[..]), ("stored", b"all of the text")] {
                // An atomic target never leaves a part.
                if scheme == "stream" && fault == "partial" {
                    continue;
                }
                let root = world.faulty(scheme, &format!("write:{fault}"));
                let arrived = || {
                    std::fs::read_dir(world.path("root"))
                        .unwrap()
                        .any(|found| std::fs::read(found.unwrap().path()).unwrap() == part)
                };
                let moved = Move::new(vec![Location::local(&source)], root.clone());
                world.cancelled_job(moved, arrived);
                assert!(source.exists(), "{scheme} {fault}: the source is gone");
                // What is left has been removed; an atomic target holds the whole
                // file or none, and keeps it.
                let good = world.connection(scheme, "a", json!({}));
                let left = world.names(&good);
                if scheme == "stream" {
                    assert_eq!(left, ["source.txt"], "{fault}");
                    std::fs::remove_file(world.path("root/source.txt")).unwrap();
                } else {
                    assert_eq!(left, [""; 0], "{scheme} {fault}");
                }
            }
        }
    }
}

#[test]
fn folders_stay_where_they_cannot_be_deleted() {
    for world in World::both() {
        let root = world.connection("keeps", "a", json!({}));
        std::fs::create_dir(world.path("root/folder")).unwrap();
        world.put("folder/x", "text");
        world.put("file", "text");
        let target = world.path("target");
        std::fs::create_dir(&target).unwrap();

        assert!(world.vfs.info(&root).allows(VfsCaps::KEEPS_FOLDERS));
        assert_eq!(world.vfs.remove_note(&root).as_deref(), Some(REMOVE_NOTE));
        let files = world.connection("files", "b", json!({}));
        assert!(!world.vfs.info(&files).allows(VfsCaps::KEEPS_FOLDERS));
        assert_eq!(world.vfs.remove_note(&files), None);

        let both = vec![child(&root, "file"), child(&root, "folder")];
        for moving in [false, true] {
            let (outcome, asked) = if moving {
                world.job(Move::new(both.clone(), Location::local(&target)), &[])
            } else {
                world.job(Delete::permanent(both.clone()), &[])
            };
            let Outcome::Failed(error) = outcome else {
                panic!("{outcome:?}");
            };
            let error = format!("{error:?}");
            assert!(error.contains("cannot be"), "{error}");
            assert_eq!(asked.len(), 0);
            // Not even the file before the folder.
            assert_eq!(world.get("file"), b"text");
            assert_eq!(world.get("folder/x"), b"text");
            assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        }
        // Nothing else removes it either.
        for recursive in [false, true] {
            let folder = child(&root, "folder");
            let error = if recursive {
                world
                    .vfs
                    .remove_tree(&folder, ReadOnlyFolders::Ask, &CancelToken::default())
            } else {
                world.vfs.remove(&folder, false)
            };
            assert!(error.unwrap_err().is_unsupported());
        }
        assert_eq!(world.get("folder/x"), b"text");

        // Copying out works, and so does deleting and moving files.
        let copy = Copy::new(vec![child(&root, "folder")], Location::local(&target));
        assert_eq!(world.job(copy, &[]).0, Outcome::Ok);
        assert_eq!(std::fs::read(target.join("folder/x")).unwrap(), b"text");
        let moved = Move::new(vec![child(&root, "folder/x")], Location::local(&target));
        assert_eq!(world.job(moved, &[]).0, Outcome::Ok);
        let delete = Delete::permanent(vec![child(&root, "file")]);
        assert_eq!(world.job(delete, &[]).0, Outcome::Ok);
        assert_eq!(world.names(&root), ["folder"]);
    }
}

#[test]
fn an_error_keeps_the_sentence_of_the_plugin() {
    for world in World::both() {
        world.put("x", "text");
        for (fault, kind) in [
            ("denied", std::io::ErrorKind::PermissionDenied),
            ("exists", std::io::ErrorKind::AlreadyExists),
            ("missing", std::io::ErrorKind::NotFound),
            ("unsupported", std::io::ErrorKind::Unsupported),
        ] {
            let root = world.faulty("files", &format!("stat:{fault}"));
            let error = world.vfs.stat(&child(&root, "x")).unwrap_err();
            assert!(
                matches!(&error, VfsError::Io { source, .. } if source.kind() == kind),
                "{fault}: {error:?}"
            );
            assert!(
                error.to_string().contains("The plugin says why."),
                "{error}"
            );
        }
    }
}

/// How many requests the plugin had at once, by the log.
fn most_at_once(log: &[String]) -> usize {
    let (mut now, mut most) = (0_usize, 0);
    for line in log {
        if line.starts_with('+') {
            now += 1;
        } else {
            now -= 1;
        }
        most = most.max(now);
    }
    most
}

#[test]
fn two_panels_never_disturb_a_plugin_with_one_request_at_a_time() {
    for world in World::both() {
        world.put("x", vec![7; 300_000]);
        for scheme in ["serial", "path", "parts", "files"] {
            let _ = std::fs::remove_file(world.path("log"));
            let root = world.connection(scheme, "a", json!({}));
            std::thread::scope(|scope| {
                for number in 0..4 {
                    let (world, root) = (&world, &root);
                    scope.spawn(move || {
                        for _ in 0..5 {
                            assert_ne!(world.list(root).unwrap().len(), 0);
                            let contents = world.read(&child(root, "x")).unwrap();
                            assert_eq!(contents.len(), 300_000);
                            if scheme == "serial" || scheme == "path" {
                                let name = format!("{scheme}{number}");
                                world.write(&child(root, &name), &contents).unwrap();
                            }
                        }
                    });
                }
            });
            let log = world.log();
            assert!(log.len() >= 80);
            if scheme != "files" {
                assert_eq!(most_at_once(&log), 1, "{scheme}");
            }
        }
        // A reader that is open keeps nobody waiting.
        let root = world.connection("serial", "a", json!({}));
        let reader = world.vfs.open_read(&child(&root, "x")).unwrap();
        world.list(&root).unwrap();
        drop(reader);
    }
}

#[test]
fn a_connection_does_not_wait_for_another() {
    let world = World::with(RUST, |options| {
        options.times.cancel = Duration::from_millis(100);
    })
    .unwrap();
    world.put("x", "text");
    let hangs = world.connection("parts", "a", json!({ "fault": "list:hang" }));
    let good = world.connection("parts", "b", json!({}));
    let cancel = CancelToken::default();
    let second = CancelToken::default();
    std::thread::scope(|scope| {
        let work = scope.spawn(|| world.list_with(&hangs, &cancel));
        eventually("the plugin is at work", || world.asked("+list /"));
        assert_eq!(world.names(&good), ["x"]);
        // One that waits for its turn can be cancelled.
        let waiting = scope.spawn(|| world.list_with(&hangs, &second));
        second.cancel();
        assert!(matches!(waiting.join().unwrap(), Err(VfsError::Cancelled)));
        cancel.cancel();
        assert!(work.join().unwrap().is_err());
    });
}

#[test]
fn passwords_come_from_the_keyring_or_the_user() {
    for world in World::both() {
        let cancel = CancelToken::default();
        let settings = json!({ "login": SECRET });
        let root = world.connection("files", "a", settings.clone());
        // Nobody is asked while a folder is opened.
        let error = world.list(&root).unwrap_err();
        assert!(needs_connect(&error), "{error}");
        assert!(error.to_string().contains("password"), "{error}");

        // The user gives up: nothing to report.
        let user = User::typing(&[]);
        assert!(matches!(
            world.systems.connect(&root, user, &cancel),
            Err(VfsError::Cancelled)
        ));
        let user = User::remembering(&["wrong", SECRET], &["wrong", SECRET]);
        let connected = world.systems.connect(&root, user.clone(), &cancel).unwrap();
        assert_eq!(
            connected.passwords,
            BTreeMap::from([(None, Password::new(SECRET))])
        );
        assert_eq!(
            *user.asked.lock().unwrap(),
            [false, true].map(|wrong| PasswordQuestion {
                plugin: "Test".into(),
                place: "Place a".into(),
                key: None,
                prompt: Some("Log in".into()),
                wrong,
            })
        );
        world.list(&root).unwrap();
        // Known while lcmd runs, also when the plugin starts again.
        world.systems.host().stop(world.id);
        world.list(&root).unwrap();
        // But not for another connection, or this one with other settings.
        let other = world.connection("files", "b", settings.clone());
        assert!(needs_connect(&world.list(&other).unwrap_err()));
        world.connection("files", "a", json!({ "login": SECRET, "certificate": "" }));
        world.systems.host().stop(world.id);
        assert!(needs_connect(&world.list(&root).unwrap_err()));

        // The saved one, without a question.
        world.save_password(SECRET);
        world.list(&other).unwrap();
        let user = User::typing(&[]);
        let connected = world
            .systems
            .connect(&other, user.clone(), &cancel)
            .unwrap();
        assert!(connected.passwords.is_empty());
        assert!(user.asked.lock().unwrap().is_empty());
    }
}

#[test]
fn a_saved_password_that_was_refused_is_not_tried_again() {
    for world in World::both() {
        world.save_password("old one");
        let root = world.connection("files", "a", json!({ "login": SECRET }));
        let error = world.list(&root).unwrap_err();
        assert!(needs_connect(&error));
        assert!(error.to_string().contains("refused"), "{error}");
        world.saved.lock().unwrap().clear();
        assert!(needs_connect(&world.list(&root).unwrap_err()));
        world.save_password("old one");
        let user = User::typing(&[SECRET]);
        world
            .systems
            .connect(&root, user.clone(), &CancelToken::default())
            .unwrap();
        // Straight to the user, who is told why.
        assert!(user.asked.lock().unwrap()[0].wrong);
        world.list(&root).unwrap();
    }
}

#[test]
fn passwords_with_a_key_are_kept_as_the_user_says_for_each() {
    for world in World::both() {
        let cancel = CancelToken::default();
        let key = |key: &str| Some(key.to_owned());
        let settings = json!({ "login": SECRET, "logins": "a=pw a;b=pw b" });
        let root = world.connection("files", "a", settings.clone());
        // Refused, then right: what counts is the switch of the last one.
        let user = User::remembering(&[SECRET, "no", "pw a", "pw b"], &["no", "pw b"]);
        let connected = world.systems.connect(&root, user.clone(), &cancel).unwrap();
        assert_eq!(
            connected.passwords,
            BTreeMap::from([(key("b"), Password::new("pw b"))])
        );
        let asked: Vec<_> = user
            .asked
            .lock()
            .unwrap()
            .iter()
            .map(|question| (question.key.clone(), question.wrong))
            .collect();
        assert_eq!(
            asked,
            [
                (None, false),
                (key("a"), false),
                (key("a"), true),
                (key("b"), false)
            ]
        );
        // Handed out once.
        world.systems.host().stop(world.id);
        let quiet = User::typing(&[]);
        let connected = world.systems.connect(&root, quiet, &cancel).unwrap();
        assert!(connected.passwords.is_empty());

        // Given up at the last one: the others are kept once it is connected.
        let root = world.connection("files", "b", settings);
        let user = User::remembering(&[SECRET, "pw a"], &[SECRET, "pw a"]);
        assert!(matches!(
            world.systems.connect(&root, user, &cancel),
            Err(VfsError::Cancelled)
        ));
        let user = User::typing(&["pw b"]);
        let connected = world.systems.connect(&root, user, &cancel).unwrap();
        let kept: Vec<_> = connected.passwords.into_keys().collect();
        assert_eq!(kept, [None, key("a")]);
    }
}

#[test]
fn a_saved_password_is_found_by_its_key_only() {
    for world in World::both() {
        let cancel = CancelToken::default();
        *world.saved.lock().unwrap() = [("a", "old"), ("b", "pw b")]
            .map(|(key, saved)| (Some(key.to_owned()), Password::new(saved)))
            .into();
        let root = world.connection("files", "a", json!({ "logins": "a=pw a;b=pw b" }));
        // The old one is refused, and not sent again.
        let error = world.list(&root).unwrap_err();
        assert!(error.to_string().contains("refused"), "{error}");
        let user = User::typing(&["pw a"]);
        world.systems.connect(&root, user.clone(), &cancel).unwrap();
        let asked = user.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].wrong && asked[0].key.as_deref() == Some("a"));
        // The one without a key is none of them.
        let own = world.connection("files", "b", json!({ "login": "old" }));
        assert!(needs_connect(&world.list(&own).unwrap_err()));
    }
}

#[test]
fn a_password_is_nowhere_to_be_seen() {
    for world in World::both() {
        world.save_password(SECRET);
        let root = world.connection(
            "files",
            "a",
            json!({ "login": SECRET, "fault": "list:leak" }),
        );
        let error = world.list(&root).unwrap_err();
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(SECRET), "{text}");
            assert!(text.contains("LOGIN"), "{text}");
        }
        assert!(!format!("{:?}", world.systems.host().status(world.id)).contains(SECRET));
        assert!(!root.to_string().contains(SECRET));
    }
}

#[test]
fn questions_are_asked_once_and_kept() {
    for world in World::both() {
        let cancel = CancelToken::default();
        let settings = json!({ "certificate": "AB:CD" });
        let root = world.connection("files", "a", settings.clone());
        let error = world.list(&root).unwrap_err();
        assert!(needs_connect(&error), "{error}");
        // Declined, and an answer that was not offered.
        for user in [Arc::new(User::default()), User::choosing("something")] {
            assert!(world.systems.connect(&root, user, &cancel).is_err());
        }

        let user = User::choosing("always");
        let connected = world.systems.connect(&root, user.clone(), &cancel).unwrap();
        {
            let chosen = user.chosen.lock().unwrap();
            assert_eq!(chosen[0].plugin, "Test");
            assert_eq!(chosen[0].place, "Place a");
            assert!(!chosen[0].title.contains('\u{1b}'));
            assert_eq!(chosen[0].text, "Line 1\nLine 2");
            assert_eq!(chosen[0].choices.len(), 2);
        }
        let kept = BTreeMap::from([("certificate AB:CD".to_owned(), "always".to_owned())]);
        assert_eq!(connected.answers, kept);
        world.list(&root).unwrap();

        // Kept with the connection for the next time.
        let mut saved = world.connections.lock().unwrap().clone();
        saved[0].id = "b".into();
        saved[0].answers = kept;
        world.systems.set_connections(saved.clone());
        let again = Location::Remote {
            uri: PluginPlace::root(world.id, "files", Some("b")).to_uri(),
        };
        world.list(&again).unwrap();
        // Another certificate is another question.
        saved[0].settings.insert("certificate".into(), json!("EF"));
        world.systems.set_connections(saved);
        assert!(needs_connect(&world.list(&again).unwrap_err()));
    }
}

#[test]
fn temporary_copies_have_a_limit_and_are_deleted() {
    for world in World::both() {
        world.put("x", "0123456789");
        world.systems.set_copy_limit(Some(9));
        for scheme in ["serial", "path"] {
            for fault in ["", "stat:unknown"] {
                let root = world.connection(scheme, "a", json!({ "fault": fault }));
                let error = world.read(&child(&root, "x")).unwrap_err().to_string();
                assert!(error.contains("too large"), "{error}");
            }
        }
        // Not for those that are read as they come.
        for scheme in ["files", "stream", "parts"] {
            let root = world.connection(scheme, "a", json!({}));
            assert_eq!(world.read(&child(&root, "x")).unwrap().len(), 10);
        }
        let root = world.connection("stream", "a", json!({}));
        let mut reader = world.vfs.open_read(&child(&root, "x")).unwrap();
        assert_eq!(reader.seek(SeekFrom::Start(5)).unwrap(), 5);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"56789");
    }
}

#[test]
fn settings_that_do_not_fit_start_nothing() {
    let world = World::with(RUST, |_| {}).unwrap();
    for (settings, field) in [
        (json!({ "root": "" }), "The root"),
        (json!({ "log": 5 }), "The log"),
    ] {
        let root = world.connection("files", "a", settings);
        let error = world.list(&root).unwrap_err().to_string();
        assert!(error.contains(field), "{error}");
        assert!(!world.is_running());
    }
}

#[test]
fn a_large_folder_comes_in_a_moment() {
    let world = World::with(RUST, |_| {}).unwrap();
    let entries: Vec<Value> = (0..50_000)
        .map(|number| json!({ "name": format!("{number} A message.eml"), "size": number }))
        .collect();
    world.put(".entries.json", json!({ "entries": entries }).to_string());
    let root = world.connection("parts", "a", json!({}));
    let (mut batches, mut found) = (0, 0);
    world
        .vfs
        .read_dir(&root, &CancelToken::default(), &mut |batch| {
            batches += 1;
            found += batch.len();
        })
        .unwrap();
    assert_eq!(found, 50_000);
    assert!(batches > 20);
}
