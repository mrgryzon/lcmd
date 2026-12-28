//! `skin.toml`. A mistake leaves out the part it is in, with a message that
//! names the file and the key.

use super::color::Color;
use super::images::{Images, MAX_EDGES, ModeImages, PictureRef, Place, Slot};
use super::{Colors, Density, Mode, Skin};
use crate::fonts::FontSpec;
use crate::i18n::{Fill, gettext};

/// The largest corner radius and border a skin may ask for, in pixels.
pub const MAX_RADIUS: u8 = 24;
pub const MAX_BORDER: u8 = 4;

/// Reads `text`, the content of the `skin.toml` named `file` in messages.
pub fn parse(text: &str, file: &str) -> (Skin, Vec<String>) {
    let mut reader = Reader {
        file,
        messages: Vec::new(),
    };
    let mut skin = Skin::default();
    let table = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            let line = error.span().map_or(1, |span| {
                text.char_indices()
                    .take_while(|(at, _)| *at < span.start)
                    .filter(|(_, c)| *c == '\n')
                    .count()
                    + 1
            });
            // Translators: {file} is a skin's file, {line} a line number,
            // {error} what is wrong there (in English).
            reader.messages.push(
                gettext("{file}, line {line}: {error}. The file is not used.").fill(&[
                    ("file", &file),
                    ("line", &line),
                    ("error", &error.message()),
                ]),
            );
            return (skin, reader.messages);
        }
    };
    for (key, value) in &table {
        match key.as_str() {
            // Listed beside other names: nothing that reorders or hides.
            "name" => {
                skin.name = reader
                    .text(key, value)
                    .map(|name| super::shown(&name, usize::MAX).trim().to_owned())
                    .filter(|name| !name.is_empty());
            }
            "base" => skin.base = reader.text(key, value),
            "accent" => skin.accent = reader.color(key, value, true),
            "mark" => skin.mark = reader.color(key, value, true),
            "light" => skin.light = reader.colors(Mode::Light, value),
            "dark" => skin.dark = reader.colors(Mode::Dark, value),
            "shape" => reader.shape(&mut skin, value),
            "fonts" => reader.fonts(&mut skin, value),
            "icon_themes" => reader.icon_themes(&mut skin, value),
            "images" => reader.images(&mut skin, value),
            _ => reader.unknown(key),
        }
    }
    (skin, reader.messages)
}

struct Reader<'a> {
    file: &'a str,
    messages: Vec<String>,
}

