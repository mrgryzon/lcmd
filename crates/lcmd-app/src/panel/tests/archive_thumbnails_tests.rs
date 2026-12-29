//! GUI tests of thumbnails inside archives and disk images: in the Thumbnails view
//! an image in a floppy image gets a real thumbnail, kept in lcmd's own cache (never
//! the shared freedesktop one); an encrypted ZIP member keeps its icon without a
//! password prompt and without anything written to disk; `archives.thumbnails`
//! switches it off. Ignored: run each in its own process on an isolated X11 display.
#![allow(clippy::unused_self, dead_code)]

#[path = "../../../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

fn png(width: i32, height: i32, color: u32) -> Vec<u8> {
    let pixbuf =
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, width, height)
            .unwrap();
    pixbuf.fill(color);
    pixbuf.save_to_bufferv("png", &[]).unwrap()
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

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// The left panel shows the inside of `image` (built by `build` into the
    /// working directory) in the Thumbnails view.
    fn new(id: &str, build: &dyn Fn(&Path) -> Option<PathBuf>) -> Option<Self> {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let work = directory.join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let image = build(&work)?;
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let inside = Location::Archive {
            container: Box::new(Location::local(&image)),
            inner: ArchivePath(PathBuf::new()),
        };
        let window = LcmdWindow::new(
            &app,
            AppState::new(inside, Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        wait("window mapped", &|| window.is_mapped());
        window.dispatch(Msg::SetViewMode("thumbnails".into()));
        pump(Duration::from_millis(500));
        let harness = Self {
            window,
            directory,
            _app: app,
        };
        wait("listing", &|| {
            harness
                .window
                .state_snapshot()
                .panel(Side::Left)
                .active_tab()
                .visible_entries()
                .any(|entry| entry.name.to_string_lossy().ends_with(".png"))
        });
        Some(harness)
    }

    /// How many tiles of the left panel show a real thumbnail (a texture, not a
    /// themed icon).
    fn thumbnails(&self) -> usize {
        let panel = self.window.panel(Side::Left);
        let mut all = Vec::new();
        collect(panel.grid().upcast_ref(), &mut all);
        all.iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Image>())
            .filter(|image| {
                image
                    .paintable()
                    .is_some_and(|paintable| paintable.is::<gtk::gdk::Texture>())
            })
            .count()
    }

    /// The thumbnails in lcmd's own cache that belong to this test, as
    /// (pseudo-URI, file mode).
    fn cached(&self) -> Vec<(String, u32)> {
        let root = glib::user_cache_dir()
            .join("lcmd")
            .join("thumbnails")
            .join("normal");
        let Ok(entries) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file(entry.path()).ok()?;
                let uri = pixbuf.option("tEXt::Thumb::URI")?.to_string();
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    entry.metadata().ok()?.permissions().mode() & 0o777
                };
                #[cfg(not(unix))]
                let mode = 0o600;
                uri.contains(self.directory.to_str()?)
                    .then_some((uri, mode))
            })
            .collect()
    }

    /// Saves light and dark screenshots into `LCMD_SHOT_DIR` (nothing when unset).
    fn screenshots(&self, name: &str) {
        let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
            return;
        };
        for (scheme, suffix) in [
            (libadwaita::ColorScheme::ForceLight, "light"),
            (libadwaita::ColorScheme::ForceDark, "dark"),
        ] {
            libadwaita::StyleManager::default().set_color_scheme(scheme);
            pump(Duration::from_millis(600));
            crate::devtools::window_texture(&self.window)
                .expect("window texture")
                .save_to_png(Path::new(&dir).join(format!("{name}-{suffix}.png")))
                .expect("PNG");
        }
    }

    fn password_dialog_open(&self) -> bool {
        self.window
            .visible_dialog()
            .is_some_and(|dialog| dialog.widget_name() == "archive-password-dialog")
    }
}

#[allow(clippy::unnecessary_wraps)]
fn floppy(work: &Path) -> Option<PathBuf> {
    let image = work.join("photos.img");
    std::fs::write(
        &image,
        fat_builder::FatBuilder::floppy()
            .label("PHOTOS")
            .file("Holiday photo.png", &png(256, 128, 0x3366_ccff))
            .file("Sunset.png", &png(200, 150, 0xe661_00ff))
            .file("Forest.png", &png(128, 192, 0x2ec2_7eff))
            .file("Notes.txt", b"not an image")
            .build()
            .bytes,
    )
    .unwrap();
    Some(image)
}

fn encrypted_zip(work: &Path) -> Option<PathBuf> {
    let source = work.join("source");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("secret.png"), png(64, 64, 0x3366_ccff)).unwrap();
    let zip = work.join("secret.zip");
    let status = std::process::Command::new("7z")
        .current_dir(&source)
        .args(["a", "-tzip", "-mem=AES256", "-pright"])
        .arg(&zip)
        .arg("secret.png")
        .stdout(std::process::Stdio::null())
        .status()
        .ok()?;
    if !status.success() {
        eprintln!("skipped: 7-Zip is not installed");
        return None;
    }
    Some(zip)
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn images_in_a_disk_image_get_thumbnails_in_lcmd_own_cache() {
    let harness = Harness::new("archthumbs", &floppy).unwrap();
    wait("thumbnails", &|| harness.thumbnails() == 3);
    assert_eq!(harness.thumbnails(), 3, "only the PNGs get thumbnails");
    let cached = harness.cached();
    assert_eq!(cached.len(), 3, "{cached:?}");
    assert!(
        cached
            .iter()
            .all(|(uri, mode)| uri.starts_with("lcmd-archive:") && *mode == 0o600)
    );
    harness.screenshots("archive-thumbnails");
    // Nothing of it in the shared freedesktop cache.
    let shared = glib::user_cache_dir().join("thumbnails").join("normal");
    assert!(
        std::fs::read_dir(shared).map_or(true, |mut entries| entries.next().is_none()),
        "the shared cache stays empty"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn encrypted_members_keep_their_icon_without_a_prompt() {
    let Some(harness) = Harness::new("archthumbsenc", &encrypted_zip) else {
        return;
    };
    pump(Duration::from_secs(3));
    assert_eq!(harness.thumbnails(), 0);
    assert!(!harness.password_dialog_open());
    assert!(harness.cached().is_empty(), "nothing written to disk");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn thumbnails_in_archives_follow_the_setting() {
    let harness = Harness::new("archthumbsoff", &floppy).unwrap();
    wait("thumbnails", &|| harness.thumbnails() == 3);
    // Switch it off in Preferences.
    let (close, root) = crate::settings::test_open_archives(&harness.window);
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<libadwaita::SwitchRow>())
        .find(|row| row.title() == "Thumbnails inside archives and disk images")
        .expect("the setting row")
        .clone();
    assert!(row.is_active());
    row.set_active(false);
    pump(Duration::from_millis(300));
    assert!(!harness.window.config_snapshot().archives.thumbnails);
    close();
    pump(Duration::from_millis(300));
    // A view shown from now on has no thumbnails: switch the view mode back and forth.
    harness.window.dispatch(Msg::SetViewMode("full".into()));
    pump(Duration::from_millis(300));
    harness
        .window
        .dispatch(Msg::SetViewMode("thumbnails".into()));
    pump(Duration::from_secs(2));
    assert_eq!(harness.thumbnails(), 0);
}
