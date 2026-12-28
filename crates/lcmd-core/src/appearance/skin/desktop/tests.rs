#![allow(clippy::assert_is_empty)]

use std::path::Path;

use proptest::prelude::*;

use super::super::color::{Color, TEXT_CONTRAST};
use super::super::palette::{Accent, derive};
use super::super::{Density, Mode, Skin};
use super::*;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/desktop/",
            $name
        ))
    };
}

const DMS_LIGHT: &str = fixture!("dms-light.json");
const DMS_DARK: &str = fixture!("dms-dark.json");
const DMS_MONO: &str = fixture!("dms-mono.json");
const TYPOGRAPHY: &str = fixture!("dms-typography.json");
const LAYOUT: &str = fixture!("layout.kdl");
const KDE: [&str; 5] = [
    fixture!("kde-light.kdeglobals"),
    fixture!("kde-dark.kdeglobals"),
    fixture!("kde-mono.kdeglobals"),
    fixture!("breeze-light.kdeglobals"),
    fixture!("breeze-dark.kdeglobals"),
];

fn kde(files: &[&str]) -> (Skin, Vec<String>) {
    let mut config = kde::Config::default();
    for file in files {
        config.add(file);
    }
    kde::skin(config, None)
}

fn color(text: &str) -> Color {
    Color::parse(text).unwrap()
}

/// Every text colour of the desktop's skin reads on its background, and no
/// message is shown for what had to be corrected.
fn readable(skin: &Skin, mode: Mode) {
    let palette = derive(skin, mode, Accent::Skin);
    assert_eq!(palette.messages, Vec::<String>::new());
    let get = |name: &str| palette.get(name).unwrap_or_else(|| panic!("{name}"));
    for surface in super::super::palette::SURFACES {
        let (bg, fg) = (
            get(&format!("{surface}_bg_color")),
            get(&format!("{surface}_fg_color")),
        );
        assert!(fg.contrast(bg) >= TEXT_CONTRAST, "{surface} {mode:?}");
    }
    assert!(get("accent_fg_color").contrast(get("accent_bg_color")) >= TEXT_CONTRAST);
    for background in ["view_bg_color", "window_bg_color"] {
        assert!(get("accent_color").contrast(get(background)) >= TEXT_CONTRAST);
    }
}

#[test]
fn kde_breeze_icons_follow_the_scheme() {
    let icons = |scheme: &str, theme: &str| {
        let chosen = format!("[General]\nColorScheme={scheme}\n[Icons]\nTheme={theme}\n");
        kde(&[&chosen]).0.icon_themes.interface
    };
    for (scheme, theme, expected) in [
        ("BreezeDark", "breeze", "breeze-dark"),
        ("BreezeDark", "breeze-dark", "breeze-dark"),
        ("BreezeLight", "breeze-dark", "breeze"),
        ("BreezeLight", "breeze", "breeze"),
        ("BreezeDark", "Papirus", "Papirus"),
    ] {
        assert_eq!(
            icons(scheme, theme).as_deref(),
            Some(expected),
            "{scheme}, {theme}"
        );
    }
}

#[test]
fn the_shell_maps_its_roles_as_its_gtk_sheet_does() {
    let (skin, messages) = dms::parse(DMS_DARK, Some(TYPOGRAPHY), Some(LAYOUT));
    let skin = skin.unwrap();
    assert!(messages.is_empty(), "{messages:?}");
    assert_eq!(skin.dark["window_bg"], color("#1a2120"));
    assert_eq!(skin.dark["view_bg"], color("#161d1c"));
    assert_eq!(skin.dark["sidebar_bg"], color("#252b2a"));
    assert_eq!(skin.dark["accent"], color("#5fdbcf"));
    assert_eq!(skin.light["window_bg"], color("#e8efed"));
    assert_eq!(skin.preferred, Some(Mode::Dark));
    assert_eq!(skin.only_mode(), None);
    assert!(!skin.dark.contains_key("mark"), "the accent carries marks");
    assert_eq!(skin.shape.radius, Some(14));
    let family = |font: &Option<crate::fonts::FontSpec>| font.clone().map(|f| (f.family, f.size));
    let serif = Some(("DejaVu Serif".to_owned(), None));
    let mono = Some(("DejaVu Sans Mono".to_owned(), None));
    assert_eq!(family(&skin.fonts.file_list), serif);
    assert_eq!(family(&skin.fonts.interface), serif);
    assert_eq!(family(&skin.fonts.viewer), mono);
    assert_eq!(family(&skin.fonts.terminal), mono);
    for mode in [Mode::Light, Mode::Dark] {
        readable(&skin, mode);
    }
}

