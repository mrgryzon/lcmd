//! Archives through packer plugins, from the file in the panel to the library.

#[allow(dead_code)]
mod support;

use std::io::Read as _;
use std::path::{Component, Path};
use std::thread;
use std::time::{Duration, Instant};

use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Vfs as _, VfsError};
use serde_json::{Value, json};
use support::{KINDS, World, at, for_windows};

fn file(name: &str, text: &str) -> Value {
    json!({ "name": name, "text": text })
}

#[test]
fn archives_open_like_folders() {
    for kind in KINDS {
        // The test plugins do not know the code page of Windows.
        let special = if for_windows() && kind != "wide" {
            "zolw.txt"
        } else {
            "żółw.txt"
        };
        let world = World::new(kind);
        let mut dated = file("folder\\two.txt", "second");
        dated["time"] = json!(1_766_570_401);
        dated["packed"] = json!(4);
        let members = [
            file("one.txt", "first"),
            json!({ "name": "folder", "attributes": 0x10 }),
            dated,
            file("empty", ""),
            file(special, "name"),
        ];
        let archive = world.archive("a.tcx", &members);
        let root = at(&archive, "");
        assert_eq!(world.names(&root), ["empty", "folder", "one.txt", special]);
        assert_eq!(world.names(&at(&archive, "folder")), ["two.txt"]);
        for (name, text) in [
            ("one.txt", "first"),
            ("folder/two.txt", "second"),
            ("empty", ""),
            (special, "name"),
        ] {
            assert_eq!(world.read(&at(&archive, name)).unwrap(), text, "{kind}");
        }
        assert!(world.read(&at(&archive, "none")).is_err());
        // On Windows the number means another time.
        let modified = world.vfs.stat(&at(&archive, "folder/two.txt"));
        let time = std::time::UNIX_EPOCH + Duration::from_secs(1_766_570_401);
        assert_eq!(modified.unwrap().modified == Some(time), !for_windows());
    }
}

#[test]
fn plugins_for_linux_give_unix_modes() {
    use lcmd_vfs::property::{PropertyValue, keys};
    if for_windows() {
        return;
    }
    let world = World::new("wide");
    let members = [
        json!({ "name": "tool", "text": "x", "attributes": 0o100_755 }),
        json!({ "name": "folder", "attributes": 0o040_700 }),
    ];
    let archive = world.archive("a.tcx", &members);
    let entries = world.list(&at(&archive, "")).unwrap();
    assert!(entries[0].is_dir() && !entries[1].is_dir());
    assert_eq!(
        entries[1].property(keys::UNIX_MODE),
        Some(PropertyValue::Mode(0o100_755))
    );
}

#[test]
fn many_files_are_extracted_in_one_pass() {
    for kind in KINDS {
        let world = World::new(kind);
        let names: Vec<String> = (0..3000).map(|n| format!("f{n:04}")).collect();
        let members: Vec<Value> = names.iter().map(|name| file(name, name)).collect();
        let archive = world.archive("a.tcx", &members);
        assert_eq!(world.names(&at(&archive, "")), names);
        assert_eq!(world.log(), ["open to list", "close"]);

        // Some of them, over more than one part of the archive.
        let wanted = [3, 4, 1500, 2999].map(|n: usize| names[n].as_str());
        let cancel = CancelToken::default();
        let pass = world
            .vfs
            .start_pass(&archive, wanted.map(Path::new), &cancel);
        assert!(pass.is_some());
        for name in wanted {
            let text = world.read_with(&at(&archive, name), &cancel).unwrap();
            assert_eq!(text, name);
        }
        drop(pass);
        let mut expected = vec!["open to extract".to_owned()];
        expected.extend(wanted.map(|name| format!("extract {name}")));
        expected.push("close".into());
        world.expect_log(&expected);
    }
}

