//! KDE Plasma: the color scheme, accent, fonts and icon theme of `kdeglobals`
//! and, where it has no colors, of the color scheme it names.
//!
//! A Plasma scheme is light or dark by its window colour, so only that one of
//! the skin's two tables is filled: the skin then sets the colour scheme. The
//! radius and spacing of Breeze are not in any file and are constants. Plasma
//! can also colour libadwaita programs through `gtk.css` (`ColorizeAdwaita`);
//! the skin defines every name that sheet defines, so that the result is the
//! same with it and without.

use std::collections::BTreeMap;

use super::super::color::Color;
use super::super::{Density, Mode, Skin};
use crate::fonts::FontSpec;
use crate::i18n::{Fill, gettext};

/// The corner radius of Breeze (`Frame_FrameRadius`).
const RADIUS: u8 = 5;
/// The longest line and the most entries read from a file.
const MAX_LINE: usize = 4096;
const MAX_ENTRIES: usize = 20_000;

/// The names `gtk.css` of Plasma may set that a skin has no key for, and its
/// rules.
const RULES: &str = "\
@define-color borders alpha(@window_fg_color, 0.15);\n\
@define-color shade_color rgba(0, 0, 0, 0.12);\n\
@define-color sidebar_shade_color rgba(0, 0, 0, 0.08);\n\
@define-color secondary_sidebar_shade_color rgba(0, 0, 0, 0.08);\n\
@define-color scrollbar_outline_color @window_bg_color;\n\
:root {\n\
--borders: @borders;\n\
--sidebar-border-color: alpha(@window_fg_color, 0.07);\n\
--card-shade-color: alpha(@window_fg_color, 0.07);\n\
--accent-bg-color: @accent_bg_color;\n\
--headerbar-bg-color: @headerbar_bg_color;\n\
--headerbar-fg-color: @headerbar_fg_color;\n\
--active-toggle-bg-color: alpha(@window_fg_color, 0.1);\n\
--active-toggle-fg-color: @window_fg_color;\n\
--overview-bg-color: @overview_bg_color;\n\
--overview-fg-color: @overview_fg_color;\n\
}\n\
toast { background: @popover_bg_color; color: @popover_fg_color; \
border: 1px solid @borders; }\n\
toolbarview > box > box:last-child > headerbar { background: none; }\n";

/// The merged files of a `KConfig` cascade.
#[derive(Debug, Default)]
pub struct Config {
    entries: BTreeMap<(String, String), String>,
}

impl Config {
    /// Lays the file `text` over what was read before. Anything that is not a
    /// group or an entry is skipped.
    pub fn add(&mut self, text: &str) {
        let mut group = String::new();
        for line in text.lines() {
            let line = line.trim();
            if line.len() > MAX_LINE || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(header) = line.strip_prefix('[') {
                if let Some(header) = header.strip_suffix(']') {
                    header.clone_into(&mut group);
                }
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                // `key[$d]` removes an entry of a lower file.
                if let Some(key) = line.strip_suffix("[$d]") {
                    self.entries.remove(&(group.clone(), key.trim().to_owned()));
                }
                continue;
            };
            let mut key = key.trim();
            // Flags such as `[$i]` and `[$e]`; translated entries are not used.
            if let Some(at) = key.find('[') {
                if !key[at..].starts_with("[$") {
                    continue;
                }
                key = &key[..at];
            }
            if key.is_empty() || self.entries.len() >= MAX_ENTRIES {
                continue;
            }
            self.entries
                .insert((group.clone(), key.to_owned()), value.trim().to_owned());
        }
    }

