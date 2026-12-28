//! Finding a skin by its name, and the chain of its `base` skins.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use super::desktop::{Desktop, Watched};
use super::files::Files;
use super::images::{Placed, Slot};
use super::{
    Builtin, DesktopLook, IconSet, Mode, Resources, Skin, icons, parse, picture, sanitize,
};
use crate::i18n::{Fill, gettext};

/// The value of the setting that follows the desktop.
pub const DESKTOP: &str = "desktop";
/// The value of the setting for plain libadwaita.
pub const ADWAITA: &str = "adwaita";
/// The folder of the custom skins, in the configuration folder.
pub const FOLDER: &str = "skins";

pub const MAX_TOML_BYTES: u64 = 64 * 1024;
pub const MAX_CSS_BYTES: u64 = 256 * 1024;
/// The longest chain of `base` skins, the chosen one included.
pub const MAX_DEPTH: usize = 8;

/// Where skins come from.
#[derive(Clone, Copy)]
pub struct Sources<'a> {
    /// The `skins` folder.
    pub folder: &'a Path,
    pub builtins: &'a [Builtin],
    pub desktop: &'a dyn DesktopLook,
    /// The files of the built-in skins.
    pub resources: &'a dyn Resources,
}

/// A skin with its bases merged into it.
#[derive(Debug, Default, PartialEq)]
pub struct Loaded {
    pub name: String,
    pub skin: Skin,
    /// The accepted style sheets, the base's first.
    pub style_sheets: Vec<String>,
    pub messages: Vec<String>,
    /// The folders whose changes change the skin.
    pub watch: Vec<PathBuf>,
    /// The files of the desktop whose changes change the skin.
    pub desktop_watch: Vec<Watched>,
    /// The desktop whose look is in the skin.
    pub desktop: Option<Desktop>,
    /// The pictures of `[images]` that passed the checks.
    pub pictures: BTreeMap<(Mode, Slot), Placed>,
    pub icons: IconSet,
}

/// Loads the skin chosen by the setting. Never fails: what cannot be read is
/// left out with a message.
pub fn load(choice: &str, sources: Sources<'_>) -> Loaded {
    let mut loaded = Loaded {
        name: choice.to_owned(),
        ..Loaded::default()
    };
    let mut seen = Vec::new();
    // Chosen first; merged from the last base upwards.
    let mut layers = Vec::new();
    let mut next = Some(choice.to_owned());
    while let Some(name) = next.take() {
        if seen.contains(&name) {
            loaded.messages.push(
                // Translators: {name} is a skin that is its own base through
                // other skins.
                gettext("The skins based on each other form a loop at \u{201c}{name}\u{201d}.")
                    .fill(&[("name", &name)]),
            );
            break;
        }
        if seen.len() >= MAX_DEPTH {
            loaded.messages.push(
                // Translators: {count} is the largest number of skins based on
                // each other.
                gettext("More than {count} skins are based on each other.")
                    .fill(&[("count", &MAX_DEPTH)]),
            );
            break;
        }
        seen.push(name.clone());
        let Some(layer) = layer(&name, sources, &mut loaded) else {
            loaded.messages.push(
                // Translators: {name} is the name of a skin.
                gettext("No skin named \u{201c}{name}\u{201d} was found.").fill(&[("name", &name)]),
            );
            break;
        };
        if layers.is_empty()
            && let Some(title) = &layer.skin.name
        {
            loaded.name.clone_from(title);
        }
        next.clone_from(&layer.skin.base);
        layers.push(layer);
    }
    // The desktop's icons give way to the icon theme a skin based on the
    // desktop names.
    if layers
        .iter()
        .any(|layer| layer.skin.icon_themes.interface.is_some())
    {
        for layer in layers.iter_mut().filter(|layer| layer.desktop) {
            layer.icons = IconSet::default();
        }
    }
    for (number, layer) in layers.into_iter().rev().enumerate() {
        loaded.skin.apply(&layer.skin);
        loaded.style_sheets.extend(layer.css);
        loaded.pictures.extend(layer.pictures);
        loaded.icons.lay_over(&layer.icons, number);
    }
    // The messages quote the files of the skin.
    for message in &mut loaded.messages {
        *message = super::shown(message, usize::MAX);
    }
    loaded
}

/// The skin in the folder `name` of `folder` by itself, without its base: what
/// a skin that is not installed yet holds, and what is wrong with it.
pub(super) fn load_own(name: &str, folder: &Path) -> Loaded {
    let sources = Sources {
        folder,
        builtins: &[],
        desktop: &super::NoDesktopLook,
        resources: &super::NoResources,
    };
    let mut loaded = Loaded {
        name: name.to_owned(),
        ..Loaded::default()
    };
    if let Some(layer) = layer(name, sources, &mut loaded) {
        loaded.skin = layer.skin;
        loaded.style_sheets.extend(layer.css);
        loaded.pictures = layer.pictures;
        loaded.icons = layer.icons;
    }
    loaded
}