#[test]
fn monochrome_palettes_mark_with_a_colored_role() {
    let (skin, messages) = dms::parse(DMS_MONO, None, None);
    let skin = skin.unwrap();
    assert!(messages.is_empty(), "{messages:?}");
    // Only the error role is coloured.
    assert_eq!(skin.dark["mark"], color("#ffb4ab"));
    assert_eq!(skin.light["mark"], color("#ba1a1a"));
    assert_eq!(skin.shape.radius, None);
    for mode in [Mode::Light, Mode::Dark] {
        readable(&skin, mode);
        let palette = derive(&skin, mode, Accent::Skin);
        let mark = palette.get("mark").unwrap();
        assert_ne!(Some(mark), palette.get("view_fg_color"));
        assert!(mark.contrast(palette.get("view_bg_color").unwrap()) >= TEXT_CONTRAST);
    }
    let light = dms::parse(DMS_LIGHT, None, None).0.unwrap();
    assert_eq!(light.preferred, Some(Mode::Light));
}

#[test]
fn broken_shell_files_are_reported_and_left_out() {
    for colors in [
        "",
        "{",
        "[]",
        "{\"colors\": 3}",
        "{\"colors\": {\"dark\": {\"primary\": \"#fff\"}}}",
        "{\"colors\": {\"dark\": {\"surface\": \"red\", \"on_surface\": \"#fff\", \"primary\": \"#fff\"}}}",
    ] {
        let (skin, messages) = dms::parse(colors, None, None);
        assert!(skin.is_none(), "{colors}");
        assert_eq!(messages.len(), 1, "{colors}");
    }
    // The least that is enough.
    let least = "{\"colors\":{\"dark\":{\"surface\":\"#101010\",\"on_surface\":\"#eeeeee\",\"primary\":\"#88aaff\"}}}";
    let (skin, messages) = dms::parse(least, Some("nonsense"), Some("geometry-corner-radius x"));
    let skin = skin.unwrap();
    assert_eq!(skin.dark["view_bg"], color("#101010"));
    assert!(skin.light.is_empty());
    assert_eq!(skin.preferred, None);
    assert_eq!(skin.shape.radius, None);
    assert_eq!(messages.len(), 1, "the typography file");
}

#[test]
fn the_corner_radius_is_the_first_one_outside_comments() {
    let radius = |text| {
        dms::parse(DMS_DARK, None, Some(text))
            .0
            .unwrap()
            .shape
            .radius
    };
    assert_eq!(
        radius("// geometry-corner-radius 9\n geometry-corner-radius 3\ngeometry-corner-radius 8"),
        Some(3)
    );
    assert_eq!(
        radius("window-rule { geometry-corner-radius 12; }"),
        Some(12)
    );
    assert_eq!(radius("geometry-corner-radius 500"), Some(24));
    assert_eq!(radius("geometry-corner-radius -1"), None);
    assert_eq!(radius("corner-radius 5"), None);
}

