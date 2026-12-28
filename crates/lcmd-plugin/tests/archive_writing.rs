//! Plugins that write archives, from the job to the file, with real processes:
//! the test plugins in Rust (`test_plugin/archives.rs`, which describes the
//! archives and what goes wrong in them) and in Python.

// Not every test file uses all of it.
#[allow(dead_code)]
mod support;

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::ops::archive::{AddToArchive, DeleteFromZip, Pack, PluginPack};
use lcmd_core::ops::{Mkdir, Move};
use lcmd_core::plugins::{PluginArchiveOptions, PluginArchives, PluginHost};
use lcmd_core::vfs::archive::rewritable::{Changes, NewData, NewMember};
use lcmd_core::vfs::{FsKind, ReadOnlyReason, VfsCaps, VfsRegistry, WriteOpts};
use lcmd_core::{
    BasicPlatform, CancelToken, ConflictPolicy, EntryKind, Location, Password, Rename, Vfs,
    VfsError,
};
use serde_json::{Value, json};
use support::{Fixture, Folder, PATIENCE, PYTHON, RUST, eventually, folder};

struct World {
    archives: PluginArchives,
    registry: Arc<VfsRegistry>,
    files: Folder,
    id: &'static str,
    _fixture: Fixture,
}

impl World {
    fn new(id: &'static str, free: Option<u64>) -> Option<Self> {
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
        let world = Self {
            archives: PluginArchives::new(
                Arc::new(PluginHost::new(options)),
                PluginArchiveOptions {
                    mime_type: None,
                    free_space: Some(Arc::new(move |_| free)),
                },
            ),
            registry: Arc::new(VfsRegistry::default()),
            files: folder(),
            id,
            _fixture: fixture,
        };
        world.archives.set_enabled([id.to_owned()]);
        world.registry.set_plugin_formats(world.archives.formats());
        Some(world)
    }

    /// One for each plugin that can run.
    fn both() -> impl Iterator<Item = Self> {
        [RUST, PYTHON]
            .into_iter()
            .filter_map(|id| Self::new(id, None))
    }

    fn kind(&self) -> FsKind {
        FsKind::new(format!("archive/plugin/{}/write", self.id))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.files.path.join(name)
    }

    fn file(&self, name: &str, text: &str) -> Location {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        Location::local(path)
    }

    fn write(&self, name: &str, content: &Value) -> Location {
        self.file(name, &content.to_string())
    }

    /// Names (folders with `/`) and contents of everything in the archive.
    fn tree(&self, archive: &Location) -> Vec<(String, String)> {
        let vfs = self.registry.archives();
        let mut found = Vec::new();
        let mut folders = vec![PathBuf::new()];
        while let Some(folder) = folders.pop() {
            let location = at(archive, folder.to_str().unwrap());
            vfs.read_dir(&location, &CancelToken::default(), &mut |chunk| {
                for entry in chunk {
                    let path = folder.join(&entry.name);
                    let name = path.to_str().unwrap().replace('\\', "/");
                    match entry.kind {
                        EntryKind::Dir => {
                            found.push((format!("{name}/"), String::new()));
                            folders.push(path);
                        }
                        EntryKind::Symlink { target, .. } => {
                            found.push((name, format!("-> {}", target.display())));
                        }
                        _ => {
                            let mut text = String::new();
                            vfs.open_read(&entry.location)
                                .unwrap()
                                .read_to_string(&mut text)
                                .unwrap();
                            found.push((name, text));
                        }
                    }
                }
            })
            .unwrap();
        }
        found.sort();
        found
    }

