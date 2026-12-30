//! GUI tests of the Owner column.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side, SortKey};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::tools::owner_names;
use crate::window::{LcmdWindow, WindowOptions};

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

/// One member: a ustar header with user id 1000 and the user name `user`, and
/// no data.
fn member(name: &str, user: &str) -> Vec<u8> {
    let mut header = vec![0_u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..107].copy_from_slice(b"0000644");
    header[108..115].copy_from_slice(b"0001750");
    header[116..123].copy_from_slice(b"0001750");
    header[124..135].copy_from_slice(b"00000000000");
    header[136..147].copy_from_slice(b"14000000000");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    header[265..265 + user.len()].copy_from_slice(user.as_bytes());
    let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    header
}

fn children<T: IsA<gtk::Widget>>(root: &gtk::Widget, out: &mut Vec<T>) {
    if let Ok(widget) = root.clone().downcast::<T>() {
        out.push(widget);
    }
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        children(&next, out);
    }
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new() -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.ownercolumn")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-ownercolumn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let files = root.join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(files.join("a.txt"), "a").unwrap();
        let mut tar = member("first", "zoe");
        tar.extend(member("second", ""));
        tar.extend(member("third", "amy"));
        tar.extend(vec![0_u8; 1024]);
        std::fs::write(files.join("owners.tar"), tar).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&files), Location::local(&files)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config: config.clone(),
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_view_modes(config.view_modes);
        window.set_default_size(1200, 700);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        wait("the listing", &|| harness.names().len() == 2);
        harness
    }

    fn names(&self) -> Vec<String> {
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn column(&self) -> Option<gtk::ColumnViewColumn> {
        let columns = self.window.panel(Side::Left).view().columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .find(|column| column.is_visible() && column.title().as_deref() == Some("Owner"))
    }

    /// The Owner text of the row `name` of the left panel.
    fn owner(&self, name: &str) -> String {
        let model = self.window.panel(Side::Left).selection().model().unwrap();
        (0..model.n_items())
            .filter_map(|index| {
                model
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
            })
            .find(|object| object.name() == name)
            .map(|object| object.owner())
            .unwrap_or_default()
    }

    /// Whether a label of the left list shows `text`.
    fn shows(&self, text: &str) -> bool {
        let mut labels = Vec::<gtk::Label>::new();
        children(
            self.window.panel(Side::Left).view().upcast_ref(),
            &mut labels,
        );
        labels
            .iter()
            .any(|label| label.is_mapped() && label.text() == text)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn owner_column_is_hidden_until_chosen_and_then_names_and_sorts() {
    let harness = Harness::new();
    pump(Duration::from_millis(300));
    assert!(harness.column().is_none(), "hidden by default");
    assert!(
        owner_names::asked().is_empty(),
        "nothing is looked up while hidden"
    );

    let uid = std::fs::metadata(harness.root.join("files/a.txt"))
        .unwrap()
        .uid();
    let user = lcmd_core::perms::accounts::user_name(uid).unwrap_or_else(|| uid.to_string());

    // Added from the column chooser of Preferences.
    let (close, panels) = crate::settings::test_open_panels(&harness.window);
    pump(Duration::from_millis(600));
    let mut buttons = Vec::<gtk::Button>::new();
    children(&panels, &mut buttons);
    buttons
        .into_iter()
        .find(|button| button.widget_name() == "view-add-column")
        .expect("Add column")
        .emit_clicked();
    wait("the dialog", &|| harness.window.visible_dialog().is_some());
    pump(Duration::from_millis(400));
    let dialog = harness.window.visible_dialog().unwrap();
    let mut rows = Vec::<adw::ActionRow>::new();
    children(dialog.upcast_ref(), &mut rows);
    rows.into_iter()
        .find(|row| row.widget_name() == "owner")
        .expect("Owner is offered")
        .emit_by_name::<()>("activated", &[]);
    dialog.close();
    close();
    wait("the column", &|| harness.column().is_some());
    wait("the name of the owner", &|| harness.owner("a.txt") == user);
    wait("the cell", &|| harness.shows(&user));
    assert_eq!(owner_names::asked(), [uid], "each user once");

    // Members of an archive: the stored name, else the number as it is.
    harness.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(harness.root.join("files/owners.tar"))),
        inner: ArchivePath(PathBuf::new()),
    }));
    wait("the archive", &|| harness.names().len() == 3);
    wait("the stored name", &|| harness.shows("zoe"));
    assert_eq!(harness.owner("first"), "zoe");
    assert_eq!(harness.owner("second"), "1000");
    assert_eq!(harness.owner("third"), "amy");
    assert_eq!(owner_names::asked(), [uid], "no account of another system");

    // A click on the header sorts by name, then by number.
    let column = harness.column().unwrap();
    harness
        .window
        .panel(Side::Left)
        .view()
        .sort_by_column(Some(&column), gtk::SortType::Ascending);
    wait("sort by owner", &|| {
        harness.window.tab_settings(Side::Left).0.key == SortKey::Owner
    });
    assert_eq!(harness.names(), ["third", "first", "second"]);
    harness
        .window
        .panel(Side::Left)
        .view()
        .sort_by_column(Some(&column), gtk::SortType::Descending);
    wait("the other direction", &|| {
        harness.names() == ["second", "first", "third"]
    });
}
