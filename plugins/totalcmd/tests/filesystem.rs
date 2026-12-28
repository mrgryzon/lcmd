//! File system plugins (WFX), from the place to the job, with real processes: the plugins of
//! `test_wfx/`, installed by the adapter's own command. With Wine
//! (`tools/test-in-container.sh --totalcmd-wine`) they are built for Windows.

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lcmd_core::jobs::Outcome;
use lcmd_core::ops::Delete;
use lcmd_core::vfs::plugin::needs_connect;
use lcmd_core::{CancelToken, ConflictPolicy, Copy, EntryKind, Location, Move, VfsCaps, VfsError};
use serde_json::{Value, json};
use support::files::{Files, User, child};
use support::{wait_until, windows_build, windows_file};

/// With functions for wide characters, and without.
const KINDS: [&str; 2] = ["wide", "ansi"];

fn tree() -> Value {
    json!({
        "\\docs": { "folder": true },
        // 2026-12-24 12:00:00.5
        "\\docs\\a.txt": { "text": "contents", "time": 134_425_872_005_000_000_u64 },
        "\\docs\\empty": { "folder": true },
        "\\docs\\sub": { "folder": true },
        "\\docs\\sub\\b.txt": { "text": "second" },
        "\\top.bin": { "text": "" },
    })
}

fn is_taken(result: &Result<(), VfsError>) -> bool {
    result.as_ref().is_err_and(VfsError::is_already_exists)
}

fn is_missing<T>(result: &Result<T, VfsError>) -> bool {
    result.as_ref().is_err_and(|error| match error {
        VfsError::Io { source, .. } => source.kind() == std::io::ErrorKind::NotFound,
        other => matches!(other, VfsError::NotFound(_)),
    })
}

