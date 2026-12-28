//! Skins: the colours, shape, fonts and icon themes of a look, read from a
//! `skin.toml` (and an optional `skin.css`) in a folder, or built in.
//!
//! Every part is optional. What a skin leaves out comes from its `base` skin,
//! else it is libadwaita's. The app turns a skin into style sheets
//! ([`palette`], [`css`]) and applies the user's own settings on top
//! ([`effective`]).

mod builtin;
pub mod color;
pub mod cover;
pub mod css;
pub mod desktop;
mod effective;
mod files;
pub mod icons;
pub mod images;
pub mod install;
mod load;
pub mod palette;
mod parse;
pub mod picture;
pub mod sanitize;
mod svg;
pub mod veil;

#[cfg(test)]
mod builtin_tests;
#[cfg(test)]
mod install_tests;
#[cfg(test)]
mod picture_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

pub use builtin::BUILTINS;
pub use color::Color;
pub use effective::{Surroundings, effective};
pub use files::{NoResources, Resources};
pub use icons::IconSet;
pub use images::{Images, Place, Placed, Slot};
pub use load::{
    ADWAITA, DESKTOP, FOLDER, Loaded, MAX_CSS_BYTES, MAX_DEPTH, MAX_TOML_BYTES, Sources,
    custom_skins, load,
};
pub use parse::{MAX_BORDER, MAX_RADIUS, parse};

use crate::fonts::FontSpec;

/// Text of a skin or of its source as it is shown: one line of at most `limit`
/// characters, without what is not seen but changes how the rest reads (the
/// controls of writing direction can make a name look like another one).
pub fn shown(text: &str, limit: usize) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
        .take(limit)
        .collect()
}

/// The names a `[light]` or `[dark]` table may set.
pub const COLOR_KEYS: [&str; 36] = [
    "window_bg",
    "window_fg",
    "view_bg",
    "view_fg",
    "headerbar_bg",
    "headerbar_fg",
    "sidebar_bg",
    "sidebar_fg",
    "secondary_sidebar_bg",
    "secondary_sidebar_fg",
    "card_bg",
    "card_fg",
    "popover_bg",
    "popover_fg",
    "dialog_bg",
    "dialog_fg",
    "overview_bg",
    "overview_fg",
    "thumbnail_bg",
    "thumbnail_fg",
    "accent",
    "accent_fg",
    "accent_text",
    "destructive",
    "destructive_fg",
    "destructive_text",
    "success",
    "success_fg",
    "success_text",
    "warning",
    "warning_fg",
    "warning_text",
    "error",
    "error_fg",
    "error_text",
    "mark",
];

/// The colours of one of light and dark, by the names of [`COLOR_KEYS`].
pub type Colors = BTreeMap<&'static str, Color>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    Light,
    Dark,
}

impl Mode {
    pub fn of(dark: bool) -> Self {
        if dark { Self::Dark } else { Self::Light }
    }

