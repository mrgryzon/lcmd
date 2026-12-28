#![allow(clippy::assert_is_empty)]

use std::fs;
use std::path::Path;

use super::color::{Color, TEXT_CONTRAST};
use super::palette::{Accent, SURFACES, derive};
use super::*;
use crate::config::{AppearanceConfig, FROM_SKIN};
use crate::fonts::FontSpec;

fn skin(text: &str) -> Skin {
    let (skin, messages) = parse(text, "t/skin.toml");
    assert!(messages.is_empty(), "{messages:?}");
    skin
}

fn write(folder: &Path, name: &str, file: &str, text: &str) {
    fs::create_dir_all(folder.join(name)).unwrap();
    fs::write(folder.join(name).join(file), text).unwrap();
}

fn load_from(folder: &Path, name: &str) -> Loaded {
    load(
        name,
        Sources {
            folder,
            builtins: &TEST_BUILTINS,
            desktop: &NoDesktopLook,
            resources: &NoResources,
        },
    )
}

const TEST_BUILTINS: [Builtin; 2] = [
    Builtin {
        id: "test-base",
        name: "Test base",
        toml: "accent = '#e66100'\n[shape]\nradius = 4",
        css: Some("button { font-weight: normal; }"),
        resources: None,
    },
    Builtin {
        id: "test-loop",
        name: "Test loop",
        toml: "base = 'back'",
        css: None,
        resources: None,
    },
];

#[test]
fn every_part_is_read() {
    let skin = skin(
        "name = 'All'\nbase = 'desktop'\naccent = '#f00'\nmark = '#0f0'\n\
         [light]\nwindow_bg = '#ffffff'\n[dark]\nwindow_bg = 'rgb(0,0,0)'\n\
         [shape]\nradius = 0\nborder = 2\ndensity = 'compact'\n\
         [fonts]\nfile_list = 'DejaVu Sans 12'\nviewer = 'Source Code Pro'\n\
         [icon_themes]\nfiles = 'Papirus'\ninterface = 'Breeze'\n",
    );
    assert_eq!(skin.name.as_deref(), Some("All"));
    assert_eq!(skin.base.as_deref(), Some("desktop"));
    assert_eq!(skin.accent, Color::parse("#f00"));
    assert_eq!(skin.light["window_bg"], Color::WHITE);
    assert_eq!(skin.dark["window_bg"], Color::BLACK);
    assert_eq!(
        skin.shape,
        Shape {
            radius: Some(0),
            border: Some(2),
            density: Some(Density::Compact)
        }
    );
    assert_eq!(
        skin.fonts.file_list,
        Some(FontSpec::new("DejaVu Sans", Some(12.0)))
    );
    assert_eq!(
        skin.fonts.viewer,
        Some(FontSpec::new("Source Code Pro", None))
    );
    assert_eq!(skin.icon_themes.files.as_deref(), Some("Papirus"));
    assert_eq!(skin.only_mode(), None);
}

#[test]
fn a_mistake_drops_only_its_part() {
    for (text, key) in [
        ("accnet = '#fff'", "accnet"),
        ("accent = 'blue'", "accent"),
        ("accent = 5", "accent"),
        ("[light]\nwindow_bg = 'x'", "light.window_bg"),
        ("[light]\nwindowbg = '#000'", "light.windowbg"),
        ("light = 1", "light"),
        ("[shape]\nradius = 25", "shape.radius"),
        ("[shape]\nradius = -1", "shape.radius"),
        ("[shape]\nborder = 'thin'", "shape.border"),
        ("[shape]\ndensity = 'tiny'", "shape.density"),
        ("[fonts]\nfile_list = ''", "fonts.file_list"),
        ("[fonts]\ntitle = 'x'", "fonts.title"),
        ("[icon_themes]\nfiles = []", "icon_themes.files"),
        ("[images]\nwindows = 'a.png'", "images.windows"),
        ("name = \"a\\nb\"", "name"),
    ] {
        let (parsed, messages) = parse(&format!("mark = '#123456'\n{text}"), "t/skin.toml");
        // A table at the start would swallow the line before it.
        assert_eq!(parsed.mark, Color::parse("#123456"), "{text}");
        assert_eq!(messages.len(), 1, "{text}: {messages:?}");
        assert!(
            messages[0].contains("t/skin.toml") && messages[0].contains(key),
            "{text}: {messages:?}"
        );
    }
    let (parsed, messages) = parse("a = 1\nb = [", "t/skin.toml");
    assert_eq!(parsed, Skin::default());
    assert!(messages[0].contains("line 2"), "{messages:?}");
    let (parsed, messages) = parse("[light]\nwindow_bg = '#ffffff80'", "f");
    assert_eq!(parsed.light["window_bg"], Color::WHITE);
    assert_eq!(messages.len(), 1);
}

