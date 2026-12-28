//! Theme colours of the terminal (GNOME Console / Adwaita style), shared by
//! the backends.

/// Foreground, background and the 16 ANSI colours as `0xRRGGBB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub foreground: u32,
    pub background: u32,
    pub ansi: [u32; 16],
}

thread_local! {
    /// Foreground and background a skin gives in light and in dark.
    static SKIN: std::cell::Cell<[Option<(u32, u32)>; 2]> =
        const { std::cell::Cell::new([None, None]) };
}

/// The colours of a skin, `(foreground, background)` as `0xRRGGBB`; `None`
/// for the usual ones.
pub(super) fn set_skin(light: Option<(u32, u32)>, dark: Option<(u32, u32)>) {
    SKIN.set([light, dark]);
}

/// The theme for a dark or light libadwaita colour scheme, with the
/// foreground and background of the skin, if it has them.
#[must_use]
pub fn theme(dark: bool) -> Theme {
    let mut theme = own_theme(dark);
    if let Some((foreground, background)) = SKIN.get()[usize::from(dark)] {
        theme.foreground = foreground;
        theme.background = background;
    }
    theme
}

fn own_theme(dark: bool) -> Theme {
    if dark {
        Theme {
            foreground: 0xff_ff_ff,
            background: 0x1e_1e_1e,
            ansi: [
                0x24_1f_31,
                0xc0_1c_28,
                0x26_a2_69,
                0xa2_73_4c,
                0x12_48_8b,
                0xa3_47_ba,
                0x2a_a1_b3,
                0xd0_cf_cc,
                0x005e_5c64,
                0xf6_61_51,
                0x33_d1_7a,
                0xe9_ad_0c,
                0x2a_7b_de,
                0xc0_61_cb,
                0x33_c7_de,
                0xff_ff_ff,
            ],
        }
    } else {
        Theme {
            foreground: 0x2e_34_36,
            background: 0xff_ff_ff,
            ansi: [
                0x24_1f_31,
                0xa5_1d_2d,
                0x1b_75_4d,
                0x86_5e_3c,
                0x1a_5f_b4,
                0x81_3d_9c,
                0x18_75_82,
                0xc0_bf_bc,
                0x005e_5c64,
                0xc0_1c_28,
                0x21_84_57,
                0x94_6b_00,
                0x1c_71_d8,
                0x91_41_ac,
                0x1b_7c_8b,
                0xf6_f5_f4,
            ],
        }
    }
}

/// A GDK colour from `0xRRGGBB`.
#[must_use]
pub fn rgba(rgb: u32) -> gtk::gdk::RGBA {
    let [_, red, green, blue] = rgb.to_be_bytes();
    gtk::gdk::RGBA::new(
        f32::from(red) / 255.0,
        f32::from(green) / 255.0,
        f32::from(blue) / 255.0,
        1.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_have_distinct_backgrounds_and_sixteen_colours() {
        let dark = theme(true);
        let light = theme(false);
        assert_ne!(dark.background, light.background);
        assert_eq!(dark.ansi.len(), 16);
        // Bright white on the dark theme is the foreground; black is dark.
        assert_eq!(dark.ansi[15], dark.foreground);
        assert_eq!(light.ansi[0], 0x24_1f_31);
    }

    #[test]
    fn rgba_splits_channels() {
        let color = rgba(0xff_80_00);
        assert!((color.red() - 1.0).abs() < 1e-6);
        assert!((color.green() - 128.0 / 255.0).abs() < 1e-6);
        assert!(color.blue().abs() < 1e-6);
    }
}
