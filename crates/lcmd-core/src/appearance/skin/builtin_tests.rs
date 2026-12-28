//! The skins that are part of the program.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::palette::{Accent, derive};
use super::*;

/// The app's resources, read from its source tree.
struct Tree(PathBuf);

impl Tree {
    fn app() -> Self {
        Self(Path::new(env!("CARGO_MANIFEST_DIR")).join("../lcmd-app/resources"))
    }

    fn path(&self, path: &str) -> PathBuf {
        let below = path
            .strip_prefix("/io/github/mrgryzon/lcmd/")
            .expect("a resource of lcmd");
        self.0.join(below)
    }
}

impl Resources for Tree {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        fs::read(self.path(path)).ok()
    }

    fn entries(&self, path: &str) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.path(path)) else {
            return Vec::new();
        };
        entries
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                if entry.path().is_dir() {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .collect()
    }
}

fn load_builtin(id: &str) -> Loaded {
    load(
        id,
        Sources {
            folder: Path::new("/nonexistent"),
            builtins: BUILTINS,
            desktop: &NoDesktopLook,
            resources: &Tree::app(),
        },
    )
}

/// The modes a skin has colours for.
fn modes(skin: &Skin) -> Vec<Mode> {
    skin.only_mode()
        .map_or_else(|| vec![Mode::Light, Mode::Dark], |mode| vec![mode])
}

#[test]
fn the_ids_are_plain_and_stay() {
    let ids: Vec<&str> = BUILTINS.iter().map(|builtin| builtin.id).collect();
    // Stored in the settings.
    assert_eq!(ids, ["ledger", "linen", "blossom", "pixels", "pitch"]);
    for id in &ids {
        assert!(id.bytes().all(|b| b.is_ascii_lowercase()), "{id}");
        assert!(*id != DESKTOP && *id != ADWAITA);
    }
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
}

/// The icons of a skin's `icons/` folder, its sized folders included.
fn pictures_below(folder: &Path) -> usize {
    let Ok(entries) = fs::read_dir(folder) else {
        return 0;
    };
    entries
        .map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pictures_below(&path)
            } else {
                usize::from(path.extension().is_some_and(|e| e == "svg" || e == "png"))
            }
        })
        .sum()
}

#[test]
fn every_built_in_skin_loads_without_messages() {
    for builtin in BUILTINS {
        let id = builtin.id;
        assert!(builtin.toml.len() as u64 <= MAX_TOML_BYTES, "{id}");
        let css = builtin.css.unwrap_or_default();
        assert!(css.len() as u64 <= MAX_CSS_BYTES, "{id}");
        assert!(!css.contains("url(") && !css.contains("@import"), "{id}");
        let (own, messages) = parse(builtin.toml, id);
        assert_eq!(messages, Vec::<String>::new(), "{id}");
        assert!(own.name.is_none() && own.base.is_none(), "{id}");
        let loaded = load_builtin(id);
        assert_eq!(loaded.messages, Vec::<String>::new(), "{id}");
        assert_eq!(loaded.name, builtin.name);
        for mode in [Mode::Light, Mode::Dark] {
            let named = loaded.skin.images.mode(mode).files.len();
            let found = loaded.pictures.keys().filter(|(of, _)| *of == mode).count();
            assert_eq!(found, named, "{id} {mode:?}");
            let palette = derive(&loaded.skin, mode, Accent::Skin);
            assert_eq!(palette.messages, Vec::<String>::new(), "{id} {mode:?}");
        }
        let icons = Tree::app().path(&format!("/io/github/mrgryzon/lcmd/skins/{id}/icons"));
        assert_eq!(loaded.icons.files.len(), pictures_below(&icons), "{id}");
    }
}

#[test]
fn every_file_of_a_skin_is_in_the_resources() {
    fn walk(folder: &Path, below: &str, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{below}/{}", entry.file_name().to_str().unwrap());
            if entry.path().is_dir() {
                walk(&entry.path(), &name, found);
            } else if !name.ends_with("skin.toml") && !name.ends_with("skin.css") {
                found.insert(name);
            }
        }
    }
    let resources = Tree::app().0;
    let mut files = BTreeSet::new();
    walk(&resources.join("skins"), "skins", &mut files);
    let listed: BTreeSet<String> = fs::read_to_string(resources.join("lcmd.gresource.xml"))
        .unwrap()
        .lines()
        .filter_map(|line| line.trim().strip_prefix("<file>")?.strip_suffix("</file>"))
        .filter(|file| file.starts_with("skins/"))
        .map(str::to_owned)
        .collect();
    assert_eq!(files, listed);
}

/// Marked names stay readable under the cursor, which the skins fill with at
/// most a quarter of the accent, and names are so without a picture.
#[test]
fn names_and_marks_are_readable_under_the_cursor() {
    for builtin in BUILTINS {
        let loaded = load_builtin(builtin.id);
        for mode in modes(&loaded.skin) {
            let palette = derive(&loaded.skin, mode, Accent::Skin);
            let view = palette.get("view_bg_color").unwrap();
            let accent = palette.get("accent_bg_color").unwrap();
            let cursor = view.mix(accent, 0.25);
            for name in ["view_fg_color", "mark"] {
                let color = palette.get(name).unwrap();
                assert!(
                    color.is_readable_on(&[view, cursor]),
                    "{} {mode:?} {name}: {:.2} {:.2}",
                    builtin.id,
                    color.contrast(view),
                    color.contrast(cursor)
                );
            }
        }
    }
}

#[test]
fn linen_is_soft_and_pitch_is_black() {
    let linen = load_builtin("linen");
    for mode in [Mode::Light, Mode::Dark] {
        let palette = derive(&linen.skin, mode, Accent::Skin);
        let ratio = palette
            .get("view_fg_color")
            .unwrap()
            .contrast(palette.get("view_bg_color").unwrap());
        // libadwaita's own text has about 12 in light and 16 in dark.
        assert!((4.5..11.5).contains(&ratio), "{mode:?}: {ratio:.2}");
    }
    let pitch = load_builtin("pitch");
    assert_eq!(pitch.skin.only_mode(), Some(Mode::Dark));
    assert!(pitch.pictures.is_empty());
    let palette = derive(&pitch.skin, Mode::Dark, Accent::Skin);
    for surface in ["window_bg_color", "view_bg_color"] {
        assert_eq!(palette.get(surface), Some(Color::BLACK));
    }
    assert_eq!(load_builtin("pixels").skin.only_mode(), Some(Mode::Dark));
}
