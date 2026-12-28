//! Plugins for Windows on Linux: what differs from Windows. That they work the same is
//! tested by `packer.rs`, which `tools/test-in-container.sh --totalcmd-wine` runs with
//! plugins for Windows, too. Elsewhere these tests do nothing.
#![cfg(unix)]

#[allow(dead_code)]
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use lcmd_plugin_host::HostOptions;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, Location, Vfs as _, VfsError};
use serde_json::{Value, json};
use support::{KINDS, World, at, folder, install, library, windows_build, windows_file};

/// Whether there is Wine to test with.
fn has_wine() -> bool {
    let has = windows_build().is_some();
    if !has {
        eprintln!("skipped: run tools/test-in-container.sh --totalcmd-wine");
    }
    has
}

fn file(name: &str, text: &str) -> Value {
    json!({ "name": name, "text": text })
}

/// Runs `lcmd-totalcmd` with these arguments and variables, in an environment without
/// anything else; what it printed.
fn adapter(args: &[&str], variables: &[(&str, &Path)]) -> Result<String, String> {
    let output = Command::new(env!("CARGO_BIN_EXE_lcmd-totalcmd"))
        .args(args)
        .env_clear()
        .envs(variables.iter().copied())
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    if output.status.success() {
        Ok(text(output.stdout))
    } else {
        Err(text(output.stderr))
    }
}

/// One plugin, installed with these further arguments.
fn world_with(library: &Path, more: &[&str], change: impl FnOnce(&mut HostOptions)) -> World {
    let (root, guard) = folder();
    let plugin = root.join("box.wcx");
    fs::copy(library, &plugin).unwrap();
    install(&plugin, &root.join("plugins"), more);
    World::installed(root, guard, &["totalcmd.box".into()], change)
}

