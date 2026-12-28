//! GUI tests of the built-in skins.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::assert_is_empty)]

use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::Side;
use lcmd_core::appearance::skin::{BUILTINS, Color};
use lcmd_core::fonts::{FontSpec, GENERIC_FAMILIES};

use super::skin_pictures_tests::{
    audit_list, empty_part, find, function_key, marked_color, render, row_height, varied,
};
use super::skins_tests::Harness;
use crate::appearance::font_settings::{self, FontTarget};
use crate::appearance::skins;

/// The skins that are dark only.
const DARK_ONLY: [&str; 2] = ["pixels", "pitch"];
/// The skins with a picture behind the file lists.
const PICTURED: [&str; 2] = ["blossom", "pixels"];

/// Every built-in skin and mode.
fn cases() -> impl Iterator<Item = (&'static str, &'static str)> {
    BUILTINS.iter().flat_map(|builtin| {
        ["light", "dark"]
            .into_iter()
            .filter(|scheme| *scheme == "dark" || !DARK_ONLY.contains(&builtin.id))
            .map(|scheme| (builtin.id, scheme))
    })
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn builtin_skins_have_no_problems_and_keep_the_layout() {
    libadwaita::init().unwrap();
    let harness = Harness::new("skin-builtins", &[], "adwaita");
    harness.set("appearance.layout_density", "regular");
    let height = row_height(&harness);
    for (skin, scheme) in cases() {
        harness.set("appearance.theme", scheme);
        harness.set("appearance.skin", skin);
        assert_eq!(skins::messages(), Vec::<String>::new(), "{skin} {scheme}");
        assert_eq!(row_height(&harness), height, "{skin} {scheme}");
        if PICTURED.contains(&skin) {
            assert!(varied(&empty_part(&harness).0), "{skin}: the picture");
            audit_list(&harness, marked_color(&harness));
        }
    }
    // A skin that is dark only sets the scheme.
    harness.set("appearance.theme", "skin");
    for skin in DARK_ONLY {
        harness.set("appearance.skin", skin);
        assert!(libadwaita::StyleManager::default().is_dark(), "{skin}");
    }
}

/// A color of the user can need a stronger veil over the picture. That is done
/// without a word: it is not a problem in the skin.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn the_users_colors_are_no_problem_of_a_builtin_skin() {
    libadwaita::init().unwrap();
    let harness = Harness::new("skin-user-colors", &[], "adwaita");
    let accents = [
        "blue", "teal", "green", "yellow", "orange", "red", "pink", "purple", "slate", "system",
    ];
    for (skin, scheme) in cases().filter(|(skin, _)| PICTURED.contains(skin)) {
        harness.set("appearance.theme", scheme);
        harness.set("appearance.skin", skin);
        for accent in accents {
            harness.set("appearance.accent_color", accent);
            let context = format!("{skin} {scheme} {accent}");
            assert_eq!(skins::messages(), Vec::<String>::new(), "{context}");
            audit_list(&harness, marked_color(&harness));
        }
        harness.set("appearance.accent_color", "skin");
        for mark in ["#e01b24", "#f6d32d"] {
            harness.set("appearance.mark_color", mark);
            assert_eq!(skins::messages(), Vec::<String>::new(), "{skin} {mark}");
        }
        harness.set("appearance.mark_color", "skin");
    }
}