#[test]
fn hostile_names_stay_in_the_archive() {
    for kind in KINDS {
        let world = World::new(kind);
        let long = "n".repeat(2000);
        let names = [
            "..\\..\\evil",
            "/etc/absolute",
            "C:\\Windows\\x",
            "\\\\server\\share\\y",
            "a/../../../z",
            "same",
            "same",
            "SAME",
            ".",
            "..",
            &long,
            "line\nbreak\u{1b}[1m",
        ];
        let mut members: Vec<Value> = names.iter().map(|name| file(name, "text")).collect();
        // No name at all, and only separators.
        members.push(file("", "nameless"));
        members.push(file("\\\\", "nameless"));
        // Half of a surrogate pair; bytes that are not UTF-8.
        members.push(json!({
            "name": "broken", "units": [0x61, 0xd800], "bytes": [0x61, 0xff], "text": "text"
        }));
        members.push(file("last", "text"));
        let archive = world.archive("a.tcx", &members);
        let files = world.files(&at(&archive, ""));
        assert!(files.len() > names.len(), "{kind}: {files:?}");
        for (path, location) in files {
            assert!(
                path.components()
                    .all(|part| matches!(part, Component::Normal(_))),
                "{}",
                path.display()
            );
            assert_eq!(world.read(&location).unwrap(), "text", "{}", path.display());
        }
        // Nothing was written next to the archive.
        assert!(!world.root.join("evil").exists() && !world.root.join("same").exists());
    }
}

#[test]
fn absurd_numbers_are_no_harm() {
    for kind in KINDS {
        let world = World::new(kind);
        let members = [
            json!({ "name": "negative", "size": -1, "packed": -1, "time": -1, "attributes": 0x20,
                    "text": "x" }),
            json!({ "name": "unknown", "size": 0, "packed": 5000, "text": "x" }),
            json!({ "name": "lowest", "size": i64::MIN, "time": i32::MIN, "text": "x" }),
            json!({ "name": "everything", "attributes": -1, "text": "x" }),
            file("good", "text"),
        ];
        let archive = world.archive("a.tcx", &members);
        assert_eq!(world.list(&at(&archive, "")).unwrap().len(), 5);
        // Without a size that can be, it is found out.
        for name in ["negative", "unknown"] {
            assert_eq!(world.read(&at(&archive, name)).unwrap(), "x", "{kind}");
        }
        // The oldest header has only the lower half, which is 0.
        let lowest = world.read(&at(&archive, "lowest")).unwrap();
        assert_eq!(lowest, if kind == "old" { "" } else { "x" });
        assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
    }
    // A claim that is possible but far too large is refused, as in every archive.
    let world = World::new("wide");
    let huge = json!({ "name": "huge", "size": 1_i64 << 62, "text": "x" });
    let archive = world.archive("a.tcx", &[huge]);
    let error = world.list(&at(&archive, "")).unwrap_err().to_string();
    assert!(error.contains("limit"), "{error}");
}

#[test]
fn compressed_single_files_can_have_any_size() {
    // "old" does not say that its archives hold several files; the others do, and are
    // asked again only about a size of 0.
    for (kind, sizes) in [
        ("old", &[json!(0), json!(3), json!(-1), json!(100_000)][..]),
        ("wide", &[json!(0), json!(-1)]),
    ] {
        let world = World::new(kind);
        for (index, size) in sizes.iter().enumerate() {
            let only = json!({ "name": "only", "text": "text", "times": 1000, "size": size,
                               "packed": if index == 1 { 3 } else { 0 } });
            let archive = world.archive(&format!("{index}.tcx"), &[only]);
            let file = at(&archive, "only");
            assert_eq!(
                world.vfs.stat(&file).unwrap().size,
                Some(4000),
                "{kind} {size}"
            );
            assert_eq!(world.read(&file).unwrap(), "text".repeat(1000));
        }
        let damaged = json!({ "name": "only", "size": 0, "do": "fail", "code": 12 });
        let archive = world.archive("damaged.tcx", &[damaged]);
        let error = world.error(&at(&archive, "only"));
        assert!(error.contains("damaged"), "{error}");
    }
}

