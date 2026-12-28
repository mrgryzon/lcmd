use super::*;
use lcmd_plugin_host::{Origin, PluginFolder, find_plugins};
use std::io::Read as _;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A folder that is removed at the end, with spaces in its name.
struct Temporary(PathBuf);

impl Temporary {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("lcmd dist plugins {name} {}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unpack(archive: &Path, into: &Path) -> Vec<String> {
    let mut zip = zip::ZipArchive::new(fs::File::open(archive).unwrap()).unwrap();
    let mut names = Vec::new();
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).unwrap();
        assert_eq!(file.last_modified(), Some(zip::DateTime::default()));
        names.push(file.name().unwrap().into_owned());
        let path = into.join(file.enclosed_name().unwrap());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut data = Vec::new();
        file.read_to_end(&mut data).unwrap();
        fs::write(path, data).unwrap();
    }
    names
}

#[test]
fn the_plugins_of_the_sources_agree_on_versions_and_protocol() {
    check_plugins(&workspace()).unwrap();
}

#[test]
fn versions_are_compared() {
    let manifest = manifest(&workspace().join("plugins/examples/imap-python")).unwrap();
    let version = manifest.version.clone();
    assert!(same_version(&manifest, std::slice::from_ref(&version)).is_ok());
    assert!(same_version(&manifest, &[version, "0.0".to_owned()]).is_err());
    assert!(same_version(&manifest, &[]).is_err());
    assert_eq!(
        python_versions("    version = \"1.2\"\nPROTOCOL = 1\n"),
        ["1.2"]
    );
    assert_eq!(
        rust_versions("Info::new(\"a.b\", \"2.0\", &[])", "a.b"),
        ["2.0"]
    );
    let lock = "[[package]]\nname = \"x\"\nversion = \"3.0.0\"\n";
    assert_eq!(lock_version(lock, "x").unwrap(), "3.0.0");
    assert!(lock_version(lock, "y").is_err());
}

#[test]
fn unpacking_the_archives_installs_every_plugin() {
    let root = workspace();
    let temporary = Temporary::new("install");
    let (dist, again, plugins) = (
        temporary.0.join("dist"),
        temporary.0.join("again"),
        temporary.0.join("plugin folder"),
    );
    fs::create_dir(&dist).unwrap();
    fs::create_dir(&again).unwrap();
    write_portable(&root, &dist).unwrap();
    write_portable(&root, &again).unwrap();

    let mut archives: Vec<_> = fs::read_dir(&dist)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    archives.sort();
    let imap = manifest(&root.join(PYTHON_EXAMPLES).join(IMAP)).unwrap();
    assert_eq!(
        archives,
        [
            format!("lcmd-plugin-examples-{VERSION}.zip"),
            format!("lcmd-plugin-imap-{}.zip", imap.version),
        ]
    );
    let mut names = Vec::new();
    for archive in &archives {
        // Reproducible.
        assert_eq!(
            fs::read(dist.join(archive)).unwrap(),
            fs::read(again.join(archive)).unwrap()
        );
        let inside = unpack(&dist.join(archive), &plugins);
        assert!(inside.is_sorted(), "{inside:?}");
        names.extend(inside);
    }
    assert!(
        !names
            .iter()
            .any(|name| name.contains("__pycache__") || name.contains(".pyc")),
        "{names:?}"
    );

    let found = find_plugins(&[PluginFolder {
        path: plugins.clone(),
        origin: Origin::User,
    }]);
    let ids: Vec<&str> = found.iter().map(|plugin| plugin.id.as_str()).collect();
    let expected = examples(&root).unwrap();
    let expected: Vec<&str> = expected
        .iter()
        .map(|example| example.manifest.id.as_str())
        .collect();
    assert_eq!(ids, expected);
    for plugin in &found {
        let manifest = plugin.manifest.as_ref().unwrap();
        let program = manifest.program_on(false).unwrap();
        assert!(plugin.folder.join(&program.file).is_file(), "{}", plugin.id);
        for file in ["README.md", "LICENSE", "lcmd_plugin.py"] {
            assert!(plugin.folder.join(file).is_file(), "{} {file}", plugin.id);
        }
        // Everything the program imports came along.
        #[cfg(unix)]
        {
            let module = program.file.trim_end_matches(".py");
            let status = Command::new("python3")
                .args(["-I", "-B", "-c"])
                .arg("import sys; sys.path.insert(0, sys.argv[1]); __import__(sys.argv[2])")
                .arg(&plugin.folder)
                .arg(module)
                .status()
                .unwrap();
            assert!(status.success(), "{}", plugin.id);
        }
    }
}

/// The archive of the Total Commander plugin, from stand-ins for the built programs.
#[test]
fn the_total_commander_archive_keeps_its_programs_runnable() {
    let root = workspace();
    let temporary = Temporary::new("totalcmd");
    let program = temporary.0.join("program");
    fs::write(&program, "#!/bin/sh\n").unwrap();
    let programs = BTreeMap::from([("lcmd-totalcmd", program.clone())]);
    write_totalcmd(
        &root,
        &temporary.0,
        "linux",
        &programs,
        "the notices\n".to_owned(),
        Some(&program),
    )
    .unwrap();
    let version = totalcmd_version(&root).unwrap();
    let archive = temporary
        .0
        .join(format!("lcmd-plugin-totalcmd-{version}-linux-x86_64.zip"));
    let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    let names: Vec<String> = zip
        .file_names()
        .map(|name| name.unwrap().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "LICENSE",
            "MINGW_W64_COPYRIGHT.txt",
            "README.md",
            "THIRD_PARTY_LICENSES.txt",
            "lcmd-totalcmd"
        ]
        .map(|name| format!("{TOTALCMD_FOLDER}/{name}"))
    );
    let binary = zip
        .by_name(&format!("{TOTALCMD_FOLDER}/lcmd-totalcmd"))
        .unwrap();
    assert_eq!(binary.unix_mode().map(|mode| mode & 0o777), Some(0o755));
    drop(binary);
    let mut notices = String::new();
    zip.by_name(&format!("{TOTALCMD_FOLDER}/THIRD_PARTY_LICENSES.txt"))
        .unwrap()
        .read_to_string(&mut notices)
        .unwrap();
    assert_eq!(notices, "the notices\n");
}
