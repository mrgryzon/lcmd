//! Colours of a skin and the WCAG 2.x contrast rules.

use std::fmt;

/// The contrast text needs against what it is drawn on.
pub const TEXT_CONTRAST: f64 = 4.5;

/// A colour with 8-bit channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

impl Color {
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const WHITE: Self = Self::rgb(255, 255, 255);

    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self {
            red,
            green,
            blue,
            alpha: 255,
        }
    }

    /// An opaque colour from `0xRRGGBB`.
    pub const fn hex(rgb: u32) -> Self {
        let [_, red, green, blue] = rgb.to_be_bytes();
        Self::rgb(red, green, blue)
    }

    /// Reads `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(r, g, b)` and
    /// `rgba(r, g, b, a)` (alpha from 0 to 1).
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(digits) = text.strip_prefix('#') {
            return Self::parse_hex(digits);
        }
        let lower = text.to_ascii_lowercase();
        let (arguments, with_alpha) = if let Some(rest) = lower.strip_prefix("rgba(") {
            (rest, true)
        } else {
            (lower.strip_prefix("rgb(")?, false)
        };
        let mut parts = arguments.strip_suffix(')')?.split(',').map(str::trim);
        let mut channel = || parts.next()?.parse::<u8>().ok();
        let (red, green, blue) = (channel()?, channel()?, channel()?);
        let alpha = if with_alpha {
            let value: f64 = parts.next()?.parse().ok()?;
            if !(0.0..=1.0).contains(&value) {
                return None;
            }
            byte(value * 255.0)
        } else {
            255
        };
        parts.next().is_none().then_some(Self {
            red,
            green,
            blue,
            alpha,
        })
    }

    fn parse_hex(digits: &str) -> Option<Self> {
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let pair = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        let single = |at: usize| {
            u8::from_str_radix(&digits[at..=at], 16)
                .ok()
                .map(|v| v * 17)
        };
        Some(match digits.len() {
            3 => Self::rgb(single(0)?, single(1)?, single(2)?),
            6 => Self::rgb(pair(0)?, pair(2)?, pair(4)?),
            8 => Self {
                alpha: pair(6)?,
                ..Self::rgb(pair(0)?, pair(2)?, pair(4)?)
            },
            _ => return None,
        })
    }

    #[must_use]
    pub fn opaque(self) -> Self {
        Self { alpha: 255, ..self }
    }

    /// `self` painted over the opaque `under`.
    #[must_use]
    pub fn over(self, under: Self) -> Self {
        under.mix(self.opaque(), f64::from(self.alpha) / 255.0)
    }

    /// `amount` (0 to 1) of `other` mixed into `self`; the result is opaque.
    #[must_use]
    pub fn mix(self, other: Self, amount: f64) -> Self {
        let channel = |a: u8, b: u8| byte(f64::from(a) + (f64::from(b) - f64::from(a)) * amount);
        Self::rgb(
            channel(self.red, other.red),
            channel(self.green, other.green),
            channel(self.blue, other.blue),
        )
    }

    pub(super) fn luminance(self) -> f64 {
        let linear = |channel: u8| {
            let value = f64::from(channel) / 255.0;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(self.red) + 0.7152 * linear(self.green) + 0.0722 * linear(self.blue)
    }

    /// The contrast ratio of this colour (composited) on `background`.
    pub fn contrast(self, background: Self) -> f64 {
        let text = self.over(background).luminance();
        let under = background.luminance();
        let (high, low) = if text > under {
            (text, under)
        } else {
            (under, text)
        };
        (high + 0.05) / (low + 0.05)
    }

    /// Whether text of this colour is readable on every one of `backgrounds`.
    pub fn is_readable_on(self, backgrounds: &[Self]) -> bool {
        backgrounds
            .iter()
            .all(|background| self.contrast(*background) >= TEXT_CONTRAST)
    }

    /// This colour if it is readable on all of `backgrounds`, else the
    /// nearest mix with black or white that is (or, when the backgrounds
    /// are too unlike for any colour, the best of black and white).
    #[must_use]
    pub fn readable_on(self, backgrounds: &[Self]) -> Self {
        if self.is_readable_on(backgrounds) {
            return self;
        }
        for step in 1..=20 {
            let amount = f64::from(step) / 20.0;
            for end in [Self::BLACK, Self::WHITE] {
                let mixed = self
                    .over(backgrounds.first().copied().unwrap_or(end))
                    .mix(end, amount);
                if mixed.is_readable_on(backgrounds) {
                    return mixed;
                }
            }
        }
        Self::text_on(backgrounds)
    }

    /// White or black, whichever reads better on all of `backgrounds`
    /// (white when both are readable).
    pub fn text_on(backgrounds: &[Self]) -> Self {
        let worst = |color: Self| {
            backgrounds
                .iter()
                .map(|background| color.contrast(*background))
                .fold(f64::INFINITY, f64::min)
        };
        let white = worst(Self::WHITE);
        if white >= TEXT_CONTRAST || white >= worst(Self::BLACK) {
            Self::WHITE
        } else {
            Self::BLACK
        }
    }
}

/// A channel value rounded and clamped to 0..=255.
fn byte(value: f64) -> u8 {
    // Clamped first, so the conversion cannot truncate or wrap.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = value.clamp(0.0, 255.0).round() as u8;
    byte
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            red,
            green,
            blue,
            alpha,
        } = *self;
        if alpha == 255 {
            write!(f, "#{red:02x}{green:02x}{blue:02x}")
        } else {
            write!(
                f,
                "rgba({red}, {green}, {blue}, {:.3})",
                f64::from(alpha) / 255.0
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn colours_are_read_in_the_documented_forms() {
        assert_eq!(Color::parse("#f80"), Some(Color::rgb(255, 136, 0)));
        assert_eq!(Color::parse(" #FF8800 "), Some(Color::rgb(255, 136, 0)));
        assert_eq!(Color::parse("#ff880080").unwrap().alpha, 128);
        assert_eq!(Color::parse("rgb(1, 2, 3)"), Some(Color::rgb(1, 2, 3)));
        assert_eq!(Color::parse("rgba(1,2,3,0.5)").unwrap().alpha, 128);
        for bad in [
            "",
            "red",
            "#ff",
            "#ggg",
            "#ffé",
            "rgb(1,2)",
            "rgb(1,2,3,4)",
            "rgb(256,0,0)",
            "rgba(1,2,3,2)",
            "url(x)",
            "#+1+1+1",
        ] {
            assert_eq!(Color::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn contrast_of_black_and_white_is_21() {
        assert!((Color::BLACK.contrast(Color::WHITE) - 21.0).abs() < 0.01);
    }

    proptest! {
        #[test]
        fn every_background_gets_readable_text(
            fr in any::<u8>(), fg in any::<u8>(), fb in any::<u8>(), fa in any::<u8>(),
            r in any::<u8>(), g in any::<u8>(), b in any::<u8>(),
        ) {
            let background = Color::rgb(r, g, b);
            let text = Color { red: fr, green: fg, blue: fb, alpha: fa };
            prop_assert!(text.readable_on(&[background]).is_readable_on(&[background]));
            prop_assert!(Color::text_on(&[background]).is_readable_on(&[background]));
        }

        #[test]
        fn printed_colours_are_read_back(r in any::<u8>(), g in any::<u8>(), b in any::<u8>()) {
            let color = Color::rgb(r, g, b);
            prop_assert_eq!(Color::parse(&color.to_string()), Some(color));
        }
    }
}