    fn get(&self, group: &str, key: &str) -> Option<&str> {
        self.entries
            .get(&(group.to_owned(), key.to_owned()))
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    fn color(&self, group: &str, key: &str) -> Option<Color> {
        color(self.get(group, key)?)
    }

    fn background(&self, group: &str) -> Option<Color> {
        self.color(&format!("Colors:{group}"), "BackgroundNormal")
    }

    fn scheme_name(&self) -> Option<&str> {
        self.get("General", "ColorScheme")
    }

    /// The color scheme to read, when the files have no colors of their own
    /// and do not name Breeze (whose colors are built in).
    pub fn missing_scheme(&self) -> Option<String> {
        if self.background("Window").is_some() {
            return None;
        }
        let name = self.scheme_name()?;
        let file_name = !name.contains(['/', '\\']) && !name.starts_with('.') && name.len() <= 200;
        (file_name && builtin(name).is_none()).then(|| name.to_owned())
    }
}

/// `r,g,b`, `r,g,b,a` (the alpha is not used) or `#rrggbb`.
fn color(text: &str) -> Option<Color> {
    if text.starts_with('#') {
        return Color::parse(text).map(Color::opaque);
    }
    let mut parts = text.split(',').map(|part| part.trim().parse::<u8>().ok());
    let color = Color::rgb(parts.next()??, parts.next()??, parts.next()??);
    match (parts.next(), parts.next()) {
        (None, _) | (Some(Some(_)), None) => Some(color),
        _ => None,
    }
}

/// A Qt font string as Qt 5 (`family,size,pixels,hint,weight,…` with 10 or 11
/// fields) or Qt 6 (16 or 17 fields) write it: the family and, unless the size
/// is in pixels, the size in points.
pub fn qt_font(text: &str) -> Option<FontSpec> {
    let mut fields = text.split(',');
    let family = fields.next()?.trim().trim_matches('"');
    if family.is_empty() || family.len() > 200 || family.chars().any(char::is_control) {
        return None;
    }
    let size = fields
        .next()
        .and_then(|size| size.trim().parse::<f64>().ok())
        .filter(|size| *size > 0.0);
    Some(FontSpec::new(family, size))
}

/// The skin of the cascade `config` and the color scheme file it names.
/// Without any colors anywhere it is Breeze Light, Plasma's default.
pub fn skin(mut config: Config, scheme: Option<&str>) -> (Skin, Vec<String>) {
    let mut messages = Vec::new();
    if config.background("Window").is_none() {
        let name = config.scheme_name().unwrap_or("BreezeLight").to_owned();
        let file = scheme.or_else(|| builtin(&name));
        if let Some(text) = file {
            let mut colors = Config::default();
            colors.add(text);
            for ((group, key), value) in colors.entries {
                if group.starts_with("Colors:") || group == "WM" {
                    config.entries.entry((group, key)).or_insert(value);
                }
            }
        }
        if config.background("Window").is_none() {
            messages.push(
                // Translators: {name} is a color scheme of KDE Plasma.
                gettext("The KDE color scheme \u{201c}{name}\u{201d} could not be read.")
                    .fill(&[("name", &name)]),
            );
        }
    }
    let mut skin = Skin::default();
    colors(&mut skin, &config);
    // Family only: GTK gets the sizes from the desktop's settings, and the
    // interface font altogether.
    if let Some(font) = config.get("General", "fixed").and_then(qt_font) {
        let font = FontSpec::new(font.family, None);
        skin.fonts.viewer = Some(font.clone());
        skin.fonts.terminal = Some(font);
    }
    if let Some(theme) = config
        .get("Icons", "Theme")
        .filter(|name| !name.contains(['/', '\\']) && !name.chars().any(char::is_control))
    {
        let theme = fitting_icons(theme, skin.only_mode());
        skin.icon_themes.files = Some(theme.to_owned());
        skin.icon_themes.interface = Some(theme.to_owned());
    }
    skin.shape.radius = Some(RADIUS);
    skin.shape.density = Some(Density::Regular);
    (skin, messages)
}

/// Breeze draws its small icons in one colour, for light or for dark. Plasma
/// repaints them in the colours of the scheme and GTK does not, so a dark
/// scheme with the light theme chosen gets the dark one, and the other way
/// round.
fn fitting_icons(theme: &str, mode: Option<Mode>) -> &str {
    match (theme, mode) {
        ("breeze", Some(Mode::Dark)) => "breeze-dark",
        ("breeze-dark", Some(Mode::Light)) => "breeze",
        _ => theme,
    }
}

fn colors(skin: &mut Skin, config: &Config) {
    let Some(window) = config.background("Window") else {
        return;
    };
    let mode = if Color::WHITE.contrast(window) > Color::BLACK.contrast(window) {
        Mode::Dark
    } else {
        Mode::Light
    };
    let group = |group: &str, key: &str| config.color(&format!("Colors:{group}"), key);
    let text = |name: &str| group(name, "ForegroundNormal");
    let view = config.background("View");
    // Schemes older than Plasma 5.25 have no header colours.
    let header = config
        .background("Header")
        .or_else(|| config.color("WM", "activeBackground"))
        .unwrap_or(window);
    let header_text = text("Header").or_else(|| config.color("WM", "activeForeground"));
    let chosen = config.get("General", "AccentColor").and_then(color);
    let accent = chosen.or_else(|| config.background("Selection"));
    let mut table = vec![
        ("window_bg", Some(window)),
        ("window_fg", text("Window")),
        ("view_bg", view),
        ("view_fg", text("View")),
        ("headerbar_bg", Some(header)),
        ("headerbar_fg", header_text),
        ("sidebar_bg", Some(window)),
        ("sidebar_fg", text("Window")),
        ("secondary_sidebar_bg", Some(window)),
        ("secondary_sidebar_fg", text("Window")),
        ("card_bg", view),
        ("card_fg", text("View")),
        // Breeze draws menus in the window colours.
        ("popover_bg", Some(window)),
        ("popover_fg", text("Window")),
        ("dialog_bg", Some(window)),
        ("dialog_fg", text("Window")),
        ("overview_bg", view),
        ("overview_fg", text("View")),
        ("thumbnail_bg", view),
        ("thumbnail_fg", text("View")),
        ("accent", accent),
        // The scheme's text on the selection fits the scheme's selection; on
        // a chosen accent it is derived.
        ("accent_fg", text("Selection").filter(|_| chosen.is_none())),
    ];
    for (names, key) in [
        (["destructive", "error"].as_slice(), "ForegroundNegative"),
        (&["warning"], "ForegroundNeutral"),
        (&["success"], "ForegroundPositive"),
    ] {
        let value = group("View", key);
        table.extend(names.iter().map(|name| (*name, value)));
    }
    let colors = match mode {
        Mode::Light => &mut skin.light,
        Mode::Dark => &mut skin.dark,
    };
    colors.extend(
        table
            .into_iter()
            .filter_map(|(key, color)| Some((key, color?))),
    );
    skin.silent.extend(colors.keys().map(|key| (mode, *key)));
    skin.preferred = Some(mode);
    skin.rules.push(RULES);
}

/// The colors of Breeze Light and Breeze Dark as Plasma publishes them, for
/// when no file has them (the default scheme of a new account, or the
/// Flatpak, which does not see the system's schemes).
fn builtin(name: &str) -> Option<&'static str> {
    match name {
        "BreezeLight" => Some(
            "[Colors:Window]\nBackgroundNormal=239,240,241\nForegroundNormal=35,38,41\n\
             [Colors:View]\nBackgroundNormal=255,255,255\nForegroundNormal=35,38,41\n\
             ForegroundNegative=218,68,83\nForegroundNeutral=246,116,0\nForegroundPositive=39,174,96\n\
             [Colors:Header]\nBackgroundNormal=222,224,226\nForegroundNormal=35,38,41\n\
             [Colors:Selection]\nBackgroundNormal=61,174,233\nForegroundNormal=255,255,255\n",
        ),
        "BreezeDark" => Some(
            "[Colors:Window]\nBackgroundNormal=32,35,38\nForegroundNormal=252,252,252\n\
             [Colors:View]\nBackgroundNormal=20,22,24\nForegroundNormal=252,252,252\n\
             ForegroundNegative=218,68,83\nForegroundNeutral=246,116,0\nForegroundPositive=39,174,96\n\
             [Colors:Header]\nBackgroundNormal=41,44,48\nForegroundNormal=252,252,252\n\
             [Colors:Selection]\nBackgroundNormal=61,174,233\nForegroundNormal=252,252,252\n",
        ),
        _ => None,
    }
}
