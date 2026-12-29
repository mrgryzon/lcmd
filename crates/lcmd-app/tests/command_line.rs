#[path = "../src/tests/patience.rs"]
mod patience;

use patience::PATIENCE;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_app::command_line::CommandLine;
use lcmd_core::Location;

#[test]
fn widget_executes_using_current_location_and_reports_errors() {
    if std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
        && std::env::var_os("GDK_BACKEND").is_none()
        && !cfg!(windows)
    {
        eprintln!("Skipping GTK test: no display; run with xvfb-run");
        return;
    }
    gtk::init().expect("run this test with a display, e.g. xvfb-run");
    let location = Rc::new(RefCell::new(Location::local(".")));
    let results = Rc::new(RefCell::new(Vec::new()));
    let component = CommandLine::new(
        {
            let location = Rc::clone(&location);
            move || location.borrow().clone()
        },
        {
            let results = Rc::clone(&results);
            move |result| results.borrow_mut().push(result)
        },
    );
    let directory = std::env::temp_dir().join(format!(
        "lcmd-command-line-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("command-line-fixture"), "").unwrap();
    *location.borrow_mut() = Location::local(&directory);
    component.update_location(&location.borrow());
    assert_eq!(
        component.widget().first_child().unwrap(),
        component.entry().clone().upcast::<gtk::Widget>(),
        "the entry is the first child: no prompt label before it"
    );
    assert_eq!(
        component.entry().tooltip_text().unwrap(),
        format!("Runs in {}", directory.display())
    );
    #[cfg(not(windows))]
    component.entry().set_text("pwd; ls; printf test-error >&2");
    #[cfg(windows)]
    component
        .entry()
        .set_text("cd & dir /b & echo test-error 1>&2");
    component.entry().emit_activate();
    assert_eq!(component.entry().text(), "");
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while results.borrow().is_empty() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let completed = results.borrow();
    assert_eq!(completed.len(), 1);
    let result = &completed[0];
    let output = result.outcome.as_ref().unwrap();
    assert!(output.status.success());
    assert_eq!(
        std::path::PathBuf::from(output.stdout.lines().next().unwrap().trim())
            .canonicalize()
            .unwrap(),
        directory.canonicalize().unwrap()
    );
    assert!(output.stdout.contains("command-line-fixture"));
    assert!(result.message().contains("test-error"));
    drop(completed);

    let controllers = component.entry().observe_controllers();
    let keys = (0..controllers.n_items())
        .filter_map(|index| controllers.item(index))
        .find_map(|controller| controller.downcast::<gtk::EventControllerKey>().ok())
        .unwrap();
    component.entry().set_text("draft");
    let press = |key| {
        keys.emit_by_name::<bool>(
            "key-pressed",
            &[&key, &0_u32, &gtk::gdk::ModifierType::empty()],
        )
    };
    assert!(press(gtk::gdk::Key::Up));
    assert!(component.entry().text().contains("test-error"));
    assert!(press(gtk::gdk::Key::Down));
    assert_eq!(component.entry().text(), "draft");

    *location.borrow_mut() = Location::Remote {
        uri: "sftp://example/".into(),
    };
    component.entry().set_text("echo ignored");
    component.entry().emit_activate();
    assert_eq!(component.entry().text(), "echo ignored");
    assert!(results.borrow()[1].outcome.is_err());
    std::fs::remove_file(directory.join("command-line-fixture")).unwrap();
    std::fs::remove_dir(directory).unwrap();
}