#[test]
fn colours_for_one_of_light_and_dark_set_the_scheme() {
    assert_eq!(skin("accent = '#f00'").only_mode(), None);
    assert_eq!(
        skin("[light]\naccent = '#f00'").only_mode(),
        Some(Mode::Light)
    );
    assert_eq!(
        skin("[dark]\nview_bg = '#000'").only_mode(),
        Some(Mode::Dark)
    );
    assert_eq!(skin("").only_mode(), None);
}

/// Every surface of the derived palette has text readable on it.
fn assert_readable(palette: &palette::Palette) {
    for surface in SURFACES {
        if let (Some(bg), Some(fg)) = (
            palette.get(&format!("{surface}_bg_color")),
            palette.get(&format!("{surface}_fg_color")),
        ) {
            assert!(fg.contrast(bg) >= TEXT_CONTRAST, "{surface}: {fg} on {bg}");
        }
    }
    for name in ["accent", "destructive", "success", "warning", "error"] {
        if let Some(fill) = palette.get(&format!("{name}_bg_color")) {
            let on = palette.get(&format!("{name}_fg_color")).unwrap();
            assert!(on.contrast(fill) >= TEXT_CONTRAST, "{name}: {on} on {fill}");
        }
        if let (Some(text), Some(backgrounds)) = (
            palette.get(&format!("{name}_color")),
            palette.text_backgrounds(),
        ) {
            assert!(text.is_readable_on(&backgrounds), "{name}: {text}");
        }
    }
}

#[test]
fn a_window_background_derives_every_surface() {
    for (mode, color) in [(Mode::Light, "#fdf6e3"), (Mode::Dark, "#002b36")] {
        let skin = skin(&format!("[{}]\nwindow_bg = '{color}'", mode.section()));
        let palette = derive(&skin, mode, Accent::Skin);
        for surface in SURFACES {
            assert!(palette.get(&format!("{surface}_bg_color")).is_some());
            assert!(palette.get(&format!("{surface}_fg_color")).is_some());
        }
        assert!(palette.get("success_color").is_some());
        assert!(palette.get("accent_bg_color").is_none(), "no accent given");
        assert!(palette.messages.is_empty());
        assert_readable(&palette);
    }
}

#[test]
fn an_accent_alone_changes_only_the_accent() {
    let skin = skin("accent = '#f6d32d'");
    for mode in [Mode::Light, Mode::Dark] {
        let palette = derive(&skin, mode, Accent::Skin);
        let names: Vec<_> = palette.colors.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            ["accent_bg_color", "accent_color", "accent_fg_color"]
        );
        assert_eq!(palette.get("accent_fg_color"), Some(Color::BLACK));
    }
}

#[test]
fn another_accent_leaves_the_skin_accent_out() {
    let skin = skin("accent = '#f00'\n[light]\nwindow_bg = '#808080'");
    let system = derive(&skin, Mode::Light, Accent::Other { text: None });
    assert!(system.get("accent_bg_color").is_none() && system.get("accent_color").is_none());
    let text = Color::parse("#1c71d8");
    let adjusted = derive(&skin, Mode::Light, Accent::Other { text });
    assert!(adjusted.get("accent_bg_color").is_none());
    let backgrounds = adjusted.text_backgrounds().unwrap();
    assert!(
        adjusted
            .get("accent_color")
            .unwrap()
            .is_readable_on(&backgrounds)
    );
}

#[test]
fn an_unreadable_text_colour_is_corrected_and_reported() {
    let skin = skin("[light]\nwindow_bg = '#ffffff'\nwindow_fg = '#cccccc'\nmark = '#ffff00'");
    let palette = derive(&skin, Mode::Light, Accent::Skin);
    assert_readable(&palette);
    assert!(palette.messages[0].contains("light.window_fg"));
    assert!(palette.messages.iter().any(|m| m.contains("light.mark")));
    let readable = skin.mark_color(Mode::Light).unwrap();
    assert!(readable.contrast(Color::WHITE) >= TEXT_CONTRAST);
}

proptest::proptest! {
    #[test]
    fn derived_text_is_readable_on_any_background(
        window in "#[0-9a-f]{6}", sidebar in "#[0-9a-f]{6}", accent in "#[0-9a-f]{6}",
        error in "#[0-9a-f]{6}", dark in proptest::bool::ANY,
    ) {
        let mode = Mode::of(dark);
        let skin = skin(&format!(
            "accent = '{accent}'\n[{}]\nwindow_bg = '{window}'\nsidebar_bg = '{sidebar}'\nerror = '{error}'",
            mode.section(),
        ));
        let palette = derive(&skin, mode, Accent::Skin);
        for surface in SURFACES {
            let bg = palette.get(&format!("{surface}_bg_color")).unwrap();
            let fg = palette.get(&format!("{surface}_fg_color")).unwrap();
            proptest::prop_assert!(fg.contrast(bg) >= TEXT_CONTRAST);
        }
    }
}

