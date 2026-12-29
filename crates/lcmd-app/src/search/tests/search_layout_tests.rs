//! GUI tests of the layout of the Alt+F7 search window: the search bar stays
//! compact, the results keep their room in small windows, the filters popover
//! opens by key and by mouse, and the chips of the filters that are set can be
//! removed. Ignored: each must run in its own process on an isolated X11
//! display (real XTEST keys).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::places::gui_tests::places_tests::screenshot;
use crate::search::search_window::{create, widget};
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    builder: gtk::Builder,
    /// The toplevel holding the search: the search window or the main window.
    window: gtk::Window,
    inline: bool,
    work: std::path::PathBuf,
    parent: LcmdWindow,
    _app: adw::Application,
}

impl Harness {
    fn new(id: &str, inline: bool, size: (i32, i32)) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let work = directory.join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        for index in 0..40 {
            std::fs::write(work.join(format!("file{index}.txt")), "fn main() { todo }").unwrap();
        }
        std::fs::write(work.join("sub/deep.rs"), "fn main() { todo }").unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let parent = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: inline,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        if !inline {
            parent
                .save_config_setting("search.open_in", &"separate_window")
                .unwrap();
        }
        if inline {
            parent.set_default_size(size.0, size.1);
            parent.present();
            Self::pump(Duration::from_millis(800));
        }
        let builder = create(&parent, None);
        let window: gtk::Window = if inline {
            parent.clone().upcast()
        } else {
            let window: gtk::Window = widget(&builder, "search_window");
            window.set_default_size(size.0, size.1);
            window
        };
        let harness = Self {
            builder,
            window,
            inline,
            work,
            parent,
            _app: app,
        };
        harness.wait("search mapped", &|| {
            harness.w::<gtk::Button>("start").is_mapped()
        });
        Self::pump(Duration::from_millis(800));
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

    fn w<T: IsA<glib::Object>>(&self, id: &str) -> T {
        widget(&self.builder, id)
    }

    fn press(&self, keys: &[&str]) {
        let mut command = crate::tests::test_input::command("send_keys");
        command.args(keys);
        if !self.inline {
            command.env("LCMD_KEYS_TITLE_PREFIX", "Search files");
        }
        assert!(command.status().expect("python3").success(), "keys failed");
        Self::pump(Duration::from_millis(500));
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window)
    }

    fn focus_is(&self, id: &str) -> bool {
        let target: gtk::Widget = self.w(id);
        self.focus()
            .is_some_and(|focus| focus == target || focus.is_ancestor(&target))
    }

    /// Runs a search for everything and waits for it to end.
    fn search_all(&self) {
        self.w::<gtk::Editable>("root")
            .set_text(&self.work.to_string_lossy());
        self.w::<gtk::Editable>("mask").set_text("*");
        self.w::<gtk::Button>("start").emit_clicked();
        self.wait("search finished", &|| {
            self.w::<gtk::Button>("start").is_sensitive()
                && self.w::<gtk::Label>("status").label().contains("scanned")
        });
        Self::pump(Duration::from_millis(300));
    }
}

