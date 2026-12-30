//! Archive types of plugins, from the file to the job, with real processes: the
//! test plugins in Rust (`test_plugin/archives.rs`, which describes the archives)
//! and in Python.

// Not every test file uses all of it.
#[path = "../../lcmd-core/tests/support/read_only_conformance.rs"]
mod conformance;
#[allow(dead_code)]
mod support;

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lcmd_core::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::ops::archive::{AddToArchive, TestArchive, Unpack};
use lcmd_core::plugins::{PluginArchiveOptions, PluginArchives, PluginHost};
use lcmd_core::property::{PropertyValue, keys};
use lcmd_core::search::{ContentQuery, SearchEncoding, SearchEvent, SearchQuery, Searcher};
use lcmd_core::vfs::VfsRegistry;
use lcmd_core::{
    ArchivesConfig, BasicPlatform, CancelToken, ConflictPolicy, Copy, Entry, EntryKind, Location,
    Password, Vfs, VfsError,
};
use proptest::prelude::*;
use serde_json::{Value, json};
use support::{Fixture, Folder, PATIENCE, PYTHON, RUST, eventually, folder};

/// The first bytes of a ZIP archive that is empty, and all of it.
const EMPTY_ZIP: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";

struct World {
    archives: PluginArchives,
    registry: Arc<VfsRegistry>,
    files: Folder,
    _fixture: Fixture,
}

impl World {
    /// The plugin `id`, not turned on.
    fn off(id: &str, change: impl FnOnce(&mut lcmd_core::plugins::HostOptions)) -> Option<Self> {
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
        Some(Self {
            archives: PluginArchives::new(
                Arc::new(PluginHost::new(options)),
                PluginArchiveOptions {
                    mime_type: Some(Arc::new(|name, _| {
                        name.contains(".mime").then(|| "application/x-box".into())
                    })),
                    free_space: None,
                },
            ),
            registry: Arc::new(VfsRegistry::default()),
            files: folder(),
            _fixture: fixture,
        })
    }

    fn turn_on(&self, ids: &[&str]) {
        self.archives.set_enabled(ids.iter().map(|&id| id.into()));
        self.registry.set_plugin_formats(self.archives.formats());
    }

    fn with(id: &str, change: impl FnOnce(&mut lcmd_core::plugins::HostOptions)) -> Option<Self> {
        let world = Self::off(id, change)?;
        world.turn_on(&[id]);
        Some(world)
    }

    /// One for each plugin that can run.
    fn both() -> impl Iterator<Item = Self> {
        [RUST, PYTHON]
            .into_iter()
            .filter_map(|id| Self::with(id, |_| {}))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.files.path.join(name)
    }

    fn write(&self, name: &str, content: &Value) -> Location {
        std::fs::write(self.path(name), content.to_string()).unwrap();
        Location::local(self.path(name))
    }

