use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{JobEvent, JobPhase, JobProgress, Location, Side};
use libadwaita as adw;

use super::{LcmdWindow, StartGate, click, contains, descendants, select};

impl super::Operations {
    /// Whether no job runs or waits (developer scenarios).
    pub(crate) fn jobs_idle(&self) -> bool {
        self.jobs.borrow().is_empty()
    }
}

#[derive(Default)]
pub struct Smoke {
    stage: u8,
}

#[derive(Default)]
pub struct ScreenshotScenario {
    stage: u8,
    closed_at: Option<Instant>,
    injected: bool,
    pub background: Option<gtk::gdk::Texture>,
    pub progress: Option<gtk::gdk::Texture>,
}

impl ScreenshotScenario {
    /// The `trash` and `empty-trash` scenarios: put the files of the left folder
    /// into the trash (use an isolated `XDG_DATA_HOME` on the same file system),
    /// show the trash, and for `empty-trash` ask to empty it.
    fn trash_step(&mut self, window: &LcmdWindow, scenario: &str) -> Result<bool, String> {
        use lcmd_core::PlatformServices;
        use lcmd_core::platform::BasicPlatform;
        if self.stage == 0 {
            lcmd_gio::trash::prefer_system_trash();
            let Location::Local(dir) = window.location(Side::Left) else {
                return Err("local source required".into());
            };
            let mut items: Vec<_> = std::fs::read_dir(&dir)
                .map_err(|error| error.to_string())?
                .flatten()
                .map(|entry| Location::local(entry.path()))
                .collect();
            items.truncate(6);
            BasicPlatform
                .trash(&items)
                .map_err(|error| error.to_string())?;
            window.dispatch(lcmd_core::Msg::Navigate(lcmd_core::trash::root()));
            self.stage = 1;
            return Ok(false);
        }
        if self.stage == 1 {
            if window.location(Side::Left) != lcmd_core::trash::root() || window.is_loading() {
                return Ok(false);
            }
            if scenario == "trash" {
                return Ok(true);
            }
            window.operations().empty_trash();
            self.stage = 2;
        }
        Ok(window.operations().test_alert().is_some())
    }