impl Reader<'_> {
    fn say(&mut self, message: &str, key: &str) {
        self.messages.push(
            message
                .to_owned()
                .fill(&[("file", &self.file), ("key", &key)]),
        );
    }

    fn unknown(&mut self, key: &str) {
        self.say(
            // Translators: {file} is a skin's file, {key} a name in it.
            &gettext("{file}: \u{201c}{key}\u{201d} is not a key of a skin; it is ignored."),
            key,
        );
    }

    fn text(&mut self, key: &str, value: &toml::Value) -> Option<String> {
        let text = value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty() && !text.chars().any(char::is_control));
        if text.is_none() {
            self.say(
                // Translators: {file} is a skin's file, {key} a name in it.
                &gettext("{file}: \u{201c}{key}\u{201d} has to be a line of text."),
                key,
            );
        }
        text.map(str::to_owned)
    }

    fn table<'v>(&mut self, key: &str, value: &'v toml::Value) -> Option<&'v toml::Table> {
        let table = value.as_table();
        if table.is_none() {
            self.say(
                // Translators: {file} is a skin's file, {key} a name in it.
                &gettext("{file}: \u{201c}{key}\u{201d} has to be a table."),
                key,
            );
        }
        table
    }

    /// A colour; `translucent` says whether it may have an alpha.
    fn color(&mut self, key: &str, value: &toml::Value, translucent: bool) -> Option<Color> {
        let Some(color) = value.as_str().and_then(Color::parse) else {
            self.say(
                // Translators: {file} is a skin's file, {key} a name in it.
                // The examples are not translated.
                &gettext(
                    "{file}: \u{201c}{key}\u{201d} is not a color. Write it as \"#rrggbb\" or \"rgb(r, g, b)\".",
                ),
                key,
            );
            return None;
        };
        if !translucent && color.alpha != 255 {
            self.say(
                // Translators: {file} is a skin's file, {key} a name in it.
                &gettext(
                    "{file}: \u{201c}{key}\u{201d} cannot be translucent; it is used as opaque.",
                ),
                key,
            );
            return Some(color.opaque());
        }
        Some(color)
    }

    fn colors(&mut self, mode: Mode, value: &toml::Value) -> Colors {
        let mut colors = Colors::new();
        let section = mode.section();
        let Some(table) = self.table(section, value) else {
            return colors;
        };
        for (name, value) in table {
            let key = format!("{section}.{name}");
            let Some(&known) = super::COLOR_KEYS.iter().find(|known| *known == name) else {
                self.unknown(&key);
                continue;
            };
            // Fills have to hide what is under them; text may be faded.
            let translucent = known.ends_with("_fg") || known.ends_with("_text") || known == "mark";
            if let Some(color) = self.color(&key, value, translucent) {
                colors.insert(known, color);
            }
        }
        colors
    }

    fn pixels(&mut self, key: &str, value: &toml::Value, max: u8) -> Option<u8> {
        let pixels = value
            .as_integer()
            .and_then(|number| u8::try_from(number).ok())
            .filter(|number| *number <= max);
        if pixels.is_none() {
            self.messages.push(
                // Translators: {file} is a skin's file, {key} a name in it,
                // {max} a number of pixels.
                gettext("{file}: \u{201c}{key}\u{201d} has to be a whole number from 0 to {max}.")
                    .fill(&[("file", &self.file), ("key", &key), ("max", &max)]),
            );
        }
        pixels
    }

    fn shape(&mut self, skin: &mut Skin, value: &toml::Value) {
        let Some(table) = self.table("shape", value) else {
            return;
        };
        for (name, value) in table {
            let key = format!("shape.{name}");
            match name.as_str() {
                "radius" => skin.shape.radius = self.pixels(&key, value, MAX_RADIUS),
                "border" => skin.shape.border = self.pixels(&key, value, MAX_BORDER),
                "density" => {
                    skin.shape.density = match value.as_str() {
                        Some("regular") => Some(Density::Regular),
                        Some("compact") => Some(Density::Compact),
                        _ => {
                            self.say(
                                // Translators: {file} is a skin's file, {key} a
                                // name in it. The two words are not translated.
                                &gettext(
                                    "{file}: \u{201c}{key}\u{201d} has to be \"regular\" or \"compact\".",
                                ),
                                &key,
                            );
                            None
                        }
                    };
                }
                _ => self.unknown(&key),
            }
        }
    }

    fn fonts(&mut self, skin: &mut Skin, value: &toml::Value) {
        let Some(table) = self.table("fonts", value) else {
            return;
        };
        for (name, value) in table {
            let key = format!("fonts.{name}");
            let slot = match name.as_str() {
                "file_list" => &mut skin.fonts.file_list,
                "viewer" => &mut skin.fonts.viewer,
                "terminal" => &mut skin.fonts.terminal,
                "interface" => &mut skin.fonts.interface,
                _ => {
                    self.unknown(&key);
                    continue;
                }
            };
            *slot = self.text(&key, value).map(|text| font(&text));
        }
    }

    fn icon_themes(&mut self, skin: &mut Skin, value: &toml::Value) {
        let Some(table) = self.table("icon_themes", value) else {
            return;
        };
        for (name, value) in table {
            let key = format!("icon_themes.{name}");
            let slot = match name.as_str() {
                "files" => &mut skin.icon_themes.files,
                "interface" => &mut skin.icon_themes.interface,
                _ => {
                    self.unknown(&key);
                    continue;
                }
            };
            *slot = self.text(&key, value);
        }
    }

    /// `[images]` applies to light and dark; `[images.light]` and
    /// `[images.dark]` say otherwise for one of them.
    fn images(&mut self, skin: &mut Skin, value: &toml::Value) {
        let Some(table) = self.table("images", value) else {
            return;
        };
        let mut both = ModeImages::default();
        self.mode_images(&mut both, "images", table);
        skin.images = Images {
            light: both.clone(),
            dark: both,
        };
        for (name, value) in table {
            let slot = match name.as_str() {
                "light" => &mut skin.images.light,
                "dark" => &mut skin.images.dark,
                _ => continue,
            };
            let key = format!("images.{name}");
            if let Some(table) = self.table(&key, value) {
                for key_of_mode in ["light", "dark"] {
                    if table.contains_key(key_of_mode) {
                        self.unknown(&format!("{key}.{key_of_mode}"));
                    }
                }
                self.mode_images(slot, &key, table);
            }
        }
    }

    fn mode_images(&mut self, images: &mut ModeImages, section: &str, table: &toml::Table) {
        for (name, value) in table {
            let key = format!("{section}.{name}");
            if let Some(slot) = Slot::ALL.into_iter().find(|slot| slot.key() == name) {
                if let Some(picture) = self.picture(&key, value, slot) {
                    images.files.insert(slot, picture);
                }
                continue;
            }
            if let Some(slot) = Slot::ALL
                .into_iter()
                .find(|slot| slot.veil_key() == Some(name.as_str()))
            {
                if let Some(veil) = self.veil(&key, value) {
                    images.veils.insert(slot, veil);
                }
                continue;
            }
            match name.as_str() {
                "light" | "dark" => {}
                "button_edges" => {
                    images.edges = self.pixels(&key, value, MAX_EDGES).or(images.edges);
                }
                _ => self.unknown(&key),
            }
        }
    }

    fn veil(&mut self, key: &str, value: &toml::Value) -> Option<f64> {
        #[allow(clippy::cast_precision_loss)]
        let veil = value
            .as_float()
            .or_else(|| value.as_integer().map(|number| number as f64))
            .filter(|veil| (0.0..=1.0).contains(veil));
        if veil.is_none() {
            self.say(
                // Translators: {file} is a skin's file, {key} a name in it.
                &gettext("{file}: \u{201c}{key}\u{201d} has to be a number from 0 to 1."),
                key,
            );
        }
        veil
    }

    /// A file name, or `{ file = …, place = … }` for a picture that is placed.
    fn picture(&mut self, key: &str, value: &toml::Value, slot: Slot) -> Option<PictureRef> {
        let Some(table) = value.as_table().filter(|_| !slot.is_button()) else {
            return Some(PictureRef {
                file: self.text(key, value)?,
                place: Place::default(),
            });
        };
        let mut file = None;
        let mut place = Place::default();
        for (name, value) in table {
            let key = format!("{key}.{name}");
            match name.as_str() {
                "file" => file = self.text(&key, value),
                "place" => {
                    let known = Place::ALL
                        .into_iter()
                        .find(|place| value.as_str() == Some(place.name()));
                    if let Some(known) = known {
                        place = known;
                    } else {
                        self.say(
                            // Translators: {file} is a skin's file, {key} a
                            // name in it. The quoted words are not translated.
                            &gettext(
                                "{file}: \u{201c}{key}\u{201d} has to be \"cover\", \"tile\", \"top-left\", \"top-right\", \"bottom-left\" or \"bottom-right\".",
                            ),
                            &key,
                        );
                    }
                }
                _ => self.unknown(&key),
            }
        }
        if file.is_none() {
            self.say(
                // Translators: {file} is a skin's file, {key} a name in it.
                &gettext("{file}: \u{201c}{key}\u{201d} names no file."),
                key,
            );
        }
        Some(PictureRef { file: file?, place })
    }
}

/// `"Family"` or `"Family 11"`.
fn font(text: &str) -> FontSpec {
    if let Some((family, size)) = text.rsplit_once(' ')
        && let Ok(size) = size.parse::<f64>()
    {
        return FontSpec::new(family.trim(), Some(size));
    }
    FontSpec::new(text, None)
}