#[track_caller]
fn error<T: std::fmt::Debug>(result: Result<T, VfsError>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn folders_are_listed_and_files_read() {
    for kind in KINDS {
        let world = Files::new(kind, &tree());
        assert_eq!(world.names(&world.place), ["docs", "top.bin"]);
        let docs = world.list(&child(&world.place, "docs")).unwrap();
        assert_eq!(docs.len(), 3);
        assert_eq!((docs[0].size, docs[1].is_dir()), (Some(8), true));
        let time = SystemTime::UNIX_EPOCH + Duration::from_millis(1_798_113_600_500);
        assert_eq!(docs[0].modified, Some(time));
        assert_eq!(docs[1].modified, None);
        assert_eq!(world.names(&child(&world.place, "docs/empty")), [""; 0]);

        let file = child(&world.place, "docs/sub/b.txt");
        assert_eq!(world.read(&file).unwrap(), "second");
        assert_eq!(world.vfs.stat(&file).unwrap().size, Some(6));
        assert_eq!(world.read(&child(&world.place, "top.bin")).unwrap(), "");
        for missing in ["docs/none", "none", "none/none"] {
            let result = world.vfs.stat(&child(&world.place, missing));
            assert!(is_missing(&result), "{result:?}");
        }
        let result = world.list(&child(&world.place, "none"));
        assert!(is_missing(&result), "{result:?}");
        let info = world.vfs.info(&world.place);
        assert!(info.allows(VfsCaps::WRITE));
        assert_eq!(info.label, kind);
    }
}

#[test]
fn other_characters_reach_a_plugin_that_has_them() {
    let name = "żółw 日本 🐢.txt";
    let tree = json!({ format!("\\{name}"): { "text": "zażółć" } });
    let world = Files::new("wide", &tree);
    assert_eq!(world.names(&world.place), [name]);
    let file = child(&world.place, name);
    assert_eq!(world.read(&file).unwrap(), "zażółć");
    world
        .vfs
        .rename(&file, &child(&world.place, "Ünï"))
        .unwrap();
    assert_eq!(world.names(&world.place), ["Ünï"]);
}

#[test]
fn jobs_copy_move_and_delete() {
    for kind in KINDS {
        let world = Files::new(kind, &tree());
        let source = world.root.join("source");
        std::fs::create_dir_all(source.join("inner")).unwrap();
        std::fs::write(source.join("one.txt"), "first").unwrap();
        std::fs::write(source.join("inner").join("two.txt"), "").unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let file = std::fs::File::options()
            .write(true)
            .open(source.join("one.txt"))
            .unwrap();
        file.set_modified(time).unwrap();
        drop(file);

        // In, with the times.
        let place = &world.place;
        let into = || Copy::new(vec![Location::local(&source)], place.clone());
        assert_eq!(world.job(into()), Outcome::Ok, "{:?}", world.log());
        let one = child(place, "source/one.txt");
        assert_eq!(world.read(&one).unwrap(), "first");
        assert_eq!(world.vfs.stat(&one).unwrap().modified, Some(time));
        assert_eq!(world.names(&child(place, "source")), ["inner", "one.txt"]);
        assert_eq!(world.names(&child(place, "source/inner")), ["two.txt"]);

        // Over what is there.
        std::fs::write(source.join("one.txt"), "changed").unwrap();
        let mut over = into();
        over.options.conflict_policy = ConflictPolicy::Overwrite;
        assert_eq!(world.job(over), Outcome::Ok, "{:?}", world.log());
        assert_eq!(world.read(&one).unwrap(), "changed");
        assert_eq!(world.names(&child(place, "source")), ["inner", "one.txt"]);

        // Within the place, and out of it.
        let docs = child(place, "docs");
        let copy = Copy::new(vec![one.clone()], docs.clone());
        assert_eq!(world.job(copy), Outcome::Ok, "{:?}", world.log());
        let moved = Move::new(vec![child(place, "source")], docs.clone());
        assert_eq!(world.job(moved), Outcome::Ok, "{:?}", world.log());
        assert_eq!(world.names(place), ["docs", "top.bin"]);
        assert_eq!(
            world.read(&child(&docs, "source/one.txt")).unwrap(),
            "changed"
        );
        let target = world.root.join("target");
        std::fs::create_dir(&target).unwrap();
        let out = Copy::new(vec![docs.clone()], Location::local(&target));
        assert_eq!(world.job(out), Outcome::Ok, "{:?}", world.log());
        let read = |name: &str| std::fs::read_to_string(target.join("docs").join(name)).unwrap();
        assert_eq!(read("one.txt"), "changed");
        assert_eq!(read("sub/b.txt"), "second");
        assert_eq!(read("source/inner/two.txt"), "");
        assert!(target.join("docs").join("empty").is_dir());

        let delete = Delete::permanent(vec![docs, child(place, "top.bin")]);
        assert_eq!(world.job(delete), Outcome::Ok, "{:?}", world.log());
        assert_eq!(world.names(place), [""; 0]);
    }
}

#[test]
fn single_changes_and_their_errors() {
    for kind in KINDS {
        let mut tree = tree();
        tree["\\needed"] = json!({ "text": "x", "do": "keep" });
        tree["\\big"] = json!({ "text": "big", "do": "do not copy" });
        let world = Files::new(kind, &tree);
        let at = |name: &str| child(&world.place, name);
        world.vfs.create_dir(&at("new")).unwrap();
        for taken in ["new", "docs", "top.bin"] {
            let result = world.vfs.create_dir(&at(taken));
            assert!(is_taken(&result), "{result:?}");
        }
        assert!(error(world.vfs.create_dir(&at("impossible"))).contains("but not why"));
        world.write(&at("new/x"), "text").unwrap();
        world.vfs.rename(&at("new/x"), &at("new/y")).unwrap();
        world.vfs.rename(&at("new"), &at("docs/new")).unwrap();
        assert_eq!(world.read(&at("docs/new/y")).unwrap(), "text");
        let result = world.vfs.rename(&at("top.bin"), &at("docs/a.txt"));
        assert!(is_taken(&result), "{result:?}");
        assert_eq!(world.read(&at("docs/a.txt")).unwrap(), "contents");

        // The plugin's own message.
        assert!(error(world.vfs.remove(&at("needed"), false)).contains("It is needed"));
        assert!(world.names(&world.place).contains(&"needed".to_owned()));
        assert!(world.vfs.remove(&at("docs"), false).is_err());
        world.vfs.remove(&at("docs/empty"), false).unwrap();

        // What the plugin cannot copy goes through lcmd.
        let copy = Copy::new(vec![at("big")], at("docs"));
        assert_eq!(world.job(copy), Outcome::Ok, "{:?}", world.log());
        assert_eq!(world.read(&at("docs/big")).unwrap(), "big");

        // Windows has no such time itself.
        let before_1601 = SystemTime::UNIX_EPOCH.checked_sub(Duration::from_hours(400 * 366 * 24));
        let set = |time| world.vfs.set_modified(&at("top.bin"), time);
        set(SystemTime::UNIX_EPOCH).unwrap();
        if let Some(time) = before_1601 {
            assert!(set(time).is_err());
        }
        let stat = world.vfs.stat(&at("top.bin")).unwrap();
        assert_eq!(stat.modified, Some(SystemTime::UNIX_EPOCH));
    }
}

#[test]
fn faults_stay_with_their_file() {
    let faults = [
        ("error", "cannot read the file"),
        ("odd error", "number -77"),
        ("abort", "has stopped the work"),
        ("not supported", "cannot do this"),
        ("nothing", "has not written the file"),
        ("folder", "not a file"),
        ("long", "longer than the plugin said"),
        ("endless", "longer than the plugin said"),
        ("short", "shorter than the plugin said"),
        ("crash", ""),
    ];
    let mut tree = json!({
        "\\good": { "text": "text" },
        "\\changed": { "text": "text", "do": "other name" },
        "\\unknown": { "text": "text", "size": 0 },
        "\\minus": { "text": "text", "size": u64::MAX },
        "\\refused": { "folder": true, "do": "refuse" },
        "\\dying": { "folder": true, "do": "crash" },
    });
    for (fault, _) in faults {
        tree[format!("\\{fault}")] = json!({ "text": "text", "do": fault });
    }
    for kind in KINDS {
        let world = Files::new(kind, &tree);
        let at = |name: &str| child(&world.place, name);
        for (fault, expected) in faults {
            let text = error(world.read(&at(fault)));
            assert!(text.contains(expected), "{fault}: {text}");
            assert_eq!(world.read(&at("good")).unwrap(), "text", "after {fault}");
        }
        for name in ["changed", "unknown", "minus"] {
            assert_eq!(world.read(&at(name)).unwrap(), "text", "{name}");
        }
        assert_eq!(world.vfs.stat(&at("minus")).unwrap().size, None);
        let text = error(world.list(&at("refused")));
        assert!(
            text.contains("Not today") || text.contains("denied"),
            "{text}"
        );
        assert!(world.list(&at("dying")).is_err());
        assert_eq!(world.names(&at("")).len(), 6 + faults.len());
    }
}

#[test]
fn a_plugin_that_hangs_is_ended() {
    let tree = json!({
        "\\hang": { "text": "x", "do": "hang" },
        "\\good": { "text": "text" },
    });
    let world = Files::with("wide", &tree, &json!({}), |options| {
        options.times.reply = Duration::from_secs(2);
        options.times.cancel = Duration::from_millis(500);
    });
    world.be_impatient();
    assert!(world.read(&child(&world.place, "hang")).is_err());
    wait_until(|| !world.is_running());
    assert_eq!(world.read(&child(&world.place, "good")).unwrap(), "text");
}

#[test]
fn a_store_without_room_leaves_the_old_file() {
    for kind in ["wide", "ansi", "basic"] {
        let world = Files::with(kind, &tree(), &json!({ "put": "full" }), |_| {});
        let source = world.root.join("a.txt");
        std::fs::write(&source, "newer").unwrap();
        let docs = child(&world.place, "docs");
        let mut copy = Copy::new(vec![Location::local(&source)], docs.clone());
        copy.options.conflict_policy = ConflictPolicy::Overwrite;
        assert_ne!(world.job(copy), Outcome::Ok);
        assert_eq!(world.read(&child(&docs, "a.txt")).unwrap(), "contents");
        // Nor is a part of a new one left.
        let new = child(&world.place, "new");
        let text = error(world.write(&new, "newer"));
        assert!(text.contains("No room left"), "{text}");
        if kind != "basic" {
            // Written in place, where lcmd has not asked for more.
            let _ = world.vfs.remove(&new, false);
        }
        assert_eq!(world.names(&docs), ["a.txt", "empty", "sub"]);
        assert_eq!(world.names(&world.place), ["docs", "top.bin"]);
    }
}

#[test]
fn a_plugin_that_cannot_rename_never_replaces() {
    let world = Files::new("basic", &tree());
    let info = world.vfs.info(&world.place);
    assert!(info.allows(VfsCaps::WRITE) && !info.allows(VfsCaps::RENAME));
    let file = child(&world.place, "docs/a.txt");
    let text = error(world.write(&file, "newer"));
    assert!(text.contains("cannot replace a file safely"), "{text}");
    assert_eq!(world.read(&file).unwrap(), "contents");
    assert!(!world.log().iter().any(|line| line.starts_with("put")));
    let new = child(&world.place, "docs/new.txt");
    world.write(&new, "new").unwrap();
    assert_eq!(world.read(&new).unwrap(), "new");
    world.vfs.remove(&file, false).unwrap();
    world.write(&file, "newer").unwrap();
    assert_eq!(world.read(&file).unwrap(), "newer");
}

#[test]
fn wrong_names_are_shown_and_never_used() {
    let endless = "x".repeat(400);
    let mut tree = json!({
        "\\1": { "text": "x", "name": ".." },
        "\\2": { "text": "x", "name": "." },
        "\\3": { "text": "x", "name": "" },
        "\\4": { "text": "x", "name": "..\\..\\etc" },
        "\\5": { "text": "x", "name": "/etc/passwd" },
        "\\6": { "text": "x", "name": "a\nb" },
        "\\7": { "text": "x", "name": "double" },
        "\\8": { "text": "y", "name": "double" },
        "\\9": { "text": "x", "name": endless },
    });
    tree["\\10"] = json!({ "text": "x", "name": "half ♦" });
    let world = Files::new("wide", &tree);
    let mut names = world.names(&world.place);
    let cut = names
        .iter()
        .position(|name| name.starts_with("xxx"))
        .unwrap();
    assert_eq!(names.remove(cut).len(), 260);
    assert_eq!(
        names,
        [
            "..\u{fffd}..\u{fffd}etc",
            "a\u{fffd}b",
            "double",
            "half \u{fffd}",
            "\u{fffd}etc\u{fffd}passwd"
        ]
    );
    let before = world.log().len();
    for name in &names {
        if name.contains('\u{fffd}') {
            let file = child(&world.place, name);
            assert!(error(world.read(&file)).contains("cannot be shown or passed on"));
            assert!(world.vfs.remove(&file, false).is_err());
            assert!(world.vfs.rename(&file, &child(&world.place, "a")).is_err());
        }
    }
    for name in ["a\\b", "..\\a", "a\nb"] {
        assert!(world.write(&child(&world.place, name), "x").is_err());
    }
    let log = world.log().split_off(before);
    let is_change = |line: &String| !line.starts_with("list") && line != "close";
    assert!(!log.iter().any(is_change), "{log:?}");
}

#[test]
fn a_folder_in_itself_comes_to_an_end() {
    for kind in KINDS {
        let world = Files::new(kind, &json!({ "\\loop": { "folder": true } }));
        let mut folder = child(&world.place, "loop");
        let mut depth = 1;
        while let Ok(entries) = world.list(&folder) {
            assert_eq!(entries.len(), 1);
            folder = entries[0].location.clone();
            depth += 1;
            assert!(depth < 1000, "no end");
        }
        // 5 characters each, of 1023 or 259.
        assert_eq!(depth, if kind == "wide" { 205 } else { 52 });
        assert!(error(world.list(&folder)).contains("too long"));
        // Nor does the plugin ever see a longer name of a file.
        let name = "a".repeat(if kind == "wide" { 1024 } else { 260 });
        let created = world.vfs.create_dir(&child(&world.place, &name));
        assert!(error(created).contains("too long"));
        assert!(!world.log().iter().any(|line| line.starts_with("mkdir")));
    }
}

#[test]
fn an_endless_folder_can_be_cancelled_and_is_limited() {
    let tree = json!({
        "\\endless": { "folder": true, "do": "endless" },
        "\\endless\\x": { "text": "x" },
        "\\good": { "text": "text" },
    });
    let world = Files::new("wide", &tree);
    let folder = child(&world.place, "endless");
    let cancel = CancelToken::default();
    let mut count = 0;
    let result = world.vfs.read_dir(&folder, &cancel, &mut |chunk| {
        count += chunk.len();
        cancel.cancel();
    });
    assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
    assert!(count > 0);
    assert_eq!(world.read(&child(&world.place, "good")).unwrap(), "text");
    let text = error(world.list(&folder));
    assert!(text.contains("too many"), "{text}");
    assert_eq!(world.read(&child(&world.place, "good")).unwrap(), "text");
}

#[test]
fn copies_can_be_cancelled() {
    let mut files = tree();
    files["\\slow"] = json!({ "text": "x", "do": "slow" });
    for kind in ["wide", "ansi", "basic"] {
        let world = Files::with(kind, &files, &json!({ "put": "slow" }), |_| {});
        let target = world.root.join("target");
        std::fs::create_dir(&target).unwrap();
        let out = Copy::new(vec![child(&world.place, "slow")], Location::local(&target));
        let outcome = world.job_cancelled_when(out, Some("waiting"));
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        wait_until(|| world.has_logged("stopped"));

        std::fs::remove_file(world.root.join("log")).unwrap();
        let source = world.root.join("new.txt");
        std::fs::write(&source, "new").unwrap();
        let into = Copy::new(vec![Location::local(&source)], world.place.clone());
        let outcome = world.job_cancelled_when(into, Some("waiting"));
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(
            world.names(&world.place),
            ["docs", "slow", "top.bin"],
            "{:?}",
            world.log()
        );
    }
}

fn protected() -> Value {
    json!({
        "\\safe": { "folder": true },
        "\\safe\\gold": { "text": "shiny" },
        "\\ask": { "folder": true },
        "\\ask\\file": { "text": "x" },
        "\\ask\\gone": { "text": "x", "do": "confirm" },
        "\\user": { "folder": true },
        "\\user\\file": { "text": "x" },
        "\\typed": { "folder": true },
        "\\either": { "folder": true },
        "\\either\\file": { "text": "x" },
        "\\vault": { "folder": true },
        "\\vault\\gem": { "text": "green" },
    })
}

#[test]
fn a_password_is_asked_for_while_lcmd_connects() {
    for kind in KINDS {
        let settings = json!({ "password": "s3cret" });
        let world = Files::with(kind, &protected(), &settings, |_| {});
        let safe = child(&world.place, "safe");
        let failed = world.list(&safe).unwrap_err();
        assert!(needs_connect(&failed), "{failed}");
        // Nobody answers.
        assert!(matches!(
            world.connect(&User::typing(&[])),
            Err(VfsError::Cancelled)
        ));
        assert!(needs_connect(&world.list(&safe).unwrap_err()));

        let user = User::typing(&["wr0ng", "s3cret"]);
        world.connect(&user).unwrap();
        let prompt = "Password of the safe".to_owned();
        assert_eq!(
            *user.asked.lock().unwrap(),
            [(prompt.clone(), false), (prompt, true)]
        );
        assert_eq!(world.names(&safe), ["gold"]);
        assert_eq!(world.read(&child(&safe, "gold")).unwrap(), "shiny");

        // The connection ends with the program, and the password is nowhere.
        world.systems.host().shutdown();
        wait_until(|| world.has_logged("disconnect \\safe"));
        let mut folders = vec![world.root.join("plugins")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if !path.ends_with("fsplugin.ini") {
                    let bytes = std::fs::read(&path).unwrap();
                    let is_there = bytes.windows(6).any(|part| part == b"s3cret");
                    assert!(!is_there, "{}", path.display());
                }
            }
        }
        let error = format!("{failed:?}");
        assert!(!error.contains("s3cret") && !error.contains("wr0ng"));
    }
}

