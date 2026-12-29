//! GUI test of a self-extracting archive (a program with an archive after it):
//! Enter treats it as the program it is (here not executable, so it is opened
//! like a document; the launch is recorded through the `launch_context` seam
//! and no program starts), and Ctrl+PgDn browses it as an archive; the
//! same for an `AppImage`, while a Snap package opens with Enter. Enter on a
//! later volume of a multipart archive opens the whole set, also of a RAR set
//! whose first volume is such a program. Delete and New folder inside a
//! self-extractor or a multipart set are refused with the read-only reason, before any
//! confirmation. Ignored: each GUI
//! test runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;

use crate::launch::launch_context::seam;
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

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    while !predicate() && std::time::Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn names(window: &LcmdWindow) -> Vec<String> {
    window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .visible_entries()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

fn select(window: &LcmdWindow, name: &str) {
    let panel = window.panel(Side::Left);
    let index = (0..panel.selection().n_items())
        .find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
        .unwrap_or_else(|| panic!("row {name}"));
    panel.selection().set_selected(index);
}

fn location(window: &LcmdWindow) -> Location {
    window.location(Side::Left)
}

#[test]
#[allow(clippy::too_many_lines)]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn enter_runs_a_self_extracting_archive_and_ctrl_page_down_browses_it() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.sfxarchive")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-sfx-archive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();

    // A ZIP self-extractor: a PE stub ("MZ") and a ZIP archive after it.
    let payload = directory.join("payload.zip");
    crate::tests::test_input::write_zip(&payload, &[("inside.txt", "from the payload")]);
    let mut sfx = b"MZ".to_vec();
    sfx.resize(4096, 0);
    sfx.extend(std::fs::read(&payload).unwrap());
    std::fs::write(files.join("setup.exe"), &sfx).unwrap();
    // A joined split ZIP of two parts.
    let whole = directory.join("whole.zip");
    crate::tests::test_input::write_zip(&whole, &[("split.txt", "from the volumes")]);
    let bytes = std::fs::read(&whole).unwrap();
    let half = bytes.len() / 2;
    std::fs::write(files.join("set.zip.001"), &bytes[..half]).unwrap();
    std::fs::write(files.join("set.zip.002"), &bytes[half..]).unwrap();
    // A self-extracting RAR volume set (as WinRAR writes it): a program as
    // the first volume, then `.rar` volumes (the committed RAR 4 volumes).
    let rar =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../lcmd-formats/tests/fixtures/rar");
    let mut first = b"MZ".to_vec();
    first.resize(4096, 0);
    first.extend(std::fs::read(rar.join("vol4.part1.rar")).unwrap());
    std::fs::write(files.join("game.part1.exe"), &first).unwrap();
    for part in [2, 3] {
        std::fs::copy(
            rar.join(format!("vol4.part{part}.rar")),
            files.join(format!("game.part{part}.rar")),
        )
        .unwrap();
    }

    let images: [(&str, &[u8]); 2] = [
        (
            "tool.AppImage",
            include_bytes!(
                "../../../../lcmd-formats/tests/fixtures/vdisk/squashfs-tool.AppImage.zst"
            ),
        ),
        (
            "tool_1.snap",
            include_bytes!(
                "../../../../lcmd-formats/tests/fixtures/vdisk/squashfs-xz.squashfs.zst"
            ),
        ),
    ];
    for (name, packed) in images {
        let mut image = lcmd_core::vfs::archive::Codec::Zstd
            .decoder(Box::new(std::io::Cursor::new(packed)))
            .unwrap();
        let mut file = std::fs::File::create(files.join(name)).unwrap();
        std::io::copy(&mut image, &mut file).unwrap();
    }

    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump_until("listing", &|| {
        names(&window).contains(&"setup.exe".to_owned())
    });

    // Enter: no archive detection for a program; it is opened as usual.
    // (On Windows a local file goes through the shell, not GIO, so the launch
    // is not recorded, and the shell would try to run the stub: not pressed.)
    let _ = seam::take();
    if !cfg!(windows) {
        select(&window, "setup.exe");
        window.activate_selected();
        pump(Duration::from_millis(300));
        assert_eq!(seam::take(), [true], "Enter launched the file once");
        assert_eq!(location(&window), Location::local(&files));
    }

    // Ctrl+PgDn: browsed as an archive, recognised by content.
    select(&window, "setup.exe");
    gio::prelude::ActionGroupExt::activate_action(&window, "enter-archive", None);
    pump_until("the self-extractor's members", &|| {
        names(&window).contains(&"inside.txt".to_owned())
    });
    assert!(matches!(location(&window), Location::Archive { .. }));
    assert!(seam::take().is_empty(), "Ctrl+PgDn launched nothing");

    // Back out, then Enter on the second volume opens the whole set.
    window.dispatch(lcmd_core::Msg::Navigate(Location::local(&files)));
    pump_until("the folder again", &|| {
        names(&window).contains(&"set.zip.002".to_owned())
    });
    select(&window, "set.zip.002");
    window.activate_selected();
    pump_until("the set's members", &|| {
        names(&window).contains(&"split.txt".to_owned())
    });
    let Location::Archive { container, .. } = location(&window) else {
        panic!("not in the set");
    };
    assert_eq!(*container, Location::local(files.join("set.zip.001")));
    assert!(seam::take().is_empty(), "the volume was not launched");

    // An AppImage (not executable here, so nothing starts): Enter treats it
    // as the program it is, Ctrl+PgDn browses its SquashFS image. Snap
    // packages open with Enter.
    window.dispatch(lcmd_core::Msg::Navigate(Location::local(&files)));
    pump_until("the folder with the AppImage", &|| {
        names(&window).contains(&"tool.AppImage".to_owned())
    });
    if !cfg!(windows) {
        select(&window, "tool.AppImage");
        window.activate_selected();
        pump(Duration::from_millis(300));
        assert_eq!(seam::take(), [true], "Enter launched the AppImage once");
        assert_eq!(location(&window), Location::local(&files));
    }
    select(&window, "tool.AppImage");
    gio::prelude::ActionGroupExt::activate_action(&window, "enter-archive", None);
    pump_until("the AppImage's files", &|| {
        names(&window).contains(&"Numbers.txt".to_owned())
    });
    assert!(seam::take().is_empty(), "Ctrl+PgDn launched nothing");
    window.dispatch(lcmd_core::Msg::Navigate(Location::local(&files)));
    pump_until("the folder with the snap", &|| {
        names(&window).contains(&"tool_1.snap".to_owned())
    });
    select(&window, "tool_1.snap");
    window.activate_selected();
    pump_until("the snap's files", &|| {
        names(&window).contains(&"Numbers.txt".to_owned())
    });
    assert!(seam::take().is_empty(), "the snap was not launched");

    // The program of a RAR volume set: Enter still opens it as a program,
    // Enter on a later volume opens the set through it, and so does
    // Ctrl+PgDn on the program.
    window.dispatch(lcmd_core::Msg::Navigate(Location::local(&files)));
    pump_until("the folder with the RAR set", &|| {
        names(&window).contains(&"game.part1.exe".to_owned())
    });
    if !cfg!(windows) {
        select(&window, "game.part1.exe");
        window.activate_selected();
        pump(Duration::from_millis(300));
        assert_eq!(seam::take(), [true], "Enter launched the program once");
        assert_eq!(location(&window), Location::local(&files));
    }
    let in_set = |window: &LcmdWindow| {
        matches!(location(window), Location::Archive { container, .. }
            if *container == Location::local(files.join("game.part1.exe")))
    };
    select(&window, "game.part3.rar");
    window.activate_selected();
    pump_until("the RAR set from its last volume", &|| {
        names(&window).contains(&"readme.txt".to_owned())
    });
    assert!(in_set(&window), "{:?}", location(&window));
    window.dispatch(lcmd_core::Msg::Navigate(Location::local(&files)));
    pump_until("the folder once more", &|| {
        names(&window).contains(&"game.part1.exe".to_owned())
    });
    select(&window, "game.part1.exe");
    gio::prelude::ActionGroupExt::activate_action(&window, "enter-archive", None);
    pump_until("the RAR set from its program", &|| {
        names(&window).contains(&"readme.txt".to_owned())
    });
    assert!(in_set(&window), "{:?}", location(&window));
    assert!(seam::take().is_empty(), "no volume was launched");

    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn changing_a_self_extractor_or_a_multipart_set_is_refused_before_asking() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.sfxrefusal")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-sfx-refusal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();

    let payload = directory.join("payload.zip");
    crate::tests::test_input::write_zip(&payload, &[("inside.txt", "from the payload")]);
    let mut sfx = b"MZ".to_vec();
    sfx.resize(4096, 0);
    sfx.extend(std::fs::read(&payload).unwrap());
    std::fs::write(files.join("setup.exe"), &sfx).unwrap();
    let whole = directory.join("whole.zip");
    crate::tests::test_input::write_zip(&whole, &[("split.txt", "from the volumes")]);
    let bytes = std::fs::read(&whole).unwrap();
    let half = bytes.len() / 2;
    std::fs::write(files.join("set.zip.001"), &bytes[..half]).unwrap();
    std::fs::write(files.join("set.zip.002"), &bytes[half..]).unwrap();
    let before = std::fs::read(files.join("setup.exe")).unwrap();

    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump_until("listing", &|| {
        names(&window).contains(&"setup.exe".to_owned())
    });

    let check = |archive: &str, member: &str, message: &str| {
        window.dispatch(lcmd_core::Msg::Navigate(Location::local(&files)));
        pump_until("the folder", &|| {
            names(&window).contains(&archive.to_owned())
        });
        select(&window, archive);
        gio::prelude::ActionGroupExt::activate_action(&window, "enter-archive", None);
        pump_until("the members", &|| {
            names(&window).contains(&member.to_owned())
        });
        pump_until("the policy info", &|| {
            window.action_denial("mkdir").is_some()
        });
        select(&window, member);
        let windows = gtk::Window::list_toplevels().len();
        for action in ["delete", "delete-key", "mkdir"] {
            let denial = window
                .action_denial(action)
                .unwrap_or_else(|| panic!("{action} in {archive} is allowed"));
            assert_eq!(denial.reason, message, "{action} in {archive}");
            assert!(window.refuse_denied_action(action));
            gio::prelude::ActionGroupExt::activate_action(&window, action, None);
        }
        pump(Duration::from_millis(300));
        assert_eq!(
            gtk::Window::list_toplevels().len(),
            windows,
            "no confirmation dialog for {archive}"
        );
        assert!(names(&window).contains(&member.to_owned()));
    };
    check(
        "setup.exe",
        "inside.txt",
        "Self-extracting archives are read-only",
    );
    check(
        "set.zip.001",
        "split.txt",
        "Multipart archives are read-only",
    );
    assert_eq!(std::fs::read(files.join("setup.exe")).unwrap(), before);

    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
