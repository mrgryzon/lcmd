//! `DankMaterialShell`: the Material 3 colours of `dms-colors.json`, the fonts
//! of `dms-typography.json` and the corner radius it writes for niri.
//!
//! The mapping of roles to libadwaita's surfaces is the one of the shell's own
//! GTK style sheet. Marked files use the accent (`primary`); where that is a
//! shade of grey (monochrome palettes) marks would look like other names, so
//! the first coloured one of `tertiary`, `secondary` and `error` is used.

use serde_json::{Map, Value};

use super::super::color::Color;
use super::super::{MAX_RADIUS, Mode, Skin};
use crate::fonts::FontSpec;
use crate::i18n::{Fill, gettext};

/// The names of a `[light]` or `[dark]` table and the roles that fill them,
/// the first role that is there counts.
const ROLES: [(&str, &[&str]); 26] = [
    ("window_bg", &["surface_container", "surface"]),
    ("window_fg", &["on_surface"]),
    ("view_bg", &["surface_container_low", "surface"]),
    ("view_fg", &["on_surface"]),
    ("headerbar_bg", &["surface_container", "surface"]),
    ("headerbar_fg", &["on_surface"]),
    ("sidebar_bg", &["surface_container_high", "surface"]),
    ("sidebar_fg", &["on_surface"]),
    ("secondary_sidebar_bg", &["surface_container", "surface"]),
    ("secondary_sidebar_fg", &["on_surface"]),
    ("card_bg", &["surface_container_high", "surface"]),
    ("card_fg", &["on_surface"]),
    ("popover_bg", &["surface_container_high", "surface"]),
    ("popover_fg", &["on_surface"]),
    ("dialog_bg", &["surface_container", "surface"]),
    ("dialog_fg", &["on_surface"]),
    ("overview_bg", &["surface_container_high", "surface"]),
    ("overview_fg", &["on_surface"]),
    ("thumbnail_bg", &["surface_container_high", "surface"]),
    ("thumbnail_fg", &["on_surface"]),
    ("accent", &["primary"]),
    ("accent_fg", &["on_primary"]),
    ("destructive", &["error"]),
    ("destructive_fg", &["on_error"]),
    ("error", &["error"]),
    ("error_fg", &["on_error"]),
];

/// The least difference between the channels of a colour that is not taken for
/// a shade of grey.
const MIN_CHROMA: u8 = 48;

/// Adwaita draws the selected row of a sidebar with a veil of the text
/// colour. The shell's GTK sheet, which the user may have in `gtk.css`, gives
/// it a surface colour that can equal the sidebar's.
const RULES: &str = "\
.navigation-sidebar > row:selected, .navigation-sidebar > child:selected \
{ background-color: alpha(currentColor, 0.1); color: inherit; }\n\
.navigation-sidebar > row:selected:hover, .navigation-sidebar > child:selected:hover \
{ background-color: alpha(currentColor, 0.13); }\n";

const GREY_ACCENT_RULES: &str = "@define-color lcmd_usage_bar alpha(@accent_bg_color, 0.25);\n";

/// The skin of the shell's files; `None` when the colours cannot be used.
pub fn parse(
    colors: &str,
    typography: Option<&str>,
    layout: Option<&str>,
) -> (Option<Skin>, Vec<String>) {
    let mut messages = Vec::new();
    let file: Option<Value> = serde_json::from_str(colors).ok();
    let mut skin = Skin::default();
    if let Some(file) = &file {
        for mode in [Mode::Light, Mode::Dark] {
            if let Some(roles) = file
                .get("colors")
                .and_then(|colors| colors.get(mode.section()))
                .and_then(Value::as_object)
            {
                table(&mut skin, mode, roles);
            }
        }
        skin.preferred = match file.get("mode").and_then(Value::as_str) {
            Some("light") => Some(Mode::Light),
            Some("dark") => Some(Mode::Dark),
            _ => None,
        };
    }
    if skin.light.is_empty() && skin.dark.is_empty() {
        messages.push(
            // Translators: {file} is a file of the desktop shell
            // Dux (DankMaterialShell).
            gettext("{file} has no colors lcmd can use.").fill(&[("file", &"dms-colors.json")]),
        );
        return (None, messages);
    }
    skin.rules.push(RULES);
    // A grey accent is as light or dark as the text: keep what is filled with
    // a veil of it faint enough for the text on it.
    if skin.light.contains_key("mark") || skin.dark.contains_key("mark") {
        skin.rules.push(GREY_ACCENT_RULES);
    }
    if let Some(text) = typography {
        fonts(&mut skin, text, &mut messages);
    }
    skin.shape.radius = layout.and_then(radius);
    (Some(skin), messages)
}