#[test]
fn a_wrong_password_is_told_from_a_missing_folder() {
    let settings = json!({ "password": "s3cret" });
    for kind in KINDS {
        // The plugin leaves the error "not found" in both cases.
        let world = Files::with(kind, &protected(), &settings, |_| {});
        let vault = child(&world.place, "vault");
        assert!(needs_connect(&world.list(&vault).unwrap_err()));
        let user = User::typing(&["wr0ng", "s3cret"]);
        world.connect(&user).unwrap();
        let asked: Vec<bool> = user.asked.lock().unwrap().iter().map(|(_, w)| *w).collect();
        assert_eq!(asked, [false, true]);
        assert_eq!(world.names(&vault), ["gem"]);

        let world = Files::with(kind, &protected(), &settings, |_| {});
        let missing = child(&world.place, "vault/none");
        assert!(needs_connect(&world.list(&missing).unwrap_err()));
        let user = User::typing(&["s3cret"; 9]);
        assert!(is_missing(&world.connect(&user)));
        assert_eq!(user.asked.lock().unwrap().len(), 1);
        let result = world.list(&missing);
        assert!(is_missing(&result), "{result:?}");
        assert!(error(result).contains("cannot open this folder"));
    }
}

#[test]
fn a_refused_password_is_not_in_the_error() {
    let settings = json!({ "password": "s3cret" });
    let world = Files::with("wide", &protected(), &settings, |_| {});
    let safe = child(&world.place, "safe");
    assert!(world.list(&safe).is_err());
    let user = User::typing(&["wr0ng"; 9]);
    let text = format!("{:?}", world.connect(&user).unwrap_err());
    assert!(!text.contains("wr0ng"), "{text}");
    assert_eq!(
        user.asked.lock().unwrap().len(),
        5,
        "it must come to an end"
    );
}