#[test]
fn sizes_that_cannot_be_found_out_spoil_only_their_file() {
    for kind in ["wide", "ansi"] {
        let world = World::new(kind);
        let mut content = world.content(&[
            json!({ "name": "secret", "text": "hidden", "size": -1, "encrypted": true }),
            json!({ "name": "sized", "text": "hidden", "encrypted": true }),
            json!({ "name": "damaged", "size": -1, "do": "fail", "code": 12 }),
            json!({ "name": "found", "text": "text", "size": -1 }),
            file("good", "text"),
        ]);
        content["password"] = json!("x");
        let archive = world.write("a.tcx", &content);
        // Nobody is asked for a password.
        assert_eq!(world.list(&at(&archive, "")).unwrap().len(), 5);
        assert!(!world.log().iter().any(|line| line.starts_with("password")));
        for name in ["found", "good"] {
            assert_eq!(world.read(&at(&archive, name)).unwrap(), "text");
        }
        let error = world.error(&at(&archive, "damaged"));
        assert!(error.contains("damaged"), "{error}");
        let error = world.error(&at(&archive, "secret"));
        assert!(error.contains("how large"), "{error}");
        // It does not get in the way of the password.
        let password = Password::new("x");
        let check = world
            .vfs
            .check_password(&archive, &password, &CancelToken::default());
        check.unwrap();
        assert_eq!(world.read(&at(&archive, "sized")).unwrap(), "hidden");
    }
}

#[test]
fn lcmd_comes_first_with_files_it_recognises() {
    let world = World::new("wide");
    let kind =
        |archive: &lcmd_vfs::Location| world.vfs.info(&at(archive, "")).kind.as_str().to_owned();
    for name in ["a.7z", "a.gz"] {
        let archive = world.archive(name, &[file("a", "x")]);
        assert_eq!(world.names(&at(&archive, "")), ["a"], "{name}");
        assert!(kind(&archive).contains("totalcmd.wide"), "{name}");
    }
    // These it takes by their name.
    let archive = world.archive("a.iso", &[file("a", "x")]);
    let error = world.list(&at(&archive, "")).unwrap_err().to_string();
    assert!(error.contains("ISO 9660"), "{error}");
    // The gzip file of an empty file.
    let empty = b"\x1f\x8b\x08\0\0\0\0\0\0\x03\x03\0\0\0\0\0\0\0\0\0";
    std::fs::write(world.root.join("b.gz"), empty).unwrap();
    let archive = lcmd_vfs::Location::local(world.root.join("b.gz"));
    assert_eq!(world.names(&at(&archive, "")), ["b"]);
    assert!(!kind(&archive).contains("totalcmd"));
}

#[test]
fn what_the_plugin_writes_is_checked() {
    for kind in KINDS {
        let world = World::new(kind);
        let secret = world.root.join("secret");
        std::fs::write(&secret, "xx").unwrap();
        let mut members = vec![
            json!({ "name": "short", "text": "x", "size": 2 }),
            json!({ "name": "long", "text": "xxx", "size": 2 }),
            json!({ "name": "nothing", "text": "xx", "do": "nothing" }),
            json!({ "name": "folder", "text": "xx", "do": "folder" }),
            json!({ "name": "damaged", "text": "xx", "do": "fail", "code": 12 }),
            json!({ "name": "odd", "text": "xx", "do": "fail", "code": -77 }),
        ];
        if !for_windows() {
            members.push(json!({ "name": "link", "size": 2, "do": "link", "to": secret }));
        }
        members.push(file("good", "text"));
        let archive = world.archive("a.tcx", &members);

        // Also in one pass: each fails on its own.
        let cancel = CancelToken::default();
        let files = world.files(&at(&archive, ""));
        assert_eq!(files.len(), members.len());
        let pass = world.vfs.start_pass(
            &archive,
            files.iter().map(|(path, _)| path.as_path()),
            &cancel,
        );
        world.log();
        for member in &members {
            let name = member["name"].as_str().unwrap();
            let result = world.read_with(&at(&archive, name), &cancel);
            if name == "good" {
                assert_eq!(result.unwrap(), "text");
                continue;
            }
            let error = result.unwrap_err().to_string();
            let expected = match name {
                // Where the plugin may be wrong about sizes, lcmd compares them.
                "short" if kind == "old" => "shorter",
                "short" | "long" => "size",
                "nothing" => "not written",
                "folder" | "link" => "not a file",
                "damaged" => "damaged",
                _ => "-77",
            };
            // A file that grows too long is stopped, if that is seen in time.
            let seen = error.contains(expected) || (name == "long" && error.contains("longer"));
            assert!(seen, "{kind} {name}: {error}");
        }
        drop(pass);
        let opened = world
            .log()
            .iter()
            .filter(|line| line.starts_with("open"))
            .count();
        // lcmd starts anew after a file that is not as it was listed.
        assert!(opened == 1 || kind == "old", "{kind}: {opened}");
    }
}

