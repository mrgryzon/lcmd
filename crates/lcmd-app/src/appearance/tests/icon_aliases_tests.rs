//! Tests of the interface icons taken under another name.
//! The ignored one must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::appearance::skin::{self, desktop::Environment};

use super::{ALIASES, Choice, choose, folder, install, plan};
use crate::appearance::desktop::ICON_RESOURCE_PATH;
use crate::appearance::kept_icons::INTERFACE;

#[test]
fn the_table_names_interface_icons_once_and_bare_names() {
    let mut ours = BTreeSet::new();
    for (name, aliases) in ALIASES {
        assert!(INTERFACE.contains(name), "{name} is not an interface icon");
        assert!(ours.insert(name), "{name} is listed twice");
        assert!(!aliases.is_empty(), "{name}");
        for alias in *aliases {
            assert!(!alias.ends_with("-symbolic"), "{name}: {alias}");
            assert_ne!(format!("{alias}-symbolic"), *name);
        }
    }
}

fn choice(name: &str, themed: &[&str], taken: Option<&str>) -> Option<Choice> {
    let themed: HashMap<&str, PathBuf> = themed
        .iter()
        .map(|name| (*name, PathBuf::from(format!("/t/a/16/{name}.svg"))))
        .collect();
    choose(
        name,
        |name| themed.get(name).cloned(),
        |_, _| taken.map(|file| PathBuf::from(format!("/t/a/16/{file}.svg"))),
    )
}

#[test]
fn the_first_name_the_theme_has_is_taken_only_while_ours_is_lacking() {
    let both = [
        concat!("view-list-text", "-symbolic"),
        concat!("view-list-details", "-symbolic"),
    ];
    let Some(Choice::Theme { alias, .. }) = choice("view-list-symbolic", &both, None) else {
        panic!("no alias");
    };
    assert_eq!(alias, concat!("view-list-details", "-symbolic"));
    let Some(Choice::Theme { alias, .. }) = choice("view-list-symbolic", &both[..1], None) else {
        panic!("no alias");
    };
    assert_eq!(alias, concat!("view-list-text", "-symbolic"));
    assert_eq!(
        choice(
            "view-list-symbolic",
            &[
                "view-list-symbolic",
                concat!("view-list-details", "-symbolic")
            ],
            None
        ),
        None
    );
}

#[test]
fn only_a_full_colour_icon_is_replaced_by_adwaitas() {
    assert!(matches!(
        choice("view-list-symbolic", &[], Some("view-list")),
        Some(Choice::Adwaita { .. })
    ));
    // Also for a name the table does not have.
    assert!(matches!(
        choice("folder-new-symbolic", &[], Some("folder-new")),
        Some(Choice::Adwaita { .. })
    ));
    // Nothing GTK would take, another symbolic icon, or the "missing" one.
    for taken in [None, Some("folder-symbolic"), Some("image-missing")] {
        assert_eq!(choice("folder-new-symbolic", &[], taken), None, "{taken:?}");
    }
}

fn pump_until(what: &str, condition: impl Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn svg(mark: &str) -> String {
    format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><title>{mark}</title>\
         <rect width='16' height='16'/></svg>"
    )
}

/// The file GTK takes for an image of `name`, and what is in it.
fn drawn(theme: &gtk::IconTheme, name: &str) -> (Option<PathBuf>, String) {
    let regular = name.strip_suffix("-symbolic").unwrap();
    let paintable = theme.lookup_icon(
        name,
        &[regular],
        16,
        1,
        gtk::TextDirection::Ltr,
        gtk::IconLookupFlags::empty(),
    );
    let file = paintable.file().and_then(|file| file.path());
    let content = file
        .as_deref()
        .map(|file| std::fs::read_to_string(file).unwrap())
        .unwrap_or_default();
    (file, content)
}