#[test]
fn questions_are_asked_and_answers_kept() {
    for kind in KINDS {
        let world = Files::new(kind, &protected());
        let ask = child(&world.place, "ask");
        assert!(needs_connect(&world.list(&ask).unwrap_err()));
        // No: the folder stays closed, for that reason.
        let user = User::choosing("no");
        let text = error(world.connect(&user));
        assert!(text.contains("its question was no"), "{text}");
        // The user can think again.
        assert!(needs_connect(&world.list(&ask).unwrap_err()));
        world.connect(&User::choosing("yes")).unwrap();
        assert_eq!(world.names(&ask), ["file", "gone"]);
        // Where the plugin goes on after a no, it counts like a yes.
        let either = child(&world.place, "either");
        assert!(needs_connect(&world.list(&either).unwrap_err()));
        world.connect(&User::choosing("no")).unwrap();
        for _ in 0..2 {
            assert_eq!(world.names(&either), ["file"]);
        }
        assert!(needs_connect(
            &world.list(&child(&world.place, "user")).unwrap_err()
        ));
        let user = User::choosing("yes");
        world.connect(&user).unwrap();
        let first = [("Who?".to_owned(), "Use “me”".to_owned())];
        assert_eq!(*user.chosen.lock().unwrap(), first);
        // lcmd adds its own Cancel: the plugin's question offers no second one.
        assert_eq!(*user.offered.lock().unwrap(), [1]);
        for _ in 0..2 {
            assert_eq!(world.names(&child(&world.place, "user")), ["file"]);
        }
        let text = error(world.list(&child(&world.place, "typed")));
        assert!(
            text.contains("wants a text") && text.contains("A number"),
            "{text}"
        );
    }
}