#[test]
fn a_file_without_end_is_stopped() {
    let world = World::new("wide");
    let archive = world.archive(
        "a.tcx",
        &[
            json!({ "name": "grow", "size": 100_000, "do": "grow" }),
            file("good", "text"),
        ],
    );
    let error = world.error(&at(&archive, "grow"));
    assert!(error.contains("longer"), "{error}");
    assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
}

#[test]
fn errors_of_archives_are_told() {
    for kind in KINDS {
        let world = World::new(kind);
        std::fs::write(world.root.join("other.tcx"), "no box").unwrap();
        let other = lcmd_vfs::Location::local(world.root.join("other.tcx"));
        // Newer plugins look at the contents and leave it to others.
        assert!(world.list(&at(&other, "")).is_err());
        for (code, expected) in [(13, "damaged"), (15, "cannot open"), (1234, "1234")] {
            let mut content = world.content(&[]);
            content["open"] = json!(code);
            let archive = world.write(&format!("{code}.tcx"), &content);
            let error = world.list(&at(&archive, "")).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
        }
        // A header that cannot be read must not look like the end.
        let archive = world.archive("a.tcx", &[file("a", "x"), json!({ "header": 13 })]);
        let error = world.list(&at(&archive, "")).unwrap_err().to_string();
        assert!(error.contains("damaged"), "{error}");
    }
}

#[test]
fn the_contents_decide_between_plugins() {
    let world = World::with(&["ansi", "wide"], |_| {});
    let mut content = world.content(&[file("a", "text")]);
    let kind =
        |archive: &lcmd_vfs::Location| world.vfs.info(&at(archive, "")).kind.as_str().to_owned();
    let archive = world.write("a.tcx", &content);
    assert_eq!(world.names(&at(&archive, "")), ["a"]);
    assert!(kind(&archive).contains("totalcmd.ansi"));
    content["check"] = json!(false);
    let refused = world.write("b.tcx", &content);
    assert!(world.list(&at(&refused, "")).is_err());
    // The oldest plugins cannot tell, so they get every file with their suffix.
    let world = World::new("old");
    let archive = world.write("b.tcx", &content);
    assert_eq!(world.names(&at(&archive, "")), ["a"]);
}