fn table(skin: &mut Skin, mode: Mode, roles: &Map<String, Value>) {
    let role = |name: &str| {
        roles
            .get(name)
            .and_then(Value::as_str)
            .and_then(Color::parse)
            .map(Color::opaque)
    };
    // Without these three the rest would not fit together.
    if ROLES[..4]
        .iter()
        .chain(&ROLES[20..21])
        .any(|(_, names)| !names.iter().any(|name| role(name).is_some()))
    {
        return;
    }
    let colors = match mode {
        Mode::Light => &mut skin.light,
        Mode::Dark => &mut skin.dark,
    };
    for (key, names) in ROLES {
        if let Some(color) = names.iter().find_map(|name| role(name)) {
            colors.insert(key, color);
        }
    }
    if let Some(mark) = mark(colors.get("view_bg"), colors.get("window_bg"), &role) {
        colors.insert("mark", mark);
    }
    // The shell's colours are corrected without telling: there is nobody who
    // wrote them for lcmd.
    skin.silent.extend(colors.keys().map(|key| (mode, *key)));
}

/// The colour of marked files, when the accent cannot carry them.
fn mark(
    view: Option<&Color>,
    window: Option<&Color>,
    role: &impl Fn(&str) -> Option<Color>,
) -> Option<Color> {
    let backgrounds = [*view?, *window?];
    let coloured = |color: Color| {
        let color = color.readable_on(&backgrounds);
        let channels = [color.red, color.green, color.blue];
        let highest = channels.into_iter().max().unwrap_or(0);
        let lowest = channels.into_iter().min().unwrap_or(0);
        highest - lowest >= MIN_CHROMA
    };
    if role("primary").is_some_and(coloured) {
        return None;
    }
    ["tertiary", "secondary", "error"]
        .into_iter()
        .filter_map(role)
        .find(|color| coloured(*color))
}

/// Only the families: GTK gets the sizes from the desktop's settings, and
/// `fontScale` scales the shell's own text.
fn fonts(skin: &mut Skin, text: &str, messages: &mut Vec<String>) {
    let Ok(file) = serde_json::from_str::<Value>(text) else {
        messages.push(
            // Translators: {file} is a file of the desktop shell
            // Dux (DankMaterialShell).
            gettext("{file} is not valid; the fonts are not used.")
                .fill(&[("file", &"dms-typography.json")]),
        );
        return;
    };
    let font = |key: &str| {
        file.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|family| {
                !family.is_empty() && family.len() <= 200 && !family.chars().any(char::is_control)
            })
            .map(|family| FontSpec::new(family, None))
    };
    let family = font("fontFamily");
    let mono = font("monoFontFamily");
    skin.fonts.file_list.clone_from(&family);
    skin.fonts.interface = family;
    skin.fonts.viewer.clone_from(&mono);
    skin.fonts.terminal = mono;
}

/// The first `geometry-corner-radius N` of a KDL file, comments left out.
fn radius(layout: &str) -> Option<u8> {
    layout.lines().find_map(|line| {
        let line = line.split("//").next().unwrap_or_default();
        let mut words = line.split_whitespace();
        words.find(|word| *word == "geometry-corner-radius")?;
        let value: f64 = words.next()?.trim_end_matches([';', '}']).parse().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        // Clamped, so the conversion cannot truncate or wrap.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let pixels = value.min(f64::from(MAX_RADIUS)).round() as u8;
        Some(pixels)
    })
}