#[test]
fn a_plasma_scheme_fills_the_mode_of_its_window_color() {
    let (skin, messages) = kde(&[KDE[0]]);
    assert!(messages.is_empty(), "{messages:?}");
    assert_eq!(skin.only_mode(), Some(Mode::Light));
    assert_eq!(skin.light["window_bg"], color("#f6f0e4"));
    assert_eq!(skin.light["view_bg"], color("#fffbf2"));
    assert_eq!(skin.light["headerbar_bg"], color("#e4dac6"));
    // The chosen accent wins over the selection, whose text is not its own.
    assert_eq!(skin.light["accent"], color("#b4480f"));
    assert!(!skin.light.contains_key("accent_fg"));
    assert_eq!(skin.shape.radius, Some(5));
    assert_eq!(skin.shape.density, Some(Density::Regular));
    assert_eq!(skin.icon_themes.files.as_deref(), Some("Adwaita"));
    // Fixed only; the interface font GTK has already.
    assert_eq!(
        skin.fonts.viewer.as_ref().unwrap().family,
        "DejaVu Sans Mono"
    );
    assert_eq!(skin.fonts.viewer.as_ref().unwrap().size, None);
    assert_eq!(skin.fonts.file_list, None);
    assert_eq!(skin.fonts.interface, None);

    for file in KDE {
        let (skin, messages) = kde(&[file]);
        assert!(messages.is_empty(), "{messages:?}");
        readable(&skin, skin.only_mode().unwrap());
    }
    assert_eq!(kde(&[KDE[4]]).0.only_mode(), Some(Mode::Dark));
    assert_eq!(kde(&[KDE[4]]).0.dark["accent_fg"], color("#fcfcfc"));
}

#[test]
fn the_cascade_lays_later_files_over_earlier_ones() {
    let system =
        "[Colors:Window]\nBackgroundNormal=10,10,10\nForegroundNormal=1,2,3\n[Icons]\nTheme=a\n";
    let defaults = "[Icons]\nTheme[$i]=b\n[General]\nfixed=Mono A,9\n";
    let user = "# comment\n[Colors:Window]\nBackgroundNormal=200,200,200\nForegroundNormal[$d]\n[Icons]\nTheme[de]=falsch\n";
    let (skin, _) = kde(&[system, defaults, user]);
    assert_eq!(skin.light["window_bg"], color("#c8c8c8"));
    assert!(!skin.light.contains_key("window_fg"), "deleted");
    assert_eq!(skin.icon_themes.files.as_deref(), Some("b"));
    assert_eq!(skin.fonts.terminal.unwrap().family, "Mono A");
}

#[test]
fn a_named_scheme_gives_the_colors_the_files_lack() {
    let user = "[General]\nColorScheme=Mine\nAccentColor=1,2,200\n";
    let mine = "[Colors:Window]\nBackgroundNormal=#101418\nForegroundNormal=230,230,230,255\n";
    let mut config = kde::Config::default();
    config.add(user);
    assert_eq!(config.missing_scheme().as_deref(), Some("Mine"));
    let (skin, messages) = kde::skin(config, Some(mine));
    assert!(messages.is_empty(), "{messages:?}");
    assert_eq!(skin.dark["window_bg"], color("#101418"));
    assert_eq!(skin.dark["accent"], color("#0102c8"));

    // Not found: a message and no colors.
    let (skin, messages) = kde(&[user]);
    assert!(skin.light.is_empty() && skin.dark.is_empty());
    assert!(messages[0].contains("Mine"), "{messages:?}");

    // Breeze is built in, also when nothing names a scheme.
    for (file, mode) in [
        ("[General]\nColorScheme=BreezeDark\n", Mode::Dark),
        ("", Mode::Light),
    ] {
        let (skin, messages) = kde(&[file]);
        assert!(messages.is_empty(), "{messages:?}");
        assert_eq!(skin.only_mode(), Some(mode));
    }
    let mut outside = kde::Config::default();
    outside.add("[General]\nColorScheme=../../etc/passwd\n");
    assert_eq!(outside.missing_scheme(), None);
}

#[test]
fn qt_font_strings_of_both_versions_are_read() {
    let font = |text| kde::qt_font(text).map(|font| (font.family, font.size));
    let hack = |size| Some(("Hack".to_owned(), size));
    // Qt 5, ten and eleven fields; Qt 6, sixteen and seventeen.
    assert_eq!(font("Hack,10,-1,5,50,0,0,0,0,0"), hack(Some(10.0)));
    assert_eq!(
        font("Hack,10.5,-1,5,50,0,0,0,0,0,Regular"),
        hack(Some(10.5))
    );
    assert_eq!(
        font("Hack,11,-1,5,400,0,0,0,0,0,0,0,0,0,0,1"),
        hack(Some(11.0))
    );
    assert_eq!(
        font("Hack,11,-1,5,400,0,0,0,0,0,0,0,0,0,0,1,Regular"),
        hack(Some(11.0))
    );
    // In pixels.
    assert_eq!(font("Hack,-1,14,5,400,0"), hack(None));
    assert_eq!(font("Hack"), hack(None));
    assert_eq!(font(",10"), None);
    assert_eq!(font(""), None);
}