#[test]
fn passwords_come_from_lcmd() {
    for kind in ["wide", "ansi"] {
        let world = World::new(kind);
        let mut secret = file("secret", "hidden");
        secret["encrypted"] = json!(true);
        let mut content = world.content(&[file("open", "text"), secret]);
        // The test plugins do not know the code page of Windows.
        let password = if for_windows() && kind == "ansi" {
            "zazolc"
        } else {
            "zażółć"
        };
        content["password"] = json!(password);
        for insist in [false, true] {
            content["insist"] = json!(insist);
            let archive = world.write(&format!("{insist}.tcx"), &content);
            let secret = at(&archive, "secret");
            assert_eq!(world.read(&at(&archive, "open")).unwrap(), "text");
            let wrong = |error: VfsError| error.password().map(|error| error.wrong);
            assert_eq!(wrong(world.read(&secret).unwrap_err()), Some(false));
            let cancel = CancelToken::default();
            let check = |text: &str| {
                world
                    .vfs
                    .check_password(&archive, &Password::new(text), &cancel)
            };
            assert_eq!(wrong(check("no").unwrap_err()), Some(true));
            // One that does not fit into the plugin's buffer is not cut.
            assert!(check(&"x".repeat(64)).is_err());
            check(password).unwrap();
            assert_eq!(world.read(&secret).unwrap(), "hidden");
        }
        // Nothing keeps it.
        for file in walk(&world.plugin(kind)) {
            let bytes = std::fs::read(&file).unwrap();
            let password = password.as_bytes();
            assert!(!bytes.windows(password.len()).any(|part| part == password));
        }
    }
}