/// The font family the names of the left list are drawn in.
fn list_family(harness: &Harness) -> String {
    let label = find(harness, &|widget| {
        widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == "aaa")
    });
    label
        .pango_context()
        .font_description()
        .and_then(|font| font.family())
        .map(|family| family.to_string())
        .unwrap_or_default()
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn ledger_sets_a_fixed_width_font_and_the_users_font_wins() {
    libadwaita::init().unwrap();
    let harness = Harness::new("skin-ledger-font", &[], "adwaita");
    let active = || font_settings::active(FontTarget::FileList).map(|spec| spec.family);
    let save = |font: FontSpec| {
        harness
            .window
            .save_config_setting(FontTarget::FileList.key(), &font)
            .unwrap();
        Harness::pump(Duration::from_millis(400));
    };
    let plain = list_family(&harness);
    // With what the system adds to a chosen family for the characters it lacks.
    let drawn = |family: &str| FontSpec::new(family, None).family_list(false);

    harness.set("appearance.skin", "ledger");
    // A generic family, which every system has; Windows gets a font of its own
    // for it.
    assert!(GENERIC_FAMILIES.contains(&"Monospace"));
    let fixed = active().unwrap();
    if cfg!(windows) {
        assert!(
            ["Cascadia Mono", "Consolas"].contains(&fixed.as_str()),
            "{fixed}"
        );
    } else {
        assert_eq!(fixed, "Monospace");
    }
    assert_eq!(list_family(&harness), drawn(&fixed));

    save(FontSpec::new("DejaVu Serif", Some(12.0)));
    assert_eq!(active().as_deref(), Some("DejaVu Serif"));
    assert_eq!(list_family(&harness), drawn("DejaVu Serif"));
    harness.set("appearance.skin", "adwaita");
    harness.set("appearance.skin", "ledger");
    assert_eq!(list_family(&harness), drawn("DejaVu Serif"));

    save(FontSpec::system());
    assert_eq!(active(), None);
    assert_eq!(list_family(&harness), plain);

    // "From the skin" again.
    save(FontSpec::default());
    assert_eq!(list_family(&harness), drawn(&fixed));
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn in_portable_mode_the_icons_of_a_skin_stay_in_the_data_folder() {
    use lcmd_core::portable::{self, Mode};

    libadwaita::init().unwrap();
    let program = std::env::temp_dir().join(format!("lcmd-portable-{}", std::process::id()));
    std::fs::create_dir_all(&program).unwrap();
    let data = program.join("lcmd-data");
    portable::set_for_tests(
        Mode::On {
            program_dir: program.clone(),
            data_dir: data.clone(),
        },
        false,
    );
    let harness = Harness::new("skin-portable-icons", &[], "adwaita");
    let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
    let outside = gtk::glib::user_runtime_dir();
    let written = || {
        theme
            .search_path()
            .into_iter()
            .find(|folder| folder.starts_with(&data))
    };
    harness.set("appearance.skin", "pixels");
    harness.wait("the icons in the data folder", &|| written().is_some());
    let folder = written().unwrap();
    assert!(folder.is_dir());
    assert!(
        !theme.search_path().iter().any(|path| {
            path.strip_prefix(&outside)
                .is_ok_and(|below| below.to_string_lossy().starts_with("lcmd-"))
        }),
        "{:?}",
        theme.search_path()
    );
    harness.set("appearance.skin", "adwaita");
    harness.wait("the icons removed", &|| !folder.exists());
    portable::set_for_tests(Mode::Off, false);
    let _ = std::fs::remove_dir_all(&program);
}

/// Every file icon of Pixels is drawn in whole pixels: nothing of it is half
/// covered, at any of the sizes the lists and thumbnails use, also on a
/// display scaled by two.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn pixel_icons_are_crisp() {
    libadwaita::init().unwrap();
    let harness = Harness::new("skin-pixel-icons", &[], "adwaita");
    harness.set("appearance.skin", "pixels");
    let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
    let renderer = gtk::prelude::NativeExt::renderer(&harness.window).expect("renderer");
    let names = [
        "folder",
        "text-x-generic",
        "application-x-generic",
        "application-x-executable",
        "audio-x-generic",
        "image-x-generic",
        "package-x-generic",
        "video-x-generic",
        "x-office-document",
        "x-office-presentation",
        "x-office-spreadsheet",
    ];
    for name in names {
        for (size, scale) in [16, 24, 32, 128]
            .into_iter()
            .flat_map(|size| [(size, 1), (size, 2)])
        {
            let icon = theme.lookup_icon(
                name,
                &[],
                size,
                scale,
                gtk::TextDirection::Ltr,
                gtk::IconLookupFlags::empty(),
            );
            let file = icon.file().and_then(|file| file.path()).expect("a file");
            assert!(
                file.to_string_lossy().contains("lcmd"),
                "{name}: {}",
                file.display()
            );
            let pixels = size * scale;
            // One cell of the drawing is a whole number of pixels: no cell is
            // wider than its neighbour. A sized drawing has 12 cells and a
            // margin, the scalable one 12 cells across its width.
            let folder = file.parent().and_then(|dir| dir.file_name()).unwrap();
            let drawn = folder
                .to_str()
                .and_then(|name| name.split_once('x'))
                .map_or(12, |(drawn, _)| drawn.parse().unwrap());
            assert_eq!(
                pixels % drawn,
                0,
                "{name} at {size} x{scale}: {}",
                file.display()
            );
            let side = f64::from(pixels);
            let snapshot = gtk::Snapshot::new();
            icon.snapshot(&snapshot, side, side);
            let side = f32::from(u16::try_from(pixels).unwrap());
            let texture = renderer.render_texture(
                snapshot.to_node().expect("drawn"),
                Some(&gtk::graphene::Rect::new(0.0, 0.0, side, side)),
            );
            let width = usize::try_from(pixels).unwrap();
            let mut data = vec![0; width * width * 4];
            texture.download(&mut data, width * 4);
            let blurred = data.chunks(4).filter(|p| p[3] > 8 && p[3] < 247).count();
            assert_eq!(blurred, 0, "{name} at {size} x{scale}: {}", file.display());
            if name == "folder" || name == "x-office-spreadsheet" {
                let out = std::env::var_os("LCMD_SHOT_DIR").map(std::path::PathBuf::from);
                if let Some(out) = out {
                    texture
                        .save_to_png(out.join(format!("icon-{name}-{size}x{scale}.png")))
                        .unwrap();
                }
            }
        }
    }
}

