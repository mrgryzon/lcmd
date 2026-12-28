//! Conversion of wide-gamut and HDR colours to 8-bit sRGB, by the colour
//! description that AVIF and JPEG XL keep as code points (ITU-T H.273). ICC
//! profiles are ignored, as they are for JPEG.

/// The colour description of a picture, reduced to what is told apart here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Colour {
    pub(super) primaries: Primaries,
    pub(super) transfer: Transfer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Primaries {
    /// sRGB and BT.709, and everything unknown.
    Srgb,
    Bt2020,
    P3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Transfer {
    /// sRGB, and the curves of SDR video, which are shown as if they were sRGB.
    Srgb,
    Linear,
    /// SMPTE ST 2084 (HDR10).
    Pq,
    /// Hybrid log-gamma.
    Hlg,
}

/// What diffuse white is in an HDR picture, in cd/m² (ITU-R BT.2408).
const HDR_WHITE: f64 = 203.0;
/// Up to this share of white HDR colours stay as they are; brighter ones are
/// compressed into the rest.
const KNEE: f32 = 0.7;
const STEPS: usize = 4096;

/// Tables and matrix for a [`Colour`].
pub(super) struct Converter {
    /// Linear light, 1 being white, by encoded value.
    linear: Vec<f32>,
    matrix: [[f32; 3]; 3],
    hdr: bool,
    /// sRGB by the square root of linear light (which spreads dark values).
    encoded: Vec<u8>,
}

impl Converter {
    /// `None` when the colours can be used as they are.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Tables of small numbers.
    pub(super) fn new(colour: Colour) -> Option<Self> {
        if colour.primaries == Primaries::Srgb && colour.transfer == Transfer::Srgb {
            return None;
        }
        let steps = || (0..STEPS).map(|step| step as f64 / (STEPS - 1) as f64);
        Some(Self {
            linear: steps()
                .map(|value| to_linear(colour.transfer, value) as f32)
                .collect(),
            matrix: match colour.primaries {
                Primaries::Srgb => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                Primaries::Bt2020 => [
                    [1.6605, -0.5876, -0.0729],
                    [-0.1246, 1.1329, -0.0083],
                    [-0.0182, -0.1006, 1.1188],
                ],
                Primaries::P3 => [
                    [1.2249, -0.2249, 0.0],
                    [-0.0420, 1.0420, 0.0],
                    [-0.0196, -0.0786, 1.0982],
                ],
            },
            hdr: matches!(colour.transfer, Transfer::Pq | Transfer::Hlg),
            encoded: steps()
                .map(|root| (srgb_encoded(root * root) * 255.0).round() as u8)
                .collect(),
        })
    }

    /// Converts encoded values (0 to 1; others are clamped).
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Clamped to the table.
    pub(super) fn convert(&self, encoded: [f32; 3]) -> [u8; 3] {
        let index = |value: f32| (value.clamp(0.0, 1.0) * (STEPS - 1) as f32 + 0.5) as usize;
        let light = encoded.map(|value| self.linear[index(value)]);
        let mut light = self
            .matrix
            .map(|row| (row[0] * light[0] + row[1] * light[1] + row[2] * light[2]).max(0.0));
        if self.hdr {
            // Scaled by the brightest channel, which keeps the hue.
            let peak = light[0].max(light[1]).max(light[2]);
            if peak > KNEE {
                let over = (peak - KNEE) / (1.0 - KNEE);
                let scale = (KNEE + (1.0 - KNEE) * over / (1.0 + over)) / peak;
                light = light.map(|value| value * scale);
            }
        }
        light.map(|value| self.encoded[index(value.min(1.0).sqrt())])
    }
}

/// Linear light of an encoded value, 1 being (diffuse) white.
fn to_linear(transfer: Transfer, value: f64) -> f64 {
    match transfer {
        Transfer::Linear => value,
        Transfer::Srgb if value <= 0.04045 => value / 12.92,
        Transfer::Srgb => ((value + 0.055) / 1.055).powf(2.4),
        Transfer::Pq => {
            let root = value.powf(1.0 / 78.84375);
            let light = (root - 0.835_937_5).max(0.0) / (18.851_562_5 - 18.6875 * root);
            light.powf(1.0 / 0.159_301_757_812_5) * 10_000.0 / HDR_WHITE
        }
        Transfer::Hlg => {
            let scene = if value <= 0.5 {
                value * value / 3.0
            } else {
                (((value - 0.559_910_73) / 0.178_832_77).exp() + 0.284_668_92) / 12.0
            };
            // The system gamma of a display with a peak of 1000 cd/m².
            scene.powf(1.2) * 1000.0 / HDR_WHITE
        }
    }
}

fn srgb_encoded(light: f64) -> f64 {
    if light <= 0.003_130_8 {
        light * 12.92
    } else {
        1.055 * light.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(primaries: Primaries, transfer: Transfer, encoded: [f32; 3]) -> [u8; 3] {
        Converter::new(Colour {
            primaries,
            transfer,
        })
        .unwrap()
        .convert(encoded)
    }

    #[test]
    fn plain_srgb_needs_no_conversion() {
        assert!(
            Converter::new(Colour {
                primaries: Primaries::Srgb,
                transfer: Transfer::Srgb
            })
            .is_none()
        );
    }

    #[test]
    fn greys_keep_their_value_in_every_gamut() {
        for primaries in [Primaries::Bt2020, Primaries::P3] {
            for value in [0.0, 0.1, 0.25, 0.5, 0.75, 1.0_f32] {
                let wanted = value * 255.0;
                for channel in convert(primaries, Transfer::Srgb, [value; 3]) {
                    assert!(
                        (f32::from(channel) - wanted).abs() <= 1.5,
                        "{value} {channel}"
                    );
                }
            }
        }
    }

    #[test]
    fn linear_light_is_encoded() {
        let [grey, ..] = convert(Primaries::Srgb, Transfer::Linear, [0.2140; 3]);
        assert!((127..=129).contains(&grey), "{grey}");
    }

    #[test]
    fn hdr_is_dark_to_bright_without_clipping_early() {
        for transfer in [Transfer::Pq, Transfer::Hlg] {
            let mut last = 0;
            for step in 0..=20_u8 {
                let [grey, ..] = convert(Primaries::Bt2020, transfer, [f32::from(step) / 20.0; 3]);
                assert!(grey >= last, "{transfer:?} {step}");
                last = grey;
            }
            assert!(last > 245, "{transfer:?} {last}");
        }
        // 203 cd/m² in PQ: diffuse white, bright but below the highlights.
        let [white, ..] = convert(Primaries::Bt2020, Transfer::Pq, [0.5807; 3]);
        assert!((225..=245).contains(&white), "{white}");
    }
}
