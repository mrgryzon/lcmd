//! GUI tests of skins: applying, the overrides, broken skins and live reload.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self, clippy::assert_is_empty, deprecated)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::gdk;
use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;

use crate::appearance::font_settings::FontTarget;
use crate::appearance::{skins, theming};
use crate::window::{LcmdWindow, WindowOptions};

pub(super) struct Harness {
    pub(super) window: LcmdWindow,
    config: PathBuf,
    pub(super) directory: PathBuf,
    _app: libadwaita::Application,
}

const NAMES: [&str; 8] = [
    "window_bg_color",
    "window_fg_color",
    "view_bg_color",
    "headerbar_bg_color",
    "sidebar_bg_color",
    "popover_bg_color",
    "accent_bg_color",
    "success_color",
];

impl Harness {
    /// A window with the skins `skins` (name, `skin.toml`, `skin.css`) and the
    /// skin setting `choice`.
    pub(super) fn new(id: &str, skins: &[(&str, &str, &str)], choice: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let display = gdk::Display::default().unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = directory.join("left");
        let right = directory.join("right");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("notes.rs"), "fn main() { /* text */ }\n").unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
        }
        let config = directory.join("config");
        std::fs::create_dir_all(&config).unwrap();
        for (name, toml, css) in skins {
            let folder = config.join("skins").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            if !toml.is_empty() {
                std::fs::write(folder.join("skin.toml"), toml).unwrap();
            }
            if !css.is_empty() {
                std::fs::write(folder.join("skin.css"), css).unwrap();
            }
        }
        let mut store = ConfigStore::open(Some(&config)).unwrap();
        store.set("appearance.skin", choice).unwrap();
        store.save().unwrap();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: store.config().clone(),
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            config,
            directory,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 3)
        });
        Self::pump(Duration::from_millis(500));
        harness
    }

    pub(super) fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() && Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            condition(),
            "timed out waiting for {what}; messages: {:?}",
            skins::messages()
        );
    }

    pub(super) fn set(&self, key: &str, value: &str) {
        self.window.save_config_setting(key, &value).unwrap();
        Self::pump(Duration::from_millis(400));
    }

    pub(super) fn color(&self, name: &str) -> String {
        self.window
            .style_context()
            .lookup_color(name)
            .map(|color| crate::settings::color_setting::to_hex(&color))
            .unwrap_or_default()
    }

    pub(super) fn colors(&self) -> Vec<String> {
        NAMES.iter().map(|name| self.color(name)).collect()
    }

    fn write(&self, skin: &str, file: &str, text: &str) {
        std::fs::write(self.config.join("skins").join(skin).join(file), text).unwrap();
    }

    pub(super) fn shot(&self, name: &str) {
        let Some(folder) = std::env::var_os("LCMD_SHOT_DIR") else {
            return;
        };
        Self::pump(Duration::from_millis(700));
        let status = std::process::Command::new("import")
            .args(["-window", "root", "-crop", "1100x800+0+0"])
            .arg(PathBuf::from(folder).join(format!("{name}.png")))
            .status()
            .expect("ImageMagick import");
        assert!(status.success());
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn style() -> adw::StyleManager {
    adw::StyleManager::default()
}

const TWO: &str = "accent = '#c0448a'\n\
    [light]\nwindow_bg = '#f4ecd8'\n[dark]\nwindow_bg = '#14222e'\n";

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_skin_restyles_live_and_adwaita_leaves_no_trace() {
    let harness = Harness::new("skin-live", &[("two", TWO, "")], "desktop");
    let plain = harness.colors();
    let provider_priority = skins::priority(gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    assert_eq!(provider_priority, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    for scheme in ["light", "dark"] {
        harness.set("appearance.theme", scheme);
        harness.shot(&format!("plain-{scheme}"));
    }
    harness.set("appearance.theme", "skin");
    assert_eq!(harness.colors(), plain);

    harness.set("appearance.skin", "two");
    for (scheme, window_bg) in [("light", "#f4ecd8"), ("dark", "#14222e")] {
        harness.set("appearance.theme", scheme);
        assert_eq!(harness.color("window_bg_color"), window_bg, "{scheme}");
        assert_eq!(harness.color("accent_bg_color"), "#c0448a");
        assert_ne!(harness.color("view_bg_color"), window_bg);
        harness.shot(&format!("two-{scheme}"));
        // Preferences, the viewer and the terminal follow the same colours.
        let (close, _) = crate::settings::test_open_page(&harness.window, "appearance");
        harness.shot(&format!("two-{scheme}-preferences"));
        close();
        Harness::pump(Duration::from_millis(300));
        let terminal = lcmd_app::term::palette::theme(scheme == "dark");
        assert_eq!(
            format!("#{:06x}", terminal.background),
            harness.color("view_bg_color")
        );
    }
    harness.set("appearance.theme", "skin");

    // A saved file is seen at once.
    harness.write(
        "two",
        "skin.toml",
        &TWO.replace("#f4ecd8", "#d8f4ec")
            .replace("#14222e", "#2e1422"),
    );
    harness.wait("the saved skin", &|| {
        ["#d8f4ec", "#2e1422"].contains(&harness.color("window_bg_color").as_str())
    });
    // A style sheet added later is seen too.
    harness.write(
        "two",
        "skin.css",
        "@define-color headerbar_bg_color #112233;\n",
    );
    harness.wait("the new skin.css", &|| {
        harness.color("headerbar_bg_color") == "#112233"
    });
    assert!(skins::messages().is_empty(), "{:?}", skins::messages());

    harness.set("appearance.skin", "adwaita");
    assert_eq!(harness.colors(), plain, "no trace is left");
    assert_eq!(
        skins::priority(gtk::STYLE_PROVIDER_PRIORITY_APPLICATION),
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION
    );
    assert_ne!(
        format!("#{:06x}", lcmd_app::term::palette::theme(false).background),
        "#d8f4ec"
    );
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_light_or_dark_only_skin_sets_the_scheme() {
    let dark = "[dark]\nwindow_bg = '#101820'\n";
    let light = "[light]\nwindow_bg = '#fff4e0'\n";
    let harness = Harness::new("skin-scheme", &[("d", dark, ""), ("l", light, "")], "d");
    harness.wait("dark", &|| style().is_dark());
    assert_eq!(harness.color("window_bg_color"), "#101820");
    harness.set("appearance.skin", "l");
    assert!(!style().is_dark());
    assert_eq!(harness.color("window_bg_color"), "#fff4e0");
    // The user's choice wins, and "From the skin" gives the skin's back.
    harness.set("appearance.theme", "dark");
    assert!(style().is_dark());
    assert_ne!(harness.color("window_bg_color"), "#fff4e0");
    harness.set("appearance.theme", "skin");
    assert!(!style().is_dark());
    harness.set("appearance.skin", "adwaita");
    assert_eq!(style().color_scheme(), adw::ColorScheme::Default);
}

const FULL: &str = "accent = '#c0448a'\nmark = '#7a1f5c'\n\
    [light]\nwindow_bg = '#f4ecd8'\n\
    [shape]\ndensity = 'compact'\nradius = 2\nborder = 1\n\
    [fonts]\nfile_list = 'DejaVu Serif 14'\nviewer = 'DejaVu Serif 13'\n\
    interface = 'DejaVu Serif 12'\nterminal = 'DejaVu Sans Mono 15'\n\
    [icon_themes]\nfiles = 'SkinFiles'\ninterface = 'Adwaita'\n";

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn every_setting_wins_over_the_skin_and_from_the_skin_gives_it_back() {
    let harness = Harness::new("skin-override", &[("full", FULL, "")], "full");
    let window = &harness.window;
    let compact = || window.has_css_class("compact");
    let font = |target| crate::appearance::font_settings::active(target);
    let files = || theming::file_theme_name();
    let mark = || {
        let label = gtk::Label::new(Some("x"));
        label.add_css_class("entry-row");
        label.add_css_class("marked");
        window.panel(Side::Left).append(&label);
        let color = crate::settings::color_setting::to_hex(&label.color());
        window.panel(Side::Left).remove(&label);
        color
    };
    let from_skin = |harness: &Harness| {
        assert_eq!(harness.color("accent_bg_color"), "#c0448a");
        assert!(theming::active_accent().is_none());
        assert!(compact());
        assert_eq!(files().as_deref(), Some("SkinFiles"));
        for (target, family) in [
            (FontTarget::FileList, "DejaVu Serif"),
            (FontTarget::Viewer, "DejaVu Serif"),
            (FontTarget::Interface, "DejaVu Serif"),
            (FontTarget::Terminal, "DejaVu Sans Mono"),
        ] {
            assert_eq!(
                font(target).map(|spec| spec.family),
                Some(family.to_owned())
            );
        }
    };
    from_skin(&harness);
    let skin_mark = mark();
    harness.shot("full-light");

    harness.set("appearance.accent_color", "teal");
    assert_eq!(harness.color("accent_bg_color"), "#2190a4");
    harness.set("appearance.accent_color", "system");
    assert_ne!(harness.color("accent_bg_color"), "#c0448a");
    harness.set("appearance.accent_color", "skin");

    harness.set("appearance.mark_color", "#005500");
    assert_eq!(mark(), "#005500");
    harness.set("appearance.mark_color", "skin");
    assert_eq!(mark(), skin_mark);

    harness.set("appearance.layout_density", "regular");
    assert!(!compact());
    harness.set("appearance.layout_density", "skin");

    harness.set("appearance.file_icon_theme", "");
    assert_ne!(files().as_deref(), Some("SkinFiles"), "Follow system");
    harness.set("appearance.file_icon_theme", "skin");

    for target in FontTarget::ALL {
        window
            .save_config_setting(target.key(), &lcmd_core::fonts::FontSpec::system())
            .unwrap();
        assert!(font(target).is_none(), "system default over the skin");
        window
            .save_config_setting(
                target.key(),
                &lcmd_core::fonts::FontSpec::new("DejaVu Sans", Some(10.0)),
            )
            .unwrap();
        assert_eq!(font(target).unwrap().family, "DejaVu Sans");
        window
            .save_config_setting(target.key(), &lcmd_core::fonts::FontSpec::default())
            .unwrap();
    }
    Harness::pump(Duration::from_millis(300));
    from_skin(&harness);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn broken_skins_give_messages_and_a_usable_window() {
    let harness = Harness::new(
        "skin-broken",
        &[
            ("broken", "accent = \n", "a { b: url(/etc/passwd) }"),
            ("css", "", "button { colr: red; }"),
            ("a", "base = 'b'\naccent = '#c0448a'\n", ""),
            ("b", "base = 'a'\n", ""),
        ],
        "broken",
    );
    let usable = || {
        assert!(harness.window.is_mapped());
        assert!(harness.window.panel(Side::Left).entries().len() >= 3);
    };
    let says = |text: &str| {
        let messages = skins::messages();
        assert!(
            messages.iter().any(|message| message.contains(text)),
            "{text}: {messages:?}"
        );
    };
    says("broken/skin.toml, line 1");
    says("broken/skin.css");
    usable();
    harness.set("appearance.skin", "css");
    says("skin.css, line 1");
    usable();
    harness.set("appearance.skin", "a");
    says("loop");
    assert_eq!(harness.color("accent_bg_color"), "#c0448a");
    usable();
    // The folder of the skin in use is removed, then comes back.
    std::fs::remove_dir_all(harness.config.join("skins").join("a")).unwrap();
    harness.wait("the removed folder", &|| {
        skins::messages()
            .iter()
            .any(|message| message.contains("No skin named"))
    });
    assert_ne!(harness.color("accent_bg_color"), "#c0448a");
    usable();
    std::fs::create_dir_all(harness.config.join("skins").join("a")).unwrap();
    harness.write("a", "skin.toml", "accent = '#c0448a'\n");
    harness.wait("the folder again", &|| {
        harness.color("accent_bg_color") == "#c0448a" && skins::messages().is_empty()
    });
    harness.set("appearance.skin", "nothing");
    says("nothing");
    usable();

    // Preferences lists the skins, keeps the unknown one and shows why.
    let (close, root) = crate::settings::test_open_page(&harness.window, "appearance");
    Harness::pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let combo = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
        .find(|row| row.title() == "Skin")
        .expect("skin row");
    let model = combo.model().and_downcast::<gtk::StringList>().unwrap();
    let labels: Vec<_> = (0..model.n_items())
        .filter_map(|index| model.string(index))
        .collect();
    assert_eq!(
        labels,
        [
            "Follow desktop",
            "Adwaita",
            "Ledger",
            "Linen",
            "Blossom",
            "Pixels",
            "Pitch black",
            "a",
            "b",
            "broken",
            "css",
            "nothing (not found)"
        ]
    );
    let problems = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::ActionRow>())
        .find(|row| row.title() == "Problems in the skin")
        .expect("problems row");
    assert!(problems.is_visible());
    assert!(problems.subtitle().unwrap().contains("nothing"));
    harness.shot("preferences-problems");
    combo.set_selected(1);
    Harness::pump(Duration::from_millis(600));
    assert!(!problems.is_visible(), "the messages follow the skin");
    close();
}

pub(super) fn collect(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(widget.clone());
    let mut child = widget.first_child();
    while let Some(next) = child {
        collect(&next, out);
        child = next.next_sibling();
    }
}

/// The red, green, blue and alpha of a point near the right end of `widget`,
/// drawn alone.
fn pixel(widget: &gtk::Widget) -> (u8, u8, u8, u8) {
    let (width, height) = (widget.width(), widget.height());
    let paintable = gtk::WidgetPaintable::new(Some(widget));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
    let Some(node) = snapshot.to_node() else {
        return (0, 0, 0, 0);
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
    let at = stride * (height.unsigned_abs() as usize / 2) + stride - 4 * 4;
    (data[at + 2], data[at + 1], data[at], data[at + 3])
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_style_sheet_cannot_bring_back_the_hidden_cursor() {
    let css = "row:selected, row:selected:hover { background-color: #ff0000; }";
    let harness = Harness::new("skin-cursor", &[("red", "", css)], "red");
    let selected_row = |side: Side| {
        let mut all = Vec::new();
        collect(&harness.window.panel(side).view().upcast(), &mut all);
        all.into_iter()
            .find(|widget| {
                widget.css_name() == "row"
                    && widget.state_flags().contains(gtk::StateFlags::SELECTED)
            })
            .expect("cursor row")
    };
    Harness::pump(Duration::from_millis(500));
    let active = harness.window.active();
    let other = match active {
        Side::Left => Side::Right,
        Side::Right => Side::Left,
    };
    let red = |color: (u8, u8, u8, u8)| color.0 > 200 && color.1 < 60 && color.3 > 200;
    assert!(
        red(pixel(&selected_row(active))),
        "the skin styles the cursor: {:?}",
        pixel(&selected_row(active))
    );
    assert!(
        !red(pixel(&selected_row(other))),
        "the inactive panel draws no cursor: {:?}",
        pixel(&selected_row(other))
    );
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn high_contrast_switches_the_skin_colours_off() {
    let css = "@define-color headerbar_bg_color #ff0000;\n";
    let harness = Harness::new("skin-contrast", &[("two", TWO, css)], "two");
    assert!(
        style().is_high_contrast(),
        "run with ADW_DEBUG_HIGH_CONTRAST=1"
    );
    for name in ["window_bg_color", "accent_bg_color", "headerbar_bg_color"] {
        let color = harness.color(name);
        assert!(
            !["#f4ecd8", "#14222e", "#c0448a", "#ff0000"].contains(&color.as_str()),
            "{name} is {color}"
        );
    }
    let terminal = lcmd_app::term::palette::theme(false);
    assert_ne!(terminal.background, 0x00f4_ecd8);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn the_skins_folder_opens_in_a_new_tab() {
    let harness = Harness::new("skin-folder", &[], "desktop");
    let (_close, root) = crate::settings::test_open_page(&harness.window, "appearance");
    Harness::pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let button = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Button>())
        .find(|button| button.label().as_deref() == Some("Open skins folder"))
        .expect("button");
    button.emit_clicked();
    let folder = Location::local(harness.config.join("skins"));
    harness.wait("the skins folder", &|| {
        let state = harness.window.state_snapshot();
        state.panel(state.active).active_tab().location == folder
    });
}

/// The rows of the skin on the Appearance page, with a problem shown. The test
/// name gives it GTK's test accessibility backend.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a11y_audit_skin_preferences() {
    let harness = Harness::new("skin-a11y", &[], "nothing");
    let (close, root) = crate::settings::test_open_page(&harness.window, "appearance");
    Harness::pump(Duration::from_millis(900));
    let mut findings = crate::a11y::a11y_audit::audit_tree(&root);
    findings.extend(crate::a11y::a11y_audit::audit_keyboard_access(&root));
    assert_eq!(findings, Vec::<String>::new());
    close();
}

/// The texts of the rows of Preferences' Appearance page named "Skin".
pub(super) fn skin_subtitle(harness: &Harness) -> String {
    let (close, root) = crate::settings::test_open_page(&harness.window, "appearance");
    Harness::pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let subtitle = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
        .find(|row| row.title() == "Skin")
        .and_then(adw::prelude::ActionRowExt::subtitle)
        .expect("skin row")
        .to_string();
    close();
    Harness::pump(Duration::from_millis(300));
    subtitle
}