/// One skin of the chain.
#[derive(Default)]
struct Layer {
    skin: Skin,
    css: Option<String>,
    pictures: BTreeMap<(Mode, Slot), Placed>,
    icons: IconSet,
    /// The layer of the desktop's look.
    desktop: bool,
}

/// The skin of that name; `None` when there is none.
fn layer(name: &str, sources: Sources<'_>, loaded: &mut Loaded) -> Option<Layer> {
    match name {
        ADWAITA => return Some(Layer::default()),
        DESKTOP => {
            let look = sources.desktop.look();
            loaded.messages.extend(look.messages);
            loaded.desktop_watch = look.watch;
            loaded.desktop = look.source.filter(|_| look.skin.is_some());
            let mut layer = Layer {
                skin: look.skin.unwrap_or_default(),
                desktop: true,
                ..Layer::default()
            };
            if let Some(prefix) = look.icons {
                let files = Files::Resources(sources.resources, prefix);
                let icons = icons::load(&files, DESKTOP);
                layer.icons = icons.set;
                loaded.messages.extend(icons.messages);
            }
            return Some(layer);
        }
        _ => {}
    }
    if let Some(builtin) = sources.builtins.iter().find(|builtin| builtin.id == name) {
        let (mut skin, messages) = parse::parse(builtin.toml, builtin.id);
        loaded.messages.extend(messages);
        skin.name = Some(gettext(builtin.name));
        let files = builtin.resources.map_or(Files::Nothing, |prefix| {
            Files::Resources(sources.resources, prefix)
        });
        let mut layer = Layer {
            skin,
            css: builtin.css.map(str::to_owned),
            ..Layer::default()
        };
        read_pictures(&mut layer, &files, builtin.id, loaded);
        return Some(layer);
    }
    if !is_folder_name(name) {
        return None;
    }
    let folder = sources.folder.join(name);
    if !folder.is_dir() {
        return None;
    }
    loaded.watch.push(folder.clone());
    let mut layer = Layer::default();
    let shown = |file: &str| format!("{name}/{file}");
    match read(
        &folder.join("skin.toml"),
        &shown("skin.toml"),
        MAX_TOML_BYTES,
    ) {
        Ok(Some(text)) => {
            let messages;
            (layer.skin, messages) = parse::parse(&text, &shown("skin.toml"));
            loaded.messages.extend(messages);
        }
        Ok(None) => {}
        Err(message) => loaded.messages.push(message),
    }
    layer.css = match read(&folder.join("skin.css"), &shown("skin.css"), MAX_CSS_BYTES) {
        Ok(Some(text)) => {
            let checked = sanitize::check(&text, &folder).and_then(|checked| {
                check_css_pictures(&checked.files)?;
                Ok(checked)
            });
            match checked {
                Ok(checked) => {
                    loaded.watch.extend(
                        checked
                            .files
                            .iter()
                            .filter_map(|file| file.parent().map(Path::to_path_buf)),
                    );
                    Some(checked.css)
                }
                Err(reason) => {
                    loaded.messages.push(
                        // Translators: {file} is a skin's style sheet, {reason}
                        // why it is refused.
                        gettext("{file} is not used: {reason}.")
                            .fill(&[("file", &shown("skin.css")), ("reason", &reason)]),
                    );
                    None
                }
            }
        }
        Ok(None) => None,
        Err(message) => {
            loaded.messages.push(message);
            None
        }
    };
    if let Ok(root) = folder.canonicalize() {
        let files = Files::Folder(root);
        read_pictures(&mut layer, &files, name, loaded);
    }
    layer.skin.name.get_or_insert_with(|| name.to_owned());
    Some(layer)
}

/// The most files a `skin.css` may load, and their pixels together.
const MAX_CSS_PICTURES: usize = 32;
const MAX_CSS_PIXELS: u64 = 64_000_000;

/// What `url()` loads has to pass the checks of pictures, too.
fn check_css_pictures(files: &[PathBuf]) -> Result<(), String> {
    let files: BTreeSet<&PathBuf> = files.iter().collect();
    let too_much = || gettext("it loads too many or too large pictures");
    if files.len() > MAX_CSS_PICTURES {
        return Err(too_much());
    }
    let mut pixels = 0;
    for file in files {
        let shown = file.file_name().unwrap_or_default().to_string_lossy();
        let checked = fs::File::open(file)
            .and_then(|file| {
                let mut data = Vec::new();
                file.take(picture::BACKGROUND.bytes + 1)
                    .read_to_end(&mut data)?;
                Ok(data)
            })
            .map_err(|error| error.to_string())
            .and_then(|data| picture::check(data, picture::BACKGROUND))
            .map_err(|reason| {
                // Translators: {file} is a picture a skin's style sheet loads,
                // {reason} why it is refused.
                gettext("{file}: {reason}").fill(&[("file", &shown), ("reason", &reason)])
            })?;
        pixels += u64::from(checked.width) * u64::from(checked.height);
    }
    if pixels > MAX_CSS_PIXELS {
        return Err(too_much());
    }
    Ok(())
}