    fn list(&self, location: &Location) -> Result<Vec<Entry>, VfsError> {
        let mut all = Vec::new();
        self.registry.resolve(location).read_dir(
            location,
            &CancelToken::default(),
            &mut |chunk| all.extend(chunk),
        )?;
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

    fn read(&self, location: &Location) -> Result<String, VfsError> {
        self.read_with(location, &CancelToken::default())
    }

    fn read_with(&self, location: &Location, cancel: &CancelToken) -> Result<String, VfsError> {
        let mut reader = self
            .registry
            .resolve(location)
            .open_read_with_cancel(location, cancel)?;
        let mut text = String::new();
        reader
            .read_to_string(&mut text)
            .map_err(|error| VfsError::from_io(location, error))?;
        Ok(text)
    }

    fn is_running(&self) -> bool {
        self.archives
            .host()
            .plugins()
            .iter()
            .any(|plugin| self.archives.host().status(&plugin.id).running)
    }

    /// The requests an archive with this `log` had, without the paths.
    fn log(&self) -> Vec<String> {
        self.log_lines().into_iter().map(|line| line.0).collect()
    }

    fn log_lines(&self) -> Vec<(String, String)> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let (request, path) = line.split_once('\t').unwrap();
                (request.trim().to_owned(), path.to_owned())
            })
            .collect()
    }

    fn clear_log(&self) {
        let _ = std::fs::remove_file(self.path("log"));
    }

    /// Runs a job; `passwords` answer its questions for one, in order. Returns
    /// whether each question said that the last one was wrong.
    fn job(&self, operation: impl Operation + 'static, passwords: &[&str]) -> (Outcome, Vec<bool>) {
        let manager =
            JobManager::with_services(1, Arc::clone(&self.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        let mut asked = Vec::new();
        loop {
            match receiver.recv_timeout(PATIENCE).unwrap() {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return (outcome, asked),
                JobEvent::Question {
                    question: JobQuestion::Password { wrong, .. },
                    reply,
                    ..
                } => {
                    let answer = passwords
                        .get(asked.len())
                        .map_or(Answer::Abort, |text| Answer::Password(Password::new(text)));
                    asked.push(wrong);
                    reply.send(answer).unwrap();
                }
                JobEvent::Question { question, .. } => panic!("{question:?}"),
                _ => {}
            }
        }
    }

    fn unpack(&self, name: &str) -> Outcome {
        self.job(self.unpack_job(name), &[]).0
    }

    fn unpack_job(&self, name: &str) -> Unpack {
        let mut job = Unpack::new(self.path(name), self.path("out"));
        job.conflict_policy = ConflictPolicy::Overwrite;
        job
    }
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

/// An archive with these files (path and contents), whose ids are `0`, `1`, ….
fn plain(files: &[(&str, &str)]) -> Value {
    let mut content = json!({ "box": 1, "members": [], "data": {} });
    for (id, (name, text)) in files.iter().enumerate() {
        let id = id.to_string();
        content["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "name": name, "id": id, "size": text.len() }));
        content["data"][id] = json!({ "text": text });
    }
    content
}

/// All files and folders below `root`, with `/`, and what is in the files.
fn tree(root: &Path) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            if path.is_dir() {
                folders.push(path);
            } else {
                found.push((name, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

const TYPES: [&str; 3] = ["a.box", "a.pathbox", "a.orderedbox"];

#[test]
fn conformance_of_every_type() {
    for world in World::both() {
        for name in TYPES {
            let mut content = plain(&[
                ("data/report.txt", "archive conformance data"),
                ("implicit/deep/x", "x"),
                ("empty", ""),
            ]);
            let first = &mut content["members"][0];
            first["packed"] = json!(9);
            first["method"] = json!("squeezed");
            first["comment"] = json!("a comment");
            first["mode"] = json!(0o640);
            first["modified"] = json!(1_766_570_400.5);
            let archive = world.write(name, &content);
            let vfs = world.registry.archives();
            let root = at(&archive, "");
            let file = at(&archive, "data/report.txt");
            conformance::read_only_info_and_properties(&*vfs, &root);
            conformance::read_only_file_io(&*vfs, &file, b"archive conformance data");
            conformance::read_only_refuses_writes(&*vfs, &file, &at(&archive, "new.txt"));
            conformance::read_only_errors_and_cancellation(
                &*vfs,
                &root,
                &file,
                &at(&archive, "missing"),
            );
            assert_eq!(world.names(&root), ["data", "empty", "implicit"]);
            assert_eq!(world.read(&at(&archive, "empty")).unwrap(), "");
            let entry = vfs.stat(&file).unwrap();
            assert_eq!(
                entry.property(keys::UNIX_MODE),
                Some(PropertyValue::Mode(0o100_640))
            );
            assert_eq!(
                entry.modified,
                Some(std::time::UNIX_EPOCH + Duration::from_millis(1_766_570_400_500))
            );
        }
    }
}

#[test]
fn nothing_runs_unless_the_user_turned_it_on() {
    for id in [RUST, PYTHON] {
        let Some(world) = World::off(id, |_| {}) else {
            continue;
        };
        let archive = world.write("a.box", &plain(&[("x", "text")]));
        let root = at(&archive, "");
        let cancel = CancelToken::default();
        // Unknown ids and those of others change nothing.
        for ids in [&[][..], &["other"][..]] {
            world.turn_on(ids);
            assert!(world.archives.formats().is_empty());
            assert!(!world.registry.archives().is_archive_name("a.box"));
            assert!(
                !world
                    .registry
                    .archives()
                    .recognises(&archive, &cancel)
                    .unwrap()
            );
            assert!(matches!(
                world.list(&root),
                Err(VfsError::InvalidArchive { .. })
            ));
            assert!(!world.is_running());
        }

        // Turned on, it starts only when an archive is opened.
        world.turn_on(&[id]);
        let vfs = world.registry.archives();
        assert!(vfs.is_archive_name("A.BOX"));
        assert!(vfs.recognises(&archive, &cancel).unwrap());
        assert!(vfs.is_plugin_archive(&archive, &cancel).unwrap());
        // Also where the name is like those of messages in a mailbox.
        let timed = world.path("1700000000.a.box");
        std::fs::write(&timed, "Subject: x\n\ntext").unwrap();
        assert!(
            vfs.is_plugin_archive(&Location::local(&timed), &cancel)
                .unwrap()
        );
        std::fs::remove_file(timed).unwrap();
        vfs.info(&root);
        assert_eq!(
            world
                .list(&Location::local(&world.files.path))
                .unwrap()
                .len(),
            1
        );
        assert!(!world.is_running());
        assert_eq!(world.names(&root), ["x"]);
        assert!(world.is_running());

        // Turned off: no request any more, also through what is still open.
        world.archives.set_enabled([]);
        eventually("the plugin is stopped", || !world.is_running());
        assert!(vfs.open_read(&at(&archive, "x")).is_err());
        assert!(!world.is_running());
        world.turn_on(&[]);
        // The cached list is gone as well.
        assert!(world.list(&root).is_err());
        world.turn_on(&[id]);
        assert_eq!(world.read(&at(&archive, "x")).unwrap(), "text");
    }
}

#[test]
fn what_lcmd_knows_by_content_it_opens_itself() {
    let world = World::with(RUST, |_| {}).unwrap();
    for name in ["real.box", "real.zip"] {
        std::fs::write(world.path(name), EMPTY_ZIP).unwrap();
        let archive = Location::local(world.path(name));
        assert_eq!(world.list(&at(&archive, "")).unwrap(), []);
        assert_eq!(world.unpack(name), Outcome::Ok);
    }
    assert!(!world.is_running());
}

#[test]
fn the_type_is_found_by_suffix_signature_mime_type_and_check() {
    for world in World::both() {
        let kind = |name: &str, content: &Value| {
            let archive = world.write(name, content);
            world.list(&at(&archive, "")).unwrap();
            let kind = world.registry.archives().info(&at(&archive, "")).kind;
            kind.as_str().rsplit_once('/').unwrap().1.to_owned()
        };
        let mut content = plain(&[("x", "text")]);
        assert_eq!(kind("a.box", &content), "box");
        assert_eq!(kind("a.pathbox", &content), "path");
        assert_eq!(kind("a.checkedbox", &content), "checked");
        assert_eq!(kind("a.mime", &content), "box");
        content["check"] = json!(false);
        assert_eq!(kind("b.checkedbox", &content), "second");
        let mut other = content.clone();
        other["0box"] = json!(1);
        assert_eq!(kind("by-signature", &other), "box");
        // A failed check is no answer.
        content["check"] = json!("fail");
        let archive = world.write("d.checkedbox", &content);
        let error = world.list(&at(&archive, "")).unwrap_err().to_string();
        assert!(error.contains("the box is broken"), "{error}");
        let archive = world.write("unknown", &content);
        assert!(world.list(&at(&archive, "")).is_err());
    }
}

#[test]
fn a_type_that_needs_a_path_gets_a_copy_of_an_inner_archive() {
    for world in World::both() {
        let mut inner = plain(&[("one", "first"), ("two", "second")]);
        inner["log"] = json!(world.path("log"));
        let inner = inner.to_string();
        let outer = world.write("outer.box", &plain(&[("in.pathbox", &inner)]));
        let archive = at(&outer, "in.pathbox");
        assert_eq!(world.names(&at(&archive, "")), ["one", "two"]);
        assert_eq!(world.read(&at(&archive, "one")).unwrap(), "first");
        assert_eq!(world.read(&at(&archive, "two")).unwrap(), "second");
        let log = world.log_lines();
        assert_eq!(world.log(), ["list", "read 0", "read 1"]);
        let copy = PathBuf::from(&log[0].1);
        assert_eq!(copy.file_name().unwrap(), "in.pathbox");
        assert!(log.iter().all(|(_, path)| *path == log[0].1));
        assert!(copy.exists());
        world.turn_on(&[]);
        assert!(!copy.exists());
        assert!(!copy.parent().unwrap().exists());

        // A file of the disk is used where it is.
        world.turn_on(&[world.archives.host().plugins()[0].id.as_str()]);
        world.clear_log();
        let own = world.path("own.pathbox");
        std::fs::write(&own, &inner).unwrap();
        world.names(&at(&Location::local(&own), ""));
        assert_eq!(Path::new(&world.log_lines()[0].1), own);
    }
}

#[test]
fn an_ordered_archive_is_read_in_one_pass_by_jobs() {
    let files = [
        ("z", "last by name"),
        ("folder/b", "bb"),
        ("folder/a", "aa"),
        ("empty", ""),
        ("k", "kk"),
    ];
    for world in World::both() {
        let mut content = plain(&files);
        content["log"] = json!(world.path("log"));
        let archive = world.write("a.orderedbox", &content);
        let passes = || world.log().iter().filter(|line| *line == "extract").count();

        assert_eq!(world.unpack("a.orderedbox"), Outcome::Ok);
        let mut expected: Vec<_> = files.map(|(name, text)| (name.into(), text.into())).into();
        expected.sort();
        assert_eq!(tree(&world.path("out")), expected);
        assert_eq!(passes(), 1);

        assert_eq!(
            world
                .job(TestArchive::new(world.path("a.orderedbox")), &[])
                .0,
            Outcome::Ok
        );
        assert_eq!(passes(), 2);

        // Only a part of it, and another folder.
        let mut job = Unpack::new(world.path("a.orderedbox"), world.path("part"));
        job.selected = Some(vec!["folder".into(), "k".into()]);
        assert_eq!(world.job(job, &[]).0, Outcome::Ok);
        assert_eq!(tree(&world.path("part")).len(), 3);
        assert_eq!(passes(), 3);

        // In the order of the archive the copy job needs one pass, too.
        std::fs::create_dir(world.path("copy")).unwrap();
        let sources = ["z", "folder/b", "k"].map(|name| at(&archive, name)).into();
        let copy = Copy::new(sources, Location::local(world.path("copy")));
        assert_eq!(world.job(copy, &[]).0, Outcome::Ok);
        assert_eq!(passes(), 4);
        // Against it, the files are right all the same.
        std::fs::create_dir(world.path("back")).unwrap();
        let sources = ["k", "z", "folder"].map(|name| at(&archive, name)).into();
        let copy = Copy::new(sources, Location::local(world.path("back")));
        assert_eq!(world.job(copy, &[]).0, Outcome::Ok);
        assert_eq!(
            tree(&world.path("back")),
            [
                ("folder/a".into(), "aa".into()),
                ("folder/b".into(), "bb".into()),
                ("k".into(), "kk".into()),
                ("z".into(), "last by name".into())
            ]
        );

        // Single files.
        assert_eq!(world.read(&at(&archive, "k")).unwrap(), "kk");
        assert_eq!(world.read(&at(&archive, "z")).unwrap(), "last by name");
    }
}

#[test]
fn large_files_come_whole() {
    for world in World::both() {
        for name in TYPES {
            let mut content = plain(&[("big", ""), ("after", "end")]);
            content["members"][0]["size"] = json!(3_000_000);
            content["data"]["0"] = json!({ "text": "0123456789", "repeat": 300_000 });
            // Or it would unpack to too much for its size.
            content["padding"] = json!("x".repeat(100_000));
            let archive = world.write(name, &content);
            let text = world.read(&at(&archive, "big")).unwrap();
            assert_eq!(text.len(), 3_000_000);
            assert!(text.ends_with("0123456789"));
            // Left in the middle.
            let mut reader = world
                .registry
                .archives()
                .open_read(&at(&archive, "big"))
                .unwrap();
            reader.read_exact(&mut [0; 5]).unwrap();
            drop(reader);
            assert_eq!(world.unpack(name), Outcome::Ok);
            assert_eq!(tree(&world.path("out"))[0], ("after".into(), "end".into()));
        }
    }
}

#[test]
fn passwords_are_asked_for_until_one_fits() {
    for world in World::both() {
        for name in TYPES {
            let mut content = plain(&[("open", "public"), ("secret", "hidden"), ("too", "2")]);
            content["password"] = json!("zażółć");
            content["members"][1]["encrypted"] = json!(true);
            content["members"][2]["encrypted"] = json!(true);
            let archive = world.write(name, &content);
            let vfs = world.registry.archives();
            let cancel = CancelToken::default();
            let secret = at(&archive, "secret");
            assert_eq!(world.read(&at(&archive, "open")).unwrap(), "public");
            let error = world.read(&secret).unwrap_err();
            assert!(!error.password().unwrap().wrong);
            assert_eq!(vfs.needs_password(&secret), Some(archive.clone()));
            let check = |text| vfs.check_password(&archive, &Password::new(text), &cancel);
            assert!(check("no").unwrap_err().password().unwrap().wrong);
            assert!(!vfs.has_password(&archive));
            check("zażółć").unwrap();
            assert_eq!(world.read(&secret).unwrap(), "hidden");

            vfs.forget_passwords();
            let (outcome, asked) = world.job(self::unpack(&world, name), &["no", "zażółć"]);
            assert_eq!((outcome, asked), (Outcome::Ok, vec![false, true]));
            assert_eq!(tree(&world.path("out")).len(), 3);
            vfs.forget_passwords();
            let test = TestArchive::new(world.path(name));
            assert_eq!(world.job(test, &["zażółć"]), (Outcome::Ok, vec![false]));
            vfs.forget_passwords();
            let test = TestArchive::new(world.path(name));
            assert_eq!(world.job(test, &[]), (Outcome::Cancelled, vec![false]));
        }
    }
}

fn unpack(world: &World, name: &str) -> Unpack {
    let _ = std::fs::remove_dir_all(world.path("out"));
    world.unpack_job(name)
}

#[test]
fn names_can_need_the_password() {
    for world in World::both() {
        for name in TYPES {
            let mut content = plain(&[("x", "text")]);
            content["password"] = json!("right");
            content["secret_names"] = json!(true);
            let archive = world.write(name, &content);
            let root = at(&archive, "");
            assert!(!world.list(&root).unwrap_err().password().unwrap().wrong);
            let vfs = world.registry.archives();
            vfs.remember_password(&archive, Password::new("wrong"));
            assert!(world.list(&root).unwrap_err().password().unwrap().wrong);
            vfs.forget_passwords();
            let (outcome, asked) = world.job(unpack(&world, name), &["wrong", "right"]);
            assert_eq!((outcome, asked), (Outcome::Ok, vec![false, true]));
            assert_eq!(world.read(&at(&archive, "x")).unwrap(), "text");
        }
    }
}

#[test]
fn a_password_for_a_member_not_marked_is_an_error_and_no_question() {
    for world in World::both() {
        for name in TYPES {
            let mut content = plain(&[("x", "text")]);
            content["password"] = json!("right");
            content["data"]["0"]["ask"] = json!(true);
            let archive = world.write(name, &content);
            let error = world.read(&at(&archive, "x")).unwrap_err();
            assert!(error.password().is_none(), "{error}");
            assert!(error.to_string().contains("“Test”"), "{error}");
            let (outcome, asked) = world.job(unpack(&world, name), &["right"]);
            assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
            assert_eq!(asked, [false; 0]);
        }
    }
}

#[test]
fn hostile_names_stay_inside() {
    let files = [
        ("../../evil", "a"),
        ("/etc/absolute", "b"),
        ("x/../../../y", "c"),
        ("same", "d"),
        ("same", "e"),
        ("./z", "f"),
    ];
    for world in World::both() {
        for name in TYPES {
            let archive = world.write(name, &plain(&files));
            let mut pending = vec![at(&archive, "")];
            let mut contents = String::new();
            while let Some(folder) = pending.pop() {
                for entry in world.list(&folder).unwrap() {
                    if entry.is_dir() {
                        pending.push(entry.location.clone());
                    } else {
                        contents += &world.read(&entry.location).unwrap();
                    }
                    let Location::Archive { inner, .. } = &entry.location else {
                        panic!("{}", entry.location);
                    };
                    assert!(
                        inner
                            .0
                            .components()
                            .all(|part| matches!(part, std::path::Component::Normal(_))),
                        "{}",
                        entry.location
                    );
                }
            }
            let mut contents: Vec<char> = contents.chars().collect();
            contents.sort_unstable();
            assert_eq!(contents, ['a', 'b', 'c', 'd', 'e', 'f']);

            let _ = std::fs::remove_dir_all(world.path("out"));
            assert_eq!(world.unpack(name), Outcome::Ok);
            assert_eq!(tree(&world.path("out")).len(), files.len());
            let mut outside: Vec<_> = std::fs::read_dir(&world.files.path)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|found| !TYPES.contains(&found.as_str()))
                .collect();
            outside.sort();
            assert_eq!(outside, ["out"]);
        }
    }
}

#[test]
fn links_out_of_the_archive_are_neither_followed_nor_unpacked() {
    for world in World::both() {
        std::fs::write(world.path("outside"), "secret").unwrap();
        let mut content = plain(&[("x", "text")]);
        let members = content["members"].as_array_mut().unwrap();
        members.push(json!({ "name": "good", "link": "x" }));
        members.push(json!({ "name": "bad", "link": "../outside" }));
        members.push(json!({ "name": "absolute", "link": "/etc/passwd" }));
        members.push(json!({ "name": "chain", "link": "x/../../outside" }));
        let archive = world.write("a.box", &content);
        assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
        assert!(world.read(&at(&archive, "bad")).is_err());
        let outcome = world.unpack("a.box");
        let Outcome::Partial {
            errors,
            skipped,
            links,
        } = &outcome
        else {
            panic!("{outcome:?}");
        };
        assert!(errors.is_empty() && skipped.is_empty(), "{outcome:?}");
        let mut left_out: Vec<_> = links
            .listed()
            .iter()
            .map(|link| link.location.clone())
            .collect();
        left_out.sort_by_key(ToString::to_string);
        assert_eq!(
            left_out,
            ["absolute", "bad", "chain"].map(|name| at(&archive, name))
        );
        for name in ["absolute", "bad", "chain"] {
            let path = world.path("out").join(name);
            assert!(std::fs::symlink_metadata(path).is_err(), "{name}");
        }
        assert_eq!(std::fs::read(world.path("out/x")).unwrap(), b"text");
        let test = world.job(TestArchive::new(world.path("a.box")), &[]).0;
        assert_eq!(test, Outcome::Ok);
    }
}

#[cfg(unix)]
#[test]
fn unpacking_drops_special_modes_and_follows_no_link_of_the_target() {
    use std::os::unix::fs::PermissionsExt as _;
    let world = World::with(RUST, |_| {}).unwrap();
    for name in TYPES {
        let _ = std::fs::remove_dir_all(world.path("out"));
        let mut content = plain(&[("tool", "text")]);
        content["members"][0]["mode"] = json!(0o6777);
        world.write(name, &content);
        assert_eq!(world.unpack(name), Outcome::Ok);
        let mode = std::fs::metadata(world.path("out/tool"))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o7000, 0);

        std::fs::create_dir_all(world.path("elsewhere")).unwrap();
        std::os::unix::fs::symlink(world.path("elsewhere"), world.path("out/folder")).unwrap();
        world.write(name, &plain(&[("folder/x", "text")]));
        let _ = world.unpack(name);
        assert_eq!(tree(&world.path("elsewhere")), []);
    }
}

#[cfg(unix)]
#[test]
fn names_need_not_be_unicode() {
    use std::os::unix::ffi::OsStrExt as _;
    for world in World::both() {
        let mut content = plain(&[("x", "text")]);
        let member = content["members"][0].as_object_mut().unwrap();
        member.remove("name");
        member.insert("name_base64".into(), json!("/3gudHh0"));
        let archive = world.write("a.box", &content);
        let name = std::ffi::OsStr::from_bytes(b"\xffx.txt");
        let entry = world.list(&at(&archive, "")).unwrap().remove(0);
        assert_eq!(entry.name, name);
        assert_eq!(world.read(&entry.location).unwrap(), "text");
        let mut job = world.unpack_job("a.box");
        job.selected = Some(vec![name.into()]);
        assert_eq!(world.job(job, &[]).0, Outcome::Ok);
        assert_eq!(
            std::fs::read(world.path("out").join(name)).unwrap(),
            b"text"
        );
    }
}

#[test]
fn an_endless_list_ends_at_the_limit() {
    for id in [RUST, PYTHON] {
        let Some(world) = World::with(id, |_| {}) else {
            continue;
        };
        for what in ["endless", "empty"] {
            let vfs = world.registry.archives().with_config(ArchivesConfig {
                max_entries: 2000,
                ..ArchivesConfig::default()
            });
            let mut content = plain(&[]);
            content["list"] = json!(what);
            let archive = world.write(&format!("{what}.box"), &content);
            let error = vfs
                .read_dir(&at(&archive, ""), &CancelToken::default(), &mut |_| {})
                .unwrap_err()
                .to_string();
            assert!(error.contains("limit"), "{error}");
        }
        // The plugin was only told to stop.
        let archive = world.write("a.box", &plain(&[("x", "text")]));
        assert_eq!(world.read(&at(&archive, "x")).unwrap(), "text");
    }
}

#[test]
fn a_huge_claim_is_refused_before_anything_is_written() {
    for world in World::both() {
        let mut content = plain(&[("x", "text")]);
        content["members"][0]["size"] = json!(1_u64 << 60);
        world.write("a.box", &content);
        assert!(matches!(world.unpack("a.box"), Outcome::Failed(_)));
        assert!(!world.path("out").exists());
    }
}

#[test]
fn wrong_sizes_and_checksums_are_never_taken_for_a_file() {
    for world in World::both() {
        for name in TYPES {
            for (size, crc32, then) in [
                (3, None, None),
                (5, None, None),
                (4, Some(1), None),
                (4, None, Some("fail")),
                (4, None, Some("crash")),
                (9, None, Some("crash")),
            ] {
                let mut content = plain(&[("good", "fine"), ("x", "text")]);
                content["members"][1]["size"] = json!(size);
                content["members"][1]["crc32"] = json!(crc32);
                content["data"]["1"]["then"] = json!(then);
                let archive = world.write(name, &content);
                let what = format!("{name} {size} {crc32:?} {then:?}");
                let error = world.read(&at(&archive, "x")).expect_err(&what).to_string();
                if crc32.is_none() {
                    assert!(error.contains("“Test”"), "{what}: {error}");
                }
                if then == Some("crash") {
                    assert!(error.contains("ended"), "{what}: {error}");
                }
                // Only that read failed.
                assert_eq!(world.read(&at(&archive, "good")).unwrap(), "fine", "{what}");
                let outcome = world.job(unpack(&world, name), &[]).0;
                assert!(matches!(outcome, Outcome::Failed(_)), "{what}: {outcome:?}");
                assert_eq!(
                    tree(&world.path("out")),
                    [("good".to_owned(), "fine".to_owned())],
                    "{what}"
                );
                let test = TestArchive::new(world.path(name));
                assert!(
                    matches!(world.job(test, &[]).0, Outcome::Failed(_)),
                    "{what}"
                );
            }
        }
    }
}

#[test]
fn failures_of_the_list_leave_no_half_archive() {
    for world in World::both() {
        for (what, expected) in [
            ("fail", "the box is broken"),
            ("crash", "ended unexpectedly"),
        ] {
            let mut content = plain(&[("x", "text")]);
            content["list"] = json!(what);
            let archive = world.write(&format!("{what}.box"), &content);
            let error = world.list(&at(&archive, "")).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
        }
        for (member, expected) in [
            (json!({ "name": "x", "size": 1 }), "id"),
            (json!({ "name": "x", "id": "1" }), "size"),
            (json!({ "name": "x", "id": "", "size": 1 }), "id"),
            (json!({ "id": "1", "size": 1 }), "name"),
            (
                json!({ "name_base64": "?", "id": "1", "size": 1 }),
                "Base64",
            ),
            (json!({ "name": "x", "folder": true, "link": "y" }), "two"),
            (json!({ "name": "x", "id": "0", "size": 1 }), "twice"),
        ] {
            let mut content = plain(&[("first", "text")]);
            content["members"].as_array_mut().unwrap().push(member);
            let archive = world.write("a.box", &content);
            let error = world.list(&at(&archive, "")).unwrap_err().to_string();
            assert!(error.contains(expected), "{expected}: {error}");
        }
    }
}

#[test]
fn a_plugin_that_hangs_is_given_up() {
    let short = |options: &mut lcmd_core::plugins::HostOptions| {
        options.times.reply = Duration::from_millis(400);
        options.times.cancel = Duration::from_millis(100);
    };
    for id in [RUST, PYTHON] {
        let Some(world) = World::with(id, short) else {
            continue;
        };
        for name in TYPES {
            let mut content = plain(&[("x", "text")]);
            content["data"]["0"]["then"] = json!("hang");
            let archive = world.write(name, &content);
            let error = world.read(&at(&archive, "x")).unwrap_err().to_string();
            assert!(error.contains("“Test”"), "{error}");
        }
        let mut content = plain(&[("x", "text")]);
        content["list"] = json!("hang");
        let archive = world.write("list.box", &content);
        assert!(world.list(&at(&archive, "")).is_err());
    }
}

#[test]
fn cancelling_ends_a_read_that_hangs() {
    for id in [RUST, PYTHON] {
        let Some(world) = World::with(id, |options| {
            options.times.cancel = Duration::from_millis(100);
        }) else {
            continue;
        };
        for name in TYPES {
            let mut content = plain(&[("x", "text")]);
            content["log"] = json!(world.path("log"));
            content["data"]["0"]["then"] = json!("hang");
            let archive = world.write(name, &content);
            world.clear_log();
            let cancel = CancelToken::default();
            let begin = Instant::now();
            std::thread::scope(|scope| {
                let read = scope.spawn(|| world.read_with(&at(&archive, "x"), &cancel));
                eventually("the file is being read", || {
                    read.is_finished() || world.log().len() == 2
                });
                let early = read.is_finished();
                cancel.cancel();
                let result = read.join().unwrap();
                assert!(!early, "{id} {name}: {result:?}, {:?}", world.log());
                assert!(result.is_err());
            });
            assert!(begin.elapsed() < Duration::from_secs(20));
        }
    }
}

#[test]
fn deferred_folders_are_listed_when_they_are_opened() {
    for world in World::both() {
        let mut content = plain(&[("x", "text")]);
        content["log"] = json!(world.path("log"));
        content["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "name": "later", "folder": true, "deferred": true, "id": "f1" }));
        content["folders"] = json!({
            "f1": [
                { "name": "inner/y", "id": "y", "size": 3 },
                { "name": "../up", "id": "up", "size": 2 },
                { "name": "more", "folder": true, "deferred": true, "id": "f2" },
            ],
            "f2": [{ "name": "z", "id": "z", "size": 1 }],
        });
        content["data"]["y"] = json!({ "text": "yyy" });
        content["data"]["up"] = json!({ "text": "up" });
        content["data"]["z"] = json!({ "text": "z" });
        let archive = world.write("a.box", &content);
        assert_eq!(world.names(&at(&archive, "")), ["later", "x"]);
        assert_eq!(world.log(), ["list"]);
        assert_eq!(world.names(&at(&archive, "later")).len(), 3);
        assert_eq!(world.log(), ["list", "list f1"]);
        assert_eq!(world.read(&at(&archive, "later/inner/y")).unwrap(), "yyy");
        assert_eq!(world.read(&at(&archive, "later/more/z")).unwrap(), "z");
        assert_eq!(world.unpack("a.box"), Outcome::Ok);
        let found = tree(&world.path("out"));
        assert_eq!(found.len(), 4);
        assert!(
            found[..3]
                .iter()
                .all(|(name, _)| name.starts_with("later/"))
        );

        // A folder that cannot be listed fails the unpack: it is not left out.
        content["folders"]["f2"] = json!([{ "name": "z" }]);
        world.write("a.box", &content);
        assert!(matches!(world.unpack("a.box"), Outcome::Failed(_)));
    }
}

#[test]
fn a_pass_with_wrong_parts_fails() {
    let world = World::with(RUST, |_| {}).unwrap();
    let begin = |id: &str| json!({ "begin": id });
    let done = |id: &str| json!({ "done": id });
    for parts in [
        json!([]),
        json!([begin("1")]),
        json!([begin("1"), "text"]),
        json!([begin("1"), done("1")]),
        json!(["text", done("1")]),
        json!(["text", begin("1"), done("1")]),
        json!([done("1")]),
        json!([begin("1"), "text", done("0")]),
        json!([begin("1"), begin("1"), "text", done("1")]),
        json!([begin("1"), "text", "x", done("1")]),
        json!([begin("other"), "text", done("other")]),
        json!([{ "failed": "1", "code": "invalid_data", "message": "bad" }]),
        json!([{ "begin": "1", "done": "1" }]),
        json!([{}]),
        json!([7]),
    ] {
        let mut content = plain(&[("a", "text"), ("b", "text")]);
        content["parts"] = parts.clone();
        let archive = world.write("a.orderedbox", &content);
        assert!(world.read(&at(&archive, "b")).is_err(), "{parts}");
    }
    let mut content = plain(&[("a", "text"), ("b", "text")]);
    content["parts"] = json!([begin("1"), "te", "xt", done("1")]);
    let archive = world.write("a.orderedbox", &content);
    assert_eq!(world.read(&at(&archive, "b")).unwrap(), "text");
}

#[test]
fn search_looks_into_the_archives_of_plugins() {
    for world in World::both() {
        for name in TYPES {
            world.write(
                name,
                &plain(&[("deep/note.txt", "hay needle hay"), ("b.txt", "")]),
            );
        }
        let mut query = SearchQuery {
            roots: vec![Location::local(&world.files.path)],
            search_in_archives: true,
            content: Some(ContentQuery::Text {
                needle: "needle".to_owned(),
                case_sensitive: true,
                whole_word: false,
                encoding: SearchEncoding::Utf8,
            }),
            ..SearchQuery::default()
        };
        let hits = |query: &SearchQuery| {
            let mut hits = 0;
            Searcher
                .search_with_registry(query, &CancelToken::default(), &world.registry, |event| {
                    if let SearchEvent::Hit(hit) = event {
                        hits += usize::from(matches!(hit.location, Location::Archive { .. }));
                    }
                })
                .unwrap();
            hits
        };
        assert_eq!(hits(&query), 3);
        query.search_in_archives = false;
        assert_eq!(hits(&query), 0);
    }
}

#[test]
fn the_archives_are_never_written() {
    let world = World::with(RUST, |_| {}).unwrap();
    world.write("a.box", &plain(&[("x", "text")]));
    std::fs::write(world.path("new"), "new").unwrap();
    let before = std::fs::read(world.path("a.box")).unwrap();
    let source = vec![Location::local(world.path("new"))];
    let add = AddToArchive::new(world.path("a.box"), source, PathBuf::new());
    assert!(matches!(world.job(add, &[]).0, Outcome::Failed(_)));
    assert_eq!(std::fs::read(world.path("a.box")).unwrap(), before);
}

fn member() -> impl Strategy<Value = Value> {
    let name = prop_oneof![
        "[a-c/.\\\\: ]{0,12}",
        "(\\.\\./|/|\\./|a/){0,4}[ab]{0,2}",
        "\\PC{0,8}",
        Just("a/b\0\n".to_owned()),
    ];
    let size = prop_oneof![Just(0), Just(4), any::<u64>()];
    let extra = prop_oneof![
        Just(json!({})),
        Just(json!({ "folder": true })),
        Just(json!({ "folder": true, "deferred": true })),
        "[a./]{0,8}".prop_map(|target| json!({ "link": target })),
        any::<f64>().prop_map(|time| json!({ "modified": time, "created": -time })),
        any::<u32>().prop_map(|bits| json!({ "mode": bits, "attributes": bits, "crc32": bits })),
        any::<u64>().prop_map(|size| json!({ "packed": size, "encrypted": true })),
    ];
    (name, size, extra).prop_map(|(name, size, extra)| {
        let mut member = json!({ "name": name, "size": size });
        for (key, value) in extra.as_object().unwrap() {
            member[key] = value.clone();
        }
        if member["link"].is_string() || member["folder"] == true {
            member.as_object_mut().unwrap().remove("size");
        }
        member
    })
}

/// Whatever a plugin lists: no panic, no path outside, and a file is either what
/// was listed or an error.
#[test]
fn any_list_is_safe() {
    let world = World::with(RUST, |_| {}).unwrap();
    let round = AtomicUsize::new(0);
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 200,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&proptest::collection::vec(member(), 0..8), |members| {
            let round = round.fetch_add(1, Ordering::Relaxed);
            let mut content = json!({ "box": 1, "members": [], "data": {} });
            for (id, mut member) in members.into_iter().enumerate() {
                let id = id.to_string();
                member["id"] = json!(id);
                content["data"][&id] = json!({ "text": "text" });
                content["members"].as_array_mut().unwrap().push(member);
            }
            let name = format!("{round}{}", [".box", ".orderedbox"][round % 2]);
            let archive = world.write(&name, &content);
            let mut pending = vec![at(&archive, "")];
            while let Some(folder) = pending.pop() {
                let Ok(entries) = world.list(&folder) else {
                    continue;
                };
                for entry in entries {
                    let Location::Archive { inner, .. } = &entry.location else {
                        panic!("{}", entry.location);
                    };
                    let mut parts = inner.0.components();
                    prop_assert!(parts.all(|part| matches!(part, std::path::Component::Normal(_))));
                    if entry.is_dir() {
                        pending.push(entry.location);
                    } else if entry.kind == EntryKind::File
                        && let Ok(text) = world.read(&entry.location)
                    {
                        prop_assert_eq!(entry.size, Some(text.len() as u64));
                    }
                }
            }
            let _ = std::fs::remove_file(world.path(&name));
            Ok(())
        })
        .unwrap();
}
