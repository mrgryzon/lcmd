//! GUI test of the columns of e-mail messages: off by default, then turned on,
//! sorted by and kept through a change of the flags of a message.
//! Ignored: must run in its own process on an isolated X11 display.

use std::{
    cell::RefCell,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::custom_columns::MESSAGE_COLUMNS;
use lcmd_core::plugin_fields::messages::SENDER;
use lcmd_core::{AppState, ConfigStore, Location, Side, SortKey};

use crate::plugins::fields;
use crate::tests::patience::PATIENCE;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    cur: PathBuf,
    _app: libadwaita::Application,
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

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(20));
    }
}

fn collect(widget: &gtk::Widget, css_name: &str, out: &mut Vec<gtk::Widget>) {
    let mut child = widget.first_child();
    while let Some(current) = child {
        if current.css_name() == css_name && current.is_mapped() {
            out.push(current.clone());
        }
        collect(&current, css_name, out);
        child = current.next_sibling();
    }
}

const ANN: &str = "1700000001.M1.host,S=1:2,";
const BOB: &str = "1700000002.M2.host,S=1:2,";
const CY: &str = "1700000003.M3.host,S=1:2,";

impl Harness {
    /// A window on a Maildir folder with three messages and `more` further ones.
    fn new(more: usize) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.MessageColumns")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory =
            std::env::temp_dir().join(format!("lcmd-message-columns-{}", std::process::id()));
        let cur = directory.join("Maildir/cur");
        std::fs::create_dir_all(&cur).unwrap();
        for (name, sender, day) in [(ANN, "Ann", 20), (BOB, "Bob", 10), (CY, "Cy", 15)] {
            let message = format!(
                "From: {sender} <x@example.org>\nSubject: Hello from {sender}\n\
                 Date: {day} Nov 2023 12:00:00 +0000\n\nbody\n"
            );
            std::fs::write(cur.join(name), message).unwrap();
        }
        for number in 0..more {
            let name = format!("1700001000.M{number:04}.host,S=1:2,");
            let message = format!("From: Zed {number:04} <z@example.org>\n\nbody\n");
            std::fs::write(cur.join(name), message).unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let modes = config.view_modes.clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&cur), Location::local(&cur)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_view_modes(modes);
        window.set_default_size(1400, 700);
        window.present();
        gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
        wait("listing", &|| {
            window.panel(Side::Left).entries().len() == 3 + more
        });
        pump(Duration::from_millis(400));
        Self {
            window,
            cur,
            _app: app,
        }
    }

    fn panel(&self) -> &crate::panel::PanelView {
        self.window.panel(Side::Left)
    }

    fn column(&self, title: &str) -> Option<gtk::ColumnViewColumn> {
        let columns = self.panel().view().columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .find(|column| column.title().as_deref() == Some(title) && column.is_visible())
    }

    fn texts(&self) -> Vec<String> {
        let mut found = Vec::new();
        collect(self.panel().view().upcast_ref(), "label", &mut found);
        found
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| label.text().into())
            .collect()
    }

    fn shows(&self, text: &str) -> bool {
        self.texts().iter().any(|shown| shown == text)
    }

    fn names(&self) -> Vec<String> {
        self.panel()
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn read_any(&self) -> bool {
        self.panel()
            .entries()
            .iter()
            .any(|entry| fields::store().value(entry, SENDER).is_some())
    }

    fn show_columns(&self, shown: bool) {
        let mut modes = self.window.view_modes();
        for column in MESSAGE_COLUMNS {
            lcmd_core::set_view_column(&mut modes[0], column, shown);
        }
        self.window
            .save_config_setting("view_modes", &modes)
            .unwrap();
        pump(Duration::from_millis(200));
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn message_columns_are_off_then_show_sort_and_survive_a_flag() {
    let harness = Harness::new(0);
    // Off by default: no column, and nothing is read.
    for title in ["Sender", "Subject", "Message date"] {
        assert!(harness.column(title).is_none(), "{title}");
    }
    pump(Duration::from_millis(500));
    assert!(!harness.read_any());

    harness.show_columns(true);
    wait("the values", &|| {
        harness.shows("Ann") && harness.shows("Hello from Bob") && harness.shows("Cy")
    });
    assert!(harness.column("Message date").is_some());

    // The dates are written like the others, also after the format changed.
    harness
        .window
        .save_config_setting("general.date_format", &"%Y-%m-%d".to_owned())
        .unwrap();
    wait("ISO dates", &|| {
        harness.texts().iter().any(|text| text == "2023-11-10")
    });

    // Sorted as times, not as texts.
    let date = harness.column("Message date").unwrap();
    harness
        .panel()
        .view()
        .sort_by_column(Some(&date), gtk::SortType::Ascending);
    wait("sorted by date", &|| harness.names() == [BOB, CY, ANN]);
    assert_eq!(
        harness.window.tab_settings(Side::Left).0.key,
        SortKey::Custom("mail:date".to_owned())
    );

    // Marked as read: the new name shows the same, without the file being read
    // (it cannot be any more).
    let read = harness.cur.join(format!("{ANN}S"));
    std::fs::set_permissions(
        harness.cur.join(ANN),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    std::fs::rename(harness.cur.join(ANN), &read).unwrap();
    wait("the new name", &|| {
        harness.names().contains(&format!("{ANN}S"))
    });
    pump(Duration::from_millis(500));
    assert!(harness.shows("Hello from Ann"));
    assert_eq!(harness.names(), [BOB, CY, &format!("{ANN}S")]);
    std::fs::set_permissions(&read, std::fs::Permissions::from_mode(0o600)).unwrap();

    harness.show_columns(false);
    assert!(harness.column("Sender").is_none());
    assert!(!harness.shows("Hello from Ann"));

    std::fs::remove_dir_all(harness.cur.parent().unwrap().parent().unwrap()).unwrap();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn only_rows_in_view_are_read_until_the_folder_is_sorted() {
    let harness = Harness::new(500);
    let read = || {
        harness
            .panel()
            .entries()
            .iter()
            .filter(|entry| fields::store().value(entry, SENDER).is_some())
            .count()
    };
    harness.show_columns(true);
    wait("the rows in view", &|| harness.shows("Ann"));
    pump(Duration::from_millis(500));
    // GTK makes cells for a few hundred rows at most.
    let in_view = read();
    assert!((3..400).contains(&in_view), "{in_view}");

    let sender = harness.column("Sender").unwrap();
    harness
        .panel()
        .view()
        .sort_by_column(Some(&sender), gtk::SortType::Descending);
    wait("all read and sorted", &|| {
        read() == 503
            && harness
                .names()
                .first()
                .is_some_and(|name| name.contains(".M0499."))
    });
    std::fs::remove_dir_all(harness.cur.parent().unwrap().parent().unwrap()).unwrap();
}

/// The first cell of a row asks for the message, and it can be read while the
/// next cell is filled: that one has to show it too. Files that arrive are
/// used, as their cells are mostly filled once only.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_message_read_while_its_cells_are_filled_shows_in_all_of_them() {
    let harness = Harness::new(0);
    harness.show_columns(true);
    wait("the values", &|| {
        harness.shows("Ann") && harness.shows("Hello from Bob") && harness.shows("Cy")
    });
    pump(Duration::from_millis(500));

    // Long enough to read the message that the cell before asked for.
    fields::REQUEST_DELAY.set(Duration::from_millis(100));
    for number in 0..8 {
        std::fs::write(
            harness
                .cur
                .join(format!("170000001{number}.M4.host,S=1:2,")),
            format!(
                "From: Dan {number} <x@example.org>\nSubject: Hello {number}\n\
                 Date: 0{} Nov 2023 12:00:00 +0000\n\nbody\n",
                number + 1
            ),
        )
        .unwrap();
        wait("every cell of the new message", &|| {
            harness.shows(&format!("Dan {number}"))
                && harness.shows(&format!("Hello {number}"))
                && harness.shows(&format!("2023-11-0{} 12:00", number + 1))
        });
    }
    std::fs::remove_dir_all(harness.cur.parent().unwrap().parent().unwrap()).unwrap();
}
