//! GUI tests of the pictures and icons of skins.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::assert_is_empty, deprecated)]

use crate::tests::patience::PATIENCE;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gtk::gdk;
use gtk::prelude::*;
use lcmd_core::Side;
use lcmd_core::appearance::skin::{Builtin, Color, veil};
use libadwaita as adw;

use super::skins_tests::{Harness, collect};
use crate::appearance::cover_picture::{
    CoverArea, Slot, holds_textures, scaled_count, scaled_size,
};
use crate::appearance::{skins, theming};

const HILLS: &[u8] = include_bytes!("skin_data/hills.svg");
const TILE: &[u8] = include_bytes!("skin_data/tile.svg");
const PAW: &[u8] = include_bytes!("skin_data/paw.svg");
const BUTTON: &[u8] = include_bytes!("skin_data/button.svg");
const BUTTON_HOVER: &[u8] = include_bytes!("skin_data/button-hover.svg");
const BUTTON_PRESSED: &[u8] = include_bytes!("skin_data/button-pressed.svg");
const BUTTON_LIGHT: &[u8] = include_bytes!("skin_data/button-light.svg");
const FOLDER: &[u8] = include_bytes!("skin_data/icons/folder.svg");
const TEXT: &[u8] = include_bytes!("skin_data/icons/text-x-generic.svg");
const UP: &[u8] = include_bytes!("skin_data/icons/go-up-symbolic.svg");
const REFRESH: &[u8] = include_bytes!("skin_data/icons/view-refresh-symbolic.svg");

/// A picture as busy as a photo: large soft lights, grain and hard specks, in
/// the colors of a night.
fn photo() -> Vec<u8> {
    let (width, height) = (960_u32, 640_u32);
    let mut seed = 7_u32;
    let mut noise = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 24
    };
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let light = |cx: u32, cy: u32, reach: u32| {
                let distance = x.abs_diff(cx).pow(2) + y.abs_diff(cy).pow(2);
                255_u32.saturating_sub(distance * 255 / (reach * reach))
            };
            let (moon, lamp) = (light(700, 140, 190), light(160, 520, 300));
            let grain = noise() / 12;
            let speck = if noise() == 0 { 200 } else { 0 };
            for channel in [
                12 + moon * 3 / 4 + lamp * 2 / 3,
                16 + moon * 3 / 4 + lamp / 3 + y / 20,
                40 + moon * 2 / 3 + y / 8,
            ] {
                data.push(u8::try_from((channel + grain + speck).min(255)).unwrap());
            }
            data.push(255);
        }
    }
    gdk::MemoryTexture::new(
        width.cast_signed(),
        height.cast_signed(),
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(data),
        width as usize * 4,
    )
    .save_to_png_bytes()
    .to_vec()
}

