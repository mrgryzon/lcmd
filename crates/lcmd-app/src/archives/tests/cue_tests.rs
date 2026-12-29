//! GUI test of CD images (a CUE sheet with a BIN track file): Enter opens the
//! sheet like a folder with a folder for the data track and a WAV file for the
//! audio track, the panel shows the sheet's title as the volume label, writing
//! commands are refused, and F5 copies the audio track and a file of the data
//! track out with the same content. Ignored: run in its own process on an
//! isolated X11 display.
#![allow(
    clippy::unused_self,
    clippy::duplicate_mod,
    clippy::cast_possible_truncation,
    dead_code
)]

#[path = "../../../../lcmd-formats/tests/support/cue_builder.rs"]
mod cue_builder;
#[path = "../../../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

const GUIDE: &[u8] = b"The guide inside the data track.\n";
const AUDIO_SECTORS: usize = 30;

struct Harness {
    window: LcmdWindow,
    image: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        let iso = iso_builder::IsoBuilder::new("Game data")
            .file("readme.txt", b"readme")
            .file("docs/guide.txt", GUIDE)
            .build()
            .bytes;
        let mut bin = cue_builder::raw_sectors(&iso, 1);
        let data_sectors = bin.len() / cue_builder::RAW;
        bin.extend_from_slice(&cue_builder::sine(AUDIO_SECTORS, 0, false));
        std::fs::write(left.join("game.bin"), &bin).unwrap();
        let image = left.join("game.cue");
        std::fs::write(
            &image,
            format!(
                "TITLE \"Game\"\r\nFILE \"game.bin\" BINARY\r\n  TRACK 01 MODE1/2352\r\n    \
                 INDEX 01 00:00:00\r\n  TRACK 02 AUDIO\r\n    INDEX 01 00:{:02}:{:02}\r\n",
                data_sectors / 75,
                data_sectors % 75
            ),
        )
        .unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            image,
            right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("left listing", &|| {
            harness
                .window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "game.cue")
        });
        harness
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

    /// Real XTEST keys.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn at(&self, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(&self.image)),
            inner: ArchivePath(inner.into()),
        }
    }

    fn loaded(&self, location: &Location) -> bool {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.location == *location && matches!(tab.load, LoadState::Loaded { .. })
    }

    /// Puts the cursor of the left panel on the row called `name`.
    fn select(&self, name: &str) {
        let panel = self.window.panel(Side::Left);
        self.wait(name, &|| {
            (0..panel.selection().n_items()).any(|index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        });
        let row = (0..panel.selection().n_items())
            .find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
            .unwrap();
        panel.selection().set_selected(row);
        Self::pump(Duration::from_millis(100));
    }

    fn enabled(&self, action: &str) -> bool {
        self.window
            .lookup_action(action)
            .unwrap_or_else(|| panic!("no action {action}"))
            .is_enabled()
    }
}

impl Harness {
    /// F5 on the row `name` of the left panel, confirmed: waits for the copy in
    /// the right panel to hold `expected`.
    fn copy_out(&self, name: &str, expected: &[u8]) {
        self.select(name);
        self.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(200));
        self.press(&["F5"]);
        self.wait("copy dialog", &|| self.window.operations().test_has_form());
        Self::pump(Duration::from_millis(500));
        self.press(&["Return"]);
        let copied = self.right.join(name);
        self.wait(name, &|| {
            std::fs::read(&copied).is_ok_and(|data| data == expected)
        });
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cue_sheets_open_like_folders_and_f5_copies_files_and_tracks_out() {
    let harness = Harness::new("cuecopy");
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("game.cue");
    // Enter on a .cue opens it like a folder: one entry per track.
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let mut names: Vec<String> = harness
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["Track 01", "Track 02.wav"]);
    harness.wait("volume label", &|| {
        harness.window.panel(Side::Left).space_info() == "Volume label: Game"
    });
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside a CUE image");
    }
    assert!(harness.enabled("copy"));

    // F5 copies the audio track out as a WAV file.
    let mut wav = Vec::new();
    let pcm = cue_builder::sine(AUDIO_SECTORS, 0, false);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&[16, 0, 0, 0, 1, 0, 2, 0]);
    wav.extend_from_slice(&44_100_u32.to_le_bytes());
    wav.extend_from_slice(&176_400_u32.to_le_bytes());
    wav.extend_from_slice(&[4, 0, 16, 0]);
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    harness.copy_out("Track 02.wav", &wav);

    // Enter the data track and a folder in it; F5 copies a file out.
    harness.select("Track 01");
    harness.window.activate_selected();
    harness.wait("data track", &|| harness.loaded(&harness.at("Track 01")));
    harness.select("docs");
    harness.window.activate_selected();
    harness.wait("docs folder", &|| {
        harness.loaded(&harness.at("Track 01/docs"))
    });
    harness.copy_out("guide.txt", GUIDE);
}