fn write_script(path: &Path, lines: &str) {
    fs::write(path, format!("#!/bin/sh\n{lines}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn plugins_for_32_bits_work_as_well() {
    if !has_wine() {
        return;
    }
    for kind in KINDS {
        let library = windows_file(32, &format!("examples/testwcx_{kind}.dll"));
        let world = world_with(&library, &[], |_| {});
        let mut secret = file("secret", "hidden");
        secret["encrypted"] = json!(true);
        let name = if kind == "wide" { "żółw" } else { "zolw" };
        let member = format!("{name}\\{name}.txt");
        let crash = json!({ "name": "crash", "text": "x", "do": "crash" });
        let mut members = vec![file(&member, "text"), crash];
        if kind != "old" {
            members.push(secret);
        }
        let mut content = world.content(&members);
        content["password"] = json!("right");
        let archive = world.write("a.tcx", &content);
        let text = at(&archive, &format!("{name}/{name}.txt"));
        assert_eq!(world.read(&text).unwrap(), "text", "{kind}");
        assert!(world.read(&at(&archive, "crash")).is_err());
        assert_eq!(world.read(&text).unwrap(), "text", "{kind}");
        if kind != "old" {
            let secret = at(&archive, "secret");
            let error = world.read(&secret).unwrap_err();
            assert!(error.password().is_some_and(|error| !error.wrong));
            let cancel = CancelToken::default();
            let check = |text| {
                let password = Password::new(text);
                world.vfs.check_password(&archive, &password, &cancel)
            };
            assert!(check("left").is_err());
            check("right").unwrap();
            assert_eq!(world.read(&secret).unwrap(), "hidden");
        }
    }
}

#[test]
fn archives_can_have_any_path() {
    if !has_wine() {
        return;
    }
    let world = World::new("wide");
    let long = "ż".repeat(120);
    let paths = [
        "Żółw 1/ąę.tcx",
        "日本.tcx",
        "back\\slash.tcx",
        "12:30.tcx",
        "folder./a.tcx",
        "folder /a.tcx",
        "what?*.tcx",
        "<\"a|b\">.tcx",
        "line\nbreak.tcx",
        "con.tcx",
        "nul/a.tcx",
        &format!("{long}/{long}/{long}/a.tcx"),
        // Different files, although not for Windows.
        "case.tcx",
        "CASE.tcx",
    ];
    for path in paths {
        let folder = world.root.join(path).parent().unwrap().to_owned();
        fs::create_dir_all(folder).unwrap();
        let archive = world.archive(path, &[file("name", path)]);
        assert_eq!(world.names(&at(&archive, "")), ["name"], "{path}");
        assert_eq!(world.read(&at(&archive, "name")).unwrap(), path);
    }
    // One that is not UTF-8 at all: lcmd makes a copy.
    let name = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"a\xff.tcx");
    let path = world.root.join(name);
    fs::write(&path, world.content(&[file("name", "x")]).to_string()).unwrap();
    let archive = Location::local(path);
    assert_eq!(world.read(&at(&archive, "name")).unwrap(), "x");
}

#[test]
fn a_dialog_never_appears() {
    if !has_wine() {
        return;
    }
    // There is an X server in the container.
    assert!(std::env::var_os("DISPLAY").is_some());
    let world = World::new("wide");
    let dialog = json!({ "name": "dialog", "text": "text", "do": "dialog" });
    let archive = world.archive("a.tcx", &[dialog]);
    assert_eq!(world.read(&at(&archive, "dialog")).unwrap(), "text");
    // Not shown, so no button was pressed.
    let log = world.log();
    let button = log.iter().find_map(|line| line.strip_prefix("button "));
    assert!(matches!(button, Some("0" | "-1")), "{log:?}");
}

/// A script that starts Wine after what `lines` does.
fn wine_after(script: &Path, lines: &str) {
    write_script(script, &format!("{lines}\nexec wine \"$@\""));
}

#[test]
fn a_slow_start_is_no_failure() {
    if !has_wine() {
        return;
    }
    let (scripts, _guard) = folder();
    let script = scripts.join("wine");
    let wait = scripts.join("wait");
    wine_after(
        &script,
        &format!("while [ -e '{}' ]; do sleep 0.1; done", wait.display()),
    );
    let more = ["--wine", script.to_str().unwrap()];
    let world = world_with(&library("wide"), &more, |options| {
        options.times.start = Duration::from_secs(3);
        options.times.reply = Duration::from_secs(3);
        options.times.cancel = Duration::from_secs(1);
    });
    let archive = world.archive("a.tcx", &[file("a", "text")]);
    fs::write(&wait, "").unwrap();
    let cancel = CancelToken::default();
    std::thread::scope(|scope| {
        // Cancelled while Wine starts: the process is not ended for that.
        let begin = Instant::now();
        let listing = scope.spawn(|| world.vfs.read_dir(&at(&archive, ""), &cancel, &mut |_| {}));
        std::thread::sleep(Duration::from_millis(1500));
        cancel.cancel();
        assert!(matches!(listing.join().unwrap(), Err(VfsError::Cancelled)));
        assert!(begin.elapsed() < Duration::from_secs(3));

        let reading = scope.spawn(|| world.read(&at(&archive, "a")));
        std::thread::sleep(Duration::from_secs(7));
        assert!(!reading.is_finished());
        fs::remove_file(&wait).unwrap();
        assert_eq!(reading.join().unwrap().unwrap(), "text");
    });
    let status = world.archives.host().status("totalcmd.box");
    assert_eq!(status.last_error, None);
}

#[test]
fn what_is_wrong_with_wine_is_told_until_it_is_right() {
    if !has_wine() {
        return;
    }
    let (scripts, _guard) = folder();
    let script = scripts.join("wine");
    wine_after(&script, "");
    let more = ["--wine", script.to_str().unwrap()];
    let world = world_with(&library("wide"), &more, |_| {});
    let archive = world.archive("a.tcx", &[file("a", "text")]);
    let error = || world.list(&at(&archive, "")).unwrap_err().to_string();

    fs::remove_file(&script).unwrap();
    let missing = error();
    assert!(missing.contains("is not a program"), "{missing}");
    write_script(&script, "exit 3");
    let broken = error();
    assert!(broken.contains("cannot start"), "{broken}");
    // The same process goes on.
    wine_after(&script, "");
    assert_eq!(world.read(&at(&archive, "a")).unwrap(), "text");
}

/// What `install` needs from the environment, with a home folder of its own.
struct Setup {
    root: PathBuf,
    path: PathBuf,
    _guard: Box<dyn Send + Sync>,
}

impl Setup {
    fn new() -> Self {
        let (root, guard) = folder();
        fs::create_dir(root.join("both")).unwrap();
        for (bits, name) in [(64, "Box.WCX64"), (32, "box.wcx")] {
            let library = windows_file(bits, "examples/testwcx_wide.dll");
            fs::copy(library, root.join("both").join(name)).unwrap();
        }
        Self {
            root,
            path: std::env::var_os("PATH").unwrap().into(),
            _guard: guard,
        }
    }

    fn install(&self, more: &[&str]) -> Result<String, String> {
        let plugin = self.root.join("both").join("box.wcx");
        let args = [
            &["install", plugin.to_str().unwrap(), "--suffix", ".x"],
            more,
        ]
        .concat();
        adapter(&args, &[("HOME", &self.root), ("PATH", &self.path)])
    }

    fn data(&self) -> PathBuf {
        self.root.join(".local/share/lcmd")
    }

    /// Which file is started, and the bits of the program for it.
    fn installed(&self) -> (String, u64) {
        let folder = self.data().join("plugins/totalcmd.box");
        let manifest = fs::read_to_string(folder.join("plugin.toml")).unwrap();
        let args = manifest.lines().find(|line| line.starts_with("args"));
        let length = |path: PathBuf| fs::metadata(path).unwrap().len();
        let size = length(folder.join("lcmd-totalcmd.exe"));
        let is_64 = size == length(windows_file(64, "lcmd-totalcmd.exe"));
        (args.unwrap().to_owned(), if is_64 { 64 } else { 32 })
    }
}

#[test]
fn the_version_with_a_program_is_installed() {
    if !has_wine() {
        return;
    }
    let setup = Setup::new();
    let [both, only] = [64, 32].map(|bits| windows_file(bits, "lcmd-totalcmd.exe"));
    let (both, only) = (both.to_str().unwrap(), only.to_str().unwrap());

    let error = setup.install(&[]).unwrap_err();
    for expected in ["64-bit", "x86_64-pc-windows-gnu", "--windows-program"] {
        assert!(error.contains(expected), "{error}");
    }
    let plugin = setup.root.join("both").join("box.wcx");
    let error = setup.install(&["--windows-program", plugin.to_str().unwrap()]);
    let error = error.unwrap_err();
    assert!(error.contains("Wine cannot start"), "{error}");
    let error = setup
        .install(&["--windows-program", "/bin/sh"])
        .unwrap_err();
    assert!(error.contains("not a program for Windows"), "{error}");
    let flatpak = setup.root.join(".var/app/x/data/lcmd/plugins");
    let args = ["--windows-program", both, "--to", flatpak.to_str().unwrap()];
    let error = setup.install(&args).unwrap_err();
    assert!(error.contains("Flatpak"), "{error}");
    assert!(!setup.data().join("plugins").exists() && !flatpak.exists());

    setup.install(&["--windows-program", only]).unwrap();
    let args = "args = [\"serve-wine\", \"plugin/box.wcx\"]".to_owned();
    assert_eq!(setup.installed(), (args, 32));
    let args = ["--windows-program", only, "--windows-program", both];
    setup
        .install(&[&args[..], &["--replace"]].concat())
        .unwrap();
    let args = "args = [\"serve-wine\", \"plugin/Box.WCX64\"]".to_owned();
    assert_eq!(setup.installed(), (args, 64));
}

/// Every link below `folder`.
fn links_below(folder: &Path) -> Vec<PathBuf> {
    let mut links = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_symlink() {
            links.push(entry.path());
        } else if kind.is_dir() {
            links.extend(links_below(&entry.path()));
        }
    }
    links
}

