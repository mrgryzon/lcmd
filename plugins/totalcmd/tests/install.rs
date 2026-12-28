//! `lcmd-totalcmd install`.

#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lcmd_plugin_host::{Origin, PluginFolder, PluginHost};
use support::files::file_library;
use support::{adapter, example, folder, library};

struct Setup {
    root: PathBuf,
    plugins: PathBuf,
    _guard: Box<dyn Send + Sync>,
}

impl Setup {
    fn new() -> Self {
        let (root, guard) = folder();
        let plugins = root.join("lcmd").join("plugins");
        Self {
            root,
            plugins,
            _guard: guard,
        }
    }

    /// Puts a test plugin at `path`.
    fn plugin(&self, path: &str) -> String {
        self.copy(&library("wide"), path)
    }

    fn copy(&self, from: &Path, path: &str) -> String {
        let path = self.root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::copy(from, &path).unwrap();
        path.to_str().unwrap().to_owned()
    }

    /// Installs into the user's folder; the error when it fails.
    fn install(&self, args: &[&str]) -> Result<(), String> {
        let output = adapter(&[&["install"], args].concat(), &self.root);
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8(output.stderr).unwrap())
        }
    }

    /// The ids of the plugins lcmd finds, all of which must be right.
    fn ids(&self) -> Vec<String> {
        let folders = vec![PluginFolder {
            path: self.plugins.clone(),
            origin: Origin::User,
        }];
        let host = PluginHost::new(lcmd_plugin_host::HostOptions::new(folders, "0"));
        let plugins = host.plugins();
        for plugin in &plugins {
            assert!(plugin.manifest.is_ok(), "{plugin:?}");
        }
        plugins.into_iter().map(|plugin| plugin.id).collect()
    }

    fn manifest(&self, id: &str) -> String {
        std::fs::read_to_string(self.plugins.join(id).join("plugin.toml")).unwrap()
    }
}

#[test]
fn each_plugin_gets_a_folder_and_none_is_overwritten() {
    let setup = Setup::new();
    let plugin = setup.plugin("Box.wcx");
    let error = setup.install(&[&plugin]).unwrap_err();
    assert!(error.contains("--suffix"), "{error}");
    assert!(!setup.plugins.exists());

    setup
        .install(&[&plugin, "--suffix", "BOX", "--suffix", ".b2"])
        .unwrap();
    assert_eq!(setup.ids(), ["totalcmd.box"]);
    let manifest = setup.manifest("totalcmd.box");
    assert!(manifest.contains("[\".b2\", \".box\"]"), "{manifest}");
    let error = setup.install(&[&plugin, "--suffix", ".c"]).unwrap_err();
    assert!(error.contains("--replace"), "{error}");
    assert_eq!(setup.manifest("totalcmd.box"), manifest);

    setup
        .install(&[&plugin, "--suffix", ".c", "--name", "Other box"])
        .unwrap();
    let ids = setup.ids();
    assert_eq!(ids.len(), 2, "{ids:?}");

    // Replaced; what the plugin has saved stays.
    let settings = setup.plugins.join("totalcmd.box").join("settings");
    std::fs::create_dir(&settings).unwrap();
    std::fs::write(settings.join("pkplugin.ini"), "saved").unwrap();
    setup
        .install(&[&plugin, "--suffix", ".c", "--replace"])
        .unwrap();
    assert!(setup.manifest("totalcmd.box").contains("[\".c\"]"));
    assert_eq!(
        std::fs::read_to_string(settings.join("pkplugin.ini")).unwrap(),
        "saved"
    );
    assert_eq!(setup.ids(), ids);
    let folders = std::fs::read_dir(&setup.plugins).unwrap().count();
    assert_eq!(folders, 2, "something was left behind");
}

