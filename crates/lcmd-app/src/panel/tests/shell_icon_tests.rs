//! GUI test of the shell icons of a big folder of programs, with a slow stand-in
//! for the Windows shell, so that it runs everywhere.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::platform::shell_icons::RgbaImage;
use lcmd_core::{AppState, Location, Side};
use libadwaita as adw;

use crate::panel::shell_icons::{ShellKey, TEST_SHELL};
use crate::window::{LcmdWindow, WindowOptions};

#[allow(clippy::unnecessary_wraps)] // the signature of the real shell call
fn slow_shell(_: &ShellKey, _: u32) -> Option<RgbaImage> {
    std::thread::sleep(Duration::from_millis(20));
    Some(RgbaImage {
        width: 16,
        height: 16,
        pixels: vec![128; 16 * 16 * 4],
    })
}

/// How many of the file icons on screen are shell icons, and how many are not.
fn icons_on_screen(root: &gtk::Widget) -> (usize, usize) {
    let (mut shell, mut other) = (0, 0);
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        if let Some(image) = widget.downcast_ref::<gtk::Image>()
            && image.has_css_class("lcmd-file-icon")
            && image.is_mapped()
        {
            if image
                .paintable()
                .is_some_and(|paintable| paintable.type_().name() == "LcmdSizedTexture")
            {
                shell += 1;
            } else {
                other += 1;
            }
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            stack.push(next);
        }
    }
    (shell, other)
}

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn rows_reached_by_a_long_jump_get_their_shell_icons() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    TEST_SHELL.set(Some(slow_shell));
    let directory = std::env::temp_dir().join(format!("lcmd-shell-icons-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    for index in 0..600 {
        std::fs::write(directory.join(format!("program{index:03}.exe")), "x").unwrap();
    }
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.shelliconstest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    let panel = window.panel(Side::Left);
    wait("listing", &|| panel.selection().n_items() == 600);
    let all_shell = || {
        let (shell, other) = icons_on_screen(panel.upcast_ref());
        shell > 5 && other == 0
    };
    // The End and Home keys, while the first icons are still being fetched.
    window.move_selection(599, true);
    wait("icons at the end", &all_shell);
    window.move_selection(0, true);
    wait("icons at the start", &all_shell);
    window.move_selection(300, true);
    wait("icons in the middle", &all_shell);
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
