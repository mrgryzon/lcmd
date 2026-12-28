//! Contrast audit: the colours lcmd adds on top of libadwaita, measured in the
//! light, dark and high-contrast styles against WCAG 2.x (4.5:1 for text,
//! 3:1 for the boundaries of controls and other graphics).
//!
//! The colours are resolved the way the app sees them: named colours through
//! the style context and the computed text colour of a probe widget carrying
//! the CSS classes of `style.css`. Translucent fills are composited over the
//! background they sit on. Run with `LCMD_CONTRAST_SHOW=1` to print the table.
#![allow(
    clippy::too_many_lines,
    clippy::format_push_string,
    clippy::items_after_statements
)]
#![allow(deprecated)]

use gtk::gdk::RGBA;
use gtk::prelude::*;
use lcmd_core::appearance::skin::Skin;
use libadwaita as adw;

use crate::sync_window::compare_view::{TAGS, TagLayer, named_color, tag_color};

const TEXT: f64 = 4.5;
const GRAPHIC: f64 = 3.0;
/// Informational rows: shown in the table, never a failure (the terminal
/// palette follows the terminal conventions and belongs to the terminal task).
const INFO: f64 = 0.0;

fn linear(channel: f32) -> f64 {
    let c = f64::from(channel);
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(c: &RGBA) -> f64 {
    0.2126 * linear(c.red()) + 0.7152 * linear(c.green()) + 0.0722 * linear(c.blue())
}

/// `top` (with its alpha) painted over the opaque `under`.
fn over(top: &RGBA, under: &RGBA) -> RGBA {
    let a = top.alpha();
    let mix = |t: f32, u: f32| t * a + u * (1.0 - a);
    RGBA::new(
        mix(top.red(), under.red()),
        mix(top.green(), under.green()),
        mix(top.blue(), under.blue()),
        1.0,
    )
}

fn ratio(foreground: &RGBA, background: &RGBA) -> f64 {
    let fg = luminance(&over(foreground, background));
    let bg = luminance(background);
    let (hi, lo) = if fg > bg { (fg, bg) } else { (bg, fg) };
    (hi + 0.05) / (lo + 0.05)
}

fn with_alpha(color: &RGBA, alpha: f32) -> RGBA {
    RGBA::new(
        color.red(),
        color.green(),
        color.blue(),
        color.alpha() * alpha,
    )
}

struct Audit {
    mode: String,
    rows: Vec<(String, f64, f64)>,
    probe: gtk::Box,
}

impl Audit {
    fn named(&self, name: &str) -> RGBA {
        named_color(&self.probe, name, 1.0)
    }

    /// The computed text colour of a label with these style classes.
    fn class_color(&self, classes: &[&str]) -> RGBA {
        let label = gtk::Label::new(Some("x"));
        for class in classes {
            label.add_css_class(class);
        }
        self.probe.append(&label);
        label.color()
    }

    fn check(&mut self, element: &str, foreground: &RGBA, background: &RGBA, needed: f64) {
        self.rows
            .push((element.to_owned(), ratio(foreground, background), needed));
    }

    fn report(&self) -> Result<(), String> {
        let mut table = format!("{:<62} {:>7} {:>7}\n", self.mode, "ratio", "needed");
        let mut failures = Vec::new();
        for (element, got, needed) in &self.rows {
            let verdict = if *got + 0.005 >= *needed {
                ""
            } else {
                "  FAIL"
            };
            table.push_str(&format!(
                "  {element:<60} {got:>7.2} {needed:>7.1}{verdict}\n"
            ));
            if !verdict.is_empty() {
                failures.push(element.clone());
            }
        }
        if std::env::var_os("LCMD_CONTRAST_SHOW").is_some() {
            return Err(format!("(table requested)\n{table}"));
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{} contrast failures: {failures:?}\n{table}",
                failures.len()
            ))
        }
    }
}

/// Two test skins: the smallest useful one and one that sets every surface.
const TWO_COLOURS: &str = "accent = '#b5480f'\n\
    [light]\nwindow_bg = '#f4ecd8'\n[dark]\nwindow_bg = '#14222e'\n";
