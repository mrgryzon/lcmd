//! Nothing of Wine is left when plugins end, however they do. The tests of this file
//! share a folder of Wine and look for all of its processes, so they run one by one.
#![cfg(unix)]

#[allow(dead_code)]
mod support;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use lcmd_plugin_host::ProcessTree;
use serde_json::json;
use support::files::{Files, child};
use support::{World, at, data_folder, wait_until, windows_build};

static ALONE: Mutex<()> = Mutex::new(());

/// `None` when there is no Wine to test with.
fn alone() -> Option<MutexGuard<'static, ()>> {
    if windows_build().is_none() {
        eprintln!("skipped: run tools/test-in-container.sh --totalcmd-wine");
        return None;
    }
    Some(ALONE.lock().unwrap_or_else(PoisonError::into_inner))
}

fn prefix() -> PathBuf {
    data_folder().join("lcmd").join("wine")
}

/// The command lines of the running programs that use lcmd's folder of Wine, and of
/// those that wait for their end.
fn processes() -> Vec<String> {
    let prefix = prefix();
    let variable = format!("WINEPREFIX={}", prefix.display());
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let read = |name: &str| fs::read(entry.path().join(name)).unwrap_or_default();
        let command = String::from_utf8_lossy(&read("cmdline")).replace('\0', " ");
        let environment = read("environ");
        let mut variables = environment.split(|byte| *byte == 0);
        // One that has ended and was not waited for yet has neither.
        if variables.any(|part| part == variable.as_bytes())
            || command.contains("keep-wine") && command.contains(prefix.to_str().unwrap())
        {
            found.push(command);
        }
    }
    found
}

