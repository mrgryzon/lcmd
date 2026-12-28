//! Colour resolution for the emulator's cells.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

use crate::term::palette::Theme;

/// What a terminal colour means in the current theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub theme: Theme,
}

fn rgb(value: u32) -> Rgb {
    let [_, r, g, b] = value.to_be_bytes();
    Rgb { r, g, b }
}

/// `0xRRGGBB` of an RGB triple.
#[must_use]
pub fn pack(color: Rgb) -> u32 {
    u32::from_be_bytes([0, color.r, color.g, color.b])
}

/// The colour as drawn at two thirds of its intensity.
fn dim(color: Rgb) -> Rgb {
    let scale = |channel: u8| u8::try_from(u16::from(channel) * 2 / 3).unwrap_or(u8::MAX);
    Rgb {
        r: scale(color.r),
        g: scale(color.g),
        b: scale(color.b),
    }
}

/// Smallest contrast ratio (WCAG) between a palette-coloured foreground and
/// its background: 4.5:1, the WCAG AA level for normal-size text (3:1, the
/// large-text level, left PowerShell's grey tokens faint). The light theme's
/// own colours all pass on its background (the weakest is 4.7:1), so only
/// near-invisible ones such as bright white are repaired there; on the dark
/// background the theme's darker blue, purple and red are lightened a little.
pub const MIN_CONTRAST: f64 = 4.5;