    /// The name of its table in `skin.toml` (and of the colour scheme).
    pub fn section(self) -> &'static str {
        self.pick("light", "dark")
    }

    pub(crate) fn pick<T>(self, light: T, dark: T) -> T {
        match self {
            Self::Light => light,
            Self::Dark => dark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Density {
    Regular,
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    pub radius: Option<u8>,
    pub border: Option<u8>,
    pub density: Option<Density>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkinFonts {
    pub file_list: Option<FontSpec>,
    pub viewer: Option<FontSpec>,
    pub terminal: Option<FontSpec>,
    pub interface: Option<FontSpec>,
}

/// The monospace fonts of Windows, the preferred one first.
const WINDOWS_MONOSPACE: [&str; 2] = ["Cascadia Mono", "Consolas"];

impl SkinFonts {
    /// Replaces the generic "Monospace" with a monospace font of Windows,
    /// where the generic name stands for Courier New; `installed` tells
    /// whether a family is there. Without either font the name stays.
    pub fn use_windows_monospace(&mut self, installed: impl Fn(&str) -> bool) {
        let Some(family) = WINDOWS_MONOSPACE.into_iter().find(|name| installed(name)) else {
            return;
        };
        let fonts = [
            &mut self.file_list,
            &mut self.viewer,
            &mut self.terminal,
            &mut self.interface,
        ];
        for font in fonts.into_iter().flatten() {
            if font.family.eq_ignore_ascii_case("monospace") {
                family.clone_into(&mut font.family);
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IconThemes {
    pub files: Option<String>,
    pub interface: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Skin {
    pub name: Option<String>,
    pub base: Option<String>,
    /// The accent in light and in dark, when the tables give none.
    pub accent: Option<Color>,
    /// The mark colour in light and in dark, when the tables give none.
    pub mark: Option<Color>,
    pub light: Colors,
    pub dark: Colors,
    pub shape: Shape,
    pub fonts: SkinFonts,
    pub icon_themes: IconThemes,
    pub images: Images,
    /// Light or dark when the desktop states no preference; set by a
    /// desktop's look only, as are the next two.
    pub preferred: Option<Mode>,
    /// Colors that are corrected for contrast without a message.
    pub silent: BTreeSet<(Mode, &'static str)>,
    /// Style rules of lcmd itself, after the colours.
    pub rules: Vec<&'static str>,
}

impl Skin {
    pub fn colors(&self, mode: Mode) -> &Colors {
        match mode {
            Mode::Light => &self.light,
            Mode::Dark => &self.dark,
        }
    }

    /// The one of light and dark the skin has colours for, when it has them
    /// for only one: the skin then sets the colour scheme.
    pub fn only_mode(&self) -> Option<Mode> {
        match (self.light.is_empty(), self.dark.is_empty()) {
            (false, true) => Some(Mode::Light),
            (true, false) => Some(Mode::Dark),
            _ => None,
        }
    }

    /// The mark colour of `mode`, readable on the skin's backgrounds.
    pub fn mark_color(&self, mode: Mode) -> Option<Color> {
        palette::derive(self, mode, palette::Accent::Skin).get("mark")
    }

    /// Lays `over` on this skin: what it sets replaces what is here.
    pub fn apply(&mut self, over: &Self) {
        fn replace<T: Clone>(slot: &mut Option<T>, value: Option<&T>) {
            if let Some(value) = value {
                *slot = Some(value.clone());
            }
        }
        // What a desktop's look gave to go with its accent does not go with
        // another one.
        for (mode, colors) in [(Mode::Light, &over.light), (Mode::Dark, &over.dark)] {
            if over.accent.is_none() && !colors.contains_key("accent") {
                continue;
            }
            for key in ["accent_fg", "accent_text"] {
                if self.silent.contains(&(mode, key)) {
                    match mode {
                        Mode::Light => self.light.remove(key),
                        Mode::Dark => self.dark.remove(key),
                    };
                }
            }
        }
        replace(&mut self.name, over.name.as_ref());
        self.images.apply(&over.images);
        replace(&mut self.base, over.base.as_ref());
        // A colour for both beats what the base said for one.
        for (key, value, slot) in [
            ("accent", over.accent, &mut self.accent),
            ("mark", over.mark, &mut self.mark),
        ] {
            if value.is_some() {
                *slot = value;
                self.light.remove(key);
                self.dark.remove(key);
            }
        }
        // What the upper skin wrote itself is reported again.
        for (mode, colors) in [(Mode::Light, &over.light), (Mode::Dark, &over.dark)] {
            for key in colors.keys() {
                self.silent.remove(&(mode, *key));
            }
        }
        self.silent.extend(over.silent.iter().copied());
        self.rules.extend(&over.rules);
        replace(&mut self.preferred, over.preferred.as_ref());
        self.light.extend(over.light.clone());
        self.dark.extend(over.dark.clone());
        replace(&mut self.shape.radius, over.shape.radius.as_ref());
        replace(&mut self.shape.border, over.shape.border.as_ref());
        replace(&mut self.shape.density, over.shape.density.as_ref());
        replace(&mut self.fonts.file_list, over.fonts.file_list.as_ref());
        replace(&mut self.fonts.viewer, over.fonts.viewer.as_ref());
        replace(&mut self.fonts.terminal, over.fonts.terminal.as_ref());
        replace(&mut self.fonts.interface, over.fonts.interface.as_ref());
        replace(&mut self.icon_themes.files, over.icon_themes.files.as_ref());
        replace(
            &mut self.icon_themes.interface,
            over.icon_themes.interface.as_ref(),
        );
    }
}

/// The look of the desktop lcmd runs in.
pub trait DesktopLook {
    fn look(&self) -> desktop::Look;
}

/// A desktop whose look is not read: libadwaita follows it as far as it does
/// by itself.
pub struct NoDesktopLook;

impl DesktopLook for NoDesktopLook {
    fn look(&self) -> desktop::Look {
        desktop::Look::default()
    }
}

/// A skin that is part of the program.
#[derive(Clone, Copy, Debug)]
pub struct Builtin {
    pub id: &'static str,
    /// Its name, translated where it is shown.
    pub name: &'static str,
    pub toml: &'static str,
    pub css: Option<&'static str>,
    /// Where its pictures and `icons/` are among the program's resources.
    pub resources: Option<&'static str>,
}