#[test]
fn a_folder_of_someone_else_is_never_replaced() {
    let setup = Setup::new();
    let plugin = setup.plugin("box.wcx");
    let folder = setup.plugins.join("totalcmd.box");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("plugin.toml"), "mine").unwrap();
    for args in [&[][..], &["--replace"]] {
        let args = [&[plugin.as_str(), "--suffix", ".x"], args].concat();
        assert!(setup.install(&args).is_err());
        assert_eq!(setup.manifest("totalcmd.box"), "mine");
    }
}

#[test]
fn an_unpacked_plugin_is_taken_whole() {
    let setup = Setup::new();
    let plugin = setup.plugin("unpacked/Box.wcx");
    let from = setup.root.join("unpacked");
    std::fs::create_dir(from.join("lang")).unwrap();
    std::fs::write(from.join("lang").join("pl.lng"), "x").unwrap();
    std::fs::write(
        from.join("PluginSt.inf"),
        "[plugininstall]\r\ndescription=Opens boxes\r\ntype=wcx\r\nfile=Box.wcx\r\n\
         defaultextension=box\r\n",
    )
    .unwrap();
    setup.install(&[&plugin]).unwrap();
    assert_eq!(setup.ids(), ["totalcmd.box"]);
    let manifest = setup.manifest("totalcmd.box");
    assert!(manifest.contains("Opens boxes") && manifest.contains("[\".box\"]"));
    let inside = setup.plugins.join("totalcmd.box").join("plugin");
    assert!(inside.join("Box.wcx").is_file());
    assert!(inside.join("lang").join("pl.lng").is_file());

    // The folder itself, and texts nobody can read.
    let inf: &[u8] = b"\r\n\r\n[plugininstall]\r\ndescription=\xd0\xe0\xf1\r\ntype=wcx\r\n\
        file=Box.wcx\r\ndefaultdir=a\\b\r\ndefaultextension=iso,BOX\r\n";
    std::fs::write(from.join("PluginSt.inf"), inf).unwrap();
    let args = ["install", from.to_str().unwrap(), "--replace"];
    let output = adapter(&args, &setup.root);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("always opens .iso") && !text.contains(".box files"),
        "{text}"
    );
    let manifest = setup.manifest("totalcmd.box");
    assert!(manifest.contains("[\".box\", \".iso\"]"), "{manifest}");
    for file in ["../Box.wcx", "a\\Box.wcx", "/Box.wcx", "..", ""] {
        let inf = format!("[plugininstall]\ntype=wcx\nfile={file}\ndefaultextension=x\n");
        std::fs::write(from.join("PluginSt.inf"), inf).unwrap();
        assert!(setup.install(&args[1..]).is_err(), "{file}");
    }

    std::fs::write(from.join("PluginSt.inf"), "[plugininstall]\ntype=wfx\n").unwrap();
    let error = setup.install(&[&plugin, "--replace"]).unwrap_err();
    assert!(error.contains("wfx"), "{error}");
}

#[test]
fn the_file_that_fits_is_chosen() {
    let setup = Setup::new();
    let fitting = setup.plugin("both/Box.WCX64");
    let other = setup.root.join("both").join("box.wcx");
    std::fs::write(&other, OTHER).unwrap();
    let other = other.to_str().unwrap();
    setup.install(&[other, "--suffix", ".x"]).unwrap();
    assert!(setup.manifest("totalcmd.box").contains("plugin/Box.WCX64"));

    std::fs::remove_file(fitting).unwrap();
    let error = setup.install(&[other, "--suffix", ".x", "--replace"]);
    let expected = if cfg!(windows) { "32-bit" } else { "Windows" };
    assert!(error.unwrap_err().contains(expected));
}

/// The start of a program library for 32-bit Windows.
const OTHER: &[u8] = b"MZ\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
    \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x40\0\0\0PE\0\0\x4c\x01";

/// The start of a program library for 64-bit Windows.
#[cfg(unix)]
fn other_64() -> Vec<u8> {
    [&OTHER[..OTHER.len() - 2], b"\x64\x86"].concat()
}

