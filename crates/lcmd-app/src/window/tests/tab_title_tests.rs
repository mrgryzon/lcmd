//! GUI test: a tab's label is the name of its folder after every navigation.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

fn pump_until(what: &str, condition: &dyn Fn() -> bool) {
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

fn titles(window: &LcmdWindow, side: Side) -> Vec<String> {
    window
        .panel(side)
        .tab_pages()
        .iter()
        .map(|(_, page)| page.title().to_string())
        .collect()
}

fn expect_titles(window: &LcmdWindow, side: Side, what: &str, expected: &[&str]) {
    let want: Vec<String> = expected.iter().map(ToString::to_string).collect();
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while titles(window, side) != want && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(titles(window, side), want, "{what} ({side:?})");
}

#[test]
#[ignore = "needs a display; run through tools/test-in-container.sh --ignored"]
fn tab_title_follows_the_folder() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.tabtitle")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let dir = std::env::temp_dir().join(format!("lcmd-tabtitle-{}", std::process::id()));
    let left: PathBuf = dir.join("left");
    let right: PathBuf = dir.join("right");
    for root in [&left, &right] {
        std::fs::create_dir_all(root.join("alpha").join("beta")).unwrap();
    }
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let store = ConfigStore::open(Some(&dir.join("config"))).unwrap();
    let config = store.config().clone();
    let state = AppState::new(Location::local(&left), Location::local(&right));
    let window = LcmdWindow::new(
        &app,
        state,
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 800);
    window.present();
    pump_until("window mapped", &|| window.is_mapped());
    for (side, name) in [(Side::Left, "left"), (Side::Right, "right")] {
        expect_titles(&window, side, "first title", &[name]);
    }

    for side in [Side::Left, Side::Right] {
        let root = if side == Side::Left { &left } else { &right };
        let name = if side == Side::Left { "left" } else { "right" };
        window.dispatch(Msg::SwitchActiveTo(side));
        window.dispatch(Msg::Navigate(Location::local(root.join("alpha"))));
        expect_titles(&window, side, "alpha", &["alpha"]);
        window.dispatch(Msg::Navigate(Location::local(
            root.join("alpha").join("beta"),
        )));
        expect_titles(&window, side, "beta", &["beta"]);
        window.dispatch(Msg::GoParent);
        expect_titles(&window, side, "parent", &["alpha"]);
        window.dispatch(Msg::HistoryBack);
        expect_titles(&window, side, "back", &["beta"]);
        window.dispatch(Msg::HistoryForward);
        expect_titles(&window, side, "forward", &["alpha"]);
        window.dispatch(Msg::Navigate(Location::local("/")));
        expect_titles(&window, side, "root", &["/"]);
        // A second tab; navigating the new active tab leaves the first label.
        window.dispatch(Msg::Navigate(Location::local(root)));
        window.dispatch(Msg::OpenTab);
        window.dispatch(Msg::Navigate(Location::local(root.join("alpha"))));
        expect_titles(&window, side, "two tabs", &[name, "alpha"]);
        // A background tab follows its folder too.
        let tab_id = window.state_snapshot().panel(side).tabs[0].id;
        window.dispatch(Msg::NavigateTab {
            side,
            tab_id,
            location: Location::local(root.join("alpha").join("beta")),
        });
        pump_until("background tab", &|| {
            titles(&window, side) == ["beta", "alpha"]
        });
        let second = window.state_snapshot().panel(side).tabs[1].id;
        window.dispatch(Msg::CloseTab {
            side,
            tab_id: second,
        });
    }
}