fn linear(channel: u8) -> f64 {
    let value = f64::from(channel) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance, 0 (black) to 1 (white).
#[must_use]
pub fn luminance(color: Rgb) -> f64 {
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// WCAG contrast ratio of two colours, 1 (equal) to 21 (black on white).
#[must_use]
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `color` moved by `amount` (0 to 1) towards `target` (0 or 255) in each
/// channel, which keeps its hue.
fn toward(color: Rgb, target: u8, amount: f64) -> Rgb {
    let mix = |channel: u8| {
        let from = f64::from(channel);
        let value = from + (f64::from(target) - from) * amount;
        // Rounded into 0..=255 by construction.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = value.round().clamp(0.0, 255.0) as u8;
        byte
    };
    Rgb {
        r: mix(color.r),
        g: mix(color.g),
        b: mix(color.b),
    }
}

/// The least change to `foreground` (towards black on a light background,
/// towards white on a dark one) that gives `minimum` contrast against
/// `background`; the colour itself when it already does. When the preferred
/// direction cannot reach it, the other one is tried, then the better end.
#[must_use]
pub fn ensure_contrast(foreground: Rgb, background: Rgb, minimum: f64) -> Rgb {
    if contrast_ratio(foreground, background) >= minimum {
        return foreground;
    }
    let black = Rgb { r: 0, g: 0, b: 0 };
    let white = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    // Black beats white as a text colour on every background lighter than
    // the crossover (luminance about 0.179).
    let light_background = contrast_ratio(black, background) >= contrast_ratio(white, background);
    let order = if light_background { [0, 255] } else { [255, 0] };
    for target in order {
        let end = if target == 0 { black } else { white };
        if contrast_ratio(end, background) < minimum {
            continue;
        }
        let (mut low, mut high) = (0.0_f64, 1.0_f64);
        for _ in 0..16 {
            let middle = f64::midpoint(low, high);
            if contrast_ratio(toward(foreground, target, middle), background) >= minimum {
                high = middle;
            } else {
                low = middle;
            }
        }
        return toward(foreground, target, high);
    }
    if contrast_ratio(black, background) >= contrast_ratio(white, background) {
        black
    } else {
        white
    }
}

/// The colours of one cell on their way to the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellColors {
    pub foreground: u32,
    pub fill: u32,
    pub foreground_palette: bool,
    pub fill_palette: bool,
}

impl CellColors {
    /// Exchange foreground and background (inverse video, selection).
    pub fn swap(&mut self) {
        std::mem::swap(&mut self.foreground, &mut self.fill);
        std::mem::swap(&mut self.foreground_palette, &mut self.fill_palette);
    }

    /// The foreground to draw: a palette colour is moved until it reaches
    /// [`MIN_CONTRAST`] against the background; true colour stays exact.
    #[must_use]
    pub fn visible_foreground(&self) -> u32 {
        if self.foreground_palette {
            pack(ensure_contrast(
                unpack(self.foreground),
                unpack(self.fill),
                MIN_CONTRAST,
            ))
        } else {
            self.foreground
        }
    }
}

fn unpack(value: u32) -> Rgb {
    rgb(value)
}

impl Palette {
    #[must_use]
    pub fn new(theme: Theme) -> Self {
        Self { theme }
    }

    /// Entry `index` of the 256-colour palette: the theme's 16, the 6x6x6
    /// cube and the grey ramp.
    #[must_use]
    pub fn indexed(&self, index: usize) -> Rgb {
        match index {
            0..=15 => rgb(self.theme.ansi[index]),
            16..=231 => {
                let index = index - 16;
                let level = |value: usize| match value {
                    0 => 0,
                    value => u8::try_from(55 + value * 40).unwrap_or(u8::MAX),
                };
                Rgb {
                    r: level(index / 36),
                    g: level(index / 6 % 6),
                    b: level(index % 6),
                }
            }
            232..=255 => {
                let value = u8::try_from(8 + (index - 232) * 10).unwrap_or(u8::MAX);
                Rgb {
                    r: value,
                    g: value,
                    b: value,
                }
            }
            _ => rgb(self.theme.foreground),
        }
    }

    /// Whether `color` comes from the palette (indexed or named) rather than
    /// being an exact true-colour value; only those are adjusted for
    /// contrast, like Windows Terminal's default.
    #[must_use]
    pub fn is_palette(color: Color) -> bool {
        !matches!(color, Color::Spec(_))
    }

    /// The foreground and background colours (`0xRRGGBB`) a cell is drawn
    /// with, before selection and cursor: inverse and faint applied, the
    /// foreground adjusted for contrast. Also whether each came from the
    /// palette.
    #[must_use]
    pub fn cell_colors(
        &self,
        fg: Color,
        bg: Color,
        flags: alacritty_terminal::term::cell::Flags,
        overrides: &Colors,
    ) -> CellColors {
        use alacritty_terminal::term::cell::Flags;
        let mut colors = CellColors {
            foreground: pack(self.resolve(fg, overrides)),
            fill: pack(self.resolve(bg, overrides)),
            foreground_palette: Self::is_palette(fg),
            fill_palette: Self::is_palette(bg),
        };
        if flags.contains(Flags::INVERSE) {
            colors.swap();
        }
        if flags.contains(Flags::DIM) {
            colors.foreground = pack(Self::dimmed(unpack(colors.foreground)));
        }
        colors
    }

    #[must_use]
    pub fn foreground(&self) -> Rgb {
        rgb(self.theme.foreground)
    }

    #[must_use]
    pub fn background(&self) -> Rgb {
        rgb(self.theme.background)
    }

    /// The colour of `color`; `overrides` are the colours programs set with
    /// OSC 4/10/11.
    #[must_use]
    pub fn resolve(&self, color: Color, overrides: &Colors) -> Rgb {
        match color {
            Color::Spec(color) => color,
            Color::Indexed(index) => {
                let index = usize::from(index);
                overrides[index].unwrap_or_else(|| self.indexed(index))
            }
            Color::Named(name) => {
                let index = name as usize;
                if let Some(color) = overrides[index] {
                    return color;
                }
                match name {
                    NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => {
                        self.foreground()
                    }
                    NamedColor::Background => self.background(),
                    NamedColor::DimForeground => dim(self.foreground()),
                    NamedColor::DimBlack
                    | NamedColor::DimRed
                    | NamedColor::DimGreen
                    | NamedColor::DimYellow
                    | NamedColor::DimBlue
                    | NamedColor::DimMagenta
                    | NamedColor::DimCyan
                    | NamedColor::DimWhite => {
                        dim(self.indexed(index - NamedColor::DimBlack as usize))
                    }
                    _ => self.indexed(index),
                }
            }
        }
    }

    /// The colour of dimmed (faint) text.
    #[must_use]
    pub fn dimmed(color: Rgb) -> Rgb {
        dim(color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::palette::theme;

    fn palette() -> Palette {
        Palette::new(theme(true))
    }

    #[test]
    fn indexed_colours_cover_ansi_cube_and_greys() {
        let palette = palette();
        assert_eq!(pack(palette.indexed(1)), theme(true).ansi[1]);
        assert_eq!(pack(palette.indexed(15)), theme(true).ansi[15]);
        // The cube: 16 is black, 21 full blue, 196 full red, 231 white.
        assert_eq!(pack(palette.indexed(16)), 0x00_00_00);
        assert_eq!(pack(palette.indexed(21)), 0x00_00_ff);
        assert_eq!(pack(palette.indexed(196)), 0xff_00_00);
        assert_eq!(pack(palette.indexed(231)), 0xff_ff_ff);
        assert_eq!(pack(palette.indexed(232)), 0x08_08_08);
        assert_eq!(pack(palette.indexed(255)), 0xee_ee_ee);
    }

    #[test]
    fn named_and_dim_colours_resolve() {
        let palette = palette();
        let overrides = Colors::default();
        let theme = theme(true);
        assert_eq!(
            pack(palette.resolve(Color::Named(NamedColor::Foreground), &overrides)),
            theme.foreground
        );
        assert_eq!(
            pack(palette.resolve(Color::Named(NamedColor::Background), &overrides)),
            theme.background
        );
        assert_eq!(
            pack(palette.resolve(Color::Named(NamedColor::Red), &overrides)),
            theme.ansi[1]
        );
        assert_eq!(
            pack(palette.resolve(Color::Named(NamedColor::BrightGreen), &overrides)),
            theme.ansi[10]
        );
        let dim_red = palette.resolve(Color::Named(NamedColor::DimRed), &overrides);
        assert_eq!(dim_red, dim(rgb(theme.ansi[1])));
        assert_eq!(
            palette.resolve(Color::Spec(Rgb { r: 1, g: 2, b: 3 }), &overrides),
            Rgb { r: 1, g: 2, b: 3 }
        );
    }

    #[test]
    fn program_overrides_win() {
        let palette = palette();
        let mut overrides = Colors::default();
        overrides[NamedColor::Background as usize] = Some(Rgb { r: 9, g: 9, b: 9 });
        overrides[200] = Some(Rgb { r: 1, g: 1, b: 1 });
        assert_eq!(
            palette.resolve(Color::Named(NamedColor::Background), &overrides),
            Rgb { r: 9, g: 9, b: 9 }
        );
        assert_eq!(
            palette.resolve(Color::Indexed(200), &overrides),
            Rgb { r: 1, g: 1, b: 1 }
        );
    }

    fn rgb3(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }

    #[test]
    fn contrast_ratio_matches_wcag() {
        let white = rgb3(255, 255, 255);
        let black = rgb3(0, 0, 0);
        assert!((contrast_ratio(black, white) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio(white, white) - 1.0).abs() < 1e-9);
        assert!((luminance(white) - 1.0).abs() < 1e-9);
        assert!(luminance(black).abs() < 1e-9);
    }

    #[test]
    fn white_on_white_becomes_readable_grey() {
        let white = rgb3(255, 255, 255);
        let fixed = ensure_contrast(white, white, MIN_CONTRAST);
        assert!(contrast_ratio(fixed, white) >= MIN_CONTRAST);
        assert!(fixed.r == fixed.g && fixed.g == fixed.b && fixed.r < 200);
    }

    #[test]
    fn readable_colours_are_unchanged() {
        let light = theme(false);
        let background = rgb(light.background);
        for index in [0, 1, 2, 4, 5, 9, 10, 12] {
            let color = rgb(light.ansi[index]);
            assert_eq!(ensure_contrast(color, background, MIN_CONTRAST), color);
        }
        let dark = theme(true);
        let background = rgb(dark.background);
        for index in [2, 6, 7, 9, 10, 11, 13, 14, 15] {
            let color = rgb(dark.ansi[index]);
            assert_eq!(ensure_contrast(color, background, MIN_CONTRAST), color);
        }
    }

    #[test]
    fn adjustment_keeps_hue_meets_threshold_and_is_idempotent() {
        let background = rgb3(255, 255, 255);
        let pale = rgb3(255, 230, 200);
        let fixed = ensure_contrast(pale, background, MIN_CONTRAST);
        assert!(contrast_ratio(fixed, background) >= MIN_CONTRAST);
        // Still orange-ish: red >= green >= blue.
        assert!(fixed.r >= fixed.g && fixed.g >= fixed.b);
        assert_eq!(ensure_contrast(fixed, background, MIN_CONTRAST), fixed);
        // Not darker than needed: a slightly lighter colour misses it.
        let lighter = toward(fixed, 255, 0.05);
        assert!(contrast_ratio(lighter, background) < MIN_CONTRAST + 0.2);
    }

    #[test]
    fn dark_background_lightens_and_mid_backgrounds_still_work() {
        let dark = rgb3(0x1e, 0x1e, 0x1e);
        let fixed = ensure_contrast(rgb3(0x12, 0x48, 0x8b), dark, MIN_CONTRAST);
        assert!(contrast_ratio(fixed, dark) >= MIN_CONTRAST);
        assert!(luminance(fixed) > luminance(rgb3(0x12, 0x48, 0x8b)));
        // Every foreground/background pair of both themes ends up readable
        // whenever one end of the range can be.
        for theme in [theme(false), theme(true)] {
            for background in theme.ansi.iter().chain([&theme.background]) {
                let background = rgb(*background);
                for foreground in theme.ansi {
                    let fixed = ensure_contrast(rgb(foreground), background, MIN_CONTRAST);
                    assert!(contrast_ratio(fixed, background) >= MIN_CONTRAST);
                    assert_eq!(ensure_contrast(fixed, background, MIN_CONTRAST), fixed);
                }
            }
        }
    }

    #[test]
    fn only_palette_colours_are_adjusted() {
        assert!(Palette::is_palette(Color::Indexed(7)));
        assert!(Palette::is_palette(Color::Named(NamedColor::White)));
        assert!(!Palette::is_palette(Color::Spec(rgb3(1, 2, 3))));
    }
}