    #[allow(clippy::too_many_lines)]
    pub fn step(&mut self, window: &LcmdWindow, scenario: &str) -> Result<bool, String> {
        let ops = window.operations();
        if matches!(scenario, "trash" | "empty-trash") {
            return self.trash_step(window, scenario);
        }
        if self.stage == 0 {
            let Location::Local(source) = window.location(Side::Left) else {
                return Err("local source required".into());
            };
            // The file to copy; set `LCMD_SCREENSHOT_FILE` to take the
            // published screenshots from a demo directory.
            let name = std::env::var("LCMD_SCREENSHOT_FILE")
                .unwrap_or_else(|_| "operation-smoke.txt".to_owned());
            if !select(window, Side::Left, &source.join(name)) {
                return Ok(false);
            }
            window.dispatch(lcmd_core::Msg::ToggleMark);
            if scenario == "delete-dialog" {
                // Nothing is deleted: the screenshot shows the question.
                gio::prelude::ActionGroupExt::activate_action(window, "delete", None);
                self.stage = 1;
                return Ok(ops.alert.upgrade().is_some());
            }
            gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
            self.stage = 1;
            if scenario == "copy-dialog" {
                return Ok(true);
            }
            if scenario == "copy-dialog-mask-error" {
                // A mask whose folder does not exist: the field shows the error.
                let form = ops.form.upgrade().ok_or("copy dialog missing")?;
                descendants(&form)
                    .into_iter()
                    .find_map(|w| {
                        w.downcast::<gtk::Entry>()
                            .ok()
                            .filter(|entry| entry.widget_name() == "transfer-target")
                    })
                    .ok_or("target field missing")?
                    .set_text("/no/such/folder/*.bak");
                return Ok(true);
            }
            let form = ops.form.upgrade().ok_or("copy dialog missing")?;
            let hold = !matches!(scenario, "conflict-dialog" | "toast-show");
            if hold {
                // The fixture is a few bytes: left alone, the job is copied and
                // committed before Pause can reach it. Hold it at its start
                // until Pause has been applied through the real progress window.
                *ops.start_gate.borrow_mut() = Some(StartGate::default());
            }
            click(&descendants(&form), "Copy")?;
            if scenario == "toast-show" {
                // Let the job finish; the toast is captured once it is up.
                self.stage = 5;
                return Ok(false);
            }
            if hold {
                let gate = ops.start_gate.borrow_mut().take();
                if ops.jobs.borrow().is_empty() {
                    return Err("job missing".into());
                }
                let progress = ops.progress.borrow().as_ref().map(|(_, w)| w.clone());
                let progress = progress.ok_or("progress window missing")?;
                click(&descendants(&progress), "Pause")?;
                if let Some(gate) = gate {
                    // The job now stops at its next pause checkpoint.
                    gate.open();
                }
                if scenario == "jobs-popover" {
                    ops.close_progress();
                    self.stage = 2;
                    self.closed_at = Some(std::time::Instant::now());
                    return Ok(false);
                }
                if matches!(scenario, "progress-dialog" | "progress-finishing") {
                    self.stage = 4;
                    self.closed_at = Some(std::time::Instant::now());
                    return Ok(false);
                }
            }
            return Ok(scenario != "conflict-dialog");
        }
        if self.stage == 2 {
            if self
                .closed_at
                .is_some_and(|time| time.elapsed() < Duration::from_millis(350))
            {
                return Ok(false);
            }
            self.background = crate::devtools::window_texture(window);
            if self.background.is_none() {
                return Err("could not capture window".into());
            }
            window.operation_widgets().1.popup();
            self.stage = 3;
        }
        if self.stage == 4 {
            if self
                .closed_at
                .is_some_and(|time| time.elapsed() < Duration::from_millis(350))
            {
                return Ok(false);
            }
            if scenario == "progress-finishing" && !self.injected {
                // Stand-in for a destination that is slow to commit: report the
                // Finishing phase the way a copy does, without any real delay.
                let id = ops.progress.borrow().as_ref().map(|(id, _)| *id);
                if let Some(id) = id {
                    let target = match window.location(Side::Right) {
                        Location::Local(dir) => Location::local(dir.join("big.iso")),
                        other => other,
                    };
                    let mut progress = JobProgress {
                        files_done: 0,
                        files_total: 1,
                        bytes_done: 4_000_000_000,
                        bytes_total: 4_000_000_000,
                        current_bytes_done: 4_000_000_000,
                        current_bytes_total: 4_000_000_000,
                        phase: JobPhase::Finishing,
                        phase_target: Some(target),
                        ..JobProgress::default()
                    };
                    progress.current = ops
                        .jobs
                        .borrow()
                        .get(&id)
                        .and_then(|job| job.progress.current.clone());
                    ops.event(JobEvent::Progress { id, progress });
                    if let Some(job) = ops.jobs.borrow_mut().get_mut(&id) {
                        job.started = Instant::now()
                            .checked_sub(Duration::from_secs(83))
                            .unwrap_or_else(Instant::now);
                    }
                    ops.update_progress(id);
                }
                self.injected = true;
                // Let the window re-allocate before it is captured.
                self.closed_at = Some(Instant::now());
                return Ok(false);
            }
            self.background = crate::devtools::window_texture(window);
            self.progress = ops
                .progress
                .borrow()
                .as_ref()
                .and_then(|(_, progress)| crate::devtools::window_texture(progress));
            if self.background.is_none() || self.progress.is_none() {
                return Err("could not capture progress window".into());
            }
            self.stage = 3;
        }
        if self.stage == 5 {
            if !ops.jobs.borrow().is_empty() {
                return Ok(false);
            }
            let since = *self.closed_at.get_or_insert_with(Instant::now);
            if since.elapsed() < Duration::from_millis(600) {
                return Ok(false);
            }
            self.background = crate::devtools::window_texture(window);
            if self.background.is_none() {
                return Err("could not capture window".into());
            }
            self.stage = 3;
            return Ok(true);
        }
        Ok(scenario != "conflict-dialog" || ops.alert.upgrade().is_some())
    }
}

