//! The `icons/` folder of a skin: an icon theme for interface and file icons.
//!
//! The app does not point the toolkit at the author's folder: it writes the
//! checked files as a theme of its own, with an `index.theme` of its own, so
//! that nothing unchecked is read.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use super::files::Files;
use super::picture::{self, ICON, Kind};
use crate::i18n::{Fill, gettext};

/// The most icons of a skin, their bytes together, and the most names looked
/// at in their folders.
pub const MAX_ICONS: usize = 400;
pub const MAX_ICON_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 2000;
/// Folders below `icons/`, as in `scalable/actions`.
const MAX_FOLDERS_DEEP: usize = 3;
const MAX_INDEX_BYTES: u64 = 64 * 1024;
const MAX_MESSAGES: usize = 8;
/// The folder of the icons that lie directly in `icons/`.
const PLAIN: &str = "plain";

/// A folder of the theme, as `index.theme` describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconDir {
    pub path: String,
    pub size: u16,
    pub min: u16,
    pub max: u16,
    pub scale: u16,
    /// `Fixed`, `Scalable` or `Threshold`.
    pub kind: &'static str,
}

impl IconDir {
    fn scalable(path: String) -> Self {
        Self {
            path,
            size: 48,
            min: 8,
            max: 512,
            scale: 1,
            kind: "Scalable",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct IconFile {
    pub dir: String,
    /// With its extension.
    pub name: String,
    pub data: Arc<[u8]>,
}

impl std::fmt::Debug for IconFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.dir, self.name)
    }
}

impl IconFile {
    fn icon(&self) -> &str {
        self.name
            .rsplit_once('.')
            .map_or(&self.name, |(stem, _)| stem)
    }
}

/// The checked icons of a skin.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IconSet {
    pub dirs: Vec<IconDir>,
    pub files: Vec<IconFile>,
}

impl IconSet {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Whether every icon is a symbolic one of the interface.
    pub fn is_symbolic_only(&self) -> bool {
        self.files.iter().all(|file| {
            let icon = file.icon();
            ["-symbolic", "-symbolic-rtl", "-symbolic-ltr"]
                .iter()
                .any(|suffix| icon.ends_with(suffix))
        })
    }

    /// Lays the icons of a skin on those of its base, numbered `layer`: an
    /// icon of the upper one replaces every file of that name below, also the
    /// ones for one writing direction (`-rtl`, `-ltr`), which would otherwise
    /// be shown instead of it.
    pub(super) fn lay_over(&mut self, over: &Self, layer: usize) {
        let names: BTreeSet<&str> = over.files.iter().map(IconFile::icon).collect();
        self.files.retain(|file| {
            let icon = file.icon();
            let either = icon
                .strip_suffix("-rtl")
                .or_else(|| icon.strip_suffix("-ltr"))
                .unwrap_or(icon);
            !names.contains(icon) && !names.contains(either)
        });
        let prefix = |path: &str| format!("l{layer}/{path}");
        self.dirs.extend(over.dirs.iter().map(|dir| IconDir {
            path: prefix(&dir.path),
            ..dir.clone()
        }));
        self.files.extend(over.files.iter().map(|file| IconFile {
            dir: prefix(&file.dir),
            ..file.clone()
        }));
    }

    /// The `index.theme` of the theme, falling back on `parent`.
    pub fn index(&self, parent: &str) -> String {
        let used: Vec<&IconDir> = self
            .dirs
            .iter()
            .filter(|dir| self.files.iter().any(|file| file.dir == dir.path))
            .collect();
        let names: Vec<&str> = used.iter().map(|dir| dir.path.as_str()).collect();
        let parent: String = parent
            .chars()
            .filter(|c| !c.is_control() && *c != ',')
            .collect();
        let mut index = format!(
            "[Icon Theme]\nName=lcmd skin\nComment=Icons of the skin in use\n\
             Inherits={parent}\nDirectories={}\n",
            names.join(",")
        );
        for dir in used {
            let _ = write!(
                index,
                "\n[{}]\nSize={}\nMinSize={}\nMaxSize={}\nScale={}\nType={}\n",
                dir.path, dir.size, dir.min, dir.max, dir.scale, dir.kind
            );
        }
        index
    }

    /// Writes the theme `name` into `base`.
    pub fn write(&self, base: &Path, name: &str, parent: &str) -> std::io::Result<()> {
        let theme = base.join(name);
        for file in &self.files {
            let folder = theme.join(&file.dir);
            fs::create_dir_all(&folder)?;
            fs::write(folder.join(&file.name), &file.data)?;
        }
        fs::create_dir_all(&theme)?;
        fs::write(theme.join("index.theme"), self.index(parent))
    }
}

/// A name of a file or folder of a theme.
fn is_plain_name(name: &str) -> bool {
    !name.starts_with('.')
        && !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-@".contains(&b))
}

