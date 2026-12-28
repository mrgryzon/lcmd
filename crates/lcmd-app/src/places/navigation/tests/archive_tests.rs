#[cfg(unix)]
use std::path::Path;
use std::time::Duration;

use lcmd_core::location::ArchivePath;

#[cfg(unix)]
use super::completion::MAX_COMPLETIONS;
use super::*;

fn archive(container: Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container),
        inner: ArchivePath(inner.into()),
    }
}

mod path_control_tests {
    use super::*;
    use lcmd_core::{AppState, Config};
    use std::collections::BTreeMap;
    use std::time::Instant;

    #[test]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn path_controls_complete_navigate_and_keep_panels_independent() {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-path-test-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        for name in ["alpha", "alpine", "beta"] {
            std::fs::create_dir(directory.join(name)).unwrap();
        }
        for index in 0..24 {
            std::fs::create_dir(directory.join(format!("z{index:02}"))).unwrap();
        }
        std::fs::write(directory.join("al-file"), "").unwrap();
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.pathtest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&directory), Location::local(&directory)),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: Config::default(),
                config_store: Rc::new(RefCell::new(None)),
            },
        );
        window.set_default_size(1100, 800);
        window.set_size_request(1100, 800);
        window.present();
        let wait = |condition: &dyn Fn() -> bool| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for path control"
                );
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait(&|| window.is_mapped());
        let activate_trigger = |trigger: &str| {
            let expected = gtk::ShortcutTrigger::parse_string(trigger)
                .unwrap()
                .to_string();
            let controllers = window.observe_controllers();
            for index in 0..controllers.n_items() {
                if let Some(controller) = controllers
                    .item(index)
                    .and_downcast::<gtk::ShortcutController>()
                {
                    for index in 0..controller.n_items() {
                        let shortcut = controller
                            .item(index)
                            .and_downcast::<gtk::Shortcut>()
                            .unwrap();
                        if shortcut
                            .trigger()
                            .is_some_and(|trigger| trigger.to_string() == expected)
                        {
                            return shortcut.action().unwrap().activate(
                                gtk::ShortcutActionFlags::empty(),
                                &window,
                                None,
                            );
                        }
                    }
                }
            }
            false
        };
        let key = |entry: &gtk::Entry, key: gtk::gdk::Key| {
            let controllers = entry.observe_controllers();
            for index in 0..controllers.n_items() {
                if let Some(controller) = controllers
                    .item(index)
                    .and_downcast::<gtk::EventControllerKey>()
                    && controller.emit_by_name::<bool>(
                        "key-pressed",
                        &[&key, &0_u32, &gtk::gdk::ModifierType::empty()],
                    )
                {
                    return;
                }
            }
            panic!("key was not handled");
        };
        let path_entry = |side: Side| {
            window
                .panel(side)
                .navigation()
                .last_child()
                .unwrap()
                .downcast::<gtk::Entry>()
                .unwrap()
        };
        let left = path_entry(Side::Left);
        let right = path_entry(Side::Right);
        assert_eq!(left.text().as_str(), directory.to_string_lossy().as_ref());
        assert_eq!(right.text(), left.text());
        if std::env::var_os("LCMD_PATH_CLICK_TEST").is_some() {
            wait(&|| window.width() >= 1000 && right.width() > 1 && right.height() > 1);
            window.panel(Side::Left).view().grab_focus();
            right.select_region(0, 0);
            let bounds = right.compute_bounds(&window).unwrap();
            eprintln!(
                "path-click-test: {} {} {}",
                std::process::id(),
                bounds.center().x(),
                bounds.center().y()
            );
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while (right.selection_bounds() != Some((0, right.text_length().into()))
                || window.active() != Side::Right)
                && Instant::now() < deadline
            {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                window.active(),
                Side::Right,
                "click did not activate right panel; focus {:?}, selection {:?}",
                gtk::prelude::GtkWindowExt::focus(&window),
                right.selection_bounds()
            );
            assert_eq!(
                right.selection_bounds(),
                Some((0, right.text_length().into())),
                "click did not select path"
            );
            assert_eq!(window.location(Side::Right), Location::local(&directory));
            window.dispatch(Msg::SwitchActiveTo(Side::Left));
            window.panel(Side::Left).view().grab_focus();
        }
        assert!(activate_trigger("<Control>l"));
        assert_eq!(
            left.selection_bounds(),
            Some((0, left.text_length().into()))
        );
        assert_eq!(window.location(Side::Left), Location::local(&directory));
        left.set_text(&format!("{}/", directory.display()));
        let popover = left
            .last_child()
            .unwrap()
            .downcast::<gtk::Popover>()
            .unwrap();
        let list = popover
            .child()
            .unwrap()
            .downcast::<gtk::ScrolledWindow>()
            .unwrap()
            .child()
            .unwrap()
            .downcast::<gtk::Viewport>()
            .unwrap()
            .child()
            .unwrap()
            .downcast::<gtk::ListBox>()
            .unwrap();
        wait(&|| popover.is_visible());
        assert!(list.row_at_index(26).is_some());
        assert!(list.row_at_index(27).is_none());
        left.set_text(&format!("{}/al", directory.display()));
        wait(&|| popover.is_visible());
        let labels = (0..)
            .map_while(|i| list.row_at_index(i))
            .map(|row| {
                row.child()
                    .unwrap()
                    .downcast::<gtk::Label>()
                    .unwrap()
                    .text()
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            [
                directory.join("alpha").display().to_string(),
                directory.join("alpine").display().to_string()
            ]
        );
        if std::env::var_os("LCMD_PATH_CLICK_TEST").is_some() {
            eprintln!("path-key-test: choose");
            wait(&|| window.location(Side::Left) == Location::local(directory.join("alpha")));
        } else {
            key(&left, gtk::gdk::Key::Down);
            key(&left, gtk::gdk::Key::Down);
            assert_eq!(list.selected_row().unwrap().index(), 1);
            key(&left, gtk::gdk::Key::Up);
            assert_eq!(list.selected_row().unwrap().index(), 0);
            left.emit_activate();
        }
        assert_eq!(
            window.location(Side::Left),
            Location::local(directory.join("alpha"))
        );
        assert_eq!(window.location(Side::Right), Location::local(&directory));
        window.dispatch(Msg::SwitchActiveTo(Side::Right));
        assert!(activate_trigger("<Control>l"));
        assert_eq!(
            right.selection_bounds(),
            Some((0, right.text_length().into()))
        );
        let missing = directory.join("missing");
        right.set_text(&format!("{}/", missing.display()));
        wait(&|| right.has_css_class("error"));
        assert!(
            right
                .tooltip_text()
                .unwrap()
                .contains("Could not read folder")
        );
        assert!(
            right
                .tooltip_text()
                .unwrap()
                .contains(&missing.display().to_string())
        );
        assert_eq!(window.location(Side::Right), Location::local(&directory));
        right.set_text(&format!("{}/", directory.join("another-missing").display()));
        right.set_text(&format!("{}/al", directory.display()));
        let stale_deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < stale_deadline {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !right.has_css_class("error"),
            "stale completion error was applied"
        );
        right.set_text(&format!("{}/z", directory.display()));
        let right_popover = right
            .last_child()
            .unwrap()
            .downcast::<gtk::Popover>()
            .unwrap();
        let right_scroll = right_popover
            .child()
            .unwrap()
            .downcast::<gtk::ScrolledWindow>()
            .unwrap();
        wait(&|| {
            right_popover.is_visible()
                && right_scroll.vadjustment().upper() > right_scroll.vadjustment().page_size()
        });
        for _ in 0..20 {
            key(&right, gtk::gdk::Key::Down);
        }
        assert!(right_scroll.vadjustment().value() > 0.0);
        key(&right, gtk::gdk::Key::Escape);
        assert!(activate_trigger("<Control>l"));
        right.set_text("/lcmd-invalid-path-for-test");
        right.emit_activate();
        assert!(right.has_css_class("error"));
        if std::env::var_os("LCMD_PATH_CLICK_TEST").is_some() {
            eprintln!("path-key-test: escape");
            wait(&|| right.text().as_str() == directory.to_string_lossy().as_ref());
        } else {
            key(&right, gtk::gdk::Key::Escape);
        }
        assert_eq!(right.text().as_str(), directory.to_string_lossy().as_ref());
        assert!(!right.has_css_class("error"));
        right.set_text("uncommitted");
        window.dispatch(Msg::Refresh);
        assert_eq!(right.text(), "uncommitted");
        window.dispatch(Msg::OpenTab);
        right.set_text("uncommitted");
        window.dispatch(Msg::SelectTab {
            side: Side::Right,
            index: 0,
        });
        assert_eq!(right.text().as_str(), directory.to_string_lossy().as_ref());
        right.set_text(&directory.join("beta").display().to_string());
        right.emit_activate();
        assert_eq!(
            window.location(Side::Right),
            Location::local(directory.join("beta"))
        );
        assert_eq!(
            window.location(Side::Left),
            Location::local(directory.join("alpha"))
        );
        crate::commands::shortcuts::install(
            &window,
            &BTreeMap::from([("nav.edit-path".to_owned(), vec!["<Control>g".to_owned()])]),
        );
        assert!(!activate_trigger("<Control>l"));
        if std::env::var_os("LCMD_PATH_CLICK_TEST").is_some() {
            window.panel(Side::Right).view().grab_focus();
            right.select_region(0, 0);
            eprintln!("path-key-test: shortcut");
            wait(&|| right.selection_bounds() == Some((0, right.text_length().into())));
        } else {
            assert!(activate_trigger("<Control>g"));
        }
        assert_eq!(
            right.selection_bounds(),
            Some((0, right.text_length().into()))
        );
        if std::env::var_os("LCMD_PATH_CLICK_TEST").is_some() {
            right.set_position(3);
            eprintln!("path-key-test: caret-left");
            wait(&|| right.position() == 2);
            assert_eq!(
                window.location(Side::Right),
                Location::local(directory.join("beta"))
            );
            eprintln!("path-key-test: caret-right");
            wait(&|| right.position() == 3);
            assert_eq!(
                window.location(Side::Right),
                Location::local(directory.join("beta"))
            );
        }
        window.close();
        std::fs::remove_file(directory.join("al-file")).unwrap();
        for name in ["alpha", "alpine", "beta"] {
            std::fs::remove_dir(directory.join(name)).unwrap();
        }
        for index in 0..24 {
            std::fs::remove_dir(directory.join(format!("z{index:02}"))).unwrap();
        }
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn history_and_completion_popovers_fit_their_paths() {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let base = std::env::temp_dir().join(format!("lcmd-popup-test-{}", std::process::id()));
        let deep = base
            .join("projects-with-a-rather-long-name")
            .join("lcmd-file-manager-sources")
            .join("crates");
        std::fs::create_dir_all(&deep).unwrap();
        for name in ["gallery", "gamma-directory", "games"] {
            std::fs::create_dir(base.join(name)).unwrap();
        }
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.popuptest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&base), Location::local(&base)),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: Config::default(),
                config_store: Rc::new(RefCell::new(None)),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let pump = |duration: Duration| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + duration;
            while Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let wait = |condition: &dyn Fn() -> bool| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(Instant::now() < deadline, "timed out waiting for popup");
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let screenshot = |name: &str| {
            pump(Duration::from_millis(400));
            if let (Some(dir), Some(display)) = (
                std::env::var_os("LCMD_POPUP_SHOT_DIR"),
                std::env::var_os("DISPLAY"),
            ) {
                let tag = std::env::var("LCMD_POPUP_SHOT_TAG").unwrap_or_default();
                let path = PathBuf::from(dir).join(format!("{name}{tag}.png"));
                let status = std::process::Command::new("import")
                    .arg("-display")
                    .arg(display)
                    .args(["-window", "root"])
                    .arg(&path)
                    .status()
                    .unwrap();
                assert!(status.success());
                eprintln!("screenshot: {}", path.display());
            }
        };
        let labels_in = |root: &gtk::Widget| {
            let mut labels = Vec::new();
            let mut stack = vec![root.clone()];
            while let Some(widget) = stack.pop() {
                if let Ok(label) = widget.clone().downcast::<gtk::Label>()
                    && !label.text().is_empty()
                {
                    labels.push(label);
                }
                let mut child = widget.first_child();
                while let Some(current) = child {
                    child = current.next_sibling();
                    stack.push(current);
                }
            }
            labels
        };
        // Every label must get its natural width up to the popup cap,
        // so short and medium paths are never clipped or ellipsized.
        let assert_readable = |popover: &gtk::Popover, entry: &gtk::Entry, what: &str| {
            assert!(
                popover.width() >= entry.width(),
                "{what} popover is {}px wide, entry is {}px",
                popover.width(),
                entry.width()
            );
            let labels = labels_in(popover.upcast_ref());
            assert!(!labels.is_empty(), "{what} popover has no labels");
            for label in labels {
                let (_, natural, _, _) = label.measure(gtk::Orientation::Horizontal, -1);
                assert!(
                    label.width() >= natural.min(300),
                    "{what} label {:?} got {}px of {natural}px",
                    label.text(),
                    label.width()
                );
                assert!(
                    label.width() >= 120,
                    "{what} label {:?} is only {}px wide",
                    label.text(),
                    label.width()
                );
            }
        };
        wait(&|| window.is_mapped());
        let mut path = base.clone();
        for name in [
            "projects-with-a-rather-long-name",
            "lcmd-file-manager-sources",
            "crates",
        ] {
            path.push(name);
            window.dispatch(Msg::Navigate(Location::local(&path)));
        }
        window.dispatch(Msg::HistoryBack);
        wait(&|| window.location(Side::Left) == Location::local(deep.parent().unwrap()));
        let navigation = window.panel(Side::Left).navigation();
        let mut child = navigation.first_child();
        let mut history_button = None;
        let mut entry = None;
        while let Some(current) = child {
            child = current.next_sibling();
            if let Ok(button) = current.clone().downcast::<gtk::MenuButton>()
                && button.tooltip_text().as_deref() == Some("History")
            {
                history_button = Some(button);
            } else if let Ok(found) = current.downcast::<gtk::Entry>() {
                entry = Some(found);
            }
        }
        let history_button = history_button.unwrap();
        let entry = entry.unwrap();
        history_button.popup();
        let history = history_button.popover().unwrap();
        wait(&|| history.is_mapped() && history.width() > 1);
        screenshot("history");
        assert_readable(&history, &entry, "history");
        history.popdown();
        wait(&|| !history.is_visible());

        entry.grab_focus();
        let completion = entry
            .last_child()
            .unwrap()
            .downcast::<gtk::Popover>()
            .unwrap();
        entry.set_text(&format!("{}/g", base.display()));
        wait(&|| completion.is_mapped() && completion.width() > 1);
        screenshot("completion");
        assert_readable(&completion, &entry, "completion");
        window.close();
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(unix)]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn trailing_slash_lists_subdirectories_without_access_errors() {
        use std::os::unix::fs::PermissionsExt;

        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        // Removed (permissions restored) even when an assertion fails.
        let fixture = crate::places::navigation::completion_tests::Fixture::new("gui");
        let base = fixture.0.clone();
        for name in ["alpha", "Beta", "gamma", ".hidden-dir", "locked"] {
            std::fs::create_dir(base.join(name)).unwrap();
        }
        std::fs::write(base.join("file.txt"), "").unwrap();
        std::os::unix::fs::symlink(base.join("missing-target"), base.join("dangling")).unwrap();
        std::os::unix::fs::symlink(base.join("loop"), base.join("loop")).unwrap();
        std::os::unix::fs::symlink(base.join("alpha"), base.join("link-to-alpha")).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(base.join("pipe"))
                .status()
                .unwrap()
                .success()
        );
        std::fs::set_permissions(base.join("locked"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.completiontest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&base), Location::local(&base)),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: Config::default(),
                config_store: Rc::new(RefCell::new(None)),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let pump = |duration: Duration| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + duration;
            while Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let wait = |condition: &dyn Fn() -> bool| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for completion"
                );
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let screenshot = |name: &str| {
            pump(Duration::from_millis(400));
            if let (Some(dir), Some(display)) = (
                std::env::var_os("LCMD_POPUP_SHOT_DIR"),
                std::env::var_os("DISPLAY"),
            ) {
                let tag = std::env::var("LCMD_POPUP_SHOT_TAG").unwrap_or_default();
                let path = PathBuf::from(dir).join(format!("{name}{tag}.png"));
                let status = std::process::Command::new("import")
                    .arg("-display")
                    .arg(display)
                    .args(["-window", "root"])
                    .arg(&path)
                    .status()
                    .unwrap();
                assert!(status.success());
                eprintln!("screenshot: {}", path.display());
            }
        };
        wait(&|| window.is_mapped());
        let entry = window
            .panel(Side::Left)
            .navigation()
            .last_child()
            .unwrap()
            .downcast::<gtk::Entry>()
            .unwrap();
        let completion = entry
            .last_child()
            .unwrap()
            .downcast::<gtk::Popover>()
            .unwrap();
        let scroll = completion
            .child()
            .unwrap()
            .downcast::<gtk::ScrolledWindow>()
            .unwrap();
        let list = scroll
            .child()
            .unwrap()
            .downcast::<gtk::Viewport>()
            .unwrap()
            .child()
            .unwrap()
            .downcast::<gtk::ListBox>()
            .unwrap();
        let labels = || {
            (0..)
                .map_while(|i| list.row_at_index(i))
                .map(|row| {
                    row.child()
                        .unwrap()
                        .downcast::<gtk::Label>()
                        .unwrap()
                        .text()
                        .to_string()
                })
                .collect::<Vec<_>>()
        };
        // Type `text` and wait for the completion result: either the list
        // or an error state.
        let complete = |text: &str| {
            completion.popdown();
            entry.set_text(text);
            wait(&|| {
                completion.is_mapped() && completion.width() > 1 || entry.has_css_class("error")
            });
        };
        entry.grab_focus();
        complete(&format!("{}/", base.display()));
        screenshot("completion-home-like");
        assert!(
            !entry.has_css_class("error"),
            "error shown for an existing directory: {:?}",
            entry.tooltip_text()
        );
        assert_eq!(entry.tooltip_text().as_deref(), Some("Location"));
        // Hidden entries are shown by default; they follow visible ones.
        assert!(window.show_hidden(Side::Left));
        let expected = [
            "alpha",
            "Beta",
            "gamma",
            "link-to-alpha",
            "locked",
            ".hidden-dir",
        ]
        .map(|name| base.join(name).display().to_string());
        assert_eq!(labels(), expected);
        // No empty strip (such as an arrow) above the first row: the
        // space above it matches the space below the last one. They may
        // differ by the theme's gap between rows, because libadwaita makes
        // that gap a row margin which the last row keeps too. Measured
        // inside the popover's frame: the popover widget itself also holds
        // its drop shadow, which is drawn deeper below than above.
        let frame = completion.child().and_then(|child| child.parent());
        let frame = frame
            .as_ref()
            .map_or(completion.upcast_ref(), |frame| frame);
        let row_edges = |index| {
            let bounds = list
                .row_at_index(index)
                .unwrap()
                .compute_bounds(frame)
                .unwrap();
            (f64::from(bounds.y()), f64::from(bounds.bottom_right().y()))
        };
        let (top, first_end) = row_edges(0);
        let row_gap = row_edges(1).0 - first_end;
        let bottom = f64::from(frame.height()) - row_edges(5).1;
        assert!(
            (top - bottom).abs() <= row_gap + 1.0,
            "first completion row starts {top}px below the popover top, last ends {bottom}px above its bottom (row gap {row_gap}px)"
        );

        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window.dispatch(Msg::ToggleHidden);
        assert!(!window.show_hidden(Side::Left));
        entry.grab_focus();
        complete(&format!("{}/", base.display()));
        assert!(!entry.has_css_class("error"));
        assert_eq!(labels(), &expected[..5]);
        // Typing a dot asks for hidden names even when they are not shown.
        complete(&format!("{}/.", base.display()));
        assert!(!entry.has_css_class("error"));
        assert_eq!(labels(), [base.join(".hidden-dir").display().to_string()]);

        complete(&format!("{}/b", base.display()));
        assert!(!entry.has_css_class("error"));
        assert_eq!(labels(), [base.join("Beta").display().to_string()]);

        complete("/");
        screenshot("completion-root");
        assert!(
            !entry.has_css_class("error"),
            "error shown for /: {:?}",
            entry.tooltip_text()
        );
        assert!(labels().contains(&"/usr".to_owned()), "{:?}", labels());
        assert!(labels().iter().all(|label| !label.contains("/."))); // hidden excluded

        // A missing directory prefix is still reported while typing.
        complete(&format!("{}/missing/", base.display()));
        assert!(entry.has_css_class("error"));
        assert!(!completion.is_visible());
        // An unreadable directory is not: it has nothing to offer.
        entry.set_text(&format!("{}/locked/", base.display()));
        pump(Duration::from_millis(300));
        assert!(!entry.has_css_class("error"));
        assert!(!completion.is_visible());
        // Submitting it is still refused.
        entry.emit_activate();
        assert!(entry.has_css_class("error"));
        assert_eq!(window.location(Side::Left), Location::local(&base));

        // Large directories are listed promptly and capped.
        if Path::new("/usr/lib").is_dir() {
            let started = Instant::now();
            complete("/usr/lib/");
            assert!(!entry.has_css_class("error"));
            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(list.row_at_index(0).is_some());
            assert!(
                list.row_at_index(i32::try_from(MAX_COMPLETIONS).unwrap())
                    .is_none()
            );
        }

        // Keyboard selection still picks and opens a listed directory.
        complete(&format!("{}/", base.display()));
        let key = |key: gtk::gdk::Key| {
            let controllers = entry.observe_controllers();
            for index in 0..controllers.n_items() {
                if let Some(controller) = controllers
                    .item(index)
                    .and_downcast::<gtk::EventControllerKey>()
                    && controller.emit_by_name::<bool>(
                        "key-pressed",
                        &[&key, &0_u32, &gtk::gdk::ModifierType::empty()],
                    )
                {
                    return;
                }
            }
            panic!("key was not handled");
        };
        key(gtk::gdk::Key::Down);
        key(gtk::gdk::Key::Down);
        key(gtk::gdk::Key::Up);
        assert_eq!(list.selected_row().unwrap().index(), 0);
        entry.emit_activate();
        assert!(!entry.has_css_class("error"));
        assert_eq!(
            window.location(Side::Left),
            Location::local(base.join("alpha"))
        );

        window.close();
    }
}

