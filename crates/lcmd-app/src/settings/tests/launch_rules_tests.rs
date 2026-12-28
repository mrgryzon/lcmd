//! GUI test of the layout of a launch rule in Preferences. Ignored: each GUI
//! test runs in its own process on an isolated X11 display.

use std::{cell::RefCell, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::launch::RuleKind;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_number_of_a_rule_is_not_broken_apart_by_its_controls() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.launchrules")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-launch-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    // The widest set of controls that fits on one line.
    let mut rule = store.config().programs.rules[0].clone();
    rule.kind = RuleKind::AnyFile;
    rule.mask = "*.md".to_owned();
    rule.action = lcmd_core::launch::LaunchAction::Open;
    store.config_mut().programs.rules.push(rule);
    let config = store.config().clone();
    let title = format!("Rule {}", config.programs.rules.len());
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();

    // The controls fill a line exactly at some widths only; which ones depends
    // on the fonts.
    let mut broken = Vec::new();
    for width in (640..=1280).step_by(20) {
        window.set_default_size(width, 800);
        pump(Duration::from_millis(100));
        let (close, root) = crate::settings::test_open_general(&window);
        pump(Duration::from_millis(400));
        let mut all = Vec::new();
        collect(&root, &mut all);
        let label = all
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
            .find(|label| label.text() == title.as_str())
            .expect("the title of the rule");
        let natural = label.measure(gtk::Orientation::Horizontal, -1).1;
        // Narrow windows show the list of pages first.
        if label.is_mapped() && label.width() < natural {
            broken.push((width, label.width(), natural));
        }
        close();
        pump(Duration::from_millis(100));
    }
    assert!(broken.is_empty(), "(window, label, natural): {broken:?}");
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
