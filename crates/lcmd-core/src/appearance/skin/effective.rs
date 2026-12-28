//! The appearance in force: what the user chose, with every setting left at
//! "From the skin" taken from the skin (or the app's default).

use super::{Density, Mode, Skin};
use crate::config::{AppearanceConfig, FROM_SKIN};
use crate::fonts::FontSpec;

/// What decides besides the settings and the skin.
#[derive(Clone, Copy, Debug, Default)]
pub struct Surroundings {
    pub dark: bool,
    pub high_contrast: bool,
}

/// `chosen` with no "From the skin" left in it: `theme` is `system`, `light`
/// or `dark`; `accent_color` is `system` or an accent name (the skin's own
/// accent is part of its style sheet); `mark_color` is a colour, or empty for
/// the accent; the icon themes are folder names, or empty for the system's;
/// an empty font is the system's.
#[must_use]
pub fn effective(
    chosen: &AppearanceConfig,
    skin: &Skin,
    surroundings: Surroundings,
) -> AppearanceConfig {
    let mut result = chosen.clone();
    let from_skin = |value: &str| value == FROM_SKIN;
    if from_skin(&chosen.theme) {
        // High contrast switches the skin's colours off, and with them the
        // reason to keep one of light and dark.
        let forced = (!surroundings.high_contrast)
            .then(|| skin.only_mode())
            .flatten();
        let preferred = (!surroundings.high_contrast)
            .then_some(skin.preferred)
            .flatten();
        match (forced, preferred) {
            (Some(mode), _) => mode.section(),
            // Unless the desktop states otherwise.
            (None, Some(mode)) => mode.pick("prefer-light", "prefer-dark"),
            (None, None) => "system",
        }
        .clone_into(&mut result.theme);
    }
    if from_skin(&chosen.accent_color) {
        "system".clone_into(&mut result.accent_color);
    }
    if from_skin(&chosen.mark_color) {
        let mode = if surroundings.dark {
            Mode::Dark
        } else {
            Mode::Light
        };
        result.mark_color = (!surroundings.high_contrast)
            .then(|| skin.mark_color(mode))
            .flatten()
            .map_or_else(String::new, |color| color.to_string());
    }
    if from_skin(&chosen.layout_density) {
        match skin.shape.density {
            Some(Density::Compact) => "compact",
            Some(Density::Regular) | None => "regular",
        }
        .clone_into(&mut result.layout_density);
    }
    for (value, theme) in [
        (&mut result.file_icon_theme, &skin.icon_themes.files),
        (
            &mut result.interface_icon_theme,
            &skin.icon_themes.interface,
        ),
    ] {
        if from_skin(value) {
            *value = theme.clone().unwrap_or_default();
        }
    }
    // A size chosen without a family goes over the skin's or the system's font.
    let font = |value: &mut FontSpec, skin: &Option<FontSpec>| {
        let size = value.size;
        if value.is_system_default() {
            *value = skin.clone().unwrap_or_default();
        } else if value.is_explicit_system() {
            *value = FontSpec::default();
        } else {
            return;
        }
        value.size = size.or(value.size);
    };
    font(&mut result.fonts.file_list, &skin.fonts.file_list);
    font(&mut result.fonts.viewer, &skin.fonts.viewer);
    font(&mut result.fonts.terminal, &skin.fonts.terminal);
    font(&mut result.fonts.interface, &skin.fonts.interface);
    result
}