#[test]
fn wine_leaves_the_home_folder_alone() {
    if !has_wine() {
        return;
    }
    let setup = Setup::new();
    fs::create_dir(setup.root.join("Documents")).unwrap();
    let program = windows_file(64, "lcmd-totalcmd.exe");
    let args = ["--windows-program", program.to_str().unwrap()];
    setup.install(&args).unwrap();
    let wine = setup.data().join("wine");
    assert_eq!(
        fs::metadata(&wine).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(wine.join("drive_c/windows/system32").is_dir());

    let mut names: Vec<_> = fs::read_dir(&setup.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [".local", "Documents", "both"]);
    let share = fs::read_dir(setup.root.join(".local/share")).unwrap();
    assert_eq!(share.count(), 1);
    assert_eq!(
        links_below(&wine.join("drive_c").join("users")),
        Vec::<PathBuf>::new()
    );

    // What is there is kept, with what the user has changed in it, unless the start that
    // made it was interrupted.
    let again = [&args[..], &["--replace"]].concat();
    let mine = wine.join("drive_c").join("mine");
    fs::write(&mine, "").unwrap();
    setup.install(&again).unwrap();
    assert!(mine.exists());
    let mark = wine.join("lcmd-unfinished");
    fs::write(&mark, "").unwrap();
    setup.install(&again).unwrap();
    assert!(!mine.exists() && !mark.exists());
    assert!(wine.join("drive_c/windows/system32").is_dir());
}