    fn names(&self, archive: &Location) -> Vec<String> {
        self.tree(archive)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    /// Runs a job; `passwords` answer its questions for one, in order. Returns how
    /// often it asked.
    fn job(&self, operation: impl Operation + 'static, passwords: &[&str]) -> (Outcome, usize) {
        let manager =
            JobManager::with_services(1, Arc::clone(&self.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        let mut asked = 0;
        loop {
            match receiver.recv_timeout(PATIENCE).unwrap() {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return (outcome, asked),
                JobEvent::Question {
                    question: JobQuestion::Password { .. },
                    reply,
                    ..
                } => {
                    let answer = passwords
                        .get(asked)
                        .map_or(Answer::Abort, |text| Answer::Password(Password::new(text)));
                    asked += 1;
                    reply.send(answer).unwrap();
                }
                JobEvent::Question { question, .. } => panic!("{question:?}"),
                _ => {}
            }
        }
    }

    fn pack_job(&self, sources: Vec<Location>, output: &str, password: Option<&str>) -> Pack {
        let plugin = PluginPack {
            kind: self.kind(),
            level: Some(9),
            password: password.map(Password::new),
        };
        Pack::with_plugin(sources, self.path(output), plugin)
    }

    fn pack(&self, sources: Vec<Location>, output: &str, password: Option<&str>) -> Outcome {
        self.job(self.pack_job(sources, output, password), &[]).0
    }

    fn add(&self, sources: Vec<Location>, archive: &Location, folder: &str) -> Outcome {
        self.job(add_job(sources, archive, folder), &[]).0
    }

    fn delete(&self, archive: &Location, members: &[&str]) -> Outcome {
        let members = members.iter().map(PathBuf::from).collect();
        self.job(DeleteFromZip::new(local(archive), members), &[]).0
    }

    fn rename(&self, archive: &Location, from: &str, to: &str) -> Outcome {
        self.job(Rename::new(at(archive, from), at(archive, to)), &[])
            .0
    }

    /// The archive as the plugin wrote it.
    fn content(&self, name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.path(name)).unwrap()).unwrap()
    }

    /// Everything next to the archives, sorted.
    fn folder(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.files.path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn add_job(sources: Vec<Location>, archive: &Location, folder: &str) -> AddToArchive {
    AddToArchive::new(local(archive), sources, folder.into())
        .with_conflict_policy(ConflictPolicy::Overwrite)
}

fn local(location: &Location) -> &Path {
    match location {
        Location::Local(path) => path,
        other => panic!("{other}"),
    }
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

/// An archive with these files (path and contents), whose ids are `0`, `1`, …; a
/// path that ends with `/` is a folder.
fn plain(files: &[(&str, &str)]) -> Value {
    let mut content = json!({ "box": 1, "members": [], "data": {} });
    for (id, (name, text)) in files.iter().enumerate() {
        let id = id.to_string();
        let member = match name.strip_suffix('/') {
            Some(name) => json!({ "name": name, "folder": true }),
            None => json!({ "name": name, "id": id, "size": text.len() }),
        };
        content["members"].as_array_mut().unwrap().push(member);
        content["data"][id] = json!({ "text": text });
    }
    content
}

fn pairs(files: &[(&str, &str)]) -> Vec<(String, String)> {
    files
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect()
}

fn failure(outcome: Outcome) -> String {
    match outcome {
        Outcome::Failed(text) => text.to_string(),
        Outcome::Partial { errors, .. } => errors[0].message.to_string(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_new_archive_has_files_folders_and_links() {
    for world in World::both() {
        world.file("src/one.txt", "1");
        world.file("src/zażółć/Ünï 🎁.txt", "two\nlines");
        world.file("src/empty file", "");
        std::fs::create_dir(world.path("src/empty")).unwrap();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut expected = pairs(&[
            ("src/", ""),
            ("src/empty file", ""),
            ("src/empty/", ""),
            ("src/one.txt", "1"),
            ("src/zażółć/", ""),
            ("src/zażółć/Ünï 🎁.txt", "two\nlines"),
        ]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("one.txt", world.path("src/link")).unwrap();
            expected.push(("src/link".into(), "-> one.txt".into()));
            expected.sort();
        }
        let source = vec![Location::local(world.path("src"))];
        assert_eq!(world.pack(source.clone(), "new.wbox", None), Outcome::Ok);
        let archive = Location::local(world.path("new.wbox"));
        assert_eq!(world.tree(&archive), expected);
        assert_eq!(world.content("new.wbox")["level"], 9);
        assert_eq!(world.folder(), ["new.wbox", "src"]);
        // It is there now.
        let text = failure(world.pack(source, "new.wbox", None));
        assert_ne!(text, "");
        assert_eq!(world.tree(&archive), expected);
    }
}

#[test]
fn the_time_and_the_mode_are_kept() {
    let world = World::new(RUST, None).unwrap();
    let source = world.file("a", "text");
    let time = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    std::fs::File::options()
        .write(true)
        .open(local(&source))
        .unwrap()
        .set_modified(time)
        .unwrap();
    world.pack(vec![source], "new.wbox", None);
    let archive = Location::local(world.path("new.wbox"));
    let entry = world.registry.archives().stat(&at(&archive, "a")).unwrap();
    assert_eq!(entry.modified, Some(time));
    assert!(world.content("new.wbox")["members"][0]["mode"].is_number());
}

#[test]
fn files_are_added_and_replaced_in_a_folder() {
    for world in World::both() {
        let old = plain(&[
            ("a", "old"),
            ("dir/", ""),
            ("dir/b", "stays"),
            ("dir/c", "old"),
        ]);
        let archive = world.write("a.wbox", &old);
        let sources = [world.file("c", "new"), world.file("more/d", "deep")];
        let sources = vec![sources[0].clone(), Location::local(world.path("more"))];
        assert_eq!(world.add(sources, &archive, "dir"), Outcome::Ok);
        assert_eq!(
            world.tree(&archive),
            pairs(&[
                ("a", "old"),
                ("dir/", ""),
                ("dir/b", "stays"),
                ("dir/c", "new"),
                ("dir/more/", ""),
                ("dir/more/d", "deep"),
            ])
        );
        assert_eq!(world.folder(), ["a.wbox", "c", "more"]);
        assert_eq!(world.registry.info(&at(&archive, "")).read_only, None);
    }
}

#[test]
fn an_empty_archive_takes_files_and_becomes_empty_again() {
    for world in World::both() {
        let archive = world.write("a.wbox", &plain(&[]));
        assert_eq!(world.tree(&archive), pairs(&[]));
        let source = world.file("one", "1");
        assert_eq!(world.add(vec![source], &archive, ""), Outcome::Ok);
        assert_eq!(world.tree(&archive), pairs(&[("one", "1")]));
        assert_eq!(world.delete(&archive, &["one"]), Outcome::Ok);
        assert_eq!(world.tree(&archive), pairs(&[]));
    }
}

#[test]
fn deleting_takes_what_is_in_a_folder() {
    for world in World::both() {
        // "implied" is no member of its own.
        let archive = world.write(
            "a.wbox",
            &plain(&[
                ("dir/", ""),
                ("dir/sub/", ""),
                ("dir/sub/a", "1"),
                ("dir/b", "2"),
                ("directory", "3"),
                ("implied/x", "4"),
            ]),
        );
        assert_eq!(
            world.delete(&archive, &["dir", "dir/b", "implied"]),
            Outcome::Ok
        );
        assert_eq!(world.names(&archive), ["directory"]);
        assert_ne!(failure(world.delete(&archive, &["gone"])), "");
    }
}

/// A move out of an archive removes nothing that did not arrive.
#[test]
fn moving_out_keeps_what_has_left_out_links() {
    for world in World::both() {
        for (source, merge) in [("dir", false), ("dir", true), ("dir/link", false)] {
            let mut content = plain(&[("dir/file", "1"), ("other", "2")]);
            content["members"]
                .as_array_mut()
                .unwrap()
                .push(json!({ "name": "dir/link", "link": "../../secret" }));
            let archive = world.write("a.wbox", &content);
            let before = world.tree(&archive);
            let out = world.path("out");
            let _ = std::fs::remove_dir_all(&out);
            std::fs::create_dir_all(if merge { out.join("dir") } else { out.clone() }).unwrap();
            let mut job = Move::new(vec![at(&archive, source)], Location::local(&out));
            job.options.copy_options.conflict_policy = ConflictPolicy::Overwrite;
            let (outcome, _) = world.job(job, &[]);
            let Outcome::Partial { links, .. } = &outcome else {
                panic!("{outcome:?}");
            };
            assert_eq!(links.count(), 1);
            assert_eq!(links.listed()[0].location, at(&archive, "dir/link"));
            assert!(std::fs::symlink_metadata(out.join("dir/link")).is_err());
            assert!(std::fs::symlink_metadata(out.join("link")).is_err());
            assert_eq!(out.join("dir/file").exists(), source == "dir");
            let after = world.tree(&archive);
            assert!(
                before
                    .iter()
                    .filter(|(name, _)| name == "dir/link" || name == "other")
                    .all(|member| after.contains(member)),
                "{source}: {after:?}"
            );
        }
    }
}

#[test]
fn renaming_moves_a_whole_folder() {
    for world in World::both() {
        let archive = world.write(
            "a.wbox",
            &plain(&[("dir/", ""), ("dir/a", "1"), ("b", "2"), ("in/x", "3")]),
        );
        assert_eq!(world.rename(&archive, "dir", "in/śćieżka"), Outcome::Ok);
        assert_eq!(world.rename(&archive, "b", "B"), Outcome::Ok);
        assert_eq!(world.rename(&archive, "in", "out"), Outcome::Ok);
        let expected = pairs(&[
            ("B", "2"),
            ("out/", ""),
            ("out/x", "3"),
            ("out/śćieżka/", ""),
            ("out/śćieżka/a", "1"),
        ]);
        assert_eq!(world.tree(&archive), expected);
        // Taken, into itself, missing.
        for (from, to) in [("B", "out/x"), ("out", "out/y"), ("no", "yes")] {
            failure(world.rename(&archive, from, to));
        }
        assert_eq!(world.tree(&archive), expected);
    }
}

#[test]
fn single_changes_go_through_the_file_system() {
    for world in World::both() {
        let archive = world.write("a.wbox", &plain(&[("a", "old")]));
        let vfs = world.registry.archives();
        let mkdir = Mkdir::new(at(&archive, "folder"));
        assert_eq!(world.job(mkdir, &[]).0, Outcome::Ok);
        vfs.create_file(&at(&archive, "folder/new")).unwrap();
        for (name, text) in [("a", "edited"), ("folder/b", "written")] {
            let mut writer = vfs.open_write(&at(&archive, name), WriteOpts).unwrap();
            writer.write_all(text.as_bytes()).unwrap();
            writer.flush().unwrap();
        }
        let expected = pairs(&[
            ("a", "edited"),
            ("folder/", ""),
            ("folder/b", "written"),
            ("folder/new", ""),
        ]);
        assert_eq!(world.tree(&archive), expected);
        assert!(vfs.create_dir(&at(&archive, "folder")).is_err());
        assert!(vfs.create_file(&at(&archive, "a")).is_err());
        assert!(vfs.create_file(&at(&archive, "none/a")).is_err());
        assert!(vfs.create_dir(&at(&archive, "a/b")).is_err());
        assert!(vfs.remove(&at(&archive, "folder"), false).is_err());
        assert!(
            vfs.set_modified(&at(&archive, "a"), std::time::SystemTime::now())
                .is_err()
        );
        // Dropped without a flush.
        let mut writer = vfs.open_write(&at(&archive, "a"), WriteOpts).unwrap();
        writer.write_all(b"half").unwrap();
        drop(writer);
        assert_eq!(world.tree(&archive), expected);
        vfs.remove(&at(&archive, "folder"), true).unwrap();
        assert_eq!(world.names(&archive), ["a"]);
    }
}

#[test]
fn a_type_does_only_what_its_manifest_says() {
    for world in World::both() {
        let info = |archive| world.registry.info(&at(archive, ""));
        let source = world.file("new", "new");
        let closed = world.write("a.box", &plain(&[("x", "1")]));
        world.names(&closed);
        assert_eq!(info(&closed).read_only, Some(ReadOnlyReason::Format));
        failure(world.add(vec![source.clone()], &closed, ""));
        failure(world.delete(&closed, &["x"]));

        let archive = world.write("a.growbox", &plain(&[("x", "1")]));
        world.names(&archive);
        let caps = info(&archive).caps;
        assert!(caps.contains(VfsCaps::WRITE | VfsCaps::CREATE_DIR));
        assert!(!caps.intersects(VfsCaps::REMOVE | VfsCaps::RENAME));
        let text = failure(world.delete(&archive, &["x"]));
        assert!(text.contains("deleting"), "{text}");
        failure(world.rename(&archive, "x", "y"));
        let vfs = world.registry.archives();
        assert!(vfs.remove(&at(&archive, "x"), false).is_err());
        assert_eq!(world.add(vec![source], &archive, ""), Outcome::Ok);
        assert_eq!(world.names(&archive), ["new", "x"]);
        let kinds: Vec<String> = vfs
            .creators()
            .map(|(format, _)| format.kind().to_string())
            .collect();
        assert_eq!(kinds, [world.kind().to_string()]);
    }
}

#[cfg(unix)]
#[test]
fn links_are_left_out_where_the_type_has_none() {
    let world = World::new(RUST, None).unwrap();
    let archive = world.write("a.growbox", &plain(&[]));
    std::os::unix::fs::symlink("file", world.path("link")).unwrap();
    let sources = vec![world.file("file", ""), Location::local(world.path("link"))];
    let text = failure(world.add(sources, &archive, ""));
    assert!(text.contains("symbolic links"), "{text}");
    assert_eq!(world.names(&archive), ["file"]);
}

/// A plugin may take a `\\` for a separator, as those of Total Commander do: it
/// never gets such a name.
#[cfg(unix)]
#[test]
fn names_with_a_backslash_are_left_out() {
    for world in World::both() {
        world.file("src/q\\x27.txt", "1");
        world.file("src/a\\b/inside", "2");
        world.file("src/fine", "3");
        let left_out = ["src/a\\b", "src/q\\x27.txt"].map(|name| Location::local(world.path(name)));
        let check = |outcome: Outcome| {
            let Outcome::Partial { errors, .. } = outcome else {
                panic!("{outcome:?}");
            };
            let mut found: Vec<_> = errors.iter().map(|error| error.location.clone()).collect();
            found.sort_by_key(ToString::to_string);
            assert_eq!(found, left_out);
            assert!(
                errors
                    .iter()
                    .all(|error| error.message.contains("backslash"))
            );
        };
        let source = Location::local(world.path("src"));
        check(world.pack(vec![source.clone()], "new.wbox", None));
        let archive = Location::local(world.path("new.wbox"));
        let packed = pairs(&[("src/", ""), ("src/fine", "3")]);
        assert_eq!(world.tree(&archive), packed);
        let empty = world.write("old.wbox", &plain(&[]));
        check(world.add(vec![source], &empty, ""));
        assert_eq!(world.tree(&empty), packed);
    }
}

/// Moving into the archive of a plugin asks about the name, with one answer for
/// all, and removes nothing that was not packed.
#[cfg(unix)]
#[test]
fn a_move_keeps_sources_with_a_backslash() {
    for world in World::both() {
        let archive = world.write("a.wbox", &plain(&[]));
        let odd = ["q\\x27.txt", "w\\x"].map(|name| world.file(name, "1"));
        let fine = world.file("fine", "2");
        let sources = odd.iter().chain([&fine]).cloned().collect();
        let manager =
            JobManager::with_services(1, Arc::clone(&world.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(Move::new(sources, at(&archive, "")));
        let mut asked = 0;
        let outcome = loop {
            match receiver.recv_timeout(PATIENCE).unwrap() {
                JobEvent::Question { reply, .. } => {
                    asked += 1;
                    let _ = reply.send(Answer::ApplyToAll(Box::new(Answer::Skip)));
                }
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => break outcome,
                _ => {}
            }
        };
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        assert_eq!(asked, 1);
        assert_eq!(world.tree(&archive), pairs(&[("fine", "2")]));
        assert!(!local(&fine).exists());
        for source in &odd {
            assert_eq!(std::fs::read(local(source)).unwrap(), b"1");
        }
    }
}

#[test]
fn a_new_archive_can_be_encrypted() {
    for world in World::both() {
        let source = world.file("secret", "hidden");
        assert_eq!(
            world.pack(vec![source], "new.wbox", Some("zażółć")),
            Outcome::Ok
        );
        let archive = Location::local(world.path("new.wbox"));
        assert_eq!(world.content("new.wbox")["password"], "zażółć");
        // The password is known from packing.
        assert_eq!(world.tree(&archive), pairs(&[("secret", "hidden")]));
        world.registry.archives().forget_passwords();
        let read = world.registry.archives().open_read(&at(&archive, "secret"));
        assert!(read.err().unwrap().password().is_some());
    }
}

#[test]
fn files_for_an_encrypted_archive_need_its_password() {
    for world in World::both() {
        let mut content = plain(&[("a", "1")]);
        content["password"] = json!("right");
        content["members"][0]["encrypted"] = json!(true);
        let archive = world.write("a.wbox", &content);
        let source = world.file("b", "2");
        let add = || add_job(vec![source.clone()], &archive, "");
        assert_eq!(world.job(add(), &[]), (Outcome::Cancelled, 1));
        assert_eq!(world.content("a.wbox"), content);
        assert_eq!(world.job(add(), &["wrong", "right"]), (Outcome::Ok, 2));
        assert_eq!(world.tree(&archive), pairs(&[("a", "1"), ("b", "2")]));
        assert_eq!(world.content("a.wbox")["members"][1]["encrypted"], true);
        // Known from now on, also for the new file; a folder needs it too.
        let mkdir = Mkdir::new(at(&archive, "folder"));
        assert_eq!(world.job(mkdir, &[]), (Outcome::Ok, 0));
        world.registry.archives().forget_passwords();
        let mkdir = Mkdir::new(at(&archive, "folder/more"));
        assert_eq!(world.job(mkdir, &["right"]), (Outcome::Ok, 1));
        // Nothing is encrypted for deleting.
        world.registry.archives().forget_passwords();
        assert_eq!(world.delete(&archive, &["a"]), Outcome::Ok);
    }
}

#[test]
fn an_encrypted_archive_gets_no_open_files() {
    let world = World::new(RUST, None).unwrap();
    let mut content = plain(&[("a", "1")]);
    content["password"] = json!("right");
    content["members"][0]["encrypted"] = json!(true);
    let archive = world.write("a.growbox", &content);
    let text = failure(world.add(vec![world.file("b", "2")], &archive, ""));
    assert!(
        text.contains("Test") && text.contains("encrypted"),
        "{text}"
    );
    assert_eq!(world.content("a.growbox"), content);
}

/// Whatever goes wrong, the archive stays and nothing else does.
#[test]
fn a_plugin_that_fails_or_lies_changes_nothing() {
    for world in World::both() {
        let source = world.file("new", "new text");
        for (fault, reason) in [
            ("crash", "ended unexpectedly"),
            ("fail", "the box is broken"),
            ("space", "the box is full"),
            ("nothing", "no archive"),
            ("folder", "no archive"),
            ("cut", "damaged"),
            ("lose", "“a”"),
            ("keep", "“b”"),
            ("grow", "too many"),
            ("short", "“new”"),
        ] {
            let mut content = plain(&[("a", "1"), ("b", "2"), ("new", "old")]);
            content["write"] = json!(fault);
            let archive = world.write("a.wbox", &content);
            world.names(&archive);
            let outcome = if fault == "keep" {
                world.delete(&archive, &["b"])
            } else {
                world.add(vec![source.clone()], &archive, "")
            };
            let text = failure(outcome);
            assert!(text.contains(reason), "{fault}: {text}");
            assert!(text.contains("Test"), "{fault} names no plugin: {text}");
            assert_eq!(world.content("a.wbox"), content, "{fault}");
            assert_eq!(world.names(&archive), ["a", "b", "new"]);
            assert_eq!(world.folder(), ["a.wbox", "new"], "{fault}");
        }
        // The same for a new archive, which then is not there.
        std::fs::remove_file(world.path("a.wbox")).unwrap();
        for fault in [
            "crash", "fail", "space", "nothing", "folder", "cut", "lose", "grow", "short",
        ] {
            let source = world.file("write", fault);
            failure(world.pack(vec![source], "a.wbox", None));
            assert_eq!(world.folder(), ["new", "write"], "{fault}");
        }
        for (fault, reason) in [("open", "not encrypted"), ("silent", "password")] {
            let source = world.file("write", fault);
            let text = failure(world.pack(vec![source], "a.wbox", Some("x")));
            assert!(text.contains(reason) && text.contains("Test"), "{text}");
            assert_eq!(world.folder(), ["new", "write"], "{fault}");
        }
    }
}

#[test]
fn cancelling_leaves_everything_as_it_was() {
    for world in World::both() {
        // "hang" does not react: its process is ended.
        for fault in ["slow", "hang"] {
            let mut content = plain(&[("a", "1")]);
            content["write"] = json!(fault);
            let archive = world.write("a.wbox", &content);
            world.names(&archive);
            let source = world.file("new", "text");
            let manager =
                JobManager::with_services(1, Arc::clone(&world.registry), Arc::new(BasicPlatform));
            let receiver = manager.subscribe();
            let id = manager.submit(add_job(vec![source], &archive, ""));
            // The half file is there.
            eventually("the plugin writes", || {
                world.folder().iter().any(|name| {
                    name.starts_with(".lcmd-part-")
                        && std::fs::metadata(world.path(name).join("a.wbox"))
                            .is_ok_and(|file| file.len() > 0)
                })
            });
            manager.cancel(id);
            let outcome = loop {
                if let JobEvent::State {
                    state: JobState::Finished(outcome),
                    ..
                } = receiver.recv_timeout(PATIENCE).unwrap()
                {
                    break outcome;
                }
            };
            assert_eq!(outcome, Outcome::Cancelled);
            assert_eq!(world.content("a.wbox"), content, "{fault}");
            assert_eq!(world.folder(), ["a.wbox", "new"], "{fault}");
        }
    }
}

#[test]
fn an_archive_changed_meanwhile_is_not_overwritten() {
    let world = World::new(RUST, None).unwrap();
    let mut content = plain(&[("a", "1")]);
    content["write"] = json!("slow");
    let archive = world.write("a.wbox", &content);
    let vfs = world.registry.archives();
    let cancel = CancelToken::default();
    let changes = Changes {
        delete: vec!["a".into()],
        ..Changes::default()
    };
    let other = plain(&[("a", "other"), ("b", "")]);
    let second = CancelToken::default();
    let result = std::thread::scope(|scope| {
        let work = scope.spawn(|| vfs.rewrite(&archive, &changes, &cancel, &|_| {}));
        eventually("the plugin writes", || world.folder().len() > 1);
        // A second change waits for the first, and gives up when it is told to.
        let waits = scope.spawn(|| vfs.rewrite(&archive, &changes, &second, &|_| {}));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waits.is_finished());
        second.cancel();
        assert!(matches!(waits.join().unwrap(), Err(VfsError::Cancelled)));
        cancel.cancel();
        work.join().unwrap()
    });
    assert!(matches!(result, Err(VfsError::Cancelled)));

    // Written by another program while the plugin works.
    content["write"] = json!("outrun");
    world.write("a.wbox", &content);
    let new = world.file("new", "x");
    let add = Changes {
        add: vec![NewMember {
            path: "new".into(),
            data: NewData::File {
                source: local(&new).to_path_buf(),
                size: 1,
            },
            modified: None,
            mode: None,
            replace: false,
        }],
        ..Changes::default()
    };
    let cancel = CancelToken::default();
    let error = vfs
        .rewrite(&archive, &add, &cancel, &|_| {
            drop(world.write("a.wbox", &other));
        })
        .unwrap_err();
    assert!(error.to_string().contains("another program"), "{error}");
    assert_eq!(world.content("a.wbox"), other);
    assert_eq!(world.folder(), ["a.wbox", "new"]);

    // The same while a question waits.
    let before = plain(&[("a", "1")]);
    let source = world.file("a", "mine");
    let manager =
        JobManager::with_services(1, Arc::clone(&world.registry), Arc::new(BasicPlatform));
    let receiver = manager.subscribe();
    manager.submit(AddToArchive::new(local(&archive), vec![source], "".into()));
    let outcome = loop {
        match receiver.recv_timeout(PATIENCE).unwrap() {
            JobEvent::Question { reply, .. } => {
                world.write("a.wbox", &before);
                reply.send(Answer::Overwrite).unwrap();
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => break outcome,
            _ => {}
        }
    };
    assert!(failure(outcome).contains("another program"));
    assert_eq!(world.content("a.wbox"), before);
}

/// Changes of one archive from many threads are made one after the other.
#[test]
fn changes_at_the_same_time_all_count() {
    let world = World::new(RUST, None).unwrap();
    let archive = world.write("a.wbox", &plain(&[]));
    let vfs = world.registry.archives();
    std::thread::scope(|scope| {
        for number in 0..8 {
            let (vfs, archive) = (&vfs, &archive);
            scope.spawn(move || vfs.create_dir(&at(archive, &format!("{number}"))).unwrap());
        }
    });
    assert_eq!(world.names(&archive).len(), 8);
}

#[test]
fn no_room_is_found_before_the_plugin_starts() {
    let world = World::new(RUST, Some(10)).unwrap();
    let archive = world.write("a.wbox", &plain(&[("a", "1")]));
    let before = world.content("a.wbox");
    let text = failure(world.add(vec![world.file("new", "")], &archive, ""));
    assert!(text.contains("no room"), "{text}");
    assert_eq!(world.content("a.wbox"), before);
    assert_eq!(world.folder(), ["a.wbox", "new"]);
}

#[test]
fn an_archive_that_cannot_be_changed_says_why() {
    let world = World::new(RUST, None).unwrap();
    let content = plain(&[("a", "1"), ("later", "")]);
    let archive = world.write("a.wbox", &content);
    let info = |location: &Location| {
        world.names(location);
        world.registry.info(&at(location, "")).read_only
    };
    assert_eq!(info(&archive), None);
    let source = world.file("new", "");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let modes = [("a.wbox", 0o444, 0o644), ("", 0o555, 0o755)];
        for (name, mode, normal) in modes {
            let set = |mode| {
                let mode = std::fs::Permissions::from_mode(mode);
                std::fs::set_permissions(world.path(name), mode).unwrap();
            };
            set(mode);
            assert_eq!(info(&archive), Some(ReadOnlyReason::Permission), "{name}");
            failure(world.add(vec![source.clone()], &archive, ""));
            failure(world.delete(&archive, &["a"]));
            set(normal);
        }
    }
    // In another archive.
    let outer = world.write("outer.wbox", &plain(&[("in.wbox", &content.to_string())]));
    let inner = at(&outer, "in.wbox");
    let Some(ReadOnlyReason::Image(reason)) = info(&inner) else {
        panic!("changes in an archive in an archive");
    };
    assert!(reason.contains("inside other archives"), "{reason}");
    // With a folder that is listed on demand.
    let mut deferred = plain(&[("a", "1")]);
    let folder = json!({ "name": "d", "folder": true, "deferred": true, "id": "d" });
    deferred["members"].as_array_mut().unwrap().push(folder);
    deferred["folders"] = json!({ "d": [] });
    let archive = world.write("b.wbox", &deferred);
    assert!(matches!(info(&archive), Some(ReadOnlyReason::Image(_))));
    failure(world.add(vec![source], &archive, ""));
    assert_eq!(world.content("b.wbox"), deferred);
}

/// Names lcmd shows in another way are found again by their ids.
#[test]
fn members_with_odd_names_are_told_apart() {
    for world in World::both() {
        let archive = world.write(
            "a.wbox",
            &plain(&[("../up", "1"), ("same", "2"), ("same", "3"), ("x", "4")]),
        );
        let names = world.names(&archive);
        assert_eq!(names.len(), 5, "{names:?}");
        let second = names
            .iter()
            .find(|name| name.starts_with("same") && *name != "same")
            .unwrap();
        assert_eq!(world.delete(&archive, &[second]), Outcome::Ok);
        assert_eq!(
            world.delete(&archive, &["(outside the archive)/up"]),
            Outcome::Ok
        );
        assert_eq!(world.tree(&archive), pairs(&[("same", "2"), ("x", "4")]));
    }
}

#[cfg(unix)]
#[test]
fn permissions_links_and_odd_folders_survive() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    let world = World::new(RUST, None).unwrap();
    let real = world.write("real/a.wbox", &plain(&[("a", "1")]));
    let mode = std::fs::Permissions::from_mode(0o640);
    std::fs::set_permissions(local(&real), mode).unwrap();
    let link = world.path("link.wbox");
    std::os::unix::fs::symlink("real/a.wbox", &link).unwrap();
    let archive = Location::local(&link);
    let source = world.file("new", "text");
    assert_eq!(world.add(vec![source], &archive, ""), Outcome::Ok);
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    let mode = std::fs::metadata(local(&real)).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o640);
    assert_eq!(world.names(&real), ["a", "new"]);

    // A folder whose name is no text, for the archive and for a source.
    let odd = world
        .path("x")
        .with_file_name(std::ffi::OsStr::from_bytes(b"\xff"));
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("a.wbox"), plain(&[]).to_string()).unwrap();
    std::fs::write(odd.join("file"), "text").unwrap();
    let archive = Location::local(odd.join("a.wbox"));
    let source = Location::local(odd.join("file"));
    assert_eq!(world.add(vec![source], &archive, ""), Outcome::Ok);
    assert_eq!(world.tree(&archive), pairs(&[("file", "text")]));
}

/// More changes than fit into a message, or into what is sent at once.
#[test]
fn many_files_are_no_problem() {
    for world in World::both() {
        let name = "a rather long name for a file ".repeat(6);
        std::fs::create_dir(world.path("src")).unwrap();
        for number in 0..5000 {
            std::fs::write(world.path(&format!("src/{name}{number}")), "").unwrap();
        }
        let source = vec![Location::local(world.path("src"))];
        assert_eq!(world.pack(source, "new.wbox", None), Outcome::Ok);
        let archive = Location::local(world.path("new.wbox"));
        assert_eq!(world.names(&archive).len(), 5001);
        assert_eq!(world.delete(&archive, &["src"]), Outcome::Ok);
        assert_eq!(world.tree(&archive), pairs(&[]));
    }
}