/// The folders and their properties that `index.theme` lists.
fn read_index(text: &str) -> BTreeMap<String, IconDir> {
    let mut groups: BTreeMap<&str, BTreeMap<&str, &str>> = BTreeMap::new();
    let mut group = "";
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name;
        } else if let Some((key, value)) = line.split_once('=') {
            groups
                .entry(group)
                .or_default()
                .insert(key.trim(), value.trim());
        }
    }
    let listed = groups.get("Icon Theme").into_iter().flat_map(|theme| {
        ["Directories", "ScaledDirectories"]
            .into_iter()
            .filter_map(|key| theme.get(key))
            .flat_map(|list| list.split(','))
    });
    listed
        .map(str::trim)
        .filter(|path| path.split('/').all(is_plain_name))
        .filter_map(|path| {
            let keys = groups.get(path)?;
            let number = |key: &str, fallback: u16| {
                keys.get(key)
                    .and_then(|value| value.parse().ok())
                    .filter(|number| (1..=1024).contains(number))
                    .unwrap_or(fallback)
            };
            let size = number("Size", 48);
            let kind = match keys.get("Type") {
                Some(&"Scalable") => "Scalable",
                Some(&"Fixed") => "Fixed",
                _ => "Threshold",
            };
            let dir = IconDir {
                path: path.to_owned(),
                size,
                min: number("MinSize", size),
                max: number("MaxSize", size),
                scale: number("Scale", 1),
                kind,
            };
            Some((path.to_owned(), dir))
        })
        .collect()
}

/// What was read of an `icons/` folder.
#[derive(Default)]
pub(super) struct LoadedIcons {
    pub set: IconSet,
    /// The folders that were looked into, relative to the skin's.
    pub folders: Vec<String>,
    pub messages: Vec<String>,
}

/// Reads and checks the icons of the skin whose files are `files`; `skin` is
/// its name in messages.
pub(super) fn load(files: &Files<'_>, skin: &str) -> LoadedIcons {
    let mut loaded = LoadedIcons::default();
    let index = files
        .read("icons/index.theme", MAX_INDEX_BYTES)
        .ok()
        .filter(|data| data.len() as u64 <= MAX_INDEX_BYTES)
        .and_then(|data| String::from_utf8(data).ok())
        .map(|text| read_index(&text));
    let mut reader = Reader {
        files,
        skin,
        index,
        entries: 0,
        bytes: 0,
        full: false,
        dirs: BTreeSet::new(),
        loaded: &mut loaded,
    };
    reader.folder("", 0);
    let dirs = std::mem::take(&mut reader.dirs);
    let index = reader.index.take().unwrap_or_default();
    loaded.set.dirs = dirs
        .into_iter()
        .map(|path| {
            index
                .get(&path)
                .cloned()
                .unwrap_or_else(|| IconDir::scalable(path))
        })
        .collect();
    loaded
}

struct Reader<'a> {
    files: &'a Files<'a>,
    skin: &'a str,
    /// The folders of `index.theme`, when there is one.
    index: Option<BTreeMap<String, IconDir>>,
    entries: usize,
    bytes: usize,
    full: bool,
    dirs: BTreeSet<String>,
    loaded: &'a mut LoadedIcons,
}

impl Reader<'_> {
    fn folder(&mut self, below: &str, depth: usize) {
        let path = if below.is_empty() {
            "icons".to_owned()
        } else {
            format!("icons/{below}")
        };
        self.loaded.folders.push(path.clone());
        for (name, folder) in self.files.entries(&path, MAX_ENTRIES) {
            self.entries += 1;
            if self.full || self.entries > MAX_ENTRIES {
                self.too_many();
                return;
            }
            if !is_plain_name(&name) {
                continue;
            }
            let child = if below.is_empty() {
                name.clone()
            } else {
                format!("{below}/{name}")
            };
            if folder {
                if depth < MAX_FOLDERS_DEEP {
                    self.folder(&child, depth + 1);
                }
                continue;
            }
            let kind = match name.rsplit_once('.').map(|(_, extension)| extension) {
                Some("svg") => Kind::Svg,
                Some("png") => Kind::Png,
                _ => continue,
            };
            let dir = match (&self.index, below) {
                (Some(index), _) if !index.contains_key(below) => continue,
                (None, "") => PLAIN,
                _ => below,
            };
            self.icon(dir, &name, kind, &format!("{path}/{name}"));
        }
    }

    fn icon(&mut self, dir: &str, name: &str, kind: Kind, path: &str) {
        let checked = self
            .files
            .read(path, ICON.bytes)
            .and_then(|data| picture::check(data, ICON))
            .and_then(|checked| {
                if checked.kind == kind {
                    Ok(checked)
                } else {
                    Err(gettext("its content does not match its name"))
                }
            });
        match checked {
            Ok(checked) => {
                if self.loaded.set.files.len() >= MAX_ICONS
                    || self.bytes + checked.data.len() > MAX_ICON_BYTES
                {
                    self.too_many();
                    return;
                }
                self.bytes += checked.data.len();
                self.dirs.insert(dir.to_owned());
                self.loaded.set.files.push(IconFile {
                    dir: dir.to_owned(),
                    name: name.to_owned(),
                    data: checked.data,
                });
            }
            Err(reason) if self.loaded.messages.len() < MAX_MESSAGES => {
                self.loaded.messages.push(
                    // Translators: {file} is a skin's file, {reason} why it is
                    // refused.
                    gettext("{file} is not used: {reason}.").fill(&[
                        ("file", &format!("{}/{path}", self.skin)),
                        ("reason", &reason),
                    ]),
                );
            }
            Err(_) => {}
        }
    }

    fn too_many(&mut self) {
        if !std::mem::replace(&mut self.full, true) {
            self.loaded.messages.push(
                // Translators: {folder} is a skin's icon folder.
                gettext("{folder} holds too many or too large icons; only some are used.")
                    .fill(&[("folder", &format!("{}/icons", self.skin))]),
            );
        }
    }
}