#[cfg(unix)]
#[test]
fn a_plugin_for_windows_needs_two_programs() {
    let setup = Setup::new();
    let plugin = setup.root.join("box.wcx");
    std::fs::write(&plugin, OTHER).unwrap();
    let program = setup.root.join("program.exe");
    let args = [
        plugin.to_str().unwrap(),
        "--suffix",
        ".x",
        "--windows-program",
        program.to_str().unwrap(),
    ];
    // The one there is has other bits.
    std::fs::write(&program, other_64()).unwrap();
    for args in [&args[..], &args[..3]] {
        let error = setup.install(args).unwrap_err();
        assert!(error.contains("32-bit plugin for Windows"), "{error}");
        assert!(error.contains("lcmd-totalcmd32.exe"), "{error}");
    }
    // Then Wine.
    std::fs::write(&program, OTHER).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_lcmd-totalcmd"))
        .arg("install")
        .args(args)
        .env("XDG_DATA_HOME", &setup.root)
        .env("PATH", setup.root.join("nothing"))
        .output()
        .unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success() && error.contains("needs Wine, which is not installed"));
    assert!(!setup.root.join("lcmd").exists());
}

#[test]
fn only_plugins_of_this_system_are_installed() {
    let setup = Setup::new();
    let write = |name: &str, bytes: &[u8]| {
        let path = setup.root.join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_owned()
    };
    for (name, bytes, expected) in [
        (
            "a.wcx",
            OTHER,
            if cfg!(windows) { "32-bit" } else { "Windows" },
        ),
        ("b.wcx", b"text", "not a plugin"),
        ("c.wfx", b"", "not a plugin"),
        ("d.zip", b"PK", "neither a packer plugin"),
        ("e.wdx", b"", "not a plugin"),
    ] {
        let path = write(name, bytes);
        let error = setup.install(&[&path, "--suffix", ".x"]).unwrap_err();
        assert!(error.contains(expected), "{name}: {error}");
    }
    let missing = setup.root.join("missing.wcx");
    assert!(
        setup
            .install(&[missing.to_str().unwrap(), "--suffix", ".x"])
            .is_err()
    );
    let plugin = setup.plugin("box.wcx");
    for suffix in ["a/b", "", "."] {
        assert!(setup.install(&[&plugin, "--suffix", suffix]).is_err());
    }
    assert!(!Path::new(&setup.plugins).exists());
}

#[test]
fn a_file_system_plugin_is_known_by_its_functions() {
    let setup = Setup::new();
    let plugin = setup.copy(&file_library("ansi"), "Files.wfx");
    let error = setup.install(&[&plugin, "--suffix", ".x"]).unwrap_err();
    assert!(error.contains("--suffix has no use"), "{error}");
    setup.install(&[&plugin]).unwrap();
    assert_eq!(setup.ids(), ["totalcmd.files"]);
    let all = "[\"write\", \"create_folder\", \"remove\", \"remove_folder\", \"rename\", \"move\", \
               \"copy\", \"set_modified\"]";
    for expected in ["kind = \"filesystem\"", "requests = \"one\"", all] {
        let manifest = setup.manifest("totalcmd.files");
        assert!(manifest.contains(expected), "{manifest}");
    }

    // The name says something else than the functions.
    let plugin = setup.copy(&file_library("basic"), "other/Basic.wcx");
    let output = adapter(&["install", &plugin], &setup.root);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("cannot rename"), "{text}");
    let manifest = setup.manifest("totalcmd.basic");
    assert!(
        manifest.contains("[\"write\", \"atomic_write\","),
        "{manifest}"
    );
    let packer = setup.plugin("third/Box.wfx");
    let error = setup.install(&[&packer]).unwrap_err();
    assert!(error.contains("--suffix"), "{error}");

    // An unpacked plugin, given as its folder.
    let folder = setup.root.join("unpacked");
    setup.copy(&file_library("wide"), "unpacked/Net.wfx");
    let inf = |kind: &str| {
        let text =
            format!("[plugininstall]\r\ndescription=A net\r\ntype={kind}\r\nfile=Net.wfx\r\n");
        std::fs::write(folder.join("pluginst.inf"), text).unwrap();
    };
    inf("wcx");
    let folder = folder.to_str().unwrap();
    let error = setup.install(&[folder]).unwrap_err();
    assert!(error.contains("says that this is a wcx plugin"), "{error}");
    inf("wfx");
    setup.install(&[folder]).unwrap();
    assert!(setup.manifest("totalcmd.net").contains("A net"));
}