fn walk(folder: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn names_can_need_the_password() {
    let world = World::new("wide");
    let mut content = world.content(&[file("a", "text")]);
    content["names"] = json!("encrypted");
    content["password"] = json!("right");
    let archive = world.write("a.tcx", &content);
    let root = at(&archive, "");
    let wrong = |error: VfsError| error.password().map(|error| error.wrong);
    assert_eq!(wrong(world.list(&root).unwrap_err()), Some(false));
    world
        .vfs
        .remember_password(&archive, Password::new("other"));
    assert_eq!(wrong(world.list(&root).unwrap_err()), Some(true));
    world
        .vfs
        .remember_password(&archive, Password::new("right"));
    assert_eq!(world.names(&root), ["a"]);
    assert_eq!(world.read(&at(&archive, "a")).unwrap(), "text");
}

#[test]
fn a_password_for_a_file_not_marked_is_an_error_and_no_question() {
    let world = World::new("wide");
    let asks = json!({ "name": "asks", "text": "x", "do": "ask" });
    let archive = world.archive("a.tcx", &[asks, file("good", "text")]);
    let error = world.read(&at(&archive, "asks")).unwrap_err();
    assert!(error.password().is_none());
    assert!(error.to_string().contains("encrypted"), "{error}");
    assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
}

#[test]
fn a_missing_volume_is_told() {
    for kind in KINDS {
        let world = World::new(kind);
        let split = json!({ "name": "split", "text": "x", "do": "volume" });
        let archive = world.archive("a.tcx", &[split, file("good", "text")]);
        let error = world.error(&at(&archive, "split"));
        assert!(error.contains("another file"), "{error}");
        assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
    }
}

#[test]
fn a_crash_ends_only_the_plugin() {
    for kind in KINDS {
        let world = World::new(kind);
        let members = [
            json!({ "name": "crash", "text": "x", "do": "crash" }),
            json!({ "name": "panic", "text": "x", "do": "panic" }),
            file("good", "text"),
        ];
        let archive = world.archive("a.tcx", &members);
        for name in ["crash", "panic"] {
            assert!(world.read(&at(&archive, name)).is_err());
            assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
        }
    }
}

#[test]
fn a_plugin_that_hangs_is_ended() {
    let world = World::with(&["wide"], |options| {
        options.times.reply = Duration::from_secs(2);
        options.times.cancel = Duration::from_millis(500);
    });
    // Without patience only signs of life count.
    let manifest = world.plugin("wide").join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let plugin = "\"plugin/wide.wcx\"";
    assert!(text.contains(plugin));
    let text = text.replace(plugin, &format!("{plugin}, \"--patience\", \"0\""));
    std::fs::write(&manifest, text).unwrap();
    world.archives.host().rescan();
    let members = [
        json!({ "name": "hang", "text": "x", "do": "hang" }),
        json!({ "name": "work", "text": "x", "do": "work" }),
        file("good", "text"),
    ];
    let archive = world.archive("a.tcx", &members);
    assert!(world.read(&at(&archive, "hang")).is_err());
    // The process is ended when it does not react to the cancel either.
    let host = world.archives.host();
    let begin = Instant::now();
    while host.status("totalcmd.wide").running {
        assert!(begin.elapsed() < Duration::from_secs(30));
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
    // One that works as long, but shows it, is left alone.
    assert_eq!(world.read(&at(&archive, "work")).unwrap(), "x");
}

#[test]
fn cancelling_reaches_the_plugin_and_others_wait_meanwhile() {
    let world = World::new("wide");
    let wait = json!({ "name": "wait", "text": "x", "do": "wait" });
    let archive = world.archive("a.tcx", &[wait, file("good", "text")]);
    assert_eq!(world.names(&at(&archive, "")), ["good", "wait"]);
    world.log();
    let cancel = CancelToken::default();
    thread::scope(|scope| {
        let waiting = scope.spawn(|| world.read_with(&at(&archive, "wait"), &cancel));
        let begin = Instant::now();
        while !std::fs::read_to_string(world.root.join("log"))
            .is_ok_and(|log| log.contains("extract wait"))
        {
            assert!(begin.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(2));
        }
        let other = scope.spawn(|| world.read(&at(&archive, "good")));
        // Another request does not disturb the first.
        thread::sleep(Duration::from_millis(500));
        assert!(!waiting.is_finished() && !other.is_finished());
        cancel.cancel();
        assert!(waiting.join().unwrap().is_err());
        assert_eq!(other.join().unwrap().unwrap(), "text");
    });
    // The same process went on: the plugin was only told to stop.
    world.expect_log(&[
        "open to extract",
        "extract wait",
        "stopped",
        "close",
        "open to extract",
        "extract good",
        "close",
    ]);
}

#[test]
fn files_read_side_by_side_do_not_wait_for_each_other() {
    let world = World::new("wide");
    // More than lcmd takes without reading.
    let big = |name: &str, text: &str| json!({ "name": name, "text": text, "times": 3_000_000 });
    let mut content = world.content(&[big("a", "a"), big("b", "b"), file("c", "text")]);
    // lcmd refuses archives that are too small for what is in them.
    content["filling"] = json!("x".repeat(1_000_000));
    let archive = world.write("a.tcx", &content);
    let cancels = [CancelToken::default(), CancelToken::default()];
    let paths = ["a", "b", "c"].map(Path::new);
    let _passes = cancels
        .each_ref()
        .map(|cancel| world.vfs.start_pass(&archive, paths, cancel));
    let mut readers = [0, 1].map(|n| {
        let name = ["a", "b"][n];
        let reader = world
            .vfs
            .open_read_with_cancel(&at(&archive, name), &cancels[n]);
        (reader.unwrap(), Vec::new())
    });
    let mut buffer = vec![0; 100_000];
    loop {
        let mut more = false;
        for (reader, bytes) in &mut readers {
            let count = reader.read(&mut buffer).unwrap();
            bytes.extend_from_slice(&buffer[..count]);
            more |= count > 0;
        }
        if !more {
            break;
        }
    }
    for ((_, bytes), byte) in readers.iter().zip(*b"ab") {
        assert!(bytes.len() == 3_000_000 && bytes.iter().all(|b| *b == byte));
    }
    drop(readers);
    // Both passes go on after that.
    for cancel in &cancels {
        assert_eq!(world.read_with(&at(&archive, "c"), cancel).unwrap(), "text");
    }
}

#[test]
fn files_at_the_same_place_of_two_archives_are_not_mixed_up() {
    let world = World::new("wide");
    let archives = ["a", "b"].map(|text| {
        let member = json!({ "name": "x", "text": text, "times": 3_000_000 });
        let mut content = world.content(&[member]);
        content["filling"] = json!("x".repeat(1_000_000));
        world.write(&format!("{text}.tcx"), &content)
    });
    // More than lcmd takes without reading, so the first is not yet sent when the
    // plugin writes the second.
    let mut readers = archives.each_ref().map(|archive| {
        let reader = world.vfs.open_read(&at(archive, "x")).unwrap();
        (reader, Vec::new())
    });
    let mut buffer = vec![0; 100_000];
    loop {
        let mut more = false;
        for (reader, bytes) in &mut readers {
            let count = reader.read(&mut buffer).unwrap();
            bytes.extend_from_slice(&buffer[..count]);
            more |= count > 0;
        }
        if !more {
            break;
        }
    }
    for ((_, bytes), byte) in readers.iter().zip(*b"ab") {
        assert!(bytes.len() == 3_000_000 && bytes.iter().all(|b| *b == byte));
    }
}

#[test]
fn a_plugin_may_look_for_a_file_by_the_name_of_the_target() {
    let world = World::new("old");
    let mut member = file("folder\\cab1.cab", "text");
    member["do"] = json!("by name");
    let archive = world.archive("a.tcx", &[member]);
    let member = at(&archive, "folder/cab1.cab");
    assert_eq!(world.read(&member).unwrap(), "text");
}

#[test]
fn many_requests_take_turns() {
    // The test plugin ends the process when it is called from two threads, or has two
    // archives open.
    let world = World::new("ansi");
    let archives: Vec<_> = (0..4)
        .map(|n| {
            let members: Vec<Value> = (0..20).map(|m| file(&format!("f{m}"), "text")).collect();
            world.archive(&format!("{n}.tcx"), &members)
        })
        .collect();
    thread::scope(|scope| {
        for n in 0..8 {
            let (world, archive) = (&world, &archives[n % 4]);
            scope.spawn(move || {
                for m in 0..20 {
                    let text = world.read(&at(archive, &format!("f{m}"))).unwrap();
                    assert_eq!(text, "text");
                }
            });
        }
    });
    let status = world.archives.host().status("totalcmd.ansi");
    assert_eq!(status.last_error, None);
}

#[test]
fn an_endless_list_ends() {
    let world = World::new("wide");
    let mut content = world.content(&[file("a", "x")]);
    content["endless"] = json!(true);
    let archive = world.write("a.tcx", &content);
    let cancel = CancelToken::default();
    thread::scope(|scope| {
        let listing = scope.spawn(|| world.vfs.read_dir(&at(&archive, ""), &cancel, &mut |_| {}));
        thread::sleep(Duration::from_millis(300));
        cancel.cancel();
        assert!(matches!(listing.join().unwrap(), Err(VfsError::Cancelled)));
    });
    let archive = world.archive("b.tcx", &[file("good", "text")]);
    assert_eq!(world.read(&at(&archive, "good")).unwrap(), "text");
}

#[test]
fn settings_are_kept_in_the_folder_of_the_plugin() {
    let world = World::new("wide");
    let mut content = world.content(&[file("a", "x")]);
    content["save"] = json!(true);
    let archive = world.write("a.tcx", &content);
    assert_eq!(world.names(&at(&archive, "")), ["a"]);
    let ini = world.plugin("wide").join("settings").join("pkplugin.ini");
    assert_eq!(std::fs::read_to_string(ini).unwrap(), "[test]\n");
}

#[test]
fn a_library_that_is_no_plugin_is_told() {
    let world = World::new("wide");
    let archive = world.archive("a.tcx", &[file("a", "x")]);
    let library = world.plugin("wide").join("plugin").join("wide.wcx");
    // The right header, nothing else.
    let start = std::fs::read(&library).unwrap()[..64].to_vec();
    std::fs::remove_file(&library).unwrap();
    std::fs::write(&library, start).unwrap();
    let error = world.list(&at(&archive, "")).unwrap_err().to_string();
    assert!(error.contains("cannot be loaded"), "{error}");
}
