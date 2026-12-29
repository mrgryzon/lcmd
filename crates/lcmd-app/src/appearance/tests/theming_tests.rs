//! GUI tests of the icon theme and accent colour settings.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self, clippy::assert_is_empty)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    icons: PathBuf,
    _app: libadwaita::Application,
}

/// A tiny icon theme with a text-file and a folder icon.
fn make_theme(root: &Path) -> PathBuf {
    let icons = root.join("icons");
    let theme = icons.join("Tiny");
    for context in ["mimetypes", "places"] {
        std::fs::create_dir_all(theme.join("scalable").join(context)).unwrap();
    }
    std::fs::write(
        theme.join("index.theme"),
        "[Icon Theme]\nName=Tiny test icons\nDirectories=scalable/mimetypes,scalable/places\n\n\
         [scalable/mimetypes]\nSize=64\nType=Scalable\nMinSize=16\nMaxSize=512\nContext=MimeTypes\n\n\
         [scalable/places]\nSize=64\nType=Scalable\nMinSize=16\nMaxSize=512\nContext=Places\n",
    )
    .unwrap();
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\"><rect width=\"64\" height=\"64\" fill=\"#808080\"/></svg>";
    for (context, name) in [
        ("mimetypes", "text-x-generic"),
        ("mimetypes", "text-plain"),
        ("places", "folder"),
    ] {
        std::fs::write(
            theme
                .join("scalable")
                .join(context)
                .join(format!("{name}.svg")),
            svg,
        )
        .unwrap();
    }
    icons
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        let display = gtk::gdk::Display::default().unwrap();
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let icons = make_theme(&directory);
        gtk::IconTheme::for_display(&display).add_search_path(&icons);
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let left = directory.join("left");
        let right = directory.join("right");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let mut config = store.config().clone();
        // Tests of the icon themes look at theme icons; Windows' shell icons have their own test.
        config.appearance.windows_file_icons = false;
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            icons,
            _app: app,
        };
        // The store keeps the default, and a later settings update reads it from
        // there: switch the shell icons off in the saved configuration too.
        harness
            .window
            .save_config_setting("appearance.windows_file_icons", &false)
            .unwrap();
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
        });
        Self::pump(Duration::from_millis(500));
        harness
    }

    fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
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

    #[cfg(windows)]
    fn set_bool(&self, key: &str, value: bool) {
        self.window.save_config_setting(key, &value).unwrap();
        self.window.apply_settings_update(key);
        Self::pump(Duration::from_millis(300));
    }

    fn set(&self, key: &str, value: &str) {
        self.window.save_config_setting(key, &value).unwrap();
        self.window.apply_settings_update(key);
        Self::pump(Duration::from_millis(300));
    }

    /// The files of the icons that the panel's rows show from a theme
    /// (paintables); rows using the display theme have a plain icon.
    fn themed_files(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![
            self.window
                .panel(Side::Left)
                .clone()
                .upcast::<gtk::Widget>(),
        ];
        while let Some(widget) = stack.pop() {
            if let Some(image) = widget.downcast_ref::<gtk::Image>()
                && image.has_css_class("lcmd-file-icon")
                && let Some(icon) = image
                    .paintable()
                    .and_then(|paintable| paintable.downcast::<gtk::IconPaintable>().ok())
                && let Some(file) = icon.file()
                && let Some(path) = file.path()
            {
                found.push(path);
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                stack.push(next.clone());
                child = next.next_sibling();
            }
        }
        found
    }

    /// How many of the panel's file icons are shell icons (Windows).
    #[cfg(windows)]
    fn shell_icons(&self) -> usize {
        let mut count = 0;
        let mut stack = vec![
            self.window
                .panel(Side::Left)
                .clone()
                .upcast::<gtk::Widget>(),
        ];
        while let Some(widget) = stack.pop() {
            if let Some(image) = widget.downcast_ref::<gtk::Image>()
                && image.has_css_class("lcmd-file-icon")
                && image
                    .paintable()
                    .is_some_and(|paintable| paintable.type_().name() == "LcmdSizedTexture")
            {
                count += 1;
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                stack.push(next.clone());
                child = next.next_sibling();
            }
        }
        count
    }

    fn plain_icons(&self) -> usize {
        let mut count = 0;
        let mut stack = vec![
            self.window
                .panel(Side::Left)
                .clone()
                .upcast::<gtk::Widget>(),
        ];
        while let Some(widget) = stack.pop() {
            if let Some(image) = widget.downcast_ref::<gtk::Image>()
                && image.has_css_class("lcmd-file-icon")
                && image.storage_type() == gtk::ImageType::Gicon
            {
                count += 1;
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                stack.push(next.clone());
                child = next.next_sibling();
            }
        }
        count
    }
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn file_and_interface_icon_themes_apply_live() {
    let harness = Harness::new("theming-icons");
    let settings = gtk::Settings::default().unwrap();
    let system = settings.gtk_icon_theme_name().map(|name| name.to_string());
    assert!(system.is_some(), "the display has an icon theme");
    assert!(crate::appearance::theming::file_theme_name().is_none());
    assert!(harness.themed_files().is_empty());
    assert!(harness.plain_icons() >= 2, "rows use the system theme");

    // The picker lists the installed theme by its display name.
    let themes =
        crate::appearance::theming::installed_themes(lcmd_core::icon_themes::ThemeUse::Files);
    assert!(
        themes
            .iter()
            .any(|theme| theme.id == "Tiny" && theme.name == "Tiny test icons"),
        "{themes:?}"
    );

    harness.set("appearance.file_icon_theme", "Tiny");
    assert_eq!(
        crate::appearance::theming::file_theme_name().as_deref(),
        Some("Tiny")
    );
    let files = harness.themed_files();
    assert!(
        files.len() >= 2 && files.iter().all(|file| file.starts_with(&harness.icons)),
        "rows show the chosen theme's icons: {files:?}"
    );
    assert_eq!(
        settings.gtk_icon_theme_name().map(|name| name.to_string()),
        system,
        "the interface icons are untouched"
    );

    harness.set("appearance.file_icon_theme", "");
    assert!(crate::appearance::theming::file_theme_name().is_none());
    assert!(harness.themed_files().is_empty());
    assert!(
        harness.plain_icons() >= 2,
        "Follow system restores the rows"
    );

    harness.set("appearance.interface_icon_theme", "Tiny");
    assert_eq!(
        settings.gtk_icon_theme_name().as_deref(),
        Some("Tiny"),
        "interface icons use the chosen theme"
    );
    assert_eq!(
        crate::appearance::theming::file_theme_name(),
        system,
        "file icons keep following the system's theme"
    );
    harness.set("appearance.interface_icon_theme", "");
    assert_eq!(
        settings.gtk_icon_theme_name().map(|name| name.to_string()),
        system
    );
    assert!(crate::appearance::theming::file_theme_name().is_none());
    assert!(harness.themed_files().is_empty());
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn following_the_system_again_leaves_no_icon_theme_of_our_own_behind() {
    let harness = Harness::new("theming-restore");
    let settings = gtk::Settings::default().unwrap();
    let name = || settings.gtk_icon_theme_name().map(|name| name.to_string());
    let system = name();
    // Stands for a value the application holds. Putting the old name back by
    // setting it would be one too, and hide the desktop's later changes.
    settings.set_gtk_icon_theme_name(Some("hicolor"));
    harness.set("appearance.interface_icon_theme", "Tiny");
    assert_eq!(name().as_deref(), Some("Tiny"));
    harness.set("appearance.interface_icon_theme", "");
    assert_eq!(name(), system);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
#[cfg(windows)]
fn windows_file_icons_can_be_switched_off_live() {
    let harness = Harness::new("theming-shell-icons");
    assert_eq!(harness.shell_icons(), 0, "off: rows use theme icons");
    assert!(harness.plain_icons() >= 2);

    harness.set_bool("appearance.windows_file_icons", true);
    harness.wait("shell icons arrive", &|| harness.shell_icons() >= 2);

    harness.set_bool("appearance.windows_file_icons", false);
    assert_eq!(harness.shell_icons(), 0, "switching off restores the theme");
    assert!(harness.plain_icons() >= 2);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
#[allow(deprecated)]
fn accent_color_is_applied_live() {
    let harness = Harness::new("theming-accent");
    assert!(crate::appearance::theming::active_accent().is_none());
    let accent = |harness: &Harness| {
        harness
            .window
            .style_context()
            .lookup_color("accent_bg_color")
            .map(|color| color.to_str().to_string())
    };
    harness.set("appearance.accent_color", "teal");
    assert_eq!(
        crate::appearance::theming::active_accent().as_deref(),
        Some("teal")
    );
    assert_eq!(accent(&harness).as_deref(), Some("rgb(33,144,164)"));
    harness.set("appearance.accent_color", "orange");
    assert_eq!(accent(&harness).as_deref(), Some("rgb(237,91,0)"));
    harness.set("appearance.accent_color", "system");
    assert!(crate::appearance::theming::active_accent().is_none());
    assert_ne!(accent(&harness).as_deref(), Some("rgb(237,91,0)"));
}

fn collect(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(widget.clone());
    let mut child = widget.first_child();
    while let Some(next) = child {
        collect(&next, out);
        child = next.next_sibling();
    }
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn preferences_rows_change_the_theming_settings() {
    let harness = Harness::new("theming-prefs");
    let (close, root) = crate::settings::test_open_page(&harness.window, "appearance");
    Harness::pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = |title: &str| {
        all.iter()
            .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
            .find(|row| row.title() == title)
            .unwrap_or_else(|| panic!("row {title}"))
            .clone()
    };
    let select = |row: &adw::ComboRow, label: &str| {
        let model = row.model().and_downcast::<gtk::StringList>().unwrap();
        let index = (0..model.n_items())
            .find(|index| model.string(*index).as_deref() == Some(label))
            .unwrap_or_else(|| panic!("{label} in {:?}", model.string(0)));
        row.set_selected(index);
        Harness::pump(Duration::from_millis(300));
    };
    let files = row("File icons");
    assert_eq!(files.selected(), 0, "Follow system is first");
    select(&files, "Tiny test icons");
    assert_eq!(
        crate::appearance::theming::file_theme_name().as_deref(),
        Some("Tiny")
    );
    assert_eq!(
        harness.window.config_snapshot().appearance.file_icon_theme,
        "Tiny"
    );
    select(&row("Interface icons"), "Tiny test icons");
    assert_eq!(
        gtk::Settings::default()
            .unwrap()
            .gtk_icon_theme_name()
            .as_deref(),
        Some("Tiny")
    );
    select(&row("Accent color"), "Teal");
    assert_eq!(
        crate::appearance::theming::active_accent().as_deref(),
        Some("teal")
    );
    select(&row("Interface icons"), "Follow system");
    assert_eq!(
        harness
            .window
            .config_snapshot()
            .appearance
            .interface_icon_theme,
        ""
    );
    close();
}

/// Breeze draws small folders in one colour. On a scaled screen GTK would take
/// such a drawing for a list icon; the drawing of the unscaled screen is used.
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn breeze_folders_keep_their_drawing_on_a_scaled_screen() {
    libadwaita::init().unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-breeze-{}", std::process::id()));
    let theme = root.join("breeze-test");
    for (folder, pixels) in [("places/16@3x", 48), ("places/32", 32)] {
        std::fs::create_dir_all(theme.join(folder)).unwrap();
        std::fs::write(
            theme.join(folder).join("folder.svg"),
            format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{pixels}\" \
                 height=\"{pixels}\"><rect width=\"{pixels}\" height=\"{pixels}\"/></svg>"
            ),
        )
        .unwrap();
    }
    std::fs::write(
        theme.join("index.theme"),
        "[Icon Theme]\nName=Test\nDirectories=places/32\n\
         ScaledDirectories=places/16@3x\n\n\
         [places/16@3x]\nSize=16\nScale=3\nType=Fixed\n\n\
         [places/32]\nSize=32\nType=Fixed\n",
    )
    .unwrap();
    let icons = gtk::IconTheme::new();
    icons.set_search_path(&[root.as_path()]);
    icons.set_theme_name(Some("breeze-test"));
    let folder: gio::Icon = gio::ThemedIcon::new("folder").upcast();
    let drawn = |file: Option<gio::File>| {
        let path = file.and_then(|file| file.path()).expect("a file");
        path.strip_prefix(&theme).unwrap().to_path_buf()
    };
    let scaled = icons.lookup_by_gicon(
        &folder,
        24,
        2,
        gtk::TextDirection::Ltr,
        gtk::IconLookupFlags::empty(),
    );
    assert_eq!(
        drawn(scaled.file()),
        Path::new("places/16@3x/folder.svg"),
        "what GTK picks by itself"
    );
    let file =
        crate::appearance::theming::breeze_drawing(&icons, &folder, 24, gtk::TextDirection::Ltr);
    assert_eq!(drawn(file), Path::new("places/32/folder.svg"));
    let _ = std::fs::remove_dir_all(&root);
}