impl Smoke {
    pub fn stage(&self) -> u8 {
        self.stage
    }

    #[allow(clippy::too_many_lines)]
    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        let ops = window.operations();
        let Location::Local(source) = window.location(Side::Left) else {
            return Err("local source required".into());
        };
        let Location::Local(target) = window.location(Side::Right) else {
            return Err("local target required".into());
        };
        match self.stage {
            0 => {
                if !select(window, Side::Left, &source.join("operation-smoke.txt")) {
                    return Ok(false);
                }
                window.dispatch(lcmd_core::Msg::ToggleMark);
                gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
                let form = ops.form.upgrade().ok_or("copy dialog missing")?;
                let fields = descendants(&form);
                let field = fields
                    .iter()
                    .find_map(|w| w.clone().downcast::<gtk::Entry>().ok())
                    .ok_or("target missing")?;
                if field.text().as_str() != target.to_string_lossy() {
                    return Err("wrong copy target".into());
                }
                click(&fields, "Copy")?;
                self.stage = 1;
            }
            1 => {
                if !ops.jobs.borrow().is_empty() {
                    return Ok(false);
                }
                if !contains(window, Side::Right, &target.join("operation-smoke.txt")) {
                    return Ok(false);
                }
                if std::fs::read(target.join("operation-smoke.txt"))
                    .ok()
                    .as_deref()
                    != Some(b"source")
                {
                    return Err("copy failed".into());
                }
                if window.operation_entries(Side::Left).len() != 1
                    || window
                        .panel(Side::Left)
                        .selection()
                        .selected_item()
                        .and_downcast::<crate::panel::entry_object::EntryObject>()
                        .is_some_and(|entry| entry.marked())
                {
                    return Err("successful copy did not clear the mark".into());
                }
                std::fs::write(target.join("operation-smoke.txt"), b"keep")
                    .map_err(|e| e.to_string())?;
                window.dispatch(lcmd_core::Msg::ToggleMark);
                gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
                let form = ops.form.upgrade().ok_or("copy dialog missing")?;
                click(&descendants(&form), "Copy")?;
                self.stage = 2;
            }
            2 => {
                let Some(alert) = ops.alert.upgrade() else {
                    return Ok(false);
                };
                alert.emit_by_name::<()>("response", &[&"skip"]);
                alert.close();
                self.stage = 3;
            }
            3 => {
                if !ops.jobs.borrow().is_empty() {
                    return Ok(false);
                }
                if std::fs::read(target.join("operation-smoke.txt"))
                    .ok()
                    .as_deref()
                    != Some(b"keep")
                {
                    return Err("skip overwrote destination".into());
                }
                if window
                    .panel(Side::Left)
                    .selection()
                    .selected_item()
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .is_none_or(|entry| !entry.marked())
                {
                    return Err("skip cleared the mark".into());
                }
                window.dispatch(lcmd_core::Msg::ClearMarks);
                gio::prelude::ActionGroupExt::activate_action(window, "mkdir", None);
                let form = ops.form.upgrade().ok_or("mkdir dialog missing")?;
                let widgets = descendants(&form);
                let field = widgets
                    .iter()
                    .find_map(|w| w.clone().downcast::<gtk::Entry>().ok())
                    .ok_or("mkdir field missing")?;
                field.set_text("created/nested");
                click(&widgets, "Create")?;
                self.stage = 4;
            }
            4 => {
                if !ops.jobs.borrow().is_empty() || !source.join("created/nested").is_dir() {
                    return Ok(false);
                }
                if window
                    .panel(Side::Left)
                    .selected_entry()
                    .is_none_or(|entry| entry.name != "created")
                {
                    return Ok(false);
                }
                std::fs::write(source.join("created/nested/match.txt"), b"match")
                    .map_err(|error| error.to_string())?;
                std::fs::write(source.join("created/nested/ignore.bin"), b"ignore")
                    .map_err(|error| error.to_string())?;
                gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
                let form = ops.form.upgrade().ok_or("copy dialog missing")?;
                let widgets = descendants(&form);
                let mask = widgets
                    .iter()
                    .filter_map(|w| w.clone().downcast::<gtk::Entry>().ok())
                    .nth(1)
                    .ok_or("mask field missing")?;
                mask.set_text("*.txt");
                click(&widgets, "Copy")?;
                self.stage = 10;
            }
            10 => {
                if !ops.jobs.borrow().is_empty() {
                    return Ok(false);
                }
                if std::fs::read(target.join("created/nested/match.txt"))
                    .ok()
                    .as_deref()
                    != Some(b"match")
                    || target.join("created/nested/ignore.bin").exists()
                {
                    return Err("recursive masked copy failed".into());
                }
                if !select(window, Side::Left, &source.join("operation-smoke.txt")) {
                    return Ok(false);
                }
                gio::prelude::ActionGroupExt::activate_action(window, "move", None);
                let form = ops.form.upgrade().ok_or("move dialog missing")?;
                let widgets = descendants(&form);
                let field = widgets
                    .iter()
                    .find_map(|w| w.clone().downcast::<gtk::Entry>().ok())
                    .ok_or("move target missing")?;
                field.set_text(&source.join("f6-renamed.txt").to_string_lossy());
                click(&widgets, "Move")?;
                self.stage = 5;
            }
            5 => {
                if !ops.jobs.borrow().is_empty() || !source.join("f6-renamed.txt").exists() {
                    return Ok(false);
                }
                if !select(window, Side::Left, &source.join("f6-renamed.txt")) {
                    return Ok(false);
                }
                let display = window
                    .panel(Side::Left)
                    .name_cell_display()
                    .ok_or("file name display missing")?;
                if display.is::<gtk::Editable>()
                    || window.panel(Side::Left).editing_name_cell().is_some()
                {
                    return Err("clickable file name is editable outside rename mode".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "rename", None);
                let label = window
                    .panel(Side::Left)
                    .editing_name_cell()
                    .ok_or("inline rename missing")?;
                if label.text() != "f6-renamed.txt" {
                    return Err("inline rename did not preload the current name".into());
                }
                label.set_text("renamed.txt");
                label.emit_by_name::<()>("activate", &[]);
                self.stage = 6;
            }
            6 => {
                if !ops.jobs.borrow().is_empty() || !source.join("renamed.txt").exists() {
                    return Ok(false);
                }
                if !select(window, Side::Left, &source.join("renamed.txt")) {
                    return Ok(false);
                }
                gio::prelude::ActionGroupExt::activate_action(window, "rename", None);
                let editor = window
                    .panel(Side::Left)
                    .editing_name_cell()
                    .ok_or("cancel rename editor missing")?;
                editor.set_text("cancelled.txt");
                // Escape reaches the editor through the window's capture-phase
                // key handler, which calls this.
                let cancelled = window
                    .panel(Side::Left)
                    .handle_editor_key(gtk::gdk::Key::Escape, gtk::gdk::ModifierType::empty());
                if !cancelled
                    || window.panel(Side::Left).editing_name_cell().is_some()
                    || !source.join("renamed.txt").exists()
                    || source.join("cancelled.txt").exists()
                {
                    return Err("Escape did not cancel inline rename".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "rename", None);
                let editor = window
                    .panel(Side::Left)
                    .editing_name_cell()
                    .ok_or("focus-loss rename editor missing")?;
                editor.set_text("focus-loss.txt");
                editor.grab_focus();
                window.panel(Side::Left).view().grab_focus();
                self.stage = 20;
            }
            20 => {
                if !ops.jobs.borrow().is_empty() || !source.join("focus-loss.txt").exists() {
                    return Ok(false);
                }
                if source.join("renamed.txt").exists() {
                    return Err("focus loss did not commit inline rename".into());
                }
                if !select(window, Side::Left, &source.join("focus-loss.txt")) {
                    return Ok(false);
                }
                gio::prelude::ActionGroupExt::activate_action(window, "delete", None);
                let alert = ops.alert.upgrade().ok_or("delete confirmation missing")?;
                alert.emit_by_name::<()>("response", &[&"trash"]);
                alert.close();
                self.stage = 11;
            }
            11 => {
                if !ops.jobs.borrow().is_empty() {
                    return Ok(false);
                }
                if source.join("focus-loss.txt").exists() {
                    return Err("trash failed".into());
                }
                let file = std::fs::File::create(source.join("operation-big.bin"))
                    .map_err(|error| error.to_string())?;
                file.set_len(2 * 1024 * 1024 * 1024)
                    .map_err(|error| error.to_string())?;
                // The file is sparse: reflink or `copy_file_range` would
                // "copy" it instantly and the copy would be committed before
                // Pause/Cancel, so make the job use the interruptible loop.
                ops.force_userspace_copy.set(true);
                self.stage = 12;
            }
            12 => {
                if !select(window, Side::Left, &source.join("operation-big.bin")) {
                    return Ok(false);
                }
                gio::prelude::ActionGroupExt::activate_action(window, "copy", None);
                let form = ops.form.upgrade().ok_or("copy dialog missing")?;
                click(&descendants(&form), "Copy")?;
                let id = *ops.jobs.borrow().keys().next().ok_or("copy job missing")?;
                let dialog = ops
                    .progress
                    .borrow()
                    .as_ref()
                    .ok_or("progress window missing")?
                    .1
                    .clone();
                if dialog.is_modal() {
                    return Err("progress window is modal".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "switch-panel", None);
                if window.active() != Side::Right {
                    return Err("progress blocked panel switching".into());
                }
                gio::prelude::ActionGroupExt::activate_action(window, "switch-panel", None);
                click(&descendants(&dialog), "Pause")?;
                click(&descendants(&dialog), "Background")?;
                if ops.progress.borrow().is_some() || !window.operation_widgets().1.is_visible() {
                    return Err("background did not retain the job".into());
                }
                let jobs = descendants(&window.operation_widgets().3);
                let open = jobs
                    .iter()
                    .find_map(|widget| {
                        widget
                            .clone()
                            .downcast::<gtk::Button>()
                            .ok()
                            .filter(|button| {
                                button
                                    .label()
                                    .is_some_and(|label| label.starts_with("Copy"))
                            })
                    })
                    .ok_or("job popover entry missing")?;
                open.emit_clicked();
                let dialog = ops
                    .progress
                    .borrow()
                    .as_ref()
                    .ok_or("progress window did not reopen")?
                    .1
                    .clone();
                if !ops.jobs.borrow().get(&id).is_some_and(|job| job.paused) {
                    return Err("pause state lost".into());
                }
                click(&descendants(&dialog), "Cancel")?;
                self.stage = 13;
            }
            _ => {
                if !ops.jobs.borrow().is_empty() {
                    return Ok(false);
                }
                if target.join("operation-big.bin").exists()
                    || std::fs::read_dir(&target)
                        .map_err(|error| error.to_string())?
                        .any(|entry| {
                            entry.is_ok_and(|entry| {
                                entry.file_name().to_string_lossy().contains(".lcmd-part")
                            })
                        })
                {
                    return Err("cancel left a destination or partial file".into());
                }
                std::fs::remove_file(source.join("operation-big.bin"))
                    .map_err(|error| error.to_string())?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