/// Writes the files of skin `name` of the test `id` before its window exists.
fn prepare(id: &str, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let folder = std::env::temp_dir()
        .join(format!("lcmd-{id}-{}", std::process::id()))
        .join("config/skins")
        .join(name);
    for (file, data) in files {
        let path = folder.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
    folder
}

/// The pixels of `widget` drawn alone, as BGRA, and their width.
pub(super) fn render(widget: &gtk::Widget) -> (Vec<u8>, usize) {
    let (width, height) = (widget.width(), widget.height());
    // A widget whose style just changed has nothing to show until its next
    // frame.
    let deadline = Instant::now() + PATIENCE;
    let node = loop {
        let paintable = gtk::WidgetPaintable::new(Some(widget));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
        if let Some(node) = snapshot.to_node() {
            break node;
        }
        assert!(Instant::now() < deadline, "something is drawn");
        Harness::pump(Duration::from_millis(20));
    };
    let bounds = gtk::graphene::Rect::new(
        0.0,
        0.0,
        f32::from(u16::try_from(width).unwrap()),
        f32::from(u16::try_from(height).unwrap()),
    );
    let texture = widget
        .native()
        .and_then(|native| native.renderer())
        .expect("renderer")
        .render_texture(node, Some(&bounds));
    let stride = width.unsigned_abs() as usize * 4;
    let mut data = vec![0; stride * height.unsigned_abs() as usize];
    texture.download(&mut data, stride);
    (data, width.unsigned_abs() as usize)
}

pub(super) fn find(harness: &Harness, matches: &dyn Fn(&gtk::Widget) -> bool) -> gtk::Widget {
    let mut all = Vec::new();
    collect(harness.window.upcast_ref(), &mut all);
    all.into_iter()
        .find(|widget| widget.is_mapped() && matches(widget))
        .expect("widget")
}

/// The widget behind the lists of the panel on `side`.
pub(super) fn list_area(harness: &Harness, side: Side) -> gtk::Widget {
    let mut all = Vec::new();
    collect(harness.window.panel(side).upcast_ref(), &mut all);
    all.into_iter()
        .find(|widget| widget.has_css_class("lcmd-file-list"))
        .expect("list area")
}

/// The widgets of both panels that draw a `cover` picture.
fn cover_areas(harness: &Harness) -> [gtk::Widget; 2] {
    [Side::Left, Side::Right].map(|side| {
        let area = list_area(harness, side);
        assert!(area.is::<CoverArea>());
        area
    })
}

/// Whether `widget` draws a texture of exactly its size.
fn exact(widget: &gtk::Widget, slot: Slot) -> bool {
    let factor = widget.scale_factor();
    let device = |side: i32| usize::try_from(side * factor).unwrap();
    scaled_size(widget, slot) == Some((device(widget.width()), device(widget.height())))
}

/// Waits until both panels draw a texture of exactly their size.
fn wait_scaled(harness: &Harness, areas: &[gtk::Widget; 2]) {
    harness.wait("the scaled pictures", &|| {
        areas.iter().all(|area| exact(area, Slot::FileList))
    });
    // Nothing more follows.
    Harness::pump(Duration::from_millis(400));
}

/// The part of the list below every row and above its scroll bar, and its
/// width.
pub(super) fn empty_part(harness: &Harness) -> (Vec<Color>, usize) {
    let area = list_area(harness, Side::Right);
    let (data, width) = render(&area);
    let height = data.len() / (width * 4);
    let pixels = (height / 2..height - 24)
        .flat_map(|y| (8..width - 24).map(move |x| (x, y)))
        .map(|(x, y)| {
            let at = (y * width + x) * 4;
            Color::rgb(data[at + 2], data[at + 1], data[at])
        })
        .collect();
    (pixels, width - 32)
}

fn color(harness: &Harness, name: &str, fallback: &str) -> Color {
    Color::parse(&harness.color(name))
        .or_else(|| Color::parse(fallback))
        .unwrap()
}

/// Names and marked names are readable on every area behind the lists (of the
/// size the veil is computed for, so that a single speck does not count).
pub(super) fn audit_list(harness: &Harness, mark: Color) {
    let text = color(harness, "view_fg_color", "#333338");
    let (pixels, width) = empty_part(harness);
    let rgba: Vec<u8> = pixels
        .iter()
        .flat_map(|color| [color.red, color.green, color.blue, 255])
        .collect();
    let height = pixels.len() / width;
    let areas = veil::extremes(&rgba, width * 4, (0, 0, width, height));
    for (what, text) in [("names", text), ("marked names", mark)] {
        let worst = areas
            .iter()
            .map(|pixel| text.contrast(*pixel))
            .fold(f64::INFINITY, f64::min);
        assert!(worst >= 4.4, "{what} {text}: {worst:.2}");
    }
}

/// The color a marked name has in the left list.
pub(super) fn marked_color(harness: &Harness) -> Color {
    let act = |name: &str| {
        gtk::prelude::WidgetExt::activate_action(&harness.window, name, None).unwrap();
        Harness::pump(Duration::from_millis(500));
    };
    harness
        .window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    act("win.mark-all");
    let mut all = Vec::new();
    collect(list_area(harness, Side::Left).upcast_ref(), &mut all);
    let marked = all
        .iter()
        .find(|widget| widget.has_css_class("marked"))
        .expect("a marked row");
    let mut inside = Vec::new();
    collect(marked, &mut inside);
    let label = inside
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
        .find(|label| !label.text().is_empty())
        .expect("a name");
    let color = crate::settings::color_setting::to_hex(&label.color());
    act("win.clear-marks");
    Color::parse(&color).unwrap()
}

pub(super) fn varied(pixels: &[Color]) -> bool {
    pixels.iter().any(|pixel| *pixel != pixels[0])
}

pub(super) fn row_height(harness: &Harness) -> i32 {
    find(harness, &|widget| widget.has_css_class("entry-row")).height()
}

pub(super) fn function_key(harness: &Harness) -> gtk::Widget {
    find(harness, &|widget| {
        widget
            .parent()
            .is_some_and(|parent| parent.has_css_class("lcmd-function-keys"))
    })
}

fn icon_theme_name() -> String {
    gtk::Settings::default()
        .unwrap()
        .gtk_icon_theme_name()
        .unwrap()
        .to_string()
}

/// The file the display's theme takes for `name`.
fn icon_file(name: &str) -> String {
    let theme = gtk::IconTheme::for_display(&gdk::Display::default().unwrap());
    theme
        .lookup_icon(
            name,
            &[],
            48,
            1,
            gtk::TextDirection::Ltr,
            gtk::IconLookupFlags::empty(),
        )
        .file()
        .and_then(|file| file.path())
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

pub(super) const NIGHT: &str = "name = 'Night'\n\
    [dark]\nwindow_bg = '#1d1a2b'\nview_bg = '#14121f'\naccent = '#8c6cff'\n\
    [images]\nwindow = { file = 'tile.svg', place = 'tile' }\nfile_list = 'night.png'\n\
    file_list_veil = 0.7\nbutton = 'button.svg'\nbutton_hover = 'button-hover.svg'\n\
    button_pressed = 'button-pressed.svg'\nbutton_edges = 10\n";

pub(super) const DAY: &str = "name = 'Day'\naccent = '#b5480f'\n\
    [light]\nwindow_bg = '#fbf3e6'\nview_bg = '#fffdf8'\n\
    [images]\nfile_list = 'hills.svg'\nfile_list_veil = 0.6\n\
    headerbar = { file = 'paw.svg', place = 'top-right' }\n\
    button = 'button-light.svg'\nbutton_edges = 10\n";

const PATTERN: &str = "[images]\nfile_list = { file = 'tile.svg', place = 'tile' }\n\
    window = { file = 'paw.svg', place = 'bottom-right' }\n";

fn files<'a>(toml: &'a str, night: &'a [u8]) -> Vec<(&'a str, &'a [u8])> {
    vec![
        ("skin.toml", toml.as_bytes()),
        ("night.png", night),
        ("hills.svg", HILLS),
        ("tile.svg", TILE),
        ("paw.svg", PAW),
        ("button.svg", BUTTON),
        ("button-hover.svg", BUTTON_HOVER),
        ("button-pressed.svg", BUTTON_PRESSED),
        ("button-light.svg", BUTTON_LIGHT),
        ("icons/folder.svg", FOLDER),
        ("icons/text-x-generic.svg", TEXT),
        ("icons/go-up-symbolic.svg", UP),
        ("icons/view-refresh-symbolic.svg", REFRESH),
    ]
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn pictures_show_keep_the_layout_and_follow_their_files() {
    libadwaita::init().unwrap();
    let id = "skin-pictures";
    let night = photo();
    let folder = prepare(id, "night", &files(NIGHT, &night));
    let harness = Harness::new(id, &[], "adwaita");
    let plain_height = row_height(&harness);
    let plain_key = (
        function_key(&harness).width(),
        function_key(&harness).height(),
    );
    assert!(!varied(&empty_part(&harness).0));
    let system = icon_theme_name();

    harness.set("appearance.skin", "night");
    assert!(
        skins::messages().iter().all(|m| m.contains("_veil")),
        "{:?}",
        skins::messages()
    );
    assert!(varied(&empty_part(&harness).0), "the picture is drawn");
    audit_list(&harness, marked_color(&harness));
    assert_eq!(row_height(&harness), plain_height);
    let key = function_key(&harness);
    assert_eq!(
        (key.width(), key.height()),
        plain_key,
        "buttons keep their size"
    );
    let (data, width) = render(&key);
    let middle = (data.len() / width / 4 / 2) * width + 6;
    let (blue, green, red) = (data[middle * 4], data[middle * 4 + 1], data[middle * 4 + 2]);
    assert!(
        blue > red && red > green,
        "the button is drawn: {red} {green} {blue}"
    );

    // The keyboard focus shows on a pictured button.
    let unfocused = render(&key).0;
    assert!(key.grab_focus(), "a function key takes the focus");
    gtk::prelude::GtkWindowExt::set_focus_visible(&harness.window, true);
    Harness::pump(Duration::from_millis(600));
    assert!(
        key.state_flags().contains(gtk::StateFlags::FOCUS_VISIBLE),
        "{:?}",
        key.state_flags()
    );
    assert!(render(&key).0 != unfocused, "the focus outline is drawn");
    harness.window.panel(Side::Left).view().grab_focus();

    // The skin's icons, over the system's.
    assert!(
        icon_theme_name().starts_with("lcmd-skin-"),
        "{}",
        icon_theme_name()
    );
    // Both fall back on the same theme here, so one theme of the skin serves
    // the files too.
    assert_eq!(theming::file_theme_name(), Some(icon_theme_name()));
    assert!(
        icon_file("folder").contains("lcmd-skin-icons-"),
        "{}",
        icon_file("folder")
    );
    assert!(icon_file("go-up-symbolic").contains("lcmd-skin-icons-"));
    assert!(!icon_file("go-home-symbolic").contains("lcmd-skin-icons-"));
    let listed = theming::installed_themes(lcmd_core::icon_themes::ThemeUse::Interface);
    assert!(
        listed
            .iter()
            .all(|theme| !theme.id.starts_with("lcmd-skin-"))
    );

    // A changed picture and a changed icon are seen at once.
    let before = empty_part(&harness);
    let theme = icon_theme_name();
    std::fs::write(folder.join("night.png"), HILLS).unwrap();
    harness.wait("the new picture", &|| empty_part(&harness) != before);
    std::fs::write(folder.join("icons/folder.svg"), TEXT).unwrap();
    harness.wait("the new icon", &|| icon_theme_name() != theme);
    assert!(!std::path::Path::new(&icon_file("folder")).starts_with(&theme));

    harness.set("appearance.skin", "adwaita");
    assert_eq!(icon_theme_name(), system);
    assert!(theming::file_theme_name().is_none());
    assert!(!varied(&empty_part(&harness).0), "no picture is left");
    assert!(!icon_file("folder").contains("lcmd-skin-icons-"));
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn the_icon_settings_win_over_the_skin_icons() {
    libadwaita::init().unwrap();
    let id = "skin-icons";
    prepare(id, "i", &[("icons/folder.svg", FOLDER)]);
    let harness = Harness::new(id, &[], "i");
    let skin_files =
        || theming::file_theme_name().is_some_and(|name| name.starts_with("lcmd-skin-"));
    assert!(skin_files() && icon_theme_name().starts_with("lcmd-skin-"));

    harness.set("appearance.interface_icon_theme", "Adwaita");
    assert_eq!(icon_theme_name(), "Adwaita");
    assert!(skin_files(), "file icons are still the skin's");
    harness.set("appearance.file_icon_theme", "Adwaita");
    assert_eq!(theming::file_theme_name().as_deref(), Some("Adwaita"));
    harness.set("appearance.file_icon_theme", "");
    harness.set("appearance.interface_icon_theme", "");
    assert!(!skin_files(), "Follow system");
    assert!(!icon_theme_name().starts_with("lcmd-skin-"));
    harness.set("appearance.file_icon_theme", "skin");
    harness.set("appearance.interface_icon_theme", "skin");
    assert!(skin_files() && icon_theme_name().starts_with("lcmd-skin-"));
}

/// The themes a written theme of a skin falls back on.
fn inherits(theme: &str) -> String {
    gtk::IconTheme::for_display(&gdk::Display::default().unwrap())
        .search_path()
        .iter()
        .find_map(|folder| std::fs::read_to_string(folder.join(theme).join("index.theme")).ok())
        .and_then(|index| {
            index
                .lines()
                .find_map(|line| line.strip_prefix("Inherits=").map(str::to_owned))
        })
        .unwrap_or_default()
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_new_desktop_icon_theme_is_followed_under_skin_icons() {
    libadwaita::init().unwrap();
    let id = "skin-desktop-theme";
    prepare(id, "i", &[("icons/folder.svg", FOLDER)]);
    let _harness = Harness::new(id, &[], "i");
    let before = icon_theme_name();
    let desktop = theming::system_theme();
    assert!(before.starts_with("lcmd-skin-"), "{before}");
    assert!(inherits(&before).starts_with(&desktop));

    // The desktop's theme is read past the override, which stays.
    let settings = gtk::Settings::default().unwrap();
    assert_eq!(
        theming::desktop_icon_theme(&settings).as_deref(),
        Some(desktop.as_str())
    );
    assert_eq!(icon_theme_name(), before);

    // What the display reports when the desktop's theme changes: the
    // property, overridden by the skin, stays silent.
    theming::desktop_theme_changed("hicolor");
    Harness::pump(Duration::from_millis(200));
    assert_eq!(theming::system_theme(), "hicolor");
    let after = icon_theme_name();
    assert!(
        after.starts_with("lcmd-skin-") && after != before,
        "{after}"
    );
    assert!(
        inherits(&after).starts_with("hicolor"),
        "{}",
        inherits(&after)
    );
    assert!(icon_file("folder").contains("lcmd-skin-icons-"));

    theming::desktop_theme_changed(&desktop);
    Harness::pump(Duration::from_millis(200));
    assert_eq!(icon_theme_name(), before);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_generic_skin_icon_does_not_stand_for_types_the_system_theme_has() {
    libadwaita::init().unwrap();
    let id = "skin-generic-icon";
    prepare(id, "g", &[("icons/text-x-generic.svg", TEXT)]);
    let _harness = Harness::new(id, &[], "g");
    let from_skin = |names: &[&str]| {
        let image = gtk::Image::new();
        theming::set_file_icon(&image, &gio::ThemedIcon::from_names(names).upcast());
        image
            .paintable()
            .and_downcast::<gtk::IconPaintable>()
            .and_then(|icon| icon.file())
            .and_then(|file| file.path())
            .is_some_and(|path| path.display().to_string().contains("lcmd-skin-icons-"))
    };
    assert!(from_skin(&["text-x-generic"]));
    assert!(from_skin(&["lcmd-no-such-type", "text-x-generic"]));
    assert!(!from_skin(&["image-x-generic", "text-x-generic"]));
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn bad_pictures_are_left_out_with_a_message() {
    libadwaita::init().unwrap();
    let id = "skin-bad";
    let mut bomb = photo();
    bomb[16..24].copy_from_slice(&[0, 0, 0xea, 0x60, 0, 0, 0xea, 0x60]);
    let outside = std::env::temp_dir().join(format!("lcmd-outside-{}.png", std::process::id()));
    std::fs::write(&outside, photo()).unwrap();
    let large = vec![b' '; 9 * 1024 * 1024];
    let reaching = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'><image href='{}'/></svg>",
        outside.display()
    );
    // A PNG whose header is right and whose content is not.
    let damaged = photo()[..64].to_vec();
    let folder = prepare(
        id,
        "bad",
        &[
            (
                "skin.toml",
                b"accent = '#c0448a'\n[images]\nwindow = 'bomb.png'\nheaderbar = 'large.png'\n\
                  file_list = 'reach.svg'\nbutton = 'type.png'\nbutton_hover = 'link.png'\n\
                  button_pressed = 'damaged.png'\n",
            ),
            ("bomb.png", &bomb),
            ("large.png", &large),
            ("reach.svg", reaching.as_bytes()),
            ("type.png", b"GIF89a"),
            ("damaged.png", &damaged),
        ],
    );
    // Without the link the file is missing, which is refused as well.
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, folder.join("link.png")).unwrap();
    let harness = Harness::new(id, &[], "bad");
    let messages = skins::messages();
    for file in ["bomb.png", "large.png", "reach.svg", "type.png", "link.png"] {
        assert!(
            messages
                .iter()
                .any(|m| m.contains(&format!("bad/{file} is not used"))),
            "{file}: {messages:?}"
        );
    }
    assert_eq!(
        harness.color("accent_bg_color"),
        "#c0448a",
        "the rest stays"
    );
    assert!(!varied(&empty_part(&harness).0));
    assert!(harness.window.panel(Side::Left).entries().len() >= 3);
    // The damaged file passes the header check and fails in the decoder; a
    // button needs its normal picture first.
    std::fs::write(folder.join("type.png"), BUTTON).unwrap();
    harness.wait("the decoder's refusal", &|| {
        skins::messages()
            .iter()
            .any(|m| m.contains("bad/damaged.png is not used"))
    });
    std::fs::remove_file(outside).unwrap();
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn high_contrast_hides_pictures_and_skin_icons() {
    libadwaita::init().unwrap();
    let id = "skin-pictures-contrast";
    let night = photo();
    prepare(id, "night", &files(NIGHT, &night));
    let harness = Harness::new(id, &[], "night");
    assert!(
        adw::StyleManager::default().is_high_contrast(),
        "run with ADW_DEBUG_HIGH_CONTRAST=1"
    );
    assert!(!varied(&empty_part(&harness).0));
    assert!(!holds_textures(Slot::FileList) && !holds_textures(Slot::Window));
    assert_eq!(scaled_count(Slot::FileList), 0);
    assert!(!icon_theme_name().starts_with("lcmd-skin-"));
    assert!(theming::file_theme_name().is_none());
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_cover_picture_is_scaled_once_for_each_size() {
    libadwaita::init().unwrap();
    let id = "skin-cover";
    let night = photo();
    prepare(id, "night", &files(NIGHT, &night));
    let harness = Harness::new(id, &[], "adwaita");
    // Rows to scroll on the left; the right list leaves the picture bare.
    for n in 0..200 {
        std::fs::write(harness.directory.join("left").join(format!("f{n:03}")), "").unwrap();
    }
    harness.wait("files", &|| {
        harness.window.panel(Side::Left).entries().len() > 200
    });
    harness.set("appearance.skin", "night");
    let areas = cover_areas(&harness);
    wait_scaled(&harness, &areas);
    assert_eq!(scaled_count(Slot::FileList), 2, "once for each panel");

    // Scrolling and moving the cursor draw the same textures.
    let view = harness.window.panel(Side::Left).view();
    view.grab_focus();
    let adjustment = view.vadjustment().unwrap();
    for step in 1..=10 {
        adjustment.set_value(f64::from(step) * 120.0);
        Harness::pump(Duration::from_millis(50));
    }
    assert_eq!(scaled_count(Slot::FileList), 2, "not while scrolling");

    // Panels of different widths, resized in quick steps: once, at the end.
    let paned = areas[0]
        .ancestor(gtk::Paned::static_type())
        .and_downcast::<gtk::Paned>()
        .unwrap();
    let start = paned.position();
    // On a busy computer a step may take so long that the size counts as settled.
    let mut slow = 0;
    for step in 1..=8 {
        let started = Instant::now();
        paned.set_position(start - step * 20);
        Harness::pump(Duration::from_millis(30));
        slow += usize::from(started.elapsed() > Duration::from_millis(100));
    }
    assert!(varied(&empty_part(&harness).0), "drawn during a resize");
    wait_scaled(&harness, &areas);
    assert!(areas[0].width() < areas[1].width());
    let scaled = scaled_count(Slot::FileList);
    assert!(
        (4..=4 + 2 * slow).contains(&scaled),
        "once more for each panel: {scaled}, with {slow} slow steps"
    );
    audit_list(&harness, marked_color(&harness));

    // Back to a skin without a picture: nothing is kept.
    harness.set("appearance.skin", "adwaita");
    assert!(!holds_textures(Slot::FileList));
    assert!(!varied(&empty_part(&harness).0));
    assert_eq!(scaled_count(Slot::FileList), scaled);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_skin_css_for_the_lists_wins_over_their_cover_picture() {
    libadwaita::init().unwrap();
    let id = "skin-cover-css";
    let night = photo();
    let mut with_css = files(NIGHT, &night);
    with_css.push(("skin.css", b".lcmd-file-list { background-image: none; }"));
    prepare(id, "night", &with_css);
    let harness = Harness::new(id, &[], "night");
    Harness::pump(Duration::from_millis(400));
    assert!(!varied(&empty_part(&harness).0), "the picture is replaced");
    assert_eq!(scaled_count(Slot::FileList), 0);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn the_window_picture_is_drawn_scaled_behind_the_main_window() {
    libadwaita::init().unwrap();
    let id = "skin-cover-window";
    let night = photo();
    let toml = "[images]\nwindow = 'night.png'\nwindow_veil = 0.6\n";
    prepare(
        id,
        "night",
        &[("skin.toml", toml.as_bytes()), ("night.png", &night)],
    );
    let harness = Harness::new(id, &[], "adwaita");
    let window: gtk::Widget = harness.window.clone().upcast();
    let status = find(&harness, &|widget| widget.has_css_class("panel-status"));
    let plain = render(&window).0;
    assert!(!varied(&empty_part(&harness).0));

    harness.set("appearance.skin", "night");
    harness.wait("the scaled picture", &|| exact(&window, Slot::Window));
    Harness::pump(Duration::from_millis(400));
    assert_eq!(scaled_count(Slot::Window), 1);
    // Behind everything, and not behind the lists, which cover it.
    assert!(render(&window).0 != plain);
    assert!(!varied(&empty_part(&harness).0));
    assert!(status.is_mapped());
    // The rounded corners of the window clip the picture too.
    assert_eq!(window.overflow(), gtk::Overflow::Hidden);

    harness.set("appearance.skin", "adwaita");
    assert!(!holds_textures(Slot::Window));
    assert_eq!(scaled_count(Slot::Window), 1);
}

const BUILTIN: [Builtin; 1] = [Builtin {
    id: "test-pictures",
    name: "Built in",
    toml: "[images]\nfile_list = 'veil.svg'\n",
    css: None,
    resources: Some("/io/github/mrgryzon/lcmd/test-skin"),
}];

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_built_in_skin_brings_pictures_and_icons_from_the_program() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd-test-skin.gresource").unwrap();
    skins::use_builtins(&BUILTIN);
    let harness = Harness::new("skin-builtin", &[], "test-pictures");
    assert!(skins::messages().is_empty(), "{:?}", skins::messages());
    let pixel = empty_part(&harness).0[0];
    assert!(
        pixel.blue > pixel.green,
        "the picture shows through: {pixel}"
    );
    assert!(icon_file("folder").contains("lcmd-skin-icons-"));
}

/// Screenshots of the test skins, to look at (`LCMD_SHOT_DIR`).
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
#[allow(clippy::too_many_lines)]
fn screenshots_of_picture_skins() {
    libadwaita::init().unwrap();
    let id = "skin-shots";
    let night = photo();
    prepare(id, "night", &files(NIGHT, &night));
    prepare(id, "day", &files(DAY, &night));
    prepare(id, "pattern", &files(PATTERN, &night));
    let harness = Harness::new(id, &[], "night");
    let cases = [
        ("night", "dark"),
        ("day", "light"),
        ("pattern", "light"),
        ("pattern", "dark"),
    ];
    // Audited while the lists are short and leave the picture bare.
    for (skin, scheme) in cases {
        harness.set("appearance.theme", scheme);
        harness.set("appearance.skin", skin);
        audit_list(&harness, marked_color(&harness));
    }
    for side in ["left", "right"] {
        let root = harness.directory.join(side);
        for name in ["Pictures", "Music", "Projects"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        for name in [
            "budget.ods",
            "readme.txt",
            "photo.jpg",
            "archive.zip",
            "main.rs",
        ] {
            std::fs::write(root.join(name), "text\n").unwrap();
        }
        std::fs::write(root.join(".hidden"), "x").unwrap();
    }
    harness.wait("files", &|| {
        harness.window.panel(Side::Right).entries().len() >= 9
    });
    let act = |name: &str, target: Option<glib::Variant>| {
        gtk::prelude::WidgetExt::activate_action(&harness.window, name, target.as_ref()).unwrap();
        Harness::pump(Duration::from_millis(500));
    };
    for (skin, scheme) in cases {
        harness.set("appearance.theme", scheme);
        harness.set("appearance.skin", skin);
        harness
            .window
            .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
        act("win.mark-all", None);
        harness.shot(&format!("{skin}-{scheme}-full"));
        act("win.clear-marks", None);
        for mode in ["brief", "miller", "thumbnails"] {
            harness.window.dispatch(lcmd_core::Msg::SetPanelViewMode {
                side: Side::Left,
                mode: mode.into(),
            });
            Harness::pump(Duration::from_millis(400));
        }
        harness.shot(&format!("{skin}-{scheme}-thumbnails"));
        for (side, mode) in [(Side::Left, "brief"), (Side::Right, "miller")] {
            harness.window.dispatch(lcmd_core::Msg::SetPanelViewMode {
                side,
                mode: mode.into(),
            });
        }
        Harness::pump(Duration::from_millis(600));
        harness.shot(&format!("{skin}-{scheme}-brief-miller"));
        for side in [Side::Left, Side::Right] {
            harness.window.dispatch(lcmd_core::Msg::SetPanelViewMode {
                side,
                mode: "full".into(),
            });
        }
        let (close, _) = crate::settings::test_open_page(&harness.window, "appearance");
        harness.shot(&format!("{skin}-{scheme}-preferences"));
        close();
        Harness::pump(Duration::from_millis(500));
        for (shot, action) in [
            ("dialog", Some("win.mkdir")),
            ("delete-dialog", Some("win.delete")),
            ("popover", Some("win.places-active")),
            ("palette", None),
        ] {
            if shot == "delete-dialog" {
                act("win.mark-all", None);
            }
            match action {
                Some(action) => act(action, None),
                None => crate::commands::command_palette::open(&harness.window),
            }
            harness.shot(&format!("{skin}-{scheme}-{shot}"));
            let status = crate::tests::test_input::command("send_keys")
                .arg("Escape")
                .status()
                .expect("python3");
            assert!(status.success(), "key injection failed");
            Harness::pump(Duration::from_millis(500));
        }
        // Keyboard focus on a function key.
        function_key(&harness).grab_focus();
        gtk::prelude::GtkWindowExt::set_focus_visible(&harness.window, true);
        harness.shot(&format!("{skin}-{scheme}-focus"));
        // The main menu.
        let menu = find(&harness, &|widget| {
            widget
                .downcast_ref::<gtk::MenuButton>()
                .is_some_and(|button| button.icon_name().as_deref() == Some("open-menu-symbolic"))
        })
        .downcast::<gtk::MenuButton>()
        .unwrap();
        menu.popup();
        harness.shot(&format!("{skin}-{scheme}-menu"));
        menu.popdown();
        Harness::pump(Duration::from_millis(400));
    }
}