#[test]
fn a_question_of_a_change_is_asked_once_for_each() {
    let tree = json!({
        "\\gone": { "text": "x", "do": "confirm" },
        "\\kept": { "text": "x", "do": "confirm" },
    });
    let world = Files::new("wide", &tree);
    let gone = child(&world.place, "gone");
    assert!(needs_connect(&world.vfs.remove(&gone, false).unwrap_err()));
    let user = User::choosing("yes");
    world.connect(&user).unwrap();
    let asked = [("Really?".to_owned(), "OK".to_owned())];
    assert_eq!(*user.chosen.lock().unwrap(), asked);
    assert_eq!(*user.offered.lock().unwrap(), [1]);
    world.vfs.remove(&gone, false).unwrap();
    assert_eq!(world.names(&world.place), ["kept"]);
    let kept = world.vfs.remove(&child(&world.place, "kept"), false);
    assert!(needs_connect(&kept.unwrap_err()));
    // Cancel is the no the plugin gets: the file stays.
    let _ = world.connect(&Arc::new(User::default()));
    assert!(
        world
            .vfs
            .remove(&child(&world.place, "kept"), false)
            .is_err()
    );
    assert_eq!(world.names(&world.place), ["kept"]);
}

#[test]
fn what_leads_elsewhere_is_deleted_without_its_contents() {
    let tree = json!({
        // As a plugin for servers lists its connections.
        "\\server": { "folder": true, "attributes": 0x400 },
        "\\server\\precious": { "text": "x" },
        // The same as a link of Unix without permissions, and not as a folder.
        "\\other": { "folder": true, "attributes": 0x8000_0000_u32, "mode": 0o120_000 },
        "\\other\\precious": { "text": "y" },
    });
    let world = Files::new("wide", &tree);
    let server = child(&world.place, "server");
    let entries = world.list(&world.place).unwrap();
    assert_eq!(entries.len(), 2);
    for entry in &entries {
        let is_link = matches!(
            entry.kind,
            EntryKind::Symlink {
                to_dir: true,
                broken: false,
                ..
            }
        );
        assert!(is_link, "{entry:?}");
        assert_eq!(world.names(&entry.location), ["precious"]);
    }
    let delete = Delete::permanent(vec![server]);
    assert_eq!(world.job(delete), Outcome::Ok, "{:?}", world.log());
    assert!(world.has_logged("delete \\server"));
    assert!(!world.has_logged("delete \\server\\precious"));
}

