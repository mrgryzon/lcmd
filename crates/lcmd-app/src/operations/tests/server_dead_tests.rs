//! GUI test of New folder on a server that does not answer. No server is
//! contacted: the test stands in for it. It is ignored and must run in its own
//! process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{
    AppState, CancelToken, ConfigStore, Entry, Location, Msg, ReadSeek, Side, Vfs, VfsCaps,
    VfsError, WriteOpts, job_scope,
};
use libadwaita as adw;
use libadwaita::prelude::AdwDialogExt;

use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

const SCHEME: &str = "lcmd-test-dead";

/// Lists as an empty folder; making a folder is never answered, and ends only
/// when the job is cancelled.
struct DeadVfs(Arc<lcmd_core::LocalVfs>);

impl Vfs for DeadVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ | VfsCaps::WRITE | VfsCaps::CREATE_DIR
    }
    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Ok(())
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        if location.to_string().ends_with("/share") {
            self.0.stat(&Location::local(std::env::temp_dir()))
        } else {
            Err(VfsError::NotFound(location.to_string()))
        }
    }
    fn open_read(&self, _location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        let job = job_scope::current().expect("on the job's thread");
        while !job.cancel().is_cancelled() {
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(VfsError::Cancelled)
    }
    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

struct Harness {
    window: LcmdWindow,
    _app: adw::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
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
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&root), Location::local(&root)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 700);
        window.present();
        Self { window, _app: app }
    }

    #[allow(clippy::unused_self)]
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

    /// The label of `name` in the progress window.
    fn progress(&self, name: &str) -> Option<String> {
        let window = self.window.operations().test_progress_window()?;
        crate::operations::descendants(&window)
            .into_iter()
            .find(|widget| widget.widget_name() == name)
            .and_then(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| label.label().to_string())
    }
}

fn find<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, name: &str) -> T {
    crate::operations::descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<T>().ok())
        .unwrap_or_else(|| panic!("no widget {name}"))
}

#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn a_new_folder_on_a_server_that_does_not_answer_says_it_waits_and_can_be_cancelled() {
    let h = Harness::new("deadmkdir");
    h.window
        .registry()
        .register_scheme(SCHEME, Arc::new(DeadVfs(Arc::new(lcmd_core::LocalVfs))));
    let server = Location::Remote {
        uri: format!("{SCHEME}://nas.example/share"),
    };
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.dispatch(Msg::Navigate(server.clone()));
    h.wait("the server folder", &|| {
        h.window.location(Side::Left) == server
    });
    gtk::prelude::WidgetExt::activate_action(&h.window, "win.mkdir", None).unwrap();
    h.wait("the form", &|| h.window.operations().test_form().is_some());
    let form = h.window.operations().test_form().unwrap();
    find::<gtk::Entry>(&form, "mkdir-name").set_text("new");
    AdwDialogExt::default_widget(&form)
        .expect("the Create button")
        .downcast::<gtk::Button>()
        .expect("a button")
        .emit_clicked();
    h.wait("the waiting line", &|| {
        h.progress("job-details")
            .is_some_and(|text| text.contains("Still waiting for nas.example…"))
    });
    screenshot("mkdir-waiting-light");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot("mkdir-waiting-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
    let window = h.window.operations().test_progress_window().unwrap();
    let controllers = window.observe_controllers();
    let escaped = (0..controllers.n_items())
        .filter_map(|index| {
            controllers
                .item(index)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .any(|keys| {
            keys.emit_by_name::<bool>(
                "key-pressed",
                &[
                    &gtk::gdk::Key::Escape,
                    &0_u32,
                    &gtk::gdk::ModifierType::empty(),
                ],
            )
        });
    assert!(escaped, "Escape was not taken");
    h.wait("the job ended", &|| {
        h.window.operations().test_job_ids().is_empty()
            && h.window.operations().test_progress_window().is_none()
    });
}