const FULL: &str = "accent = '#3fa796'\n\
    [light]\nwindow_bg = '#e8eef4'\nview_bg = '#fbfdff'\nheaderbar_bg = '#cfdbe8'\n\
    sidebar_bg = '#dbe5ef'\ncard_bg = '#ffffff'\npopover_bg = '#ffffff'\nwindow_fg = '#1c2a38'\n\
    success = '#2a7a3b'\nwarning = '#c27c0e'\nerror = '#b3261e'\n\
    [dark]\nwindow_bg = '#1f1b24'\nview_bg = '#17131c'\nheaderbar_bg = '#2b2633'\n\
    sidebar_bg = '#2b2633'\nwindow_fg = '#e9e1f2'\nsuccess = '#3fbf6a'\nerror = '#ff6b63'\n";

fn run(mode: &str, scheme: adw::ColorScheme) {
    run_skinned(mode, scheme, None);
}

fn run_skinned(mode: &str, scheme: adw::ColorScheme, skin: Option<&str>) {
    use lcmd_core::appearance::skin::parse;
    let skin = skin.map(|text| {
        let (skin, messages) = parse(text, "skin.toml");
        assert!(messages.is_empty(), "{messages:?}");
        skin
    });
    run_with(mode, scheme, skin.as_ref());
}