/// A home of a session: paths of a list in a variable and sockets are Unix's.
#[cfg(unix)]
mod sessions {
    use std::fs;
    use std::path::PathBuf;

    use super::super::super::{Sources, load};
    use super::*;

    /// A home of a session, with the environment that describes it.
    struct Session {
        directory: tempfile::TempDir,
    }

    impl Session {
        fn new() -> Self {
            Self {
                directory: tempfile::tempdir().unwrap(),
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.directory.path().join(name)
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn environment(&self, desktop: &str, flatpak: bool) -> Environment {
            let home = self.directory.path().to_str().unwrap().to_owned();
            let mut environment = Environment::from_vars(
                |name| match name {
                    "HOME" => Some(home.clone()),
                    "XDG_CURRENT_DESKTOP" => Some(desktop.to_owned()),
                    "XDG_RUNTIME_DIR" => Some(format!("{home}/run")),
                    "XDG_CONFIG_DIRS" => Some(format!("{home}/etc")),
                    "XDG_DATA_DIRS" => Some(format!("{home}/usr")),
                    _ => None,
                },
                flatpak,
            );
            environment.proc_dir = Some(self.path("proc"));
            environment
        }

        fn start_shell(&self, name: &str) -> std::os::unix::net::UnixListener {
            fs::create_dir_all(self.path("run")).unwrap();
            fs::create_dir_all(self.path("proc/4242")).unwrap();
            std::os::unix::net::UnixListener::bind(self.path("run").join(name)).unwrap()
        }
    }

    #[test]
    fn the_variables_give_the_folders_and_the_flatpak_those_of_the_host() {
        let vars = |name: &str| {
            Some(
                match name {
                    "HOME" => "/h",
                    "XDG_CONFIG_HOME" => "/sandbox/config",
                    "XDG_CACHE_HOME" => "relative",
                    "HOST_XDG_CONFIG_HOME" => "/h/cfg",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        let plain = Environment::from_vars(vars, false);
        assert_eq!(plain.config_home, Path::new("/sandbox/config"));
        assert_eq!(plain.cache_home, Path::new("/h/.cache"));
        assert_eq!(plain.config_dirs, [PathBuf::from("/etc/xdg")]);
        let sandbox = Environment::from_vars(vars, true);
        assert_eq!(sandbox.config_home, Path::new("/h/cfg"));
        assert_eq!(sandbox.cache_home, Path::new("/h/.cache"));
        assert_eq!(sandbox.data_home, Path::new("/h/.local/share"));
        assert!(sandbox.config_dirs.is_empty() && sandbox.data_dirs.is_empty());
    }

    #[test]
    fn the_desktop_decides_what_is_followed() {
        let session = Session::new();
        session.write(".cache/dms/dms-colors.json", DMS_DARK);
        let niri = session.environment("niri", false);
        // Files left behind do not count.
        assert_eq!(detect(&niri), None);
        // Nor a file where the socket would be, nor the socket of a dead shell.
        session.write("run/dms-77.sock", "");
        assert_eq!(detect(&niri), None);
        let _dead = session.start_shell("dms-99.sock");
        assert_eq!(detect(&niri), None);
        let _socket = session.start_shell("dms-4242.sock");
        assert_eq!(detect(&niri), Some(Desktop::DankMaterialShell));
        assert_eq!(
            detect(&session.environment("", false)),
            Some(Desktop::DankMaterialShell)
        );
        assert_eq!(
            detect(&session.environment("KDE", false)),
            Some(Desktop::Plasma)
        );
        for gnome in ["GNOME", "ubuntu:GNOME", "Budgie:GNOME"] {
            assert_eq!(detect(&session.environment(gnome, false)), None);
            assert!(session.environment(gnome, false).look().watch.is_empty());
        }
        fs::remove_file(session.path(".cache/dms/dms-colors.json")).unwrap();
        assert_eq!(detect(&niri), None);
        // Still watched, to be seen when it appears.
        assert!(!niri.look().watch.is_empty());
    }

    #[test]
    fn the_socket_of_the_versions_before_2_and_their_cache_folder_count() {
        let session = Session::new();
        session.write(".cache/DankMaterialShell/dms-colors.json", DMS_DARK);
        let _socket = session.start_shell("danklinux-4242.sock");
        let look = session.environment("niri", false).look();
        assert_eq!(look.source, Some(Desktop::DankMaterialShell));
        assert_eq!(look.skin.unwrap().dark["accent"], color("#5fdbcf"));
        // The current folder wins.
        session.write(".cache/dms/dms-colors.json", DMS_MONO);
        let look = session.environment("niri", false).look();
        assert_eq!(look.skin.unwrap().dark["accent"], Color::WHITE);
    }

    #[test]
    fn the_flatpak_takes_a_compositor_for_the_shell() {
        let session = Session::new();
        session.write(".cache/dms/dms-colors.json", DMS_DARK);
        for desktop in ["niri", "Hyprland", "sway"] {
            assert_eq!(
                detect(&session.environment(desktop, true)),
                Some(Desktop::DankMaterialShell),
                "{desktop}"
            );
        }
        for desktop in ["", "XFCE", "GNOME"] {
            assert_eq!(detect(&session.environment(desktop, true)), None);
        }
    }

    #[test]
    fn the_files_are_read_and_a_broken_one_is_reported() {
        let session = Session::new();
        session.write(".cache/dms/dms-colors.json", DMS_DARK);
        session.write(".cache/dms/dms-typography.json", TYPOGRAPHY);
        session.write(".config/niri/dms/layout.kdl", LAYOUT);
        let _socket = session.start_shell("dms-4242.sock");
        let look = session.environment("niri", false).look();
        assert!(look.messages.is_empty(), "{:?}", look.messages);
        assert_eq!(look.skin.unwrap().shape.radius, Some(14));
        // Only niri reads the file written for it.
        let look = session.environment("Hyprland", false).look();
        assert_eq!(look.skin.unwrap().shape.radius, None);

        session.write(".cache/dms/dms-colors.json", "{ half");
        let loaded = load(
            "desktop",
            Sources {
                folder: &session.path("skins"),
                builtins: &[],
                desktop: &session.environment("niri", false),
                resources: &crate::appearance::skin::NoResources,
            },
        );
        assert_eq!(loaded.skin, Skin::default());
        assert_eq!(loaded.desktop, None);
        assert!(loaded.messages[0].contains("dms-colors.json"));
        session.write(".cache/dms/dms-colors.json", &" ".repeat(300 * 1024));
        let look = session.environment("niri", false).look();
        assert!(look.skin.is_none());
        assert!(look.messages[0].contains("256 KiB"), "{:?}", look.messages);
    }

    #[test]
    fn plasma_reads_the_cascade_and_the_scheme_it_names() {
        let session = Session::new();
        session.write(
            "etc/kdeglobals",
            "[Icons]\nTheme=system\n[General]\nfixed=Sys,9\n",
        );
        session.write(
            ".config/kdedefaults/kdeglobals",
            "[General]\nColorScheme=Mine\n[Icons]\nTheme=defaults\n",
        );
        session.write(".config/kdeglobals", "[General]\nfixed=Own,9\n");
        session.write(
            "usr/color-schemes/Mine.colors",
            "[Colors:Window]\nBackgroundNormal=1,2,3\nForegroundNormal=250,250,250\n",
        );
        let look = session.environment("KDE", false).look();
        assert!(look.messages.is_empty(), "{:?}", look.messages);
        assert_eq!(look.source, Some(Desktop::Plasma));
        let skin = look.skin.unwrap();
        assert_eq!(skin.dark["window_bg"], color("#010203"));
        assert_eq!(skin.icon_themes.files.as_deref(), Some("defaults"));
        assert_eq!(skin.fonts.viewer.unwrap().family, "Own");
        for file in [".config/kdeglobals", "usr/color-schemes/Mine.colors"] {
            assert!(
                look.watch.contains(&Watched::File(session.path(file))),
                "{file}"
            );
        }
    }

    #[test]
    fn a_custom_skin_on_the_desktop_reports_only_its_own_colors() {
        let session = Session::new();
        session.write(".config/kdeglobals", KDE[0]);
        session.write(
            "skins/mine/skin.toml",
            "base = 'desktop'\n[light]\nwindow_fg = '#eeeeee'\n",
        );
        let loaded = load(
            "mine",
            Sources {
                folder: &session.path("skins"),
                builtins: &[],
                desktop: &session.environment("KDE", false),
                resources: &crate::appearance::skin::NoResources,
            },
        );
        assert_eq!(loaded.desktop, Some(Desktop::Plasma));
        let messages = derive(&loaded.skin, Mode::Light, Accent::Skin).messages;
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(messages[0].contains("window_fg"), "{messages:?}");
    }
}

#[test]
fn a_watched_file_is_concerned_by_the_folders_on_its_way() {
    let file = Watched::File("/h/.cache/dms/dms-colors.json".into());
    assert!(file.concerns(Path::new("/h/.cache/dms")));
    assert!(file.concerns(Path::new("/h/.cache/dms/dms-colors.json")));
    assert!(!file.concerns(Path::new("/h/.cache/dms/other")));
    assert!(!file.concerns(Path::new("/h/.cache/d")));
    let sockets = Watched::Sockets("/run/user/1".into());
    assert!(sockets.concerns(Path::new("/run/user/1/dms-12.sock")));
    assert!(!sockets.concerns(Path::new("/run/user/1/bus")));
    assert!(!sockets.concerns(Path::new("/run/user/1/dms-x.sock")));
}

/// Text that looks a little like the files.
fn noise() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            Just("[Colors:Window]".to_owned()),
            Just("[General]".to_owned()),
            Just("BackgroundNormal=".to_owned()),
            Just("fixed=".to_owned()),
            Just("AccentColor=1,2,3".to_owned()),
            Just("\n".to_owned()),
            Just("{\"colors\":{\"dark\":{".to_owned()),
            Just("\"surface\":\"#123456\",".to_owned()),
            Just("geometry-corner-radius ".to_owned()),
            Just("[$d]".to_owned()),
            ".{0,8}",
        ],
        0..40,
    )
    .prop_map(|parts| parts.concat())
}

proptest! {
    #[test]
    fn no_text_breaks_the_plasma_reader(files in proptest::collection::vec(noise(), 0..4)) {
        let mut config = kde::Config::default();
        for file in &files {
            config.add(file);
        }
        let _ = config.missing_scheme();
        let (skin, _) = kde::skin(config, files.first().map(String::as_str));
        for mode in [Mode::Light, Mode::Dark] {
            derive(&skin, mode, Accent::Skin);
        }
        let _ = kde::qt_font(files.first().map_or("", String::as_str));
    }

    #[test]
    fn no_text_breaks_the_shell_reader(colors in noise(), other in noise()) {
        if let (Some(skin), _) = dms::parse(&colors, Some(&other), Some(&other)) {
            for mode in [Mode::Light, Mode::Dark] {
                derive(&skin, mode, Accent::Skin);
            }
        }
    }

    #[test]
    fn any_window_color_gives_readable_text(r in any::<u8>(), g in any::<u8>(), b in any::<u8>()) {
        let file = format!(
            "[Colors:Window]\nBackgroundNormal={r},{g},{b}\nForegroundNormal={r},{g},{b}\n"
        );
        let (skin, _) = kde(&[&file]);
        let mode = skin.only_mode().unwrap();
        let palette = derive(&skin, mode, Accent::Skin);
        let get = |name| palette.get(name).unwrap();
        prop_assert!(get("window_fg_color").contrast(get("window_bg_color")) >= TEXT_CONTRAST);
    }
}