#[test]
fn archive_paths_preserve_nested_containers() {
    let outer = archive(Location::local("/work/a.zip"), "folder/nested.tar");
    let current = archive(outer.clone(), "inner/sub");
    assert_eq!(
        Navigation::resolve_location("../other", &current),
        Some(archive(outer.clone(), "inner/other"))
    );
    assert_eq!(
        Navigation::resolve_location(&current.to_string(), &current),
        Some(current.clone())
    );
    assert_eq!(Navigation::resolve_location("../../..", &current), None);
    assert_eq!(
        Navigation::resolve_location("/elsewhere", &current),
        Some(Location::local("/elsewhere"))
    );
}

#[test]
fn remote_path_input_stays_remote_and_rejects_credentials() {
    let current = Location::Remote {
        uri: "sftp://example.org/home".into(),
    };
    assert_eq!(Navigation::resolve_location("", &current), None);
    assert_eq!(
        Navigation::resolve_location("smb://host/share", &current),
        Some(Location::Remote {
            uri: "smb://host/share".into()
        })
    );
    assert_eq!(
        Navigation::resolve_location("network:///", &current),
        Some(Location::Remote {
            uri: "network:///".into()
        })
    );
    assert_eq!(
        Navigation::resolve_location("docs", &current),
        Some(Location::Remote {
            uri: "sftp://example.org/home/docs".into()
        })
    );
    assert_eq!(
        Navigation::resolve_location("smb://user:secret@host/share", &current),
        None
    );
    assert_eq!(
        Navigation::resolve_location("/local", &current),
        Some(Location::local("/local"))
    );
}
