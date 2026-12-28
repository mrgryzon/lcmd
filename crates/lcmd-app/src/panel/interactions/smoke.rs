use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{Location, Side};
use libadwaita as adw;

use super::drops::{DropKeys, DroppedFiles};
use crate::window::LcmdWindow;

#[cfg(unix)]
use super::descendants;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[derive(Default)]
pub struct Smoke {
    stage: u8,
    target: Option<PathBuf>,
    first: Option<PathBuf>,
    second: Option<PathBuf>,
    copy_source: Option<PathBuf>,
    move_source: Option<PathBuf>,
    cut_source: Option<PathBuf>,
    size_directory: Option<PathBuf>,
    setup: Option<mpsc::Receiver<Result<(), String>>>,
    clipboard_verified: Rc<std::cell::Cell<bool>>,
    clipboard_uri_verified: Rc<std::cell::Cell<bool>>,
    property_ticks: u16,
}

impl Smoke {
    pub fn stage(&self) -> u8 {
        self.stage
    }

    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => self.setup_fixtures(window),
            1 => self.test_clipboard(window),
            2 => self.verify_paste_and_drop(window),
            3 => self.test_properties(window),
            4 => self.test_attributes(window),
            5 => self.verify_attributes(window),
            6 => self.cleanup(window),
            _ => Ok(false),
        }
    }

    pub(super) fn setup_fixtures(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        let Location::Local(source) = window.location(Side::Left) else {
            return Err("interactions smoke requires local directories".into());
        };
        let Location::Local(target) = window.location(Side::Right) else {
            return Err("interactions smoke requires local directories".into());
        };
        if source == target {
            return Err("interactions smoke requires distinct panel locations".into());
        }
        let prefix = format!("lcmd-step11-{}", std::process::id());
        let first = source.join(format!("{prefix}-clipboard.txt"));
        let second = source.join(format!("{prefix}-drop.txt"));
        let copy_source = source.join(format!("{prefix}-copy-drop.txt"));
        let move_source = source.join(format!("{prefix}-move-drop.txt"));
        let cut_source = source.join(format!("{prefix}-clipboard-cut.txt"));
        let size_directory = source.join(format!("{prefix}-many"));
        let (sender, receiver) = mpsc::channel();
        let first_for_setup = first.clone();
        let second_for_setup = second.clone();
        let copy_for_setup = copy_source.clone();
        let move_for_setup = move_source.clone();
        let cut_for_setup = cut_source.clone();
        let size_for_setup = size_directory.clone();
        let file_count = std::env::var("LCMD_INTERACTION_SMOKE_FILES")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(10_000);
        std::thread::spawn(move || {
            let result = (|| {
                std::fs::write(&first_for_setup, b"clipboard smoke").map_err(|e| e.to_string())?;
                std::fs::write(&second_for_setup, b"drag smoke").map_err(|e| e.to_string())?;
                std::fs::write(&copy_for_setup, b"copy drop smoke").map_err(|e| e.to_string())?;
                std::fs::write(&move_for_setup, b"move drop smoke").map_err(|e| e.to_string())?;
                std::fs::write(&cut_for_setup, b"clipboard cut smoke")
                    .map_err(|e| e.to_string())?;
                std::fs::create_dir_all(&size_for_setup).map_err(|e| e.to_string())?;
                for index in 0..file_count {
                    std::fs::write(size_for_setup.join(format!("size-item-{index:05}")), b"x")
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            })();
            let _ = sender.send(result);
        });
        self.target = Some(target);
        self.first = Some(first);
        self.second = Some(second);
        self.copy_source = Some(copy_source);
        self.move_source = Some(move_source);
        self.cut_source = Some(cut_source);
        self.size_directory = Some(size_directory);
        self.setup = Some(receiver);
        self.stage = 1;
        Ok(false)
    }

    pub(super) fn test_clipboard(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        if let Some(receiver) = self.setup.as_ref() {
            match receiver.try_recv() {
                Ok(result) => result?,
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("interactions smoke fixture setup stopped".into());
                }
            }
            self.setup = None;
            window.dispatch(lcmd_core::Msg::Refresh);
            return Ok(false);
        }
        let first = self.first.as_ref().ok_or("clipboard fixture missing")?;
        if !window
            .panel(Side::Left)
            .select_location(&Location::local(first))
        {
            window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
            window.dispatch(lcmd_core::Msg::Refresh);
            return Ok(false);
        }
        window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        window.interactions().activate("clipboard-copy");
        let Some(display) = gtk::gdk::Display::default() else {
            return Err("clipboard unavailable in UI smoke".into());
        };
        let formats = display.clipboard().formats();
        if !formats.contain_mime_type("text/uri-list")
            || !formats.contains_type(gtk::gdk::FileList::static_type())
        {
            return Err("clipboard does not expose file URIs and FileList".into());
        }
        let verified = self.clipboard_verified.clone();
        let expected = first.clone();
        display.clipboard().read_value_async(
            gtk::gdk::FileList::static_type(),
            glib::Priority::DEFAULT,
            None::<&gio::Cancellable>,
            move |result| {
                let matches = result
                    .ok()
                    .and_then(|value| value.get::<gtk::gdk::FileList>().ok())
                    .is_some_and(|files| {
                        files
                            .files()
                            .iter()
                            .any(|file| file.path().as_ref() == Some(&expected))
                    });
                verified.set(matches);
            },
        );
        let uri_verified = self.clipboard_uri_verified.clone();
        let expected_uri = gio::File::for_path(first).uri();
        display.clipboard().read_async(
            &["text/uri-list"],
            glib::Priority::DEFAULT,
            None::<&gio::Cancellable>,
            move |result| {
                let Ok((stream, _)) = result else {
                    return;
                };
                stream.read_bytes_async(
                    1024 * 1024,
                    glib::Priority::DEFAULT,
                    None::<&gio::Cancellable>,
                    move |result| {
                        let matches = result.is_ok_and(|bytes| {
                            String::from_utf8_lossy(bytes.as_ref())
                                .lines()
                                .any(|line| line.trim() == expected_uri.as_str())
                        });
                        uri_verified.set(matches);
                    },
                );
            },
        );
        window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
        window.interactions().activate("clipboard-paste");
        self.stage = 2;
        Ok(false)
    }

    pub(super) fn verify_paste_and_drop(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        let target = self.target.as_ref().ok_or("target directory missing")?;
        let first = self.first.as_ref().ok_or("clipboard fixture missing")?;
        let pasted = target.join(first.file_name().ok_or("clipboard filename missing")?);
        if !self.clipboard_verified.get() || !self.clipboard_uri_verified.get() || !pasted.exists()
        {
            return Ok(false);
        }
        if std::fs::read(&pasted).map_err(|e| e.to_string())? != b"clipboard smoke" {
            return Err("Ctrl+C/Ctrl+V did not create an intact copy".into());
        }
        std::fs::remove_file(pasted).map_err(|e| e.to_string())?;
        let cut_source = self.cut_source.as_ref().ok_or("cut fixture missing")?;
        if !window
            .panel(Side::Left)
            .select_location(&Location::local(cut_source))
        {
            window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
            window.dispatch(lcmd_core::Msg::Refresh);
            return Ok(false);
        }
        window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        window.interactions().activate("clipboard-cut");
        let Some(display) = gtk::gdk::Display::default() else {
            return Err("clipboard unavailable in UI smoke".into());
        };
        let formats = display.clipboard().formats();
        if !formats.contain_mime_type("x-special/gnome-copied-files")
            || !formats.contain_mime_type("text/uri-list")
            || !formats.contains_type(gtk::gdk::FileList::static_type())
        {
            return Err("cut clipboard does not expose GNOME, URI, and FileList formats".into());
        }
        window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
        window.interactions().activate("clipboard-paste");
        let second = self.second.as_ref().ok_or("drop fixture missing")?;
        let drop = |path: &PathBuf, modifiers| {
            window.interactions().drop_files(
                Side::Right,
                DroppedFiles::Local(vec![path.clone()]),
                DropKeys::pressed(modifiers),
            );
        };
        drop(second, gtk::gdk::ModifierType::empty());
        let copy_source = self
            .copy_source
            .as_ref()
            .ok_or("copy drop fixture missing")?;
        drop(copy_source, gtk::gdk::ModifierType::CONTROL_MASK);
        let move_source = self
            .move_source
            .as_ref()
            .ok_or("move drop fixture missing")?;
        drop(move_source, gtk::gdk::ModifierType::SHIFT_MASK);
        self.stage = 3;
        Ok(false)
    }

    pub(super) fn test_properties(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        let target = self.target.as_ref().ok_or("target directory missing")?;
        let second = self.second.as_ref().ok_or("drop fixture missing")?;
        let dropped = target.join(second.file_name().ok_or("drop filename missing")?);
        if !dropped.exists() || second.exists() {
            return Ok(false);
        }
        let copy_source = self
            .copy_source
            .as_ref()
            .ok_or("copy drop fixture missing")?;
        let copied = target.join(
            copy_source
                .file_name()
                .ok_or("copy drop filename missing")?,
        );
        let move_source = self
            .move_source
            .as_ref()
            .ok_or("move drop fixture missing")?;
        let moved = target.join(
            move_source
                .file_name()
                .ok_or("move drop filename missing")?,
        );
        if !copied.exists()
            || !copy_source.exists()
            || !moved.exists()
            || move_source.exists()
            || std::fs::read(&copied).map_err(|e| e.to_string())? != b"copy drop smoke"
            || std::fs::read(&moved).map_err(|e| e.to_string())? != b"move drop smoke"
        {
            return Ok(false);
        }
        let cut_source = self.cut_source.as_ref().ok_or("cut fixture missing")?;
        let cut_target = target.join(
            cut_source
                .file_name()
                .ok_or("cut clipboard filename missing")?,
        );
        if !cut_target.exists()
            || cut_source.exists()
            || std::fs::read(&cut_target).map_err(|e| e.to_string())? != b"clipboard cut smoke"
        {
            return Ok(false);
        }
        let size_directory = self.size_directory.as_ref().ok_or("size fixture missing")?;
        let entry = window
            .panel(Side::Left)
            .entries()
            .into_iter()
            .find(|entry| entry.location == Location::local(size_directory));
        let Some(entry) = entry else {
            window.dispatch(lcmd_core::Msg::Refresh);
            return Ok(false);
        };
        window.select_entry(Side::Left, &entry);
        let started = std::time::Instant::now();
        window
            .interactions()
            .open_properties(crate::properties::Page::General);
        if started.elapsed() > Duration::from_millis(250) {
            return Err("opening 10k-file Properties blocked the UI".into());
        }
        self.stage = 4;
        Ok(false)
    }

    #[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
    pub(super) fn test_attributes(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        self.property_ticks += 1;
        if self.property_ticks < 3 {
            return Ok(false);
        }
        if let Some(dialog) = adw::prelude::AdwApplicationWindowExt::visible_dialog(window) {
            adw::prelude::AdwDialogExt::force_close(&dialog);
        }
        #[cfg(unix)]
        self.test_unix_attributes(window)?;
        self.stage = 5;
        Ok(false)
    }

    /// Opens the editor on a file, clears its write bits and applies; the
    /// job's result is checked by the next stage.
    #[cfg(unix)]
    pub(super) fn test_unix_attributes(&mut self, window: &LcmdWindow) -> Result<(), String> {
        let first = self.first.as_ref().ok_or("attribute fixture missing")?;
        let entry = window
            .panel(Side::Left)
            .entries()
            .into_iter()
            .find(|entry| entry.location == Location::local(first))
            .ok_or("permission fixture disappeared")?;
        std::fs::set_permissions(first, std::fs::Permissions::from_mode(0o644))
            .map_err(|error| error.to_string())?;
        window.select_entry(Side::Left, &entry);
        self.property_ticks = 0;
        window
            .interactions()
            .open_properties(crate::properties::Page::Permissions);
        let dialog = adw::prelude::AdwApplicationWindowExt::visible_dialog(window)
            .ok_or("Properties editor did not open")?;
        let named = |name: &str| {
            descendants(&dialog)
                .into_iter()
                .find(|widget| widget.widget_name() == name)
        };
        for name in [
            "properties-bit-0200",
            "properties-bit-0020",
            "properties-bit-0002",
        ] {
            let check = named(name)
                .and_then(|widget| widget.downcast::<gtk::CheckButton>().ok())
                .ok_or("permission checkboxes missing")?;
            check.set_active(false);
        }
        let apply = named("properties-apply")
            .and_then(|widget| widget.downcast::<gtk::Button>().ok())
            .ok_or("Apply button missing")?;
        apply.emit_clicked();
        self.stage = 5;
        Ok(())
    }

    /// The change job runs in the background: waits for the new mode.
    #[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
    pub(super) fn verify_attributes(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        #[cfg(unix)]
        {
            let first = self.first.as_ref().ok_or("attribute fixture missing")?;
            let mode = std::fs::metadata(first)
                .map_err(|e| e.to_string())?
                .permissions()
                .mode();
            if mode & 0o222 != 0 {
                self.property_ticks += 1;
                if self.property_ticks > 300 {
                    return Err(format!(
                        "Change attributes did not update Unix permissions: {mode:o}"
                    ));
                }
                return Ok(false);
            }
        }
        let _ = window;
        self.stage = 6;
        Ok(false)
    }

    pub(super) fn cleanup(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        for path in [
            self.first.as_ref(),
            self.second.as_ref(),
            self.copy_source.as_ref(),
            self.move_source.as_ref(),
            self.cut_source.as_ref(),
            self.size_directory.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if path.is_dir() {
                std::fs::remove_dir_all(path).map_err(|e| e.to_string())?;
            } else if path.exists() {
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
            }
        }
        let target = self.target.as_ref().ok_or("target directory missing")?;
        for source in [
            self.first.as_ref(),
            self.second.as_ref(),
            self.copy_source.as_ref(),
            self.move_source.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(name) = source.file_name() {
                let copied = target.join(name);
                if copied.exists() {
                    std::fs::remove_file(copied).map_err(|e| e.to_string())?;
                }
            }
        }
        window.dispatch(lcmd_core::Msg::Refresh);
        Ok(true)
    }
}

impl Drop for Smoke {
    fn drop(&mut self) {
        for path in [
            self.first.as_ref(),
            self.second.as_ref(),
            self.copy_source.as_ref(),
            self.move_source.as_ref(),
            self.cut_source.as_ref(),
            self.size_directory.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(path);
            } else {
                let _ = std::fs::remove_file(path);
            }
        }
        if let Some(target) = &self.target {
            for source in [
                self.first.as_ref(),
                self.second.as_ref(),
                self.copy_source.as_ref(),
                self.move_source.as_ref(),
                self.cut_source.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(name) = source.file_name() {
                    let _ = std::fs::remove_file(target.join(name));
                }
            }
        }
    }
}