#[track_caller]
fn expect_nothing_left() {
    let begin = std::time::Instant::now();
    while !processes().is_empty() {
        assert!(
            begin.elapsed() < Duration::from_secs(5),
            "left: {:#?}",
            processes()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// As lcmd ends a plugin.
struct Group(u32);

impl ProcessTree for Group {
    fn kill(&self) {
        let group = format!("-{}", self.0);
        let mut kill = Command::new("kill");
        let _ = kill
            .args(["-KILL", "--", &group])
            .stderr(Stdio::null())
            .status();
    }
}

fn adopt(child: &Child) -> Box<dyn ProcessTree> {
    Box::new(Group(child.id()))
}

#[test]
fn nothing_is_left_of_wine() {
    let Some(_alone) = alone() else {
        return;
    };
    // Once as lcmd does it, once with only the plugin's own process killed.
    for group in [true, false] {
        let world = World::with(&["wide"], |options| {
            options.times.reply = Duration::from_secs(2);
            options.times.cancel = Duration::from_millis(500);
            options.adopt_tree = group.then_some(adopt);
        });
        // `install` has used Wine.
        expect_nothing_left();
        let members = [
            json!({ "name": "good", "text": "text" }),
            json!({ "name": "crash", "text": "x", "do": "crash" }),
            json!({ "name": "hang", "text": "x", "do": "hang" }),
        ];
        let archive = world.archive("a.tcx", &members);
        let read = |name| world.read(&at(&archive, name));
        let host = world.archives.host();
        assert_eq!(read("good").unwrap(), "text");
        let running = processes();
        for expected in ["wineserver", "lcmd-totalcmd.exe", "keep-wine"] {
            let is_there = running.iter().any(|command| command.contains(expected));
            assert!(is_there, "{expected}: {running:#?}");
        }

        assert!(read("crash").is_err());
        expect_nothing_left();

        // The plugin has no patience left: lcmd gives up and kills it.
        let manifest = world.plugin("wide").join("plugin.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        let plugin = "\"plugin/wide.wcx\"";
        let impatient = format!("{plugin}, \"--patience\", \"0\"");
        fs::write(&manifest, text.replace(plugin, &impatient)).unwrap();
        host.rescan();
        assert!(read("hang").is_err());
        wait_until(|| !host.status("totalcmd.wide").running);
        expect_nothing_left();

        assert_eq!(read("good").unwrap(), "text");
        drop(world);
        expect_nothing_left();
    }
}

#[test]
fn nothing_is_left_of_wine_with_a_file_system_plugin() {
    let Some(_alone) = alone() else {
        return;
    };
    let tree = json!({
        "\\good": { "text": "text" },
        "\\crash": { "text": "x", "do": "crash" },
        "\\hang": { "text": "x", "do": "hang" },
    });
    let world = Files::with("wide", &tree, &json!({}), |options| {
        options.times.reply = Duration::from_secs(2);
        options.times.cancel = Duration::from_millis(500);
        options.adopt_tree = Some(adopt);
    });
    expect_nothing_left();
    let read = |name| world.read(&child(&world.place, name));
    assert_eq!(read("good").unwrap(), "text");
    assert!(
        processes()
            .iter()
            .any(|command| command.contains("wineserver"))
    );
    assert!(read("crash").is_err());
    expect_nothing_left();
    world.be_impatient();
    assert!(read("hang").is_err());
    wait_until(|| !world.is_running());
    expect_nothing_left();
    assert_eq!(read("good").unwrap(), "text");
    drop(world);
    expect_nothing_left();
}

#[test]
fn a_plugin_that_ends_does_not_disturb_another() {
    let Some(_alone) = alone() else {
        return;
    };
    let [first, second] = ["wide", "ansi"].map(World::new);
    let members = [json!({ "name": "a", "text": "text" })];
    let archives = [&first, &second].map(|world| world.archive("a.tcx", &members));
    let read = |world: &World, archive| world.read(&at(archive, "a")).unwrap();
    assert_eq!(read(&first, &archives[0]), "text");
    assert_eq!(read(&second, &archives[1]), "text");
    drop(first);
    // Longer than the first one's keeper tries.
    thread::sleep(Duration::from_millis(1500));
    assert!(second.archives.host().status("totalcmd.ansi").running);
    assert_eq!(read(&second, &archives[1]), "text");
    drop(second);
    expect_nothing_left();
}

/// The environment `process` was started with.
fn environment(process: &str) -> Vec<String> {
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let read = |name: &str| fs::read(entry.path().join(name)).unwrap_or_default();
        let is_it = String::from_utf8_lossy(&read("cmdline")).contains(process);
        if is_it {
            let text = String::from_utf8_lossy(&read("environ")).into_owned();
            return text.split('\0').map(str::to_owned).collect();
        }
    }
    Vec::new()
}

#[test]
fn a_plugin_ends_with_lcmd_and_never_sees_the_desktop() {
    let Some(_alone) = alone() else {
        return;
    };
    let world = World::new("wide");
    let folder = world.plugin("wide");
    // What a crash of lcmd looks like: the input ends, nobody kills anything.
    let mut plugin = Command::new(folder.join("lcmd-totalcmd"))
        .args(["serve-wine", "plugin/wide.wcx"])
        .current_dir(&folder)
        .env("DISPLAY", ":1")
        .env("WAYLAND_DISPLAY", "wayland-1")
        .env("XDG_RUNTIME_DIR", "/run/user/1")
        .env("LANG", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let hello = br#"{"type":"request","method":"hello","params":{"protocols":[1],"language":"en","lcmd_version":"0","plugin_id":"totalcmd.wide"}}"#;
    let mut input = plugin.stdin.take().unwrap();
    let length = u32::try_from(hello.len()).unwrap().to_le_bytes();
    let frame = [&length[..], &[1, 1, 0, 0, 0], hello].concat();
    input.write_all(&frame).unwrap();
    wait_until(|| {
        processes()
            .iter()
            .any(|command| command.contains("lcmd-totalcmd.exe"))
    });
    let variables = environment("lcmd-totalcmd.exe");
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        let start = format!("{name}=");
        assert!(
            !variables
                .iter()
                .any(|variable| variable.starts_with(&start))
        );
    }
    let home = format!("HOME={}", Path::new(&prefix()).join("home").display());
    assert!(variables.contains(&home), "{variables:?}");
    assert!(variables.contains(&"LC_ALL=C.UTF-8".to_owned()));

    drop(input);
    assert!(plugin.wait().unwrap().success());
    expect_nothing_left();
}