#[test]
fn the_style_sheet_has_the_colours_and_the_shape() {
    let skin = skin("accent = '#336699'\nmark = '#000000'\n[shape]\nradius = 3\nborder = 1");
    let css = css::style_sheet(&derive(&skin, Mode::Light, Accent::Skin), skin.shape);
    assert!(
        css.contains("@define-color accent_bg_color #336699;"),
        "{css}"
    );
    assert!(!css.contains("mark"), "{css}");
    assert!(css.contains("border-radius: 3px") && css.contains("border: 1px solid"));
    let none = derive(&Skin::default(), Mode::Dark, Accent::Skin);
    assert_eq!(css::style_sheet(&none, Shape::default()), "");
}

#[test]
fn a_folder_with_one_thing_is_a_skin() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "css-only",
        "skin.css",
        "button { color: red; }",
    );
    write(root.path(), "accent", "skin.toml", "accent = '#ff0000'");
    let loaded = load_from(root.path(), "css-only");
    assert_eq!(loaded.name, "css-only");
    assert_eq!(loaded.style_sheets.len(), 1);
    assert!(loaded.messages.is_empty());
    assert_eq!(loaded.watch, [root.path().join("css-only")]);
    assert_eq!(load_from(root.path(), "accent").name, "accent");
    assert_eq!(
        custom_skins(root.path(), &[]),
        [
            ("accent".to_owned(), "accent".to_owned()),
            ("css-only".to_owned(), "css-only".to_owned())
        ]
    );
}

#[test]
fn a_skin_takes_what_it_leaves_out_from_its_base() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "middle",
        "skin.toml",
        "base = 'test-base'\n[dark]\naccent = '#00ff00'\nwindow_bg = '#101010'",
    );
    write(
        root.path(),
        "top",
        "skin.toml",
        "name = 'Top'\nbase = 'middle'\naccent = '#0000ff'\n[shape]\nborder = 1",
    );
    write(root.path(), "top", "skin.css", "label { }");
    let loaded = load_from(root.path(), "top");
    assert!(loaded.messages.is_empty(), "{:?}", loaded.messages);
    assert_eq!(loaded.name, "Top");
    assert_eq!(loaded.skin.accent, Color::parse("#0000ff"));
    assert!(!loaded.skin.dark.contains_key("accent"));
    assert_eq!(loaded.skin.shape.radius, Some(4));
    assert_eq!(loaded.skin.shape.border, Some(1));
    assert_eq!(
        loaded.style_sheets,
        ["button { font-weight: normal; }", "label { }"]
    );
}

#[test]
fn broken_chains_give_a_message_and_keep_the_rest() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "back",
        "skin.toml",
        "base = 'test-loop'\naccent = '#111111'",
    );
    let looped = load_from(root.path(), "back");
    assert!(looped.messages[0].contains("loop"), "{:?}", looped.messages);
    assert_eq!(looped.skin.accent, Color::parse("#111111"));
    for depth in 0..10 {
        write(
            root.path(),
            &format!("d{depth}"),
            "skin.toml",
            &format!("base = 'd{}'", depth + 1),
        );
    }
    let deep = load_from(root.path(), "d0");
    assert!(deep.messages[0].contains(&MAX_DEPTH.to_string()));
    write(
        root.path(),
        "orphan",
        "skin.toml",
        "base = 'gone'\naccent = '#222222'",
    );
    let orphan = load_from(root.path(), "orphan");
    assert!(orphan.messages[0].contains("gone"));
    assert_eq!(orphan.skin.accent, Color::parse("#222222"));
}

#[test]
fn unknown_names_and_paths_are_not_skins() {
    let root = tempfile::tempdir().unwrap();
    let skins = root.path().join("skins");
    write(&skins, "a", "skin.toml", "");
    write(root.path(), "outside", "skin.toml", "accent = '#000000'");
    for name in ["missing", "../outside", "a/..", ".", "..", "", "/tmp"] {
        let loaded = load_from(&skins, name);
        assert_eq!(loaded.skin, Skin::default(), "{name}");
        assert_eq!(loaded.messages.len(), 1, "{name}: {:?}", loaded.messages);
    }
    for name in [DESKTOP, ADWAITA] {
        let loaded = load_from(&root.path().join("nothing"), name);
        assert_eq!(loaded.skin, Skin::default());
        assert!(loaded.messages.is_empty() && loaded.style_sheets.is_empty());
    }
}

