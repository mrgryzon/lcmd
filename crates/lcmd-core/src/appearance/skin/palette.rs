//! From the colours a skin gives to the libadwaita named colours.
//!
//! A colour is derived only from related ones that are given: the other
//! surfaces from the window (or view) background, a text colour from the
//! surface it sits on, the text on a fill and the colour of accented text
//! from the fill. What cannot be derived stays libadwaita's.

use std::collections::BTreeMap;

use super::color::Color;
use super::{Colors, Mode, Skin};
use crate::i18n::{Fill, gettext};

/// libadwaita's own backgrounds, which text is checked against when a skin
/// does not give one.
pub fn adwaita_surface(mode: Mode, surface: &str) -> Color {
    let (light, dark) = match surface {
        "view" => (0x00ff_ffff, 0x001d_1d20),
        "headerbar" => (0x00ff_ffff, 0x002e_2e32),
        "sidebar" => (0x00eb_ebed, 0x002e_2e32),
        "secondary_sidebar" | "overview" => (0x00f3_f3f5, 0x0028_282c),
        "card" => (0x00ff_ffff, 0x0034_3437),
        "popover" | "dialog" => (0x00ff_ffff, 0x0036_363a),
        "thumbnail" => (0x00ff_ffff, 0x0039_393d),
        _ => (0x00fa_fafb, 0x0022_2226),
    };
    Color::hex(mode.pick(light, dark))
}

/// The text libadwaita uses on its surfaces (in light, black at 80%).
pub fn adwaita_text(mode: Mode) -> Color {
    match mode {
        Mode::Light => Color {
            alpha: 204,
            ..Color::hex(0x0000_0006)
        },
        Mode::Dark => Color::WHITE,
    }
}

/// The surfaces, each with the `_bg_color` and `_fg_color` names.
pub const SURFACES: [&str; 10] = [
    "window",
    "view",
    "headerbar",
    "sidebar",
    "secondary_sidebar",
    "card",
    "popover",
    "dialog",
    "overview",
    "thumbnail",
];

/// The fills with a meaning, and libadwaita's colour of text in that meaning.
const MEANINGS: [(&str, u32, u32); 4] = [
    ("destructive", 0x00c0_0023, 0x00ff_938c),
    ("success", 0x0000_7c3d, 0x0078_e9ab),
    ("warning", 0x0090_5400, 0x00ff_c252),
    ("error", 0x00c0_0023, 0x00ff_938c),
];

/// Where the accent in force comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accent {
    /// The skin's, when it has one.
    Skin,
    /// The user's or the system's, applied elsewhere; `text` is its colour of
    /// accented text, to be adjusted to the skin's backgrounds.
    Other { text: Option<Color> },
}

/// The named colours of a skin in one mode: name to value.
#[derive(Debug, Default, PartialEq)]
pub struct Palette {
    pub colors: BTreeMap<String, Color>,
    /// What the author should know (a colour corrected for contrast).
    pub messages: Vec<String>,
    /// The colors that are corrected without a message.
    silent: Vec<&'static str>,
}

impl Palette {
    /// The backgrounds of the view and the window when the skin changes
    /// them, else `None`.
    pub fn text_backgrounds(&self) -> Option<[Color; 2]> {
        let view = self.colors.get("view_bg_color")?;
        let window = self.colors.get("window_bg_color")?;
        Some([*view, *window])
    }

    pub fn get(&self, name: &str) -> Option<Color> {
        self.colors.get(name).copied()
    }

    fn set(&mut self, name: impl Into<String>, color: Color) {
        self.colors.insert(name.into(), color);
    }
}

/// The surfaces that follow from the window background.
fn derived_surface(mode: Mode, surface: &str, window: Color) -> Color {
    let white = |amount| window.mix(Color::WHITE, amount);
    let black = |amount| window.mix(Color::BLACK, amount);
    match mode {
        Mode::Light => match surface {
            "view" | "headerbar" => white(0.6),
            "sidebar" => black(0.06),
            "secondary_sidebar" | "overview" => black(0.03),
            "card" | "popover" | "thumbnail" => white(0.7),
            _ => window,
        },
        Mode::Dark => match surface {
            "view" => black(0.15),
            "headerbar" | "sidebar" => white(0.055),
            "secondary_sidebar" | "overview" => white(0.03),
            "card" => white(0.08),
            "popover" | "dialog" => white(0.09),
            "thumbnail" => white(0.1),
            _ => window,
        },
    }
}

/// The colours `skin` gives in `mode`, with everything that follows from them.
pub fn derive(skin: &Skin, mode: Mode, accent: Accent) -> Palette {
    let given = skin.colors(mode);
    let mut palette = Palette {
        silent: skin
            .silent
            .iter()
            .filter(|(of, _)| *of == mode)
            .map(|(_, key)| *key)
            .collect(),
        ..Palette::default()
    };
    surfaces(&mut palette, mode, given);
    let backgrounds = palette.text_backgrounds();
    // Accented text and the meanings sit on the view and the window.
    let text_on = backgrounds.unwrap_or([
        adwaita_surface(mode, "view"),
        adwaita_surface(mode, "window"),
    ]);
    accent_colors(
        &mut palette,
        mode,
        skin,
        accent,
        backgrounds.is_some(),
        text_on,
    );
    for (meaning, light, dark) in MEANINGS {
        let fill = given.get(meaning).copied();
        if let Some(fill) = fill {
            palette.set(format!("{meaning}_bg_color"), fill);
        }
        on_fill(&mut palette, mode, given, meaning, fill);
        let text_key = format!("{meaning}_text");
        if let Some(text) = given.get(text_key.as_str()) {
            let text = checked(&mut palette, mode, &text_key, *text, &text_on);
            palette.set(format!("{meaning}_color"), text);
        } else if let Some(fill) = fill {
            palette.set(format!("{meaning}_color"), fill.readable_on(&text_on));
        } else if backgrounds.is_some() {
            let own = Color::hex(mode.pick(light, dark));
            palette.set(format!("{meaning}_color"), own.readable_on(&text_on));
        }
    }
    if let Some(mark) = given.get("mark").copied().or(skin.mark) {
        let mark = checked(&mut palette, mode, "mark", mark, &text_on);
        palette.set("mark", mark);
    }
    palette
}

