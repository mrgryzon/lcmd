//! How much of the view color has to lie over a picture for text to stay
//! readable on it, computed from the picture.

use super::color::{Color, TEXT_CONTRAST};

/// The side of the areas a picture is judged by, in pixels: smaller than a
/// letter, larger than a speck.
const AREA: usize = 4;
/// Kept of the lightest and of the darkest areas, over black and over white.
const KEPT: usize = 32;

/// The lightest and darkest areas of the part `region` (left, top, right,
/// bottom) of an RGBA picture with straight alpha.
pub fn extremes(rgba: &[u8], stride: usize, region: (usize, usize, usize, usize)) -> Vec<Color> {
    let (left, top, right, bottom) = region;
    let mut areas = Vec::new();
    for y in (top..bottom).step_by(AREA) {
        for x in (left..right).step_by(AREA) {
            let mut sum = [0_u64; 3];
            let (mut alpha, mut count) = (0_u64, 0_u64);
            for row in y..(y + AREA).min(bottom) {
                for column in x..(x + AREA).min(right) {
                    let at = row * stride + column * 4;
                    let Some(pixel) = rgba.get(at..at + 4) else {
                        continue;
                    };
                    let a = u64::from(pixel[3]);
                    for channel in 0..3 {
                        sum[channel] += u64::from(pixel[channel]) * a;
                    }
                    alpha += a;
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let byte = |value: u64| u8::try_from(value).unwrap_or(u8::MAX);
            let channel = |sum: u64| byte(sum.checked_div(alpha).unwrap_or(0));
            areas.push(Color {
                red: channel(sum[0]),
                green: channel(sum[1]),
                blue: channel(sum[2]),
                alpha: byte(alpha / count),
            });
        }
    }
    let mut kept = Vec::new();
    for under in [Color::BLACK, Color::WHITE] {
        areas.sort_by(|a, b| {
            a.over(under)
                .luminance()
                .total_cmp(&b.over(under).luminance())
        });
        kept.extend(areas.iter().take(KEPT));
        kept.extend(areas.iter().rev().take(KEPT));
    }
    kept
}

/// What text on a veiled picture is drawn over and under.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    /// The color behind the picture, which is also the veil's.
    pub background: Color,
    /// A translucent fill over the veil, such as the cursor's.
    pub tint: Option<Color>,
}

/// Whether text of color `text` is readable on every sample under a veil of
/// strength `veil`. The text has to stay on the same side (lighter or darker)
/// as on the plain background.
fn readable(samples: &[Color], surface: Surface, text: Color, veil: f64) -> bool {
    let tinted = |color: Color| surface.tint.map_or(color, |tint| tint.over(color));
    let side = |background: Color| text.over(background).luminance() < background.luminance();
    let plain = side(tinted(surface.background));
    samples.iter().all(|sample| {
        let under = tinted(
            sample
                .over(surface.background)
                .mix(surface.background, veil),
        );
        text.contrast(under) >= TEXT_CONTRAST && side(under) == plain
    })
}

/// The weakest veil, in whole percents as a fraction, under which `text` is
/// readable; `None` when it is not readable even on the plain background.
pub fn minimum_veil(samples: &[Color], surface: Surface, text: Color) -> Option<f64> {
    let at = |percent: u8| readable(samples, surface, text, f64::from(percent) / 100.0);
    if !at(100) {
        return None;
    }
    let (mut low, mut high) = (0_u8, 100_u8);
    while low < high {
        let middle = u8::midpoint(low, high);
        if at(middle) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    Some(f64::from(low) / 100.0)
}