#[test]
fn large_and_refused_files_are_left_out() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "big",
        "skin.toml",
        &"#".repeat(usize::try_from(MAX_TOML_BYTES).unwrap() + 1),
    );
    write(root.path(), "big", "skin.css", "@import 'x';");
    fs::create_dir(root.path().join("big/icons")).unwrap();
    let loaded = load_from(root.path(), "big");
    assert!(loaded.style_sheets.is_empty());
    assert_eq!(loaded.messages.len(), 2, "{:?}", loaded.messages);
    assert!(loaded.messages[0].contains("64 KiB"));
    assert!(loaded.messages[1].contains("@import"));
}

fn chosen(change: impl FnOnce(&mut AppearanceConfig)) -> AppearanceConfig {
    let mut config = AppearanceConfig::default();
    change(&mut config);
    config
}

#[test]
fn the_defaults_with_no_skin_are_the_previous_look() {
    let result = effective(
        &AppearanceConfig::default(),
        &Skin::default(),
        Surroundings::default(),
    );
    assert_eq!(result.theme, "system");
    assert_eq!(result.accent_color, "system");
    assert_eq!(result.mark_color, "");
    assert_eq!(result.layout_density, "regular");
    assert_eq!(result.file_icon_theme, "");
    assert_eq!(result.interface_icon_theme, "");
    assert!(result.fonts.file_list.is_system_default());
}

#[test]
fn from_the_skin_takes_the_skin_and_a_choice_beats_it() {
    let skin = skin(
        "mark = '#aa0000'\n[dark]\nwindow_bg = '#000000'\n[shape]\ndensity = 'compact'\n\
         [fonts]\nfile_list = 'Serif 14'\n[icon_themes]\nfiles = 'A'\ninterface = 'B'",
    );
    let dark = Surroundings {
        dark: true,
        high_contrast: false,
    };
    let from_skin = effective(&AppearanceConfig::default(), &skin, dark);
    assert_eq!(from_skin.theme, "dark");
    assert_eq!(from_skin.layout_density, "compact");
    assert_eq!(from_skin.file_icon_theme, "A");
    assert_eq!(from_skin.interface_icon_theme, "B");
    assert_eq!(
        from_skin.fonts.file_list,
        FontSpec::new("Serif", Some(14.0))
    );
    assert!(!from_skin.mark_color.is_empty());
    let own = chosen(|config| {
        config.theme = "system".into();
        config.accent_color = "teal".into();
        config.mark_color = "#123456".into();
        config.layout_density = "regular".into();
        config.file_icon_theme = String::new();
        config.interface_icon_theme = "C".into();
        config.fonts.file_list = FontSpec::system();
    });
    let result = effective(&own, &skin, dark);
    assert_eq!(result.theme, "system");
    assert_eq!(result.accent_color, "teal");
    assert_eq!(result.mark_color, "#123456");
    assert_eq!(result.layout_density, "regular");
    assert_eq!(result.file_icon_theme, "");
    assert_eq!(result.interface_icon_theme, "C");
    assert!(result.fonts.file_list.is_system_default());
    let contrast = effective(
        &AppearanceConfig::default(),
        &skin,
        Surroundings {
            dark: false,
            high_contrast: true,
        },
    );
    assert_eq!(contrast.theme, "system");
    assert_eq!(contrast.mark_color, "");
    assert_eq!(contrast.layout_density, "compact");
    assert_eq!(FROM_SKIN, "skin");
}

#[test]
fn windows_takes_a_monospace_font_of_its_own_for_the_generic_name() {
    let (skin, _) = super::parse(
        "[fonts]\nfile_list = \"Monospace 10\"\nviewer = \"monospace\"\ninterface = \"Inter\"\n",
        "a",
    );
    let fonts = |installed: &[&str]| {
        let mut fonts = skin.fonts.clone();
        fonts.use_windows_monospace(|name| installed.contains(&name));
        [
            fonts.file_list,
            fonts.viewer,
            fonts.terminal,
            fonts.interface,
        ]
        .map(|font| font.map(|font| (font.family, font.size)))
    };
    let ten = skin.fonts.file_list.as_ref().and_then(|font| font.size);
    assert!(ten.is_some());
    for (installed, family) in [
        (&["Consolas", "Cascadia Mono"][..], "Cascadia Mono"),
        (&["Consolas"][..], "Consolas"),
        (&[][..], "Monospace"),
    ] {
        let [file_list, viewer, terminal, interface] = fonts(installed);
        assert_eq!(file_list, Some((family.to_owned(), ten)), "{installed:?}");
        let viewer = viewer.map(|(family, _)| family.to_lowercase());
        assert_eq!(viewer, Some(family.to_lowercase()), "{installed:?}");
        assert_eq!(terminal, None, "nothing is added");
        assert_eq!(interface.map(|font| font.0), Some("Inter".to_owned()));
    }
}
