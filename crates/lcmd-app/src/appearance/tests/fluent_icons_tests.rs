//! The Fluent icons of the Windows 11 look: the files, their table and what
//! the look gives. No display is needed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcmd_core::appearance::skin::desktop::Environment;
use lcmd_core::appearance::skin::desktop::windows::{Registry, Values};
use lcmd_core::appearance::skin::{self, DESKTOP, Loaded, Sources, picture};

use crate::appearance::kept_icons::INTERFACE;
use crate::appearance::skins::Embedded;

/// The interface icons without a Fluent one, which stay Adwaita's.
const LEFT_OUT: &[&str] = &[
    // The sidebar icon of Preferences > Plugins: no file for it here yet.
    "application-x-addon-symbolic",
    // The "I" and "O" of GTK's switches, which Windows' switches do not have.
    "switch-off-symbolic",
    "switch-on-symbolic",
    // The calendar button of a plugin's date field: no file for it here yet.
    "x-office-calendar-symbolic",
];

/// A `skins` folder of one test, removed after it.
struct Skins(PathBuf);

impl Skins {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lcmd-fluent-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Skins {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/fluent")
}

fn files() -> BTreeSet<String> {
    std::fs::read_dir(folder().join("icons"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn every_fluent_file_replaces_an_interface_icon_and_is_in_the_table() {
    let readme = std::fs::read_to_string(folder().join("README.md")).unwrap();
    let table: BTreeSet<String> = readme
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .map(|line| {
            let (file, rest) = line.split_once('`').unwrap();
            assert!(rest.contains("`ic_fluent_"), "{line}");
            file.to_owned()
        })
        .collect();
    assert_eq!(table, files());

    let mut mapped = BTreeSet::new();
    let mut mirrored = BTreeSet::new();
    for file in &table {
        let stem = file.strip_suffix(".svg").unwrap();
        match stem.strip_suffix("-rtl") {
            Some(name) => mirrored.insert(name.to_owned()),
            None => mapped.insert(stem.to_owned()),
        };
    }
    assert!(mirrored.is_subset(&mapped), "{mirrored:?}");
    for name in &mapped {
        assert!(INTERFACE.contains(&name.as_str()), "{name} is not shown");
    }
    let unmapped: BTreeSet<&str> = INTERFACE
        .iter()
        .copied()
        .filter(|name| !mapped.contains(*name))
        .collect();
    assert_eq!(unmapped, LEFT_OUT.iter().copied().collect());
}

#[test]
fn every_fluent_file_passes_the_checks_of_skin_pictures() {
    for name in files() {
        assert!(
            name.ends_with("-symbolic.svg") || name.ends_with("-symbolic-rtl.svg"),
            "{name} would not be recoloured"
        );
        let data = std::fs::read(folder().join("icons").join(&name)).unwrap();
        let checked = picture::check(data, picture::ICON);
        assert!(checked.is_ok(), "{name}: {:?}", checked.err());
    }
}

#[derive(Debug)]
struct Windows(u32);

impl Registry for Windows {
    fn values(&self) -> Values {
        Values {
            palette: None,
            build: Some(self.0),
        }
    }
}

fn load(choice: &str, build: Option<u32>, skins: &Path) -> Loaded {
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let environment = Environment {
        registry: build.map(|build| Arc::new(Windows(build)) as Arc<dyn Registry>),
        ..Environment::default()
    };
    skin::load(
        choice,
        Sources {
            folder: skins,
            builtins: skin::BUILTINS,
            desktop: &environment,
            resources: &Embedded,
        },
    )
}

fn names(loaded: &Loaded) -> BTreeSet<String> {
    loaded
        .icons
        .files
        .iter()
        .map(|file| file.name.clone())
        .collect()
}

#[test]
fn only_following_windows_11_brings_the_fluent_icons() {
    let skins = Skins::new("others");
    let loaded = load(DESKTOP, Some(26100), skins.path());
    assert!(loaded.messages.is_empty(), "{:?}", loaded.messages);
    assert_eq!(names(&loaded), files());
    assert!(loaded.icons.is_symbolic_only());
    // Windows 10, no Windows at all, and another skin on Windows 11.
    for (choice, build) in [
        (DESKTOP, Some(19045)),
        (DESKTOP, None),
        ("adwaita", Some(26100)),
        ("ledger", Some(26100)),
    ] {
        let others = names(&load(choice, build, skins.path()));
        assert!(
            !others.iter().any(|name| name.ends_with("-symbolic.svg")),
            "{choice} {build:?}: {others:?}"
        );
    }
}

#[test]
fn a_skin_based_on_the_desktop_gets_them_and_may_replace_them() {
    let skins = Skins::new("based");
    for (name, toml) in [
        ("own", "base = \"desktop\"\n"),
        (
            "themed",
            "base = \"desktop\"\n[icon_themes]\ninterface = \"Adwaita\"\n",
        ),
    ] {
        std::fs::create_dir(skins.path().join(name)).unwrap();
        std::fs::write(skins.path().join(name).join("skin.toml"), toml).unwrap();
    }
    let icons = skins.path().join("own/icons");
    std::fs::create_dir(&icons).unwrap();
    let own = "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'/>";
    std::fs::write(icons.join("go-next-symbolic.svg"), own).unwrap();

    let loaded = load("own", Some(26100), skins.path());
    assert!(loaded.messages.is_empty(), "{:?}", loaded.messages);
    let next: Vec<_> = loaded
        .icons
        .files
        .iter()
        .filter(|file| file.name.starts_with("go-next-"))
        .collect();
    // Its own only: not Windows' one for right-to-left beside it.
    assert_eq!(next.len(), 1, "{next:?}");
    assert_eq!(next[0].data.as_ref(), own.as_bytes());
    assert!(names(&loaded).contains("go-home-symbolic.svg"));
    // A skin that names an icon theme gets that theme.
    assert!(load("themed", Some(26100), skins.path()).icons.is_empty());
}