fn run_with(mode: &str, scheme: adw::ColorScheme, skin: Option<&Skin>) {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    for sheet in ["style.css", "state.css"] {
        let provider = gtk::CssProvider::new();
        provider.load_from_resource(&format!("/io/github/mrgryzon/lcmd/{sheet}"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
    let manager = adw::StyleManager::default();
    manager.set_color_scheme(scheme);
    let dark = manager.is_dark();
    // The style sheet the app generates for the skin, above the other sheets.
    let mut mark = None;
    if let Some(skin) = skin {
        use lcmd_core::appearance::skin::{Mode, css, palette};
        let palette = palette::derive(skin, Mode::of(dark), palette::Accent::Skin);
        assert!(palette.messages.is_empty(), "{:?}", palette.messages);
        mark = palette.get("mark");
        let mut sheet = css::style_sheet(&palette, skin.shape);
        sheet.extend(skin.rules.iter().copied());
        let provider = gtk::CssProvider::new();
        provider.connect_parsing_error(|_, _, error| panic!("{error}"));
        provider.load_from_string(&sheet);
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }
    let high = manager.is_high_contrast();
    assert_eq!(
        high,
        mode.contains("high contrast"),
        "the high-contrast style is not active as expected"
    );
    let window = gtk::Window::new();
    let probe = gtk::Box::new(gtk::Orientation::Vertical, 0);
    window.set_child(Some(&probe));
    // Let the style manager apply the scheme.
    let context = glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
    let mut a = Audit {
        mode: format!("{mode} (dark={dark})"),
        rows: Vec::new(),
        probe,
    };

    let view = a.named("view_bg_color");
    let win = a.named("window_bg_color");
    let view_fg = a.named("view_fg_color");
    let win_fg = a.named("window_fg_color");
    let accent = a.named("accent_color");
    let accent_bg = a.named("accent_bg_color");

    for (surface, bg) in [("view", &view), ("window", &win)] {
        a.check(&format!("text on {surface}"), &view_fg, bg, TEXT);
        a.check(
            &format!(".marked (default) on {surface}"),
            &a.class_color(&["entry-row", "marked"]),
            bg,
            TEXT,
        );
        for class in ["git-success", "git-warning", "git-error"] {
            a.check(
                &format!(".{class} on {surface}"),
                &a.class_color(&[class]),
                bg,
                TEXT,
            );
        }
        // Dimmed with opacity: the text colour fades towards the background.
        for (class, opacity) in [("git-dim", 0.7_f32), ("broken-link", 0.7)] {
            let faded = with_alpha(&view_fg, opacity);
            a.check(
                &format!(".{class} (opacity {opacity}) on {surface}"),
                &faded,
                bg,
                TEXT,
            );
        }
        // A hidden file, also on the tinted cursor row.
        let hidden = a.class_color(&["entry-row", "hidden-file"]);
        let cursor = over(&with_alpha(&accent_bg, 0.2), bg);
        for (name, behind) in [("", bg), (" under the cursor", &cursor)] {
            a.check(
                &format!(".hidden-file on {surface}{name}"),
                &hidden,
                behind,
                TEXT,
            );
        }
        for color in ["error", "warning", "success", "accent", "purple"] {
            let class = format!("entry-color-{color}");
            let got = a.class_color(&["entry-row", &class]);
            a.check(&format!(".{class} on {surface}"), &got, bg, TEXT);
            // The mark wins over the rule.
            let marked = a.class_color(&["entry-row", &class, "marked"]);
            assert_eq!(marked, a.class_color(&["entry-row", "marked"]), "{class}");
        }
        a.check(
            &format!("place marker icon on {surface}"),
            &accent,
            bg,
            GRAPHIC,
        );
    }

    if let Some(mark) = mark {
        let mark = RGBA::parse(mark.to_string()).unwrap();
        for (surface, bg) in [("view", &view), ("window", &win)] {
            a.check(&format!("mark color on {surface}"), &mark, bg, TEXT);
        }
    }

    if skin.is_some() {
        for surface in lcmd_core::appearance::skin::palette::SURFACES {
            let (bg, fg) = (
                a.named(&format!("{surface}_bg_color")),
                a.named(&format!("{surface}_fg_color")),
            );
            a.check(&format!("skin text on {surface}"), &fg, &bg, TEXT);
        }
        let on_accent = a.named("accent_fg_color");
        a.check(
            "skin text on an accent button",
            &on_accent,
            &accent_bg,
            TEXT,
        );
    }

    // The quick tour: its card, and the frame around what a step speaks of.
    {
        let (card, text) = (a.named("popover_bg_color"), a.named("popover_fg_color"));
        a.check("quick tour text", &text, &card, TEXT);
        let frame = a.named("accent_color");
        for (surface, bg) in [("view", &view), ("window", &win)] {
            a.check(
                &format!("quick tour frame on {surface}"),
                &frame,
                bg,
                GRAPHIC,
            );
        }
    }

    // Syntax colours of the Rhai editors sit on the view background.
    for kind in [
        "keyword",
        "identifier",
        "string",
        "number",
        "comment",
        "operator",
        "function",
        "object",
        "property",
        "error",
    ] {
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.add_css_class("rhai-colors");
        if dark {
            outer.add_css_class("dark");
        }
        let label = gtk::Label::new(Some("x"));
        label.add_css_class(&format!("rhai-{kind}"));
        outer.append(&label);
        a.probe.append(&outer);
        let got = label.color();
        a.check(&format!("Rhai {kind}"), &got, &view, TEXT);
    }

    // Syntax colours of the viewer and the quick view sit on the view background.
    for kind in lcmd_core::viewer::syntax::TokenKind::ALL {
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.add_css_class("syntax-colors");
        if dark {
            outer.add_css_class("dark");
        }
        let label = gtk::Label::new(Some("x"));
        label.add_css_class(&format!("syntax-{}", kind.name()));
        outer.append(&label);
        a.probe.append(&outer);
        let got = label.color();
        a.check(&format!("Syntax {}", kind.name()), &got, &view, TEXT);
    }

    // A rendered document: inline code is tinted with its text colour, code
    // blocks and table headers with the window's, quotes are dimmed.
    let [tint, linked] = if high { [0.16, 0.08] } else { [0.08, 0.03] };
    let inline_code = over(&with_alpha(&view_fg, tint), &view);
    let linked_code = over(&with_alpha(&view_fg, linked), &view);
    let code_block = over(&with_alpha(&win_fg, 0.04), &view);
    for (name, foreground, background) in [
        ("text on inline code", &view_fg, &inline_code),
        ("link on inline code", &accent, &linked_code),
        ("link", &accent, &view),
        ("quoted text", &with_alpha(&view_fg, 0.75), &view),
        (
            "text on a table header",
            &view_fg,
            &over(&with_alpha(&win_fg, 0.06), &view),
        ),
        ("text of a code block", &view_fg, &code_block),
    ] {
        a.check(&format!("document: {name}"), foreground, background, TEXT);
    }

    // Controls, fills and boundaries.
    a.check("active panel border vs window", &accent, &win, GRAPHIC);
    a.check("active panel border vs view", &accent, &view, GRAPHIC);
    let chip_bg = over(&with_alpha(&accent_bg, 0.18), &win);
    a.check(
        "filter chip text on its fill",
        &a.class_color(&["panel-filter-chip"]),
        &chip_bg,
        TEXT,
    );
    a.check(
        "duplicate group shading: text",
        &view_fg,
        &over(&with_alpha(&accent_bg, 0.12), &view),
        TEXT,
    );
    a.check(
        "disk usage bar fill: text on the bar",
        &view_fg,
        &over(&a.named("lcmd_usage_bar"), &view),
        TEXT,
    );
    a.check(
        "drop target fill: text",
        &view_fg,
        &over(&with_alpha(&accent, 0.18), &view),
        TEXT,
    );
    a.check(
        "selected text in a Rhai editor",
        &view_fg,
        &over(&with_alpha(&accent_bg, 0.3), &view),
        TEXT,
    );

    // Compare view and synchronization diff colours.
    let plain = &view;
    for (name, layer, ..) in TAGS {
        let tint = tag_color(&a.probe, name);
        match layer {
            TagLayer::Line | TagLayer::Characters => {
                // Text over the tint, over characters that sit on a changed line.
                a.check(
                    &format!("compare tag {name}: text"),
                    &view_fg,
                    &over(&tint, plain),
                    TEXT,
                );
            }
            TagLayer::Text => {
                a.check(
                    &format!("compare tag {name}: text on view"),
                    &tint,
                    plain,
                    TEXT,
                );
                let under = over(&tag_color(&a.probe, "filler"), plain);
                a.check(
                    &format!("compare tag {name}: text on filler"),
                    &tint,
                    &under,
                    TEXT,
                );
            }
        }
    }
    // Characters changed inside a changed line (the stronger fill on the tint).
    for (inner, line) in [("intra-left", "left-only"), ("intra-right", "right-only")] {
        let under = over(&tag_color(&a.probe, line), plain);
        let fill = over(&tag_color(&a.probe, inner), &under);
        a.check(
            &format!("compare {inner} on {line}: text"),
            &view_fg,
            &fill,
            TEXT,
        );
    }

    // Terminal palette (read only; the terminal is not part of this audit's fixes).
    let theme = lcmd_app::term::palette::theme(dark);
    let background = lcmd_app::term::palette::rgba(theme.background);
    a.check(
        "terminal foreground on background",
        &lcmd_app::term::palette::rgba(theme.foreground),
        &background,
        TEXT,
    );
    let names = [
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];
    for (index, color) in theme.ansi.iter().enumerate() {
        let name = names[index % 8];
        let bright = if index >= 8 { "bright " } else { "" };
        // Black on a black background is how themes hide nothing; skip the
        // colour that equals the background family only when it is identical.
        a.check(
            &format!("terminal {bright}{name} on background"),
            &lcmd_app::term::palette::rgba(*color),
            &background,
            INFO,
        );
    }
    if let Err(table) = a.report() {
        panic!("{table}");
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_light() {
    run("light", adw::ColorScheme::ForceLight);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_dark() {
    run("dark", adw::ColorScheme::ForceDark);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_high_contrast_light() {
    run("high contrast light", adw::ColorScheme::ForceLight);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_high_contrast_dark() {
    run("high contrast dark", adw::ColorScheme::ForceDark);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_skin_two_colours_light() {
    run_skinned("light", adw::ColorScheme::ForceLight, Some(TWO_COLOURS));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_skin_two_colours_dark() {
    run_skinned("dark", adw::ColorScheme::ForceDark, Some(TWO_COLOURS));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_skin_full_light() {
    run_skinned("light", adw::ColorScheme::ForceLight, Some(FULL));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_skin_full_dark() {
    run_skinned("dark", adw::ColorScheme::ForceDark, Some(FULL));
}

/// The colors of the test skins with pictures; what lies on the pictures is
/// audited in `skin_pictures_tests.rs`.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_skin_pictures_dark() {
    let skin = super::skin_pictures_tests::NIGHT;
    run_skinned("dark", adw::ColorScheme::ForceDark, Some(skin));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn contrast_audit_skin_pictures_light() {
    let skin = super::skin_pictures_tests::DAY;
    run_skinned("light", adw::ColorScheme::ForceLight, Some(skin));
}

/// A built-in skin, its style sheet included.
fn builtin(id: &str) -> Skin {
    use lcmd_core::appearance::skin;
    let builtin = skin::BUILTINS
        .iter()
        .find(|builtin| builtin.id == id)
        .expect("a built-in skin");
    let (mut skin, messages) = skin::parse(builtin.toml, builtin.id);
    assert!(messages.is_empty(), "{messages:?}");
    skin.rules.extend(builtin.css);
    skin
}

macro_rules! builtin_audits {
    ($($name:ident: $id:literal, $mode:literal, $scheme:ident;)*) => {$(
        #[test]
        #[ignore = "requires a graphical display; run in its own process"]
        fn $name() {
            run_with($mode, adw::ColorScheme::$scheme, Some(&builtin($id)));
        }
    )*};
}

builtin_audits! {
    contrast_audit_builtin_ledger_light: "ledger", "light", ForceLight;
    contrast_audit_builtin_ledger_dark: "ledger", "dark", ForceDark;
    contrast_audit_builtin_linen_light: "linen", "light", ForceLight;
    contrast_audit_builtin_linen_dark: "linen", "dark", ForceDark;
    contrast_audit_builtin_blossom_light: "blossom", "light", ForceLight;
    contrast_audit_builtin_blossom_dark: "blossom", "dark", ForceDark;
    contrast_audit_builtin_pixels_dark: "pixels", "dark", ForceDark;
    contrast_audit_builtin_pitch_dark: "pitch", "dark", ForceDark;
}

/// The look of a desktop, from the fixtures of its parser.
fn plasma(file: &str) -> Skin {
    use lcmd_core::appearance::skin::desktop::kde;
    let mut config = kde::Config::default();
    config.add(file);
    kde::skin(config, None).0
}

fn shell(colors: &str) -> Skin {
    use lcmd_core::appearance::skin::desktop::dms;
    dms::parse(colors, None, None).0.expect("a skin")
}

macro_rules! desktop_audits {
    ($($name:ident: $mode:literal, $scheme:ident, $source:ident, $file:literal;)*) => {$(
        #[test]
        #[ignore = "requires a graphical display; run in its own process"]
        fn $name() {
            let file = include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../lcmd-core/tests/data/desktop/",
                $file
            ));
            run_with($mode, adw::ColorScheme::$scheme, Some(&$source(file)));
        }
    )*};
}

desktop_audits! {
    contrast_audit_desktop_breeze_light: "light", ForceLight, plasma, "breeze-light.kdeglobals";
    contrast_audit_desktop_breeze_dark: "dark", ForceDark, plasma, "breeze-dark.kdeglobals";
    contrast_audit_desktop_dms_colorful_light: "light", ForceLight, shell, "dms-light.json";
    contrast_audit_desktop_dms_colorful_dark: "dark", ForceDark, shell, "dms-light.json";
    contrast_audit_desktop_dms_mono_light: "light", ForceLight, shell, "dms-mono.json";
    contrast_audit_desktop_dms_mono_dark: "dark", ForceDark, shell, "dms-mono.json";
}