fn surfaces(palette: &mut Palette, mode: Mode, given: &Colors) {
    let background = |surface: &str| given.get(format!("{surface}_bg").as_str()).copied();
    // Each of the two main backgrounds follows from the other.
    let window = background("window").or_else(|| {
        background("view").map(|view| match mode {
            Mode::Light => view.mix(Color::BLACK, 0.02),
            Mode::Dark => view.mix(Color::WHITE, 0.03),
        })
    });
    let mut backgrounds = BTreeMap::new();
    for surface in SURFACES {
        let color = background(surface).or_else(|| match surface {
            // A second sidebar follows the first one.
            "secondary_sidebar" => background("sidebar")
                .map(|sidebar| window.map_or(sidebar, |window| sidebar.mix(window, 0.5)))
                .or_else(|| window.map(|window| derived_surface(mode, surface, window))),
            "window" => window,
            _ => window.map(|window| derived_surface(mode, surface, window)),
        });
        if let Some(color) = color {
            palette.set(format!("{surface}_bg_color"), color);
            backgrounds.insert(surface, color);
        }
    }
    // The text of a surface: its own, else the window's, else libadwaita's,
    // readable on the surface.
    let window_text = given.get("window_fg").copied();
    for surface in SURFACES {
        let key = format!("{surface}_fg");
        let own = given.get(key.as_str()).copied();
        let under = backgrounds.get(surface).copied();
        let text = match (own, under) {
            (Some(own), _) => {
                let under = under.unwrap_or_else(|| adwaita_surface(mode, surface));
                Some(checked(palette, mode, &key, own, &[under]))
            }
            (None, Some(under)) => Some(
                window_text
                    .unwrap_or_else(|| adwaita_text(mode))
                    .readable_on(&[under]),
            ),
            // Given window text reaches the surfaces it is readable on.
            (None, None) => {
                window_text.map(|text| text.readable_on(&[adwaita_surface(mode, surface)]))
            }
        };
        if let Some(text) = text {
            palette.set(format!("{surface}_fg_color"), text);
        }
    }
    let window = backgrounds.get("window").copied();
    for (surface, backdrop) in [
        ("headerbar", window),
        ("sidebar", None),
        ("secondary_sidebar", None),
    ] {
        if let Some(own) = backgrounds.get(surface).copied() {
            let backdrop = backdrop.unwrap_or_else(|| window.map_or(own, |w| own.mix(w, 0.5)));
            palette.set(format!("{surface}_backdrop_color"), backdrop);
        }
    }
    if let Some(text) = palette.get("headerbar_fg_color") {
        palette.set("headerbar_border_color", text);
    }
}

fn accent_colors(
    palette: &mut Palette,
    mode: Mode,
    skin: &Skin,
    accent: Accent,
    own_backgrounds: bool,
    text_on: [Color; 2],
) {
    let given = skin.colors(mode);
    let fill = given.get("accent").copied().or(skin.accent);
    match accent {
        Accent::Skin if fill.is_some() || given.contains_key("accent_text") => {
            if let Some(fill) = fill {
                palette.set("accent_bg_color", fill);
            }
            on_fill(palette, mode, given, "accent", fill);
            if let Some(text) = given.get("accent_text") {
                let text = checked(palette, mode, "accent_text", *text, &text_on);
                palette.set("accent_color", text);
            } else if let Some(fill) = fill {
                palette.set("accent_color", fill.readable_on(&text_on));
            }
        }
        Accent::Other { text: Some(text) } if own_backgrounds => {
            palette.set("accent_color", text.readable_on(&text_on));
        }
        _ => {}
    }
}

/// The text on the fill `name`.
fn on_fill(palette: &mut Palette, mode: Mode, given: &Colors, name: &str, fill: Option<Color>) {
    let key = format!("{name}_fg");
    let text = match (given.get(key.as_str()).copied(), fill) {
        (Some(text), Some(fill)) => checked(palette, mode, &key, text, &[fill]),
        // Without the fill there is nothing to check it against.
        (Some(text), None) => text,
        (None, Some(fill)) => Color::text_on(&[fill]),
        (None, None) => return,
    };
    palette.set(format!("{name}_fg_color"), text);
}

/// A colour the author wrote for text: kept when readable, else corrected,
/// and the author is told.
fn checked(
    palette: &mut Palette,
    mode: Mode,
    key: &str,
    color: Color,
    backgrounds: &[Color],
) -> Color {
    let readable = color.readable_on(backgrounds);
    if readable != color && !palette.silent.contains(&key) {
        palette.messages.push(
            // Translators: {key} is a name in a skin's file, {old} and {new}
            // are colors such as #808080.
            gettext("Skin color \u{201c}{key}\u{201d} {old} is hard to read; {new} is used.").fill(
                &[
                    ("key", &format!("{}.{key}", mode.section())),
                    ("old", &color),
                    ("new", &readable),
                ],
            ),
        );
    }
    readable
}