/// Reads and checks the pictures and icons of a skin's own `skin.toml` and
/// `icons/`.
fn read_pictures(layer: &mut Layer, files: &Files<'_>, name: &str, loaded: &mut Loaded) {
    // Light and dark often name the same file.
    let mut checked = BTreeMap::new();
    for mode in [Mode::Light, Mode::Dark] {
        for (&slot, named) in &layer.skin.images.mode(mode).files {
            let limits = if slot.is_button() {
                picture::BUTTON
            } else {
                picture::BACKGROUND
            };
            if let Files::Folder(root) = files
                && let Some(file) = sanitize::inside(root, &named.file)
                && let Some(parent) = file.parent()
                && !loaded.watch.iter().any(|known| known == parent)
            {
                loaded.watch.push(parent.to_path_buf());
            }
            let result = checked
                .entry((named.file.clone(), slot.is_button()))
                .or_insert_with(|| {
                    files
                        .read(&named.file, limits.bytes)
                        .and_then(|data| picture::check(data, limits))
                });
            let shown = format!("{name}/{}", named.file);
            match result {
                Ok(picture) => {
                    layer.pictures.insert(
                        (mode, slot),
                        Placed {
                            picture: picture.clone(),
                            place: named.place,
                            name: shown,
                        },
                    );
                }
                Err(reason) => {
                    let message = gettext("{file} is not used: {reason}.")
                        .fill(&[("file", &shown), ("reason", reason)]);
                    if !loaded.messages.contains(&message) {
                        loaded.messages.push(message);
                    }
                }
            }
        }
    }
    let icons = icons::load(files, name);
    if let Files::Folder(root) = files {
        loaded.watch.extend(
            icons
                .folders
                .iter()
                .map(|folder| root.join(folder))
                .filter(|folder| folder.is_dir()),
        );
    }
    layer.icons = icons.set;
    loaded.messages.extend(icons.messages);
}

/// Whether `name` is the name of one folder, not a path.
fn is_folder_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(part)) if part == name) && parts.next().is_none()
}

/// The text of a skin's file of at most `limit` bytes; `None` when there is no
/// such file.
pub(super) fn read(path: &Path, shown: &str, limit: u64) -> Result<Option<String>, String> {
    let failed = |reason: &dyn std::fmt::Display| {
        // Translators: {file} is a skin's file, {reason} why it cannot be read.
        gettext("Could not read {file}: {reason}.").fill(&[("file", &shown), ("reason", &reason)])
    };
    // Only regular files: opening a pipe would wait for a writer.
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(failed(&gettext("not a regular file"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(&error)),
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|error| failed(&error))?;
    if bytes.len() as u64 > limit {
        return Err(failed(
            // Translators: {size} is a number of KiB.
            &gettext("it is larger than {size} KiB").fill(&[("size", &(limit / 1024))]),
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| failed(&gettext("it is not UTF-8 text")))
}

/// The custom skins in `folder`: folder name and shown name, by shown name.
pub fn custom_skins(folder: &Path, builtins: &[Builtin]) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut skins: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|id| {
            !id.starts_with('.')
                && id != DESKTOP
                && id != ADWAITA
                && !builtins.iter().any(|builtin| builtin.id == id)
        })
        .map(|id| {
            let name = read(&folder.join(&id).join("skin.toml"), &id, MAX_TOML_BYTES)
                .ok()
                .flatten()
                .and_then(|text| parse::parse(&text, &id).0.name)
                .unwrap_or_else(|| super::shown(&id, usize::MAX));
            (id, name)
        })
        .collect();
    tell_apart(&mut skins);
    skins.sort_by_key(|(id, name)| (name.to_lowercase(), id.clone()));
    skins
}

/// Skins of the same name (one added beside another) are listed by their
/// folders' names.
fn tell_apart(skins: &mut [(String, String)]) {
    let mut count = BTreeMap::new();
    for (_, name) in skins.iter() {
        *count.entry(name.to_lowercase()).or_insert(0) += 1;
    }
    for (id, name) in skins {
        if count[&name.to_lowercase()] > 1 {
            *name = super::shown(id, usize::MAX);
        }
    }
}