#[allow(clippy::too_many_lines)] // one linear walk through the window states
fn run_scenario(id: &str, inline: bool, size: (i32, i32)) {
    crate::search::search_form::load_prefs(None);
    let h = Harness::new(id, inline, size);
    screenshot(&format!("{id}-idle"));

    // The bar is compact: at most a third of a small window.
    let bar: gtk::Widget = h.w("search_bar");
    assert!(
        bar.height() * 3 <= h.window.height() + 60,
        "the search bar takes {} of {} px",
        bar.height(),
        h.window.height()
    );
    // Before a search the empty state fills the rest.
    let stack: gtk::Stack = h.w("results_stack");
    assert_eq!(stack.visible_child_name().as_deref(), Some("empty"));
    assert!(h.focus_is("mask"), "focus starts in the name field");

    h.search_all();
    screenshot(&format!("{id}-results"));
    assert_eq!(stack.visible_child_name().as_deref(), Some("results"));
    let results: gtk::ColumnView = h.w("results");
    let list_height = results.parent().map_or(0, |parent| parent.height());
    assert!(
        list_height >= 160,
        "the results got {list_height} px in a {}x{} window",
        h.window.width(),
        h.window.height()
    );

    // A content search shows the first matching line.
    h.w::<gtk::Editable>("content").set_text("main");
    h.w::<gtk::Editable>("mask").set_text("*.txt");
    h.w::<gtk::Label>("status").set_label("waiting");
    h.w::<gtk::Button>("start").emit_clicked();
    h.wait("content search finished", &|| {
        h.w::<gtk::Button>("start").is_sensitive()
            && h.w::<gtk::Label>("status").label().contains("scanned")
    });
    Harness::pump(Duration::from_millis(300));
    screenshot(&format!("{id}-content"));
    assert!(
        results
            .columns()
            .item(4)
            .and_downcast::<gtk::ColumnViewColumn>()
            .unwrap()
            .is_visible(),
        "the Match column shows for a content search"
    );
    h.w::<gtk::Editable>("content").set_text("");
    h.w::<gtk::Editable>("mask").set_text("*");
    h.w::<gtk::Button>("start").emit_clicked();
    h.wait("search finished again", &|| {
        h.w::<gtk::Button>("start").is_sensitive() && results.model().unwrap().n_items() > 40
    });

    // Alt+F opens the filters popover; Esc closes it and the focus returns.
    let filters: gtk::MenuButton = h.w("filters_button");
    let popover: gtk::Popover = h.w("filters_popover");
    h.press(&["Alt_L+f"]);
    h.wait("filters popover", &|| popover.is_mapped());
    screenshot(&format!("{id}-filters"));
    let content = popover.child().unwrap();
    assert!(
        content.width() <= h.window.width(),
        "the popover is wider than the window"
    );
    h.press(&["Escape"]);
    h.wait("popover closed", &|| !popover.is_mapped());
    assert!(
        h.focus_is("filters_button") || filters.has_focus(),
        "focus returns to the Filters button"
    );
    assert!(
        crate::search::search_window::inline_search_active(&h.parent) || !inline,
        "Esc closed only the popover"
    );

    // A filter that is set shows as a chip; its button removes it.
    let chips: adw::WrapBox = h.w("chips");
    assert!(!chips.is_visible());
    h.w::<adw::ComboRow>("kind").set_selected(1);
    h.w::<adw::EntryRow>("min_size").set_text("2048");
    Harness::pump(Duration::from_millis(300));
    assert!(chips.is_visible());
    let mut count = 0;
    let mut child = chips.first_child();
    while let Some(chip) = child {
        count += 1;
        child = chip.next_sibling();
    }
    assert_eq!(count, 2, "one chip per filter set");
    screenshot(&format!("{id}-chips"));
    let first = chips.first_child().unwrap().last_child().unwrap();
    first
        .downcast::<gtk::Button>()
        .expect("the chip's remove button")
        .emit_clicked();
    assert_eq!(h.w::<adw::ComboRow>("kind").selected(), 0);
    assert_eq!(h.w::<adw::EntryRow>("min_size").text(), "2048");
    h.w::<adw::EntryRow>("min_size").set_text("");
    Harness::pump(Duration::from_millis(300));
    assert!(!chips.is_visible(), "no chip without a filter");

    // The same in the dark style.
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(600));
    screenshot(&format!("{id}-results-dark"));
    h.w::<adw::ComboRow>("kind").set_selected(2);
    h.w::<gtk::MenuButton>("filters_button").popup();
    h.wait("filters popover (dark)", &|| popover.is_mapped());
    Harness::pump(Duration::from_millis(500));
    screenshot(&format!("{id}-filters-dark"));
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
}

macro_rules! scenario {
    ($name:ident, $inline:expr, $size:expr) => {
        #[test]
        #[ignore = "requires a graphical display; run in its own process on an isolated X11 display"]
        fn $name() {
            run_scenario(stringify!($name), $inline, $size);
        }
    };
}

scenario!(inline_default_size, true, (1100, 800));
scenario!(inline_small_window, true, (640, 520));
scenario!(separate_default_size, false, (960, 680));
scenario!(separate_small_window, false, (640, 520));
