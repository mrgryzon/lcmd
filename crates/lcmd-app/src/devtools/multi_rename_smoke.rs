use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side};

use crate::window::LcmdWindow;

#[derive(Default)]
pub(crate) struct Smoke {
    stage: u8,
    files: Vec<(PathBuf, Vec<u8>)>,
    ready: Option<Instant>,
    /// The file the collision check created; removed when the scenario ends.
    occupied: Option<PathBuf>,
}

impl Smoke {
    fn check_files(&self, renamed: bool) -> Result<(), String> {
        for (index, (original, contents)) in self.files.iter().enumerate() {
            let target = original.with_file_name(format!("smoke_{:03}.txt", index + 1));
            let (present, absent) = if renamed {
                (&target, original)
            } else {
                (original, &target)
            };
            if absent.exists()
                || std::fs::read(present).map_err(|error| error.to_string())? != *contents
            {
                return Err(format!(
                    "Wrong rename/undo result for {}",
                    original.display()
                ));
            }
        }
        Ok(())
    }

    /// One step of the scenario. A finished scenario (passed or failed) removes
    /// the file its collision check left in the fixture folder.
    pub(crate) fn step(
        &mut self,
        window: &LcmdWindow,
        screenshot: Option<&Path>,
    ) -> Result<bool, String> {
        let result = self.run_step(window, screenshot);
        if !matches!(result, Ok(false))
            && let Some(occupied) = self.occupied.take()
        {
            let _ = std::fs::remove_file(occupied);
        }
        result
    }

    #[allow(clippy::too_many_lines)]
    fn run_step(&mut self, window: &LcmdWindow, screenshot: Option<&Path>) -> Result<bool, String> {
        if self.stage == 0 {
            let state = window.state_snapshot();
            let entries = &state.panel(Side::Left).active_tab().listing.entries;
            window.dispatch(Msg::SwitchActiveTo(Side::Left));
            for index in 1..=5 {
                let name = format!("source_{index}.txt");
                let entry = entries
                    .iter()
                    .find(|entry| entry.name == name.as_str())
                    .ok_or_else(|| format!("Multi-rename smoke requires fixture {name}"))?;
                let Location::Local(path) = &entry.location else {
                    return Err("Multi-rename smoke requires local fixtures".into());
                };
                self.files.push((
                    path.clone(),
                    std::fs::read(path).map_err(|error| error.to_string())?,
                ));
                window.dispatch(Msg::ToggleMarkEntry(entry.key()));
            }
            window.operations().multi_rename();
            self.stage = 1;
            return Ok(false);
        }
        // Inline by default (a page of the main window), else a window.
        let dialog =
            if crate::window::inline_host::content(window, crate::tools::multi_rename::PAGE_ID)
                .is_some()
            {
                window.clone().upcast::<gtk::Window>()
            } else {
                gtk::Window::list_toplevels()
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
                    .find(|dialog| dialog.title().as_deref() == Some("Multi-rename"))
                    .ok_or("Multi-rename dialog did not open")?
            };
        let tool = crate::tools::multi_rename::current().ok_or("Multi-rename did not open")?;
        let rename = tool.widget::<gtk::Button>("rename");
        let undo = tool.widget::<gtk::Button>("undo");
        let mask = tool.widget::<gtk::Entry>("name_mask");
        let status = tool.widget::<gtk::Label>("status");
        match self.stage {
            1 => {
                mask.set_text("smoke_[C]");
                tool.flush();
                let expected = (1..=5)
                    .map(|index| {
                        (
                            format!("source_{index}.txt"),
                            format!("smoke_{index:03}.txt"),
                            "Will be renamed".to_owned(),
                        )
                    })
                    .collect::<Vec<_>>();
                let actual = tool.preview();
                if actual != expected || !rename.is_sensitive() || undo.is_sensitive() {
                    return Err(format!(
                        "Invalid five-file preview or button state: {actual:?}"
                    ));
                }
                eprintln!("multi-rename-smoke: preview verified 001..005; Rename enabled");
                self.ready = Some(Instant::now());
                self.stage = 2;
            }
            2 => {
                if self
                    .ready
                    .is_some_and(|time| time.elapsed() < Duration::from_millis(350))
                {
                    return Ok(false);
                }
                if let Some(output) = screenshot {
                    let texture = crate::devtools::window_texture(&dialog)
                        .ok_or("Multi-rename dialog has no rendered screenshot")?;
                    texture
                        .save_to_png(output)
                        .map_err(|error| error.to_string())?;
                    eprintln!("multi-rename-smoke: screenshot {}", output.display());
                }
                rename.emit_clicked();
                self.stage = 3;
            }
            3 => {
                if tool.is_busy() {
                    return Ok(false);
                }
                self.check_files(true)?;
                if !undo.is_sensitive() || !status.text().starts_with("Renamed 5 items") {
                    return Err("Rename did not complete or enable Undo".into());
                }
                eprintln!(
                    "multi-rename-smoke: clicked Rename; five real files and contents verified"
                );
                undo.emit_clicked();
                self.stage = 4;
            }
            4 => {
                if tool.is_busy() {
                    return Ok(false);
                }
                self.check_files(false)?;
                if undo.is_sensitive() {
                    return Err("Undo remained enabled after restoring originals".into());
                }
                eprintln!("multi-rename-smoke: clicked Undo; five originals and contents restored");
                let occupied = self.files[0].0.with_file_name("smoke_003.txt");
                std::fs::write(&occupied, b"collision").map_err(|error| error.to_string())?;
                self.occupied = Some(occupied.clone());
                mask.set_text("[N]");
                mask.set_text("smoke_[C]");
                tool.flush();
                let actual = tool.preview();
                if rename.is_sensitive()
                    || actual
                        .iter()
                        .filter(|(_, _, status)| {
                            status == "A file or folder with the new name already exists"
                        })
                        .count()
                        != 1
                    || status.text() != "5 items · 4 will be renamed · 1 problem"
                {
                    return Err(format!(
                        "Collision did not mark one error and disable Rename: {actual:?}"
                    ));
                }
                for (path, contents) in &self.files {
                    if std::fs::read(path).map_err(|error| error.to_string())? != *contents {
                        return Err("Collision validation changed an original".into());
                    }
                }
                if std::fs::read(&occupied).map_err(|error| error.to_string())? != b"collision" {
                    return Err("Collision validation changed the occupied destination".into());
                }
                eprintln!(
                    "multi-rename-smoke: destination collision marked error; Rename disabled; passed"
                );
                return Ok(true);
            }
            _ => return Err("Invalid multi-rename smoke stage".into()),
        }
        Ok(false)
    }
}