/// A theme with a few icons, as Breeze has them.
fn invented_theme(base: &Path) {
    let theme = base.join("lcmd-invented");
    let icons = theme.join("actions/16");
    std::fs::create_dir_all(&icons).unwrap();
    std::fs::write(
        theme.join("index.theme"),
        "[Icon Theme]\nName=Invented\nComment=A test\nInherits=hicolor\n\
         Directories=actions/16\n\n[actions/16]\nSize=16\nMinSize=8\nMaxSize=512\nType=Scalable\n",
    )
    .unwrap();
    for name in [
        // Another name for one of ours, with its mirrored form.
        concat!("view-list-details", "-symbolic"),
        "view-list-details-symbolic-rtl",
        // Our name itself, beside another name for it.
        "view-reveal-symbolic",
        concat!("view-visible", "-symbolic"),
        // Only in full colour, with and without another name for it.
        "dialog-warning",
        "messagebox_warning-symbolic",
        "text-x-generic",
        "application-x-executable",
    ] {
        std::fs::write(icons.join(format!("{name}.svg")), svg(name)).unwrap();
    }
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_theme_gets_the_names_it_lacks_and_adwaita_stays_as_it_is() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let base = std::env::temp_dir().join(format!("lcmd-aliases-{}", std::process::id()));
    invented_theme(&base);
    let display = gtk::gdk::Display::default().unwrap();
    let theme = gtk::IconTheme::for_display(&display);
    theme.add_search_path(&base);
    theme.add_resource_path(ICON_RESOURCE_PATH);
    let settings = gtk::Settings::default().unwrap();
    settings.set_gtk_icon_theme_name(Some("Adwaita"));
    pump_until("Adwaita", || theme.theme_name() == "Adwaita");

    install();
    assert_eq!(folder(), None, "nothing is written for Adwaita");

    settings.set_gtk_icon_theme_name(Some("lcmd-invented"));
    pump_until("the written icons", || folder().is_some());
    let written = folder().unwrap();
    let check = |name: &str, mark: &str| {
        let (file, content) = drawn(&theme, name);
        let file = file.unwrap();
        assert!(file.starts_with(&written), "{name}: {}", file.display());
        assert!(file.to_str().unwrap().ends_with("-symbolic.svg"), "{name}");
        assert!(
            content.contains(&format!("<title>{mark}</title>")),
            "{name}: {content}"
        );
    };
    check(
        "view-list-symbolic",
        concat!("view-list-details", "-symbolic"),
    );
    check("dialog-warning-symbolic", "messagebox_warning-symbolic");
    let mirrored = theme.lookup_icon(
        "view-list-symbolic",
        &[],
        16,
        1,
        gtk::TextDirection::Rtl,
        gtk::IconLookupFlags::empty(),
    );
    let mirrored = mirrored.file().and_then(|file| file.path()).unwrap();
    assert!(mirrored.ends_with("lcmd-invented/actions/16/view-list-symbolic-rtl.svg"));
    // Its own icon stays.
    let (own, _) = drawn(&theme, "view-reveal-symbolic");
    assert!(own.unwrap().starts_with(&base));
    // No other name: a symbolic icon, not the theme's full-colour one. It is
    // the written copy of Adwaita's, or, with GTK 4.18, GTK's own.
    for name in [
        "text-x-generic-symbolic",
        "application-x-executable-symbolic",
    ] {
        let paintable = theme.lookup_icon(
            name,
            &[name.strip_suffix("-symbolic").unwrap()],
            16,
            1,
            gtk::TextDirection::Ltr,
            gtk::IconLookupFlags::empty(),
        );
        let file = paintable.file().unwrap();
        assert!(file.uri().contains("-symbolic."), "{name}: {}", file.uri());
        if let Some(path) = file.path() {
            assert!(path.starts_with(&written), "{name}: {}", path.display());
        }
    }

    settings.set_gtk_icon_theme_name(Some("Adwaita"));
    pump_until("nothing written", || folder().is_none());
    assert!(!written.exists());
    assert!(!theme.search_path().iter().any(|path| path == &written));
    let (file, _) = drawn(&theme, "view-list-symbolic");
    assert!(!file.is_some_and(|file| file.starts_with(&written)));

    // The built-in skins, over Adwaita, need nothing either.
    let environment = Environment::default();
    let path = theme.search_path();
    for builtin in skin::BUILTINS {
        let loaded = skin::load(
            builtin.id,
            skin::Sources {
                folder: &base.join("skins"),
                builtins: skin::BUILTINS,
                desktop: &environment,
                resources: &crate::appearance::skins::Embedded,
            },
        );
        if loaded.icons.is_empty() {
            continue;
        }
        let skins = base.join(builtin.id);
        loaded
            .icons
            .write(&skins, "lcmd-built-in", "Adwaita")
            .unwrap();
        let mut path = path.clone();
        path.push(skins);
        let needed: Vec<_> = plan("lcmd-built-in", &path)
            .into_iter()
            .map(|file| file.path)
            .collect();
        assert!(needed.is_empty(), "{}: {needed:?}", builtin.id);
    }
    let _ = std::fs::remove_dir_all(&base);
}