#[test]
fn a_packer_plugin_is_asked_what_it_can_write() {
    let setup = Setup::new();
    for (kind, expected) in [
        (
            "wide",
            "can = [\"create\", \"add\", \"delete\"]\nencrypts = true\n",
        ),
        ("single", "can = [\"create\"]\nencrypts = false\n"),
        ("old", "ordered = true\n"),
    ] {
        let plugin = setup.copy(&library(kind), &format!("{kind}.wcx"));
        let output = adapter(&["install", &plugin, "--suffix", ".x"], &setup.root);
        let text = String::from_utf8(output.stdout).unwrap();
        // One without functions for writing is not run.
        assert_eq!(text.contains("run once"), kind != "old", "{text}");
        let manifest = setup.manifest(&format!("totalcmd.{kind}"));
        assert!(manifest.ends_with(expected), "{manifest}");
    }
}

#[test]
fn a_content_plugin_is_asked_for_its_fields() {
    let setup = Setup::new();
    // Known by its functions.
    let plugin = setup.copy(&example("testwdx_wide"), "Facts.wcx");
    let error = setup.install(&[&plugin, "--suffix", ".x"]).unwrap_err();
    assert!(error.contains("--suffix has no use"), "{error}");
    assert!(!setup.plugins.exists());
    let output = adapter(&["install", &plugin], &setup.root);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("run once"), "{text}");
    assert_eq!(setup.ids(), ["totalcmd.facts"]);
    let folder = setup.plugins.join("totalcmd.facts");
    let names = || -> BTreeSet<String> {
        let entries = std::fs::read_dir(&folder).unwrap();
        entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    // Nothing is left of the question.
    assert_eq!(names().len(), 3, "{:?}", names());

    // It reads its settings, and goes wrong as they say.
    let good = setup.manifest("totalcmd.facts");
    let settings = folder.join("settings");
    std::fs::create_dir(&settings).unwrap();
    let limit = ["--time-limit", "3"];
    for (wish, expected) in [
        ("crash", "has crashed"),
        ("hang", "within 3 seconds"),
        ("none", "has none that lcmd can show"),
    ] {
        std::fs::write(settings.join("contplug.ini"), wish).unwrap();
        let more = if wish == "hang" { &limit[..] } else { &[] };
        let args = [&[plugin.as_str(), "--replace"], more].concat();
        let error = setup.install(&args).unwrap_err();
        assert!(error.contains(expected), "{wish}: {error}");
        // The old version stays.
        assert_eq!(setup.manifest("totalcmd.facts"), good);
        let left = std::fs::read_dir(&setup.plugins).unwrap().count();
        assert_eq!(left, 1, "{wish}");
    }
    for (wish, expected) in [
        ("many", "id = \"same-a-2\""),
        // Names without an end.
        ("full", ""),
        ("nonsense", "all = true"),
    ] {
        std::fs::write(settings.join("contplug.ini"), wish).unwrap();
        let output = adapter(&["install", &plugin, "--replace"], &setup.root);
        assert!(output.status.success(), "{wish}: {output:?}");
        assert_eq!(setup.ids(), ["totalcmd.facts"]);
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.contains("are left out"), wish == "many", "{text}");
        let manifest = setup.manifest("totalcmd.facts");
        let is_right = match wish {
            "full" => manifest.contains(&format!("label = \"{}\"", "x".repeat(100))),
            _ => manifest.contains(expected),
        };
        assert!(is_right, "{wish}: {manifest}");
    }
}