#[test]
fn a_link_to_a_file_is_read_whatever_its_own_size() {
    let link = |mode: u32| {
        json!({
            "text": "longer than the link", "size": 5, "attributes": 0x8000_0000_u32, "mode": mode,
        })
    };
    let tree = json!({ "\\link": link(0o120_777), "\\file": link(0o100_644) });
    let world = Files::new("wide", &tree);
    let at = |name: &str| child(&world.place, name);
    assert_eq!(world.vfs.stat(&at("link")).unwrap().size, None);
    assert_eq!(world.read(&at("link")).unwrap(), "longer than the link");
    // For a file the size is a promise.
    assert_eq!(world.vfs.stat(&at("file")).unwrap().size, Some(5));
    assert!(error(world.read(&at("file"))).contains("longer than the plugin said"));
}

#[test]
fn many_files_do_not_mean_many_listings() {
    let world = Files::new("wide", &json!({}));
    let source = world.root.join("many");
    std::fs::create_dir(&source).unwrap();
    for number in 0..40 {
        std::fs::write(source.join(number.to_string()), "x").unwrap();
    }
    let copy = Copy::new(vec![Location::local(&source)], world.place.clone());
    assert_eq!(world.job(copy), Outcome::Ok, "{:?}", world.log());
    let log = world.log();
    let lists = log.iter().filter(|line| line.starts_with("list")).count();
    // Listed again when what is known has become old.
    assert!(lists < 20, "{lists} listings");
    assert_eq!(world.names(&child(&world.place, "many")).len(), 40);
}

