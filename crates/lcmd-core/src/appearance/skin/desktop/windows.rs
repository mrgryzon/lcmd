//! Windows: the exact accent colour and, on Windows 11, its fonts, corners and
//! icons.
//!
//! libadwaita follows light and dark, high contrast and the nearest of its nine
//! accents. The exact accent's shades are in the registry, in the palette
//! `WinUI` takes its colours from. (`DWM`'s `AccentColor`, the colour of title
//! bars, is the chosen colour as it is; for many accents, very light and very
//! dark ones above all, the palette's is another one.) `WinUI` fills
//! controls with a darker shade in light mode, with white text, and a lighter
//! one in dark mode, with black text, and writes accented text one shade
//! further that way; the skin does the same (`Common_themeresources_any.xaml`
//! of microsoft-ui-xaml).

use super::super::color::Color;
use super::super::{Mode, Skin};
use crate::fonts::FontSpec;

/// Where among the program's resources the interface icons of Windows 11 are:
/// Microsoft's Fluent UI System Icons, under the names of the icons they
/// replace.
pub const ICONS: &str = "/io/github/mrgryzon/lcmd/fluent";

/// GTK draws the arrows of submenus with those of "Forward" and "Back", which
/// are arrows with a stem in Windows' icons; Windows' menus have chevrons.
const SUBMENU_ARROWS: &str = "
popover.menu arrow.right { -gtk-icon-source: -gtk-icontheme(\"pan-end-symbolic\"); }
popover.menu arrow.left { -gtk-icon-source: -gtk-icontheme(\"pan-start-symbolic\"); }
";

/// The first build of Windows 11.
pub const WINDOWS_11_BUILD: u32 = 22000;

/// The corner radius of Windows 11's controls. Its windows and dialogs have
/// 8 px; the engine makes larger surfaces half as round again.
const RADIUS: u8 = 4;

/// The font of Windows 11's own interface; GTK takes "Segoe UI".
const INTERFACE_FONT: &str = "Segoe UI Variable Text";
const MONOSPACE_FONT: &str = "Cascadia Mono";

/// Eight colours of four bytes: red, green, blue and one that is not used.
const PALETTE_BYTES: usize = 32;
/// Where in the palette the shades are, from the lightest: three lighter ones,
/// the accent, three darker ones (and one colour of another use).
const LIGHT_3: usize = 0;
const LIGHT_2: usize = 1;
const DARK_1: usize = 4;
const DARK_2: usize = 5;

/// What is read from the registry; `None` for what is not there or has
/// another type.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Values {
    /// `AccentPalette` of `Explorer\Accent`.
    pub palette: Option<Vec<u8>>,
    pub build: Option<u32>,
}

/// The reading of the registry.
pub trait Registry: std::fmt::Debug + Send + Sync {
    fn values(&self) -> Values;
}

/// The registry of this system.
#[cfg(windows)]
#[derive(Debug)]
pub struct SystemRegistry;

#[cfg(windows)]
impl Registry for SystemRegistry {
    fn values(&self) -> Values {
        use windows_registry::{CURRENT_USER, LOCAL_MACHINE, Type};

        Values {
            palette: CURRENT_USER
                .open(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent")
                .and_then(|key| key.get_value("AccentPalette"))
                .ok()
                .filter(|value| value.ty() == Type::Bytes)
                .map(|value| value.to_vec()),
            build: LOCAL_MACHINE
                .open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
                .and_then(|key| key.get_string("CurrentBuildNumber"))
                .ok()
                .and_then(|text| text.trim().parse().ok()),
        }
    }
}

/// The resources with the icons of the system the values come from; none on
/// Windows 10, whose own look is another one.
#[must_use]
pub fn icons(values: &Values) -> Option<&'static str> {
    is_windows_11(values).then_some(ICONS)
}

fn is_windows_11(values: &Values) -> bool {
    values.build.is_some_and(|build| build >= WINDOWS_11_BUILD)
}

/// The skin of the values; `None` when they give nothing.
#[must_use]
pub fn skin(values: &Values) -> Option<Skin> {
    let mut skin = Skin::default();
    if let Some(shades) = shades(values) {
        for (mode, fill, text, on_fill) in [
            (Mode::Light, DARK_1, DARK_2, Color::WHITE),
            (Mode::Dark, LIGHT_2, LIGHT_3, Color::BLACK),
        ] {
            let colors = match mode {
                Mode::Light => &mut skin.light,
                Mode::Dark => &mut skin.dark,
            };
            colors.insert("accent", shades[fill]);
            colors.insert("accent_text", shades[text]);
            // Else the engine takes white or black, whichever reads better.
            if on_fill.is_readable_on(&[shades[fill]]) {
                colors.insert("accent_fg", on_fill);
            }
            // The system's colours are corrected without telling.
            skin.silent.extend(colors.keys().map(|key| (mode, *key)));
        }
    }
    if is_windows_11(values) {
        skin.shape.radius = Some(RADIUS);
        skin.rules.push(SUBMENU_ARROWS);
        let interface = FontSpec::new(INTERFACE_FONT, None);
        let monospace = FontSpec::new(MONOSPACE_FONT, None);
        skin.fonts.file_list = Some(interface.clone());
        skin.fonts.interface = Some(interface);
        skin.fonts.viewer = Some(monospace.clone());
        skin.fonts.terminal = Some(monospace);
    }
    (skin != Skin::default()).then_some(skin)
}

/// The eight colours of the palette, when it is there and whole.
fn shades(values: &Values) -> Option<[Color; 8]> {
    let palette: &[u8; PALETTE_BYTES] = values.palette.as_deref()?.try_into().ok()?;
    let mut shades = [Color::BLACK; 8];
    for (shade, &[red, green, blue, _]) in shades.iter_mut().zip(palette.as_chunks::<4>().0) {
        *shade = Color::rgb(red, green, blue);
    }
    Some(shades)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::assert_is_empty)]

    use std::sync::Arc;

    use super::super::{Desktop, Environment, Watched, detect};
    use super::*;
    use crate::appearance::skin::color::TEXT_CONTRAST;
    use crate::appearance::skin::palette::{Accent, adwaita_surface, derive};
    use crate::appearance::skin::{BUILTINS, DesktopLook, NoResources, Sources, load};

    /// Windows 11's default, as its registry has it.
    const DEFAULT: [u32; 8] = [
        0x0099_ebff,
        0x004c_c2ff,
        0x0000_91f8,
        0x0000_78d4,
        0x0000_67c0,
        0x0000_3e92,
        0x0000_1a68,
        0x00f7_630c,
    ];

    fn values(shades: [u32; 8], build: u32) -> Values {
        Values {
            palette: Some(
                shades
                    .iter()
                    .flat_map(|rgb| {
                        let [_, r, g, b] = rgb.to_be_bytes();
                        [r, g, b, 0]
                    })
                    .collect(),
            ),
            build: Some(build),
        }
    }

    #[test]
    fn the_fill_and_the_text_are_the_shades_winui_uses() {
        let skin = skin(&values(DEFAULT, 26100)).unwrap();
        for (colors, fill, text, on) in [
            (&skin.light, 0x0000_67c0, 0x0000_3e92, Color::WHITE),
            (&skin.dark, 0x004c_c2ff, 0x0099_ebff, Color::BLACK),
        ] {
            assert_eq!(colors["accent"], Color::hex(fill));
            assert_eq!(colors["accent_text"], Color::hex(text));
            assert_eq!(colors["accent_fg"], on);
            assert_eq!(colors.len(), 3, "nothing but the accent");
        }
        assert_eq!(skin.only_mode(), None);
        assert_eq!(skin.preferred, None);
    }

    #[test]
    fn windows_11_has_its_corners_and_fonts_and_windows_10_only_the_accent() {
        let new = skin(&values(DEFAULT, WINDOWS_11_BUILD)).unwrap();
        assert_eq!(new.shape.radius, Some(4));
        assert_eq!(new.shape.density, None);
        let family = |font: &Option<FontSpec>| font.clone().map(|f| (f.family, f.size));
        let interface = Some((INTERFACE_FONT.to_owned(), None));
        let monospace = Some((MONOSPACE_FONT.to_owned(), None));
        assert_eq!(family(&new.fonts.interface), interface);
        assert_eq!(family(&new.fonts.file_list), interface);
        assert_eq!(family(&new.fonts.viewer), monospace);
        assert_eq!(family(&new.fonts.terminal), monospace);

        let old = skin(&values(DEFAULT, 19045)).unwrap();
        assert_eq!(new.rules, [SUBMENU_ARROWS]);
        assert_eq!(old.rules, [""; 0]);
        assert_eq!(old.shape.radius, None);
        assert_eq!(old.fonts, crate::appearance::skin::SkinFonts::default());
        assert_eq!(old.light, new.light);
        // An unknown build counts as the older system.
        let unknown = Values {
            build: None,
            ..values(DEFAULT, 0)
        };
        assert_eq!(skin(&unknown), Some(old));
    }

    #[test]
    fn only_windows_11_has_its_icons() {
        for (build, has) in [
            (Some(19045), false),
            (Some(WINDOWS_11_BUILD - 1), false),
            (Some(WINDOWS_11_BUILD), true),
            (Some(26100), true),
            (None, false),
        ] {
            let read = Values {
                build,
                ..values(DEFAULT, 0)
            };
            assert_eq!(icons(&read), has.then_some(ICONS), "{build:?}");
            let look = environment(read).look();
            assert_eq!(look.icons, has.then_some(ICONS), "{build:?}");
        }
    }

    #[test]
    fn missing_and_odd_values_give_no_accent() {
        let good = values(DEFAULT, 26100);
        let palette = good.palette.clone().unwrap();
        let odd = [
            None,
            Some(0),
            Some(3),
            Some(28),
            Some(31),
            Some(33),
            Some(64),
        ]
        .map(|length| Values {
            palette: length.map(|length| {
                let mut bytes = palette.clone();
                bytes.resize(length, 0);
                bytes
            }),
            ..good.clone()
        });
        for read in odd {
            let skin = skin(&read).unwrap();
            assert!(skin.light.is_empty() && skin.dark.is_empty(), "{read:?}");
            assert!(skin.accent.is_none(), "{read:?}");
            assert_eq!(skin.shape.radius, Some(4), "the rest stays: {read:?}");
            // On Windows 10 nothing is left.
            let older = Values {
                build: Some(19045),
                ..read
            };
            assert_eq!(super::skin(&older), None);
        }
        assert_eq!(skin(&Values::default()), None);
    }

    #[test]
    fn every_accent_reads() {
        // What Windows 11 made of the accents #ffff80, #080820, black and
        // #b4009e.
        let light = [
            0x00ff_fed6,
            0x00ff_ffb2,
            0x00ff_ff99,
            0x00ff_ff7f,
            0x00ff_fe66,
            0x00ff_fe4c,
            0x00ff_ff28,
            0x0088_1798,
        ];
        let dark = [
            0x002a_2aab,
            0x0023_238e,
            0x001e_1e7a,
            0x0019_1966,
            0x0014_1451,
            0x000f_0f3d,
            0x0008_0820,
            0x0088_1798,
        ];
        let black = [
            0x006b_6b6b,
            0x0059_5959,
            0x004c_4c4c,
            0x003f_3f3f,
            0x0033_3333,
            0x0026_2626,
            0x0014_1414,
            0x0088_1798,
        ];
        let magenta = [
            0x00f5_aaf1,
            0x00e9_85df,
            0x00d6_41c1,
            0x00ca_2cb2,
            0x00ac_2297,
            0x0086_1675,
            0x005a_084d,
            0x0088_1798,
        ];
        for shades in [DEFAULT, light, dark, black, magenta] {
            let skin = skin(&values(shades, 26100)).unwrap();
            for mode in [Mode::Light, Mode::Dark] {
                let palette = derive(&skin, mode, Accent::Skin);
                assert!(palette.messages.is_empty(), "{:?}", palette.messages);
                let get = |name: &str| palette.get(name).unwrap();
                assert!(
                    get("accent_fg_color").contrast(get("accent_bg_color")) >= TEXT_CONTRAST,
                    "{shades:x?} {mode:?}"
                );
                for surface in ["view", "window"] {
                    assert!(
                        get("accent_color").contrast(adwaita_surface(mode, surface))
                            >= TEXT_CONTRAST,
                        "{shades:x?} {mode:?} {surface}"
                    );
                }
            }
        }
    }

    #[derive(Debug)]
    struct Fake(Values);

    impl Registry for Fake {
        fn values(&self) -> Values {
            self.0.clone()
        }
    }

    fn environment(values: Values) -> Environment {
        Environment {
            // Whatever a Unix layer on Windows may set.
            current_desktop: "KDE".to_owned(),
            registry: Some(Arc::new(Fake(values))),
            ..Environment::default()
        }
    }

    #[test]
    fn a_registry_makes_it_windows_and_is_read_again_when_looked_at() {
        let environment = environment(values(DEFAULT, 26100));
        assert_eq!(detect(&environment), Some(Desktop::Windows));
        let look = environment.look();
        assert_eq!(look.source, Some(Desktop::Windows));
        assert_eq!(look.watch, [Watched::Activation]);
        assert!(look.messages.is_empty());
        // Nothing to follow, and still looked at again.
        let look = self::environment(Values::default()).look();
        assert_eq!((look.source, look.skin), (None, None));
        assert_eq!(look.watch, [Watched::Activation]);
    }

    #[cfg(windows)]
    #[test]
    fn the_registry_of_this_system_tells_its_build() {
        let values = SystemRegistry.values();
        assert!(
            values.build.is_some_and(|build| build >= 10240),
            "{values:?}"
        );
    }

    #[test]
    fn a_skin_based_on_the_desktop_brings_its_own_accent_text() {
        let folder = tempfile::tempdir().unwrap();
        for (name, toml) in [
            ("plain", "base = \"desktop\"\n"),
            ("red", "base = \"desktop\"\naccent = \"#c01c28\"\n"),
        ] {
            std::fs::create_dir(folder.path().join(name)).unwrap();
            std::fs::write(folder.path().join(name).join("skin.toml"), toml).unwrap();
        }
        let environment = environment(values(DEFAULT, 26100));
        let skin = |name| {
            load(
                name,
                Sources {
                    folder: folder.path(),
                    builtins: BUILTINS,
                    desktop: &environment,
                    resources: &NoResources,
                },
            )
        };
        let plain = skin("plain");
        assert_eq!(plain.desktop, Some(Desktop::Windows));
        assert_eq!(plain.skin.light["accent"], Color::hex(0x0000_67c0));
        let red = derive(&skin("red").skin, Mode::Light, Accent::Skin);
        assert_eq!(red.get("accent_bg_color"), Some(Color::hex(0x00c0_1c28)));
        // Not Windows' blue text beside the red.
        let text = red.get("accent_color").unwrap();
        assert!(text.red > text.blue, "{text}");
        assert!(red.messages.is_empty(), "{:?}", red.messages);
    }
}
