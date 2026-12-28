//! GUI test of the colour of marked files: the mark wins over the colour rules
//! and the other colours of a row.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(deprecated)]

use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{ColorRuleConfig, Msg, Side};

use super::skins_tests::Harness;

const RULES: [(&str, &str); 5] = [
    ("*.red", "entry-color-error"),
    ("*.orange", "entry-color-warning"),
    ("*.green", "entry-color-success"),
    ("*.blue", "entry-color-accent"),
    ("*.purple", "entry-color-purple"),
];

/// A skin with a style sheet of its own, which also styles marks.
const OWN_CSS: &str = ".marked { font-weight: bold; color: #00ff00; }\n\
    .entry-row label { color: #ff00ff; }\n";

fn descendants(widget: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
    found.push(widget.clone());
    let mut child = widget.first_child();
    while let Some(current) = child {
        descendants(&current, found);
        child = current.next_sibling();
    }
}

/// The shown names of a panel: the text, its colour and whether its row is
/// marked.
fn names(harness: &Harness, side: Side) -> Vec<(String, String, bool)> {
    let mut all = Vec::new();
    descendants(harness.window.panel(side).upcast_ref(), &mut all);
    let mut found = Vec::new();
    for row in all
        .iter()
        .filter(|widget| widget.has_css_class("entry-row") && widget.is_mapped())
    {
        let mut inside = Vec::new();
        descendants(row, &mut inside);
        for label in inside.iter().filter_map(|w| w.downcast_ref::<gtk::Label>()) {
            if label.is_mapped() && !label.text().is_empty() {
                found.push((
                    label.text().to_string(),
                    crate::settings::color_setting::to_hex(&label.color()),
                    row.has_css_class("marked"),
                ));
            }
        }
    }
    found
}

fn activate(harness: &Harness, action: &str) {
    gtk::prelude::WidgetExt::activate_action(&harness.window, action, None).unwrap();
    Harness::pump(Duration::from_millis(300));
}

fn mark_both(harness: &Harness) {
    for side in [Side::Right, Side::Left] {
        harness.window.dispatch(Msg::SwitchActiveTo(side));
        activate(harness, "win.mark-all");
    }
}

/// Puts a Git symbol, which has a colour class of its own on its label, in a
/// marked row of the left list: the folders here are no work tree.
fn add_git_symbol(harness: &Harness) {
    let mut all = Vec::new();
    descendants(harness.window.panel(Side::Left).upcast_ref(), &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Box>())
        .find(|row| {
            row.has_css_class("entry-row") && row.has_css_class("marked") && row.is_mapped()
        })
        .expect("a marked row");
    let symbol = gtk::Label::new(Some("M"));
    symbol.add_css_class("git-warning");
    row.append(&symbol);
    Harness::pump(Duration::from_millis(100));
}

/// Every name of both panels (the left one active, with the cursor) has one
/// colour when marked; returns it.
fn one_mark_colour(harness: &Harness, context: &str) -> String {
    let mut colour = None;
    for side in [Side::Left, Side::Right] {
        let marked: Vec<_> = names(harness, side)
            .into_iter()
            .filter(|(_, _, marked)| *marked)
            .collect();
        for extension in RULES.iter().map(|(mask, _)| &mask[2..]) {
            assert!(
                marked.iter().any(|(name, ..)| name.contains(extension)),
                "{context} {side:?}: no marked {extension} row in {marked:?}"
            );
        }
        let expected = colour.get_or_insert_with(|| marked[0].1.clone());
        for (name, got, _) in &marked {
            assert_eq!(got, expected, "{context} {side:?}: {name} in {marked:?}");
        }
    }
    colour.unwrap()
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_marked_file_has_the_mark_colour_whatever_else_colours_it() {
    let harness = Harness::new("marked-colour", &[("own", "", OWN_CSS)], "adwaita");
    let rules: Vec<ColorRuleConfig> = RULES
        .iter()
        .map(|(mask, class)| ColorRuleConfig {
            mask: (*mask).to_owned(),
            css_class: (*class).to_owned(),
        })
        .collect();
    harness
        .window
        .save_config_setting("color_rules", &rules)
        .unwrap();
    harness.window.apply_settings_update("color_rules");
    for side in ["left", "right"] {
        let folder = harness.directory.join(side);
        for name in [
            "a.red",
            "b.orange",
            "c.green",
            "d.blue",
            "e.purple",
            ".secret.red",
        ] {
            std::fs::write(folder.join(name), "x").unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("a.red", folder.join("link.green")).unwrap();
            std::os::unix::fs::symlink("gone", folder.join("broken.blue")).unwrap();
        }
    }
    for side in [Side::Right, Side::Left] {
        harness.window.dispatch(Msg::SwitchActiveTo(side));
        activate(&harness, "win.refresh");
    }
    harness.wait("the new files", &|| {
        [Side::Left, Side::Right].iter().all(|side| {
            let names = names(&harness, *side);
            names.iter().any(|(name, ..)| name.contains("purple"))
                && names.iter().any(|(name, ..)| name.contains("secret"))
        })
    });

    // Not marked: the rules colour the names.
    let plain = names(&harness, Side::Left);
    let colour_of = |part: &str| {
        plain
            .iter()
            .find(|(name, ..)| name.contains(part))
            .unwrap_or_else(|| panic!("{part} in {plain:?}"))
            .1
            .clone()
    };
    assert_ne!(colour_of("orange"), colour_of("zzz"));
    harness.shot("rules-unmarked-light");

    for (skin, scheme, view) in [
        ("adwaita", "light", "full"),
        ("adwaita", "dark", "full"),
        ("adwaita", "light", "brief"),
        ("adwaita", "dark", "thumbnails"),
        ("adwaita", "light", "miller"),
        ("ledger", "light", "full"),
        ("linen", "dark", "full"),
        ("blossom", "light", "brief"),
        ("pixels", "dark", "full"),
        ("pitch", "dark", "full"),
        ("own", "light", "full"),
        ("own", "dark", "brief"),
    ] {
        harness.set("appearance.theme", scheme);
        harness.set("appearance.skin", skin);
        for side in [Side::Right, Side::Left] {
            harness.window.dispatch(Msg::SwitchActiveTo(side));
            harness.window.dispatch(Msg::SetViewMode(view.into()));
        }
        mark_both(&harness);
        let context = format!("{skin} {scheme} {view}");
        add_git_symbol(&harness);

        harness.set("appearance.mark_color", "skin");
        one_mark_colour(&harness, &context);
        harness.shot(&format!("marked-{skin}-{scheme}-{view}"));

        harness.set("appearance.mark_color", "#005500");
        assert_eq!(one_mark_colour(&harness, &context), "#005500", "{context}");
        // The skin's style sheet is loaded again with the accent.
        harness.set("appearance.accent_color", "teal");
        assert_eq!(one_mark_colour(&harness, &context), "#005500", "{context}");
        harness.set("appearance.accent_color", "skin");
    }
}