#[test]
fn the_plugin_can_be_in_a_folder_of_the_package() {
    let setup = Setup::new();
    let folder = setup.root.join("unpacked");
    setup.copy(&file_library("wide"), "unpacked/Output/bin/Net.wfx");
    std::fs::write(folder.join("Output").join("helper.dll"), "x").unwrap();
    setup.copy(&file_library("wide"), "Out.wfx");
    let install = |file: &str, more: &[&str]| {
        let text = format!("[plugininstall]\r\ntype=wfx\r\nfile={file}\r\n");
        std::fs::write(folder.join("pluginst.inf"), text).unwrap();
        setup.install(&[&[folder.to_str().unwrap()], more].concat())
    };
    for file in [
        "..\\Out.wfx",
        "Output\\..\\..\\Out.wfx",
        "Output/bin/..",
        "\\Out.wfx",
        "C:\\Out.wfx",
        "C:Net.wfx",
        "none\\Net.wfx",
        "Output\\\\bin\\Net.wfx",
        "Output\\bin\\",
    ] {
        let error = install(file, &[]).unwrap_err();
        assert!(error.contains("is not the name of a file"), "{error}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&setup.root, folder.join("link")).unwrap();
        let error = install("link\\Out.wfx", &[]).unwrap_err();
        assert!(error.contains("is not the name of a file"), "{error}");
        std::fs::remove_file(folder.join("link")).unwrap();
    }
    assert!(!setup.plugins.exists());

    // Folders are written in any case.
    install("output\\BIN\\Net.wfx", &[]).unwrap();
    assert_eq!(setup.ids(), ["totalcmd.net"]);
    let manifest = setup.manifest("totalcmd.net");
    assert!(manifest.contains("plugin/Output/bin/Net.wfx"), "{manifest}");
    let installed = setup.plugins.join("totalcmd.net").join("plugin");
    assert!(installed.join("Output").join("helper.dll").is_file());
}

#[test]
fn a_package_can_have_more_plugins_than_it_names() {
    let setup = Setup::new();
    let content = setup.copy(&example("testwdx_wide"), "unpacked/Show.wdx");
    let packer = setup.plugin("unpacked/Show.wcx");
    let folder = setup.root.join("unpacked");
    std::fs::write(folder.join("Show.dll"), "x").unwrap();
    let inf = |kind: &str, file: &str| {
        let text = format!(
            "[plugininstall]\r\ndescription=The viewer\r\ntype={kind}\r\nfile={file}\r\n\
             defaultextension=abc\r\n"
        );
        std::fs::write(folder.join("pluginst.inf"), text).unwrap();
    };
    inf("wlx", "Show.wlx");
    let error = setup.install(&[folder.to_str().unwrap()]).unwrap_err();
    assert!(error.contains("Show.wlx is neither"), "{error}");
    setup.install(&[&content]).unwrap();
    let manifest = setup.manifest("totalcmd.show");
    assert!(manifest.contains("\"metadata\"") && !manifest.contains("The viewer"));
    // What it needs came along.
    let installed = setup.plugins.join("totalcmd.show").join("plugin");
    assert!(installed.join("Show.dll").is_file());
    // Nor are the endings those of this one.
    let more = ["--name", "Pack"];
    let error = setup.install(&[&[packer.as_str()], &more[..]].concat());
    assert!(error.unwrap_err().contains("--suffix"));
    let args = [packer.as_str(), "--suffix", ".x", "--name", "Pack"];
    setup.install(&args).unwrap();

    // What is said about the plugin itself still has to be right.
    inf("wlx", "SHOW.WDX");
    let error = setup.install(&[&content, "--replace"]).unwrap_err();
    assert!(error.contains("says that this is a wlx plugin"), "{error}");
}
