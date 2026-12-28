//! Archives written by packer plugins, from the job of lcmd to the library.

#[allow(dead_code)]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use lcmd_core::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use lcmd_core::ops::Mkdir;
use lcmd_core::ops::archive::{AddToArchive, DeleteFromZip, Pack, PluginPack};
use lcmd_core::vfs::{FsKind, ReadOnlyReason, VfsCaps, VfsRegistry};
use lcmd_core::{BasicPlatform, ConflictPolicy, Location, Password, Vfs as _};
use lcmd_plugin_host::HostOptions;
use serde_json::{Value, json};
use support::{at, for_windows, wait_until};

/// Those that can pack several files.
const KINDS: [&str; 2] = ["wide", "ansi"];

struct World {
    plugin: support::World,
    registry: Arc<VfsRegistry>,
    kind: String,
    files: PathBuf,
}

impl World {
    fn new(kind: &str) -> Self {
        Self::with(kind, |_| {})
    }

    fn with(kind: &str, change: impl FnOnce(&mut HostOptions)) -> Self {
        let plugin = support::World::with(&[kind], change);
        let registry = Arc::new(VfsRegistry::default());
        registry.set_plugin_formats(plugin.archives.formats());
        let files = plugin.root.join("files");
        std::fs::create_dir(&files).unwrap();
        Self {
            plugin,
            registry,
            kind: kind.to_owned(),
            files,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.files.join(name)
    }

    fn file(&self, name: &str, text: &str) -> Location {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        Location::local(path)
    }

    /// An archive with these files and contents; a name that ends with `/` is a folder.
    fn archive(&self, name: &str, files: &[(&str, &str)]) -> Location {
        self.file(name, &self.content(files).to_string())
    }

    fn content(&self, files: &[(&str, &str)]) -> Value {
        let members: Vec<Value> = files
            .iter()
            .map(|(name, text)| match name.strip_suffix('/') {
                Some(name) => json!({ "name": name, "attributes": 0x10 }),
                None => json!({ "name": name, "text": text }),
            })
            .collect();
        self.plugin.content(&members)
    }

    /// The archive as the plugin wrote it.
    fn written(&self, name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.path(name)).unwrap()).unwrap()
    }

    /// Names (folders with `/`) and contents of everything in the archive.
    fn tree(&self, archive: &Location) -> Vec<(String, String)> {
        // Not from what lcmd remembers of the packing.
        let vfs = &self.plugin.vfs;
        let mut found = Vec::new();
        let mut folders = vec![String::new()];
        while let Some(folder) = folders.pop() {
            for entry in self.plugin.list(&at(archive, &folder)).unwrap() {
                let name = entry.name.to_str().unwrap();
                let name = if folder.is_empty() {
                    name.to_owned()
                } else {
                    format!("{folder}/{name}")
                };
                if entry.is_dir() {
                    found.push((format!("{name}/"), String::new()));
                    folders.push(name);
                } else {
                    let mut text = String::new();
                    let mut file = vfs.open_read(&entry.location).unwrap();
                    std::io::Read::read_to_string(&mut file, &mut text).unwrap();
                    found.push((name, text));
                }
            }
        }
        found.sort();
        found
    }

    /// Runs a job; `passwords` answer its questions for one, in order.
    fn job(&self, operation: impl Operation + 'static, passwords: &[&str]) -> Outcome {
        let manager =
            JobManager::with_services(1, Arc::clone(&self.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let id = manager.submit(operation);
        let mut passwords = passwords.iter();
        loop {
            match receiver.recv_timeout(Duration::from_mins(2)).unwrap() {
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return outcome,
                JobEvent::Question {
                    question: JobQuestion::Password { .. },
                    reply,
                    ..
                } => {
                    let answer = passwords.next();
                    let answer =
                        answer.map_or(Answer::Abort, |text| Answer::Password(Password::new(text)));
                    reply.send(answer).unwrap();
                }
                JobEvent::Question { question, .. } => panic!("{question:?}"),
                _ => {}
            }
        }
    }

    fn pack(&self, sources: &[Location], output: &str, password: Option<&str>) -> Outcome {
        let plugin = PluginPack {
            kind: FsKind::new(format!("archive/plugin/totalcmd.{}/wcx", self.kind)),
            level: None,
            password: password.map(Password::new),
        };
        self.job(
            Pack::with_plugin(sources.to_vec(), self.path(output), plugin),
            &[],
        )
    }

    fn add(&self, sources: &[Location], archive: &Location, folder: &str) -> Outcome {
        self.job(add_job(sources, archive, folder), &[])
    }

    fn delete(&self, archive: &Location, members: &[&str]) -> Outcome {
        let members = members.iter().map(PathBuf::from).collect();
        self.job(DeleteFromZip::new(local(archive), members), &[])
    }

    /// Everything next to the archives, sorted.
    fn folder(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.files)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn local(location: &Location) -> &Path {
    match location {
        Location::Local(path) => path,
        other => panic!("{other}"),
    }
}

fn add_job(sources: &[Location], archive: &Location, folder: &str) -> AddToArchive {
    AddToArchive::new(local(archive), sources.to_vec(), folder.into())
        .with_conflict_policy(ConflictPolicy::Overwrite)
}

fn pairs(files: &[(&str, &str)]) -> Vec<(String, String)> {
    let pair = |(name, text): &(&str, &str)| ((*name).to_owned(), (*text).to_owned());
    files.iter().map(pair).collect()
}

#[track_caller]
fn failure(outcome: Outcome) -> String {
    match outcome {
        Outcome::Failed(text) => text.to_string(),
        Outcome::Partial { errors, .. } => errors[0].message.to_string(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_new_archive_has_files_and_folders() {
    for kind in KINDS {
        let world = World::new(kind);
        // The test plugins do not know the code page of Windows.
        let special = if for_windows() && kind == "ansi" {
            "zolw 1"
        } else {
            "żółw 🎁"
        };
        world.file("src/one.txt", "1");
        world.file(&format!("src/{special}/{special}.txt"), "two\nlines");
        world.file("src/empty file", "");
        std::fs::create_dir(world.path("src/empty")).unwrap();
        let source = [Location::local(world.path("src"))];
        assert_eq!(world.pack(&source, "new.tcx", None), Outcome::Ok);
        let archive = Location::local(world.path("new.tcx"));
        let mut expected = pairs(&[
            ("src/", ""),
            ("src/empty file", ""),
            ("src/empty/", ""),
            ("src/one.txt", "1"),
            (&format!("src/{special}/"), ""),
            (&format!("src/{special}/{special}.txt"), "two\nlines"),
        ]);
        expected.sort();
        assert_eq!(world.tree(&archive), expected, "{kind}");
        assert_eq!(world.folder(), ["new.tcx", "src"]);
    }
}

#[test]
fn files_are_added_and_replaced() {
    for kind in KINDS {
        let world = World::new(kind);
        let archive = world.archive(
            "a.tcx",
            &[
                ("a", "old"),
                ("dir/", ""),
                ("dir/b", "stays"),
                ("dir/c", "old"),
            ],
        );
        let sources = [world.file("c", "new"), world.file("more/d", "deep")];
        let sources = [sources[0].clone(), Location::local(world.path("more"))];
        assert_eq!(world.add(&sources, &archive, "dir"), Outcome::Ok);
        let expected = pairs(&[
            ("a", "old"),
            ("dir/", ""),
            ("dir/b", "stays"),
            ("dir/c", "new"),
            ("dir/more/", ""),
            ("dir/more/d", "deep"),
        ]);
        // How it is stored depends on the system; lcmd shows the same.
        assert_eq!(world.tree(&archive), expected, "{kind}");
        assert_eq!(world.folder(), ["a.tcx", "c", "more"]);
        let packed: Vec<String> = world.plugin.log();
        let packed: Vec<&String> = packed
            .iter()
            .filter(|line| line.starts_with("pack "))
            .collect();
        // In one call, right from where they are.
        assert_eq!(packed, ["pack 3 to dir"], "{kind}");
    }
}

#[test]
fn files_get_another_name_through_a_folder_of_links() {
    for kind in KINDS {
        let world = World::new(kind);
        let archive = world.archive("a.tcx", &[("a", "1")]);
        // A folder without one on the disk.
        let mkdir = Mkdir::new(at(&archive, "made"));
        assert_eq!(world.job(mkdir, &[]), Outcome::Ok);
        // What an editor saves is a file with another name.
        let vfs = world.registry.archives();
        for (name, text) in [("a", "edited"), ("made/b", "written")] {
            let mut writer = vfs
                .open_write(&at(&archive, name), lcmd_core::WriteOpts)
                .unwrap();
            std::io::Write::write_all(&mut writer, text.as_bytes()).unwrap();
            std::io::Write::flush(&mut writer).unwrap();
        }
        assert_eq!(
            world.tree(&archive),
            pairs(&[("a", "edited"), ("made/", ""), ("made/b", "written")]),
            "{kind}"
        );
        assert_eq!(world.folder(), ["a.tcx"]);
    }
}

#[test]
fn files_from_many_folders_are_packed_together() {
    let world = World::new("wide");
    let archive = world.archive("a.tcx", &[]);
    let sources: Vec<Location> = (0..6)
        .map(|n| world.file(&format!("d{n}/f{n}"), &"x".repeat(n)))
        .collect();
    assert_eq!(world.add(&sources, &archive, ""), Outcome::Ok);
    let names: Vec<(String, String)> = (0..6).map(|n| (format!("f{n}"), "x".repeat(n))).collect();
    assert_eq!(world.tree(&archive), names);
    let log = world.plugin.log();
    let packs = log.iter().filter(|line| line.starts_with("pack "));
    assert_eq!(packs.count(), 4, "{log:?}");
    // The files of the user are still what they were.
    for (n, source) in sources.iter().enumerate() {
        let text = std::fs::read_to_string(local(source)).unwrap();
        assert_eq!(text, "x".repeat(n));
    }
}

#[test]
fn the_time_is_kept() {
    // On Windows the number of the plugin means another time.
    if for_windows() {
        return;
    }
    let world = World::new("wide");
    let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let mut sources = Vec::new();
    // Taken from where they are, and more than that many folders: through links.
    for n in 0..5 {
        let source = world.file(&format!("d{n}/f{n}"), "text");
        let file = std::fs::File::options().write(true).open(local(&source));
        file.unwrap().set_modified(time).unwrap();
        sources.push(source);
    }
    assert_eq!(world.pack(&sources, "new.tcx", None), Outcome::Ok);
    let archive = Location::local(world.path("new.tcx"));
    let entries = world.plugin.list(&at(&archive, "")).unwrap();
    assert_eq!(entries.len(), 5);
    for entry in entries {
        assert_eq!(entry.modified, Some(time), "{entry:?}");
    }
}

#[test]
fn members_and_folders_are_deleted() {
    for kind in KINDS {
        let world = World::new(kind);
        // As plugins for Windows write names, and twice the same one.
        let archive = world.archive(
            "a.tcx",
            &[
                ("dir/", ""),
                ("dir\\sub/", ""),
                ("dir\\sub\\a", "1"),
                ("dir\\b", "2"),
                ("directory", "3"),
                ("implied/x", "4"),
                ("one", "5"),
            ],
        );
        assert_eq!(
            world.delete(&archive, &["dir", "implied", "one"]),
            Outcome::Ok,
            "{kind}"
        );
        assert_eq!(world.tree(&archive), pairs(&[("directory", "3")]));
        let log = world.plugin.log();
        let deleted = log.iter().find_map(|line| line.strip_prefix("delete "));
        let mut deleted: Vec<&str> = deleted.unwrap().split(' ').collect();
        deleted.sort_unstable();
        // The folder stands for what is in it.
        let folder = if for_windows() { "dir\\*.*" } else { "dir/*.*" };
        assert_eq!(deleted, [folder, "implied/x", "one"]);
        // The last one: an archive without members stays.
        assert_eq!(world.delete(&archive, &["directory"]), Outcome::Ok);
        assert_eq!(world.tree(&archive), pairs(&[]));
    }
}

#[test]
fn an_archive_that_would_vanish_stays() {
    let world = World::new("wide");
    let mut content = world.content(&[("a", "1")]);
    content["vanishes"] = json!(true);
    let archive = world.file("a.tcx", &content.to_string());
    let text = failure(world.delete(&archive, &["a"]));
    assert!(text.contains("leaves no archive"), "{text}");
    assert_eq!(world.written("a.tcx"), content);
    // Replacing the last member is no deletion.
    let source = world.file("a", "2");
    assert_eq!(world.add(&[source], &archive, ""), Outcome::Ok);
    assert_eq!(world.tree(&archive), pairs(&[("a", "2")]));
}

#[test]
fn a_plugin_does_only_what_it_says() {
    let info = |world: &World| {
        let archive = world.archive("a.tcx", &[("x", "1")]);
        let root = at(&archive, "");
        world
            .registry
            .archives()
            .read_dir(&root, &lcmd_core::CancelToken::default(), &mut |_| {})
            .unwrap();
        world.registry.info(&root)
    };
    let creators = |world: &World| world.registry.archives().creators().count();
    for kind in KINDS {
        let world = World::new(kind);
        let caps = info(&world).caps;
        assert!(caps.contains(VfsCaps::WRITE | VfsCaps::CREATE_DIR | VfsCaps::REMOVE));
        assert!(!caps.intersects(VfsCaps::RENAME | VfsCaps::MOVE));
        assert_eq!(creators(&world), 1);
    }
    for (kind, count) in [("old", 0), ("single", 1)] {
        let world = World::new(kind);
        assert_eq!(info(&world).read_only, Some(ReadOnlyReason::Format));
        assert_eq!(creators(&world), count, "{kind}");
    }
}

#[test]
fn a_plugin_for_single_files_packs_one_with_the_name_of_the_archive() {
    let world = World::new("single");
    let source = world.file("text", "contents");
    let packed = world.pack(std::slice::from_ref(&source), "text.tcx", None);
    assert_eq!(packed, Outcome::Ok);
    let archive = Location::local(world.path("text.tcx"));
    assert_eq!(world.tree(&archive), pairs(&[("text", "contents")]));

    let text = failure(world.pack(std::slice::from_ref(&source), "other.tcx", None));
    assert!(text.contains("“other” instead of “text”"), "{text}");
    let more = world.file("more", "2");
    let text = failure(world.pack(&[source, more], "both.tcx", None));
    assert!(text.contains("one file at a time"), "{text}");
    assert_eq!(world.folder(), ["more", "text", "text.tcx"]);
}

#[test]
fn passwords_come_from_lcmd() {
    for kind in KINDS {
        let password = if for_windows() && kind == "ansi" {
            "secret"
        } else {
            "zażółć"
        };
        let world = World::new(kind);
        let source = world.file("secret", "hidden");
        assert_eq!(
            world.pack(&[source], "new.tcx", Some(password)),
            Outcome::Ok
        );
        assert_eq!(world.written("new.tcx")["password"], password);
        assert_eq!(world.written("new.tcx")["members"][0]["encrypted"], true);
        let archive = Location::local(world.path("new.tcx"));

        // Files for an archive with encrypted ones need its password.
        world.registry.archives().forget_passwords();
        let before = world.written("new.tcx");
        let source = world.file("b", "2");
        let add = || add_job(std::slice::from_ref(&source), &archive, "");
        assert_eq!(world.job(add(), &[]), Outcome::Cancelled);
        assert_eq!(world.written("new.tcx"), before);
        assert_eq!(world.job(add(), &["wrong", password]), Outcome::Ok);
        assert_eq!(world.written("new.tcx")["members"][1]["encrypted"], true);

        // One with a dialog of its own, or that does not encrypt at all.
        let plain = world.file("do-plain", "x");
        let text = failure(world.pack(&[plain], "plain.tcx", Some(password)));
        assert!(text.contains("did not ask lcmd for the password"), "{text}");
        assert!(!world.path("plain.tcx").exists());
    }
}

/// Whatever goes wrong, the archive stays and nothing else does.
#[test]
fn a_plugin_that_fails_or_lies_changes_nothing() {
    let world = World::new("wide");
    let before = [("a", "1"), ("b", "2")];
    for (name, reason) in [
        ("do-crash", "ended unexpectedly"),
        ("do-fail-13", "archive is damaged"),
        ("do-fail-16", "cannot create the new archive"),
        ("do-fail-19", "disk may be full"),
        ("do-fail-22", "nothing to pack"),
        ("do-fail-23", "too many files"),
        ("do-fail-24", "cannot do this"),
        ("do-fail-77", "the number 77"),
        ("do-nothing", "written no archive"),
        ("do-lose", "missing or changed"),
        ("do-forget", "“do-forget”"),
        ("do-short", "“do-short”"),
    ] {
        let archive = world.archive("a.tcx", &before);
        let source = [world.file(name, "new text")];
        let text = failure(world.add(&source, &archive, ""));
        assert!(text.contains(reason), "{name}: {text}");
        assert!(text.contains("wide"), "{name} names no plugin: {text}");
        assert_eq!(world.written("a.tcx"), world.content(&before), "{name}");
        assert_eq!(world.folder(), ["a.tcx", name], "{name}");
        // The same for a new archive; one that loses the others has none to lose.
        if name != "do-lose" {
            std::fs::remove_file(world.path("a.tcx")).unwrap();
            let text = failure(world.pack(&source, "a.tcx", None));
            assert!(text.contains(reason), "{name}: {text}");
        }
        let _ = std::fs::remove_file(world.path("a.tcx"));
        assert!(!world.path("a.tcx").exists());
        std::fs::remove_file(world.path(name)).unwrap();
        assert_eq!(world.folder(), [""; 0], "{name}");
    }
    // Deleting.
    let archive = world.archive("a.tcx", &[("a", "1"), ("do-fail-18", "2")]);
    let text = failure(world.delete(&archive, &["do-fail-18"]));
    assert!(text.contains("cannot read the archive"), "{text}");
    assert_eq!(world.tree(&archive).len(), 2);
}

#[test]
fn a_plugin_that_keeps_the_old_file_replaces_nothing() {
    let world = World::new("wide");
    let before = [("a", "1"), ("do-keep", "old")];
    let archive = world.archive("a.tcx", &before);
    let source = world.file("do-keep", "new");
    let text = failure(world.add(&[source], &archive, ""));
    assert!(text.contains("wide"), "{text}");
    assert_eq!(world.written("a.tcx"), world.content(&before));
    // A new one of that kind is fine.
    let archive = world.archive("a.tcx", &[("a", "1")]);
    let source = world.file("do-keep", "new");
    assert_eq!(world.add(&[source], &archive, ""), Outcome::Ok);
}

#[test]
fn names_the_archive_cannot_have_are_refused() {
    // Linux has no such names, and the code page of a Windows could be UTF-8.
    if cfg!(windows) || !for_windows() {
        return;
    }
    let world = World::new("ansi");
    let archive = world.archive("a.tcx", &[]);
    for name in ["a:b", "nul", "a.", "a\\b", "日本"] {
        let source = world.file(name, "x");
        let outcome = world.add(&[source], &archive, "");
        // A `\` may separate folders in a plugin's archive: lcmd leaves such a
        // file out itself, with the path beside the reason.
        if name.contains('\\') {
            let Outcome::Partial { errors, .. } = outcome else {
                panic!("{name}: {outcome:?}");
            };
            let Location::Local(path) = &errors[0].location else {
                panic!("{name}: {errors:?}");
            };
            assert_eq!(path.file_name().unwrap(), name);
            let text = &errors[0].message;
            assert!(text.contains("backslash"), "{name}: {text}");
        } else {
            let text = failure(outcome);
            assert!(text.contains(name), "{name}: {text}");
        }
        assert_eq!(world.tree(&archive), pairs(&[]));
    }
}

#[test]
fn a_file_behind_a_link_or_an_odd_path_is_packed() {
    #[cfg(unix)]
    {
        let world = World::new("wide");
        let archive = world.archive("a.tcx", &[]);
        let odd = world.file("odd:/x", "text");
        let result = world.add(&[odd], &archive, "");
        if for_windows() {
            let text = failure(result);
            assert!(text.contains("odd:/x"), "{text}");
        } else {
            assert_eq!(result, Outcome::Ok);
        }
        // The archive itself may have such a path or name.
        let archive = world.archive("b:/a.tcx", &[]);
        let source = world.file("y", "text");
        let source = std::slice::from_ref(&source);
        assert_eq!(world.add(source, &archive, ""), Outcome::Ok);
        // lcmd gives the new one another name while it is written.
        for name in ["c:.tcx", "nul.tcx"] {
            let archive = world.archive(name, &[]);
            assert_eq!(world.add(source, &archive, ""), Outcome::Ok, "{name}");
        }
    }
}

#[test]
fn cancelling_leaves_everything_as_it_was() {
    let world = World::with("wide", |options| {
        options.times.cancel = Duration::from_secs(1);
    });
    // "do-hang" does not react: its process is ended.
    for name in ["do-wait", "do-hang"] {
        let archive = world.archive("a.tcx", &[("a", "1")]);
        let before = world.written("a.tcx");
        let source = world.file(name, "text");
        let manager =
            JobManager::with_services(1, Arc::clone(&world.registry), Arc::new(BasicPlatform));
        let receiver = manager.subscribe();
        let _ = world.plugin.log();
        let id = manager.submit(add_job(&[source], &archive, ""));
        let log = world.plugin.root.join("log");
        wait_until(|| std::fs::read_to_string(&log).is_ok_and(|log| log.contains("pack 1")));
        let begin = Instant::now();
        manager.cancel(id);
        let outcome = loop {
            if let JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } = receiver.recv_timeout(Duration::from_mins(1)).unwrap()
            {
                break outcome;
            }
        };
        assert_eq!(outcome, Outcome::Cancelled, "{name}");
        assert!(begin.elapsed() < Duration::from_secs(20));
        assert_eq!(world.written("a.tcx"), before);
        assert_eq!(world.folder(), ["a.tcx", name]);
        std::fs::remove_file(world.path(name)).unwrap();
    }
    // The plugin goes on after all that.
    let archive = world.archive("a.tcx", &[]);
    let source = world.file("b", "2");
    assert_eq!(world.add(&[source], &archive, ""), Outcome::Ok);
}