/// A picture of 120 by 80 pixels for the thumbnails and the viewer.
fn photo() -> Vec<u8> {
    let mut data = Vec::new();
    for y in 0..80_u8 {
        for x in 0..120_u8 {
            data.extend([x * 2, 90 + y, 200 - x, 255]);
        }
    }
    gtk::gdk::MemoryTexture::new(
        120,
        80,
        gtk::gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(data),
        480,
    )
    .save_to_png_bytes()
    .to_vec()
}

const SOURCE: &str = "//! Counts the words of a file.\n\nuse std::fs;\n\n\
/// The most words shown.\nconst LIMIT: usize = 100;\n\n\
fn main() -> std::io::Result<()> {\n    let text = fs::read_to_string(\"notes.txt\")?;\n    \
let count = text.split_whitespace().count().min(LIMIT);\n    \
println!(\"{count} words\");\n    Ok(())\n}\n";

/// The screenshots the skins are judged by, saved in `LCMD_SHOT_DIR`.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
#[allow(clippy::too_many_lines)]
fn screenshots_of_builtin_skins() {
    libadwaita::init().unwrap();
    let harness = Harness::new("skin-shots", &[], "adwaita");
    let photo = photo();
    for side in ["left", "right"] {
        let root = harness.directory.join(side);
        for name in ["Documents", "Music", "Pictures", "Projects"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        for name in [
            "backup.tar.gz",
            "budget.ods",
            "holiday.mp4",
            "letter.odt",
            "readme.txt",
            "song.mp3",
            "talk.odp",
        ] {
            std::fs::write(root.join(name), "text\n").unwrap();
        }
        std::fs::write(root.join("main.rs"), SOURCE).unwrap();
        std::fs::write(root.join("photo.png"), &photo).unwrap();
        std::fs::write(root.join(".hidden"), "x").unwrap();
    }
    harness.wait("files", &|| {
        harness.window.panel(Side::Right).entries().len() >= 14
    });
    let act = |name: &str| {
        gtk::prelude::WidgetExt::activate_action(&harness.window, name, None).unwrap();
        Harness::pump(Duration::from_millis(500));
    };
    let escape = || {
        let status = crate::tests::test_input::command("send_keys")
            .arg("Escape")
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Harness::pump(Duration::from_millis(500));
    };
    let mode = |side: Side, mode: &str| {
        harness.window.dispatch(lcmd_core::Msg::SetPanelViewMode {
            side,
            mode: mode.into(),
        });
        Harness::pump(Duration::from_millis(600));
    };
    let select = |name: &str| {
        let panel = harness.window.panel(Side::Left);
        let entry = panel
            .entries()
            .into_iter()
            .find(|entry| entry.name == name)
            .expect("file");
        assert!(panel.select_location(&entry.location));
        Harness::pump(Duration::from_millis(300));
    };
    for (skin, scheme) in cases() {
        harness.set("appearance.theme", scheme);
        harness.set("appearance.skin", skin);
        let shot = |what: &str| harness.shot(&format!("{skin}-{scheme}-{what}"));
        harness
            .window
            .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
        // Marked files, and the cursor on one of them and on a plain one.
        for name in ["Music", "budget.ods", "main.rs"] {
            select(name);
            harness.window.dispatch(lcmd_core::Msg::ToggleMark);
            Harness::pump(Duration::from_millis(300));
        }
        select("letter.odt");
        harness.window.panel(Side::Left).view().grab_focus();
        shot("main");
        mode(Side::Left, "thumbnails");
        shot("thumbnails");
        mode(Side::Left, "full");
        let (close, _) = crate::settings::test_open_page(&harness.window, "appearance");
        Harness::pump(Duration::from_millis(600));
        shot("preferences");
        close();
        Harness::pump(Duration::from_millis(500));
        act("win.mkdir");
        shot("dialog");
        escape();
        act("win.delete");
        shot("delete-dialog");
        escape();
        let menu = find(&harness, &|widget| {
            widget
                .downcast_ref::<gtk::MenuButton>()
                .is_some_and(|button| button.icon_name().as_deref() == Some("open-menu-symbolic"))
        })
        .downcast::<gtk::MenuButton>()
        .unwrap();
        menu.popup();
        shot("menu");
        menu.popdown();
        Harness::pump(Duration::from_millis(400));
        function_key(&harness).grab_focus();
        gtk::prelude::GtkWindowExt::set_focus_visible(&harness.window, true);
        shot("focus");
        harness.window.panel(Side::Left).view().grab_focus();
        act("win.clear-marks");
        select("main.rs");
        act("win.view");
        Harness::pump(Duration::from_millis(900));
        shot("viewer");
        escape();
        harness.window.panel(Side::Left).view().grab_focus();
        act("win.toggle-terminal");
        Harness::pump(Duration::from_millis(1500));
        shot("terminal");
        act("win.toggle-terminal");
        Harness::pump(Duration::from_millis(500));
    }
}

/// The color most of the cursor row and of the column headers of the left list
/// is painted in, over the background of the list.
fn backgrounds(harness: &Harness) -> [(&'static str, Color); 2] {
    let under = Color::parse(&harness.color("view_bg_color")).unwrap_or(Color::rgb(255, 255, 255));
    let cursor = find(harness, &|widget| {
        widget.css_name() == "row" && widget.state_flags().contains(gtk::StateFlags::SELECTED)
    });
    let header = find(harness, &|widget| widget.css_name() == "header");
    [("the cursor row", cursor), ("the column headers", header)].map(|(what, widget)| {
        let (data, _) = render(&widget);
        let mut counts = std::collections::HashMap::<[u8; 4], usize>::new();
        for &pixel in data.as_chunks::<4>().0 {
            *counts.entry(pixel).or_default() += 1;
        }
        let ([blue, green, red, alpha], _) =
            counts.into_iter().max_by_key(|(_, count)| *count).unwrap();
        // Premultiplied.
        let over = |top: u8, bottom: u8| {
            top.saturating_add(
                u8::try_from(u16::from(bottom) * u16::from(255 - alpha) / 255).unwrap(),
            )
        };
        (
            what,
            Color::rgb(
                over(red, under.red),
                over(green, under.green),
                over(blue, under.blue),
            ),
        )
    })
}

/// A skin that is dark only still has to be readable when the user asks for
/// the light color scheme with it: its `skin.css` is used there too.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn dark_only_skins_stay_readable_when_light_is_chosen() {
    libadwaita::init().unwrap();
    let harness = Harness::new("skin-forced-light", &[], "adwaita");
    harness.set("appearance.theme", "light");
    for skin in DARK_ONLY {
        harness.set("appearance.skin", skin);
        Harness::pump(Duration::from_millis(500));
        let text = Color::parse(&harness.color("view_fg_color"))
            .unwrap_or(Color::parse("#333338").unwrap());
        for (what, background) in backgrounds(&harness) {
            let contrast = text.contrast(background);
            assert!(contrast >= 4.4, "{skin}, {what}: {contrast:.2}");
        }
    }
}

/// The focused default button of a question has the accent as its background:
/// an outline in the accent would not show on it.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn builtin_skins_show_the_focus_on_the_default_button() {
    libadwaita::init().unwrap();
    let harness = Harness::new("skin-focus-button", &[], "adwaita");
    let act = |name: &str| {
        gtk::prelude::WidgetExt::activate_action(&harness.window, name, None).unwrap();
        Harness::pump(Duration::from_millis(900));
    };
    let mut unseen = Vec::new();
    for (skin, scheme) in cases() {
        harness.set("appearance.theme", scheme);
        harness.set("appearance.skin", skin);
        harness.window.panel(Side::Left).view().grab_focus();
        let entry = harness
            .window
            .panel(Side::Left)
            .entries()
            .into_iter()
            .find(|entry| entry.name == "aaa")
            .expect("file");
        assert!(
            harness
                .window
                .panel(Side::Left)
                .select_location(&entry.location)
        );
        Harness::pump(Duration::from_millis(300));
        act("win.delete");
        let button = gtk::prelude::GtkWindowExt::focus(&harness.window).expect("a focused button");
        assert!(
            button.has_css_class("suggested-action"),
            "{:?}",
            button.css_classes()
        );
        // The outline fades in: compare with the button once the focus has left
        // it.
        gtk::prelude::GtkWindowExt::set_focus_visible(&harness.window, true);
        Harness::pump(Duration::from_millis(600));
        assert!(
            button
                .state_flags()
                .contains(gtk::StateFlags::FOCUS_VISIBLE)
        );
        let focused = render(&button).0;
        assert!(
            button.child_focus(gtk::DirectionType::TabForward) || {
                let other = button.next_sibling().or_else(|| button.prev_sibling());
                other.is_some_and(|other| other.grab_focus())
            }
        );
        Harness::pump(Duration::from_millis(600));
        assert!(!button.state_flags().contains(gtk::StateFlags::FOCUSED));
        // An outline in the color under it still changes a few pixels at the
        // corners: a ring that shows changes far more than a row of them.
        let changed = render(&button)
            .0
            .as_chunks::<4>()
            .0
            .iter()
            .zip(focused.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 40))
            .count();
        let row = usize::try_from(button.width()).unwrap();
        if changed < 2 * row {
            unseen.push(format!("{skin} {scheme}: {changed} of {row}"));
        }
        let dialog = button
            .ancestor(libadwaita::Dialog::static_type())
            .and_downcast::<libadwaita::Dialog>()
            .expect("dialog");
        libadwaita::prelude::AdwDialogExt::force_close(&dialog);
        Harness::pump(Duration::from_millis(600));
    }
    assert_eq!(unseen, Vec::<String>::new());
}