#[test]
fn a_plugin_for_32_bits_works_as_well() {
    if windows_build().is_none() {
        eprintln!("skipped: run tools/test-in-container.sh --totalcmd-wine");
        return;
    }
    for kind in KINDS {
        let library = windows_file(32, &format!("examples/testwfx_{kind}.dll"));
        let settings = json!({ "password": "s3cret" });
        let mut files = protected();
        files["\\a"] = json!({ "text": "text" });
        let world = Files::from_library(&library, kind, &files, &settings, |_| {});
        let at = |name: &str| child(&world.place, name);
        assert_eq!(world.read(&at("a")).unwrap(), "text");
        world.write(&at("b"), "new").unwrap();
        world.vfs.rename(&at("b"), &at("c")).unwrap();
        world
            .vfs
            .set_modified(&at("c"), SystemTime::UNIX_EPOCH)
            .unwrap();
        assert_eq!(world.read(&at("c")).unwrap(), "new");
        world.vfs.remove(&at("c"), false).unwrap();
        assert!(needs_connect(&world.list(&at("safe")).unwrap_err()));
        world.connect(&User::typing(&["s3cret"])).unwrap();
        assert_eq!(world.names(&at("safe")), ["gold"]);
    }
}

/// The host is shared by both panels, which may ask at the same time.
#[test]
fn two_requests_take_turns() {
    let world = Arc::new(Files::new("ansi", &tree()));
    std::thread::scope(|scope| {
        for name in ["docs/a.txt", "docs/sub/b.txt"] {
            let world = &world;
            scope.spawn(move || {
                for _ in 0..20 {
                    world.read(&child(&world.place, name)).unwrap();
                    world.list(&child(&world.place, "docs")).unwrap();
                }
            });
        }
    });
}
