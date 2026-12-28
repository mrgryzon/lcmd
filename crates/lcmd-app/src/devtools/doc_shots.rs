//! Screenshot scenarios for the user documentation (`docs/screenshots`).
//!
//! Each scenario drives the window into the state shown in the manual (an
//! open tool, a filtered palette, a few marked files) and reports when the
//! picture can be taken. They only run with `--screenshot`, from
//! `docs/screenshots/generate.sh`, on the demo tree it creates; the paths they
//! use come from the active panel or from the environment variables below.
//!
//! None of them clicks a button by its label, so they work in every language.
//! A screenshot also gets a still text cursor and, from [`DISK_ENV`], the size
//! of a made-up disk instead of the one of the computer it is made on.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::platform::FreeSpace;
use lcmd_core::{Location, Msg, Side};

use crate::panel::entry_object::EntryObject;
use crate::window::LcmdWindow;

/// The scenarios of this module.
pub(crate) const SCENARIOS: &[&str] = &[
    "main",
    "locked-tabs",
    "palette",
    "thumbnails",
    "search",
    "rename-preview",
    "sync-results",
    "viewer",
    "terminal",
    "archive-password",
    "archive-password-wrong",
    "archive",
    "quick-view",
    "markdown",
    "full-screen",
    "settings-plugins",
];

/// Text file the `viewer` scenario opens (an absolute path).
const VIEW_FILE_ENV: &str = "LCMD_DOC_VIEW_FILE";
/// Folder the `search` scenario looks in.
const SEARCH_ROOT_ENV: &str = "LCMD_DOC_SEARCH_ROOT";
/// Folder inside an archive the `archive` scenario shows: the archive file,
/// then `!` and the folder in it (which may be left out).
const ARCHIVE_ENV: &str = "LCMD_DOC_ARCHIVE";
/// The disk below the panels in screenshots: `FREE:TOTAL` in GiB.
const DISK_ENV: &str = "LCMD_DOC_DISK";

static DEMO_DISK: OnceLock<FreeSpace> = OnceLock::new();

/// What every screenshot needs, before the first window shows: a text cursor
/// that does not blink and the made-up disk.
pub(crate) fn prepare() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_cursor_blink(false);
    }
    if let Some(space) = std::env::var(DISK_ENV)
        .ok()
        .and_then(|text| parse_disk(&text))
    {
        let _ = DEMO_DISK.set(space);
    }
}

/// The made-up disk of a screenshot; `None` in any other run.
pub(crate) fn demo_disk() -> Option<FreeSpace> {
    DEMO_DISK.get().copied()
}

fn parse_disk(text: &str) -> Option<FreeSpace> {
    let bytes = |part: &str| part.parse::<u64>().ok()?.checked_mul(1 << 30);
    let (free, total) = text.split_once(':')?;
    Some(FreeSpace {
        available: bytes(free)?,
        total: bytes(total)?,
    })
}

#[derive(Default)]
pub(crate) struct DocShot {
    stage: u8,
    at: Option<Instant>,
    builder: Option<gtk::Builder>,
}

/// The first descendant of `root` (depth first) of type `T` with `class`.
fn find_descendant<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, class: &str) -> Option<T> {
    let mut child = root.as_ref().first_child();
    while let Some(widget) = child {
        if widget.has_css_class(class)
            && let Some(found) = find_any::<T>(&widget)
        {
            return Some(found);
        }
        if let Some(found) = find_descendant::<T>(&widget, class) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// The first descendant of `root` (depth first) of type `T` named `name`.
fn find_named<T: IsA<gtk::Widget>>(root: &gtk::Widget, name: &str) -> Option<T> {
    let mut child = root.first_child();
    while let Some(widget) = child {
        if widget.widget_name() == name
            && let Ok(found) = widget.clone().downcast::<T>()
        {
            return Some(found);
        }
        if let Some(found) = find_named::<T>(&widget, name) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// Puts the cursor of the panel on the file `name`, in the list and the state.
fn put_cursor(window: &LcmdWindow, side: Side, name: &str) -> Result<(), String> {
    let selection = window.panel(side).selection();
    let (position, entry) = (0..selection.n_items())
        .find_map(|position| {
            let entry = selection
                .item(position)
                .and_downcast::<EntryObject>()?
                .entry()?;
            (entry.name == name).then_some((position, entry))
        })
        .ok_or_else(|| format!("{name} is not in the panel"))?;
    selection.set_selected(position);
    window.dispatch(Msg::SetCursor(Some(entry.key())));
    Ok(())
}

/// `widget` itself or its first descendant of type `T`.
fn find_any<T: IsA<gtk::Widget>>(widget: &gtk::Widget) -> Option<T> {
    if let Ok(found) = widget.clone().downcast::<T>() {
        return Some(found);
    }
    let mut child = widget.first_child();
    while let Some(next) = child {
        if let Some(found) = find_any::<T>(&next) {
            return Some(found);
        }
        child = next.next_sibling();
    }
    None
}

fn builder_widget<T: IsA<glib::Object>>(builder: &gtk::Builder, id: &str) -> Result<T, String> {
    builder
        .object::<T>(id)
        .ok_or_else(|| format!("Widget {id} not found"))
}

impl DocShot {
    /// Waits `millis` since the last `mark`; true when that time has passed.
    fn waited(&self, millis: u64) -> bool {
        self.at
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(millis))
    }

    fn advance(&mut self) {
        self.stage += 1;
        self.at = Some(Instant::now());
    }

    /// One step of `scenario`; `Ok(true)` once the window shows the state to
    /// capture.
    pub(crate) fn step(&mut self, window: &LcmdWindow, scenario: &str) -> Result<bool, String> {
        match scenario {
            "main" => self.main(window),
            "locked-tabs" => self.locked_tabs(window),
            "palette" => self.palette(window),
            "thumbnails" => self.thumbnails(window),
            "search" => self.search(window),
            "rename-preview" => self.rename_preview(window),
            "sync-results" => self.sync_results(window),
            "viewer" => self.viewer(window),
            "terminal" => self.terminal(window),
            "archive-password" => self.archive_password(window, false),
            "archive-password-wrong" => self.archive_password(window, true),
            "archive" => self.archive(window),
            "quick-view" => self.quick_view(window),
            "markdown" => self.markdown(window),
            "full-screen" => self.full_screen(window),
            "settings-plugins" => Ok(self.settings_plugins(window)),
            other => Err(format!("Unknown documentation scenario {other}")),
        }
    }

    /// The password dialog of an encrypted archive (`wrong`: after a refused
    /// password). Nothing is checked or unlocked.
    #[allow(clippy::unnecessary_wraps)]
    fn archive_password(&mut self, window: &LcmdWindow, wrong: bool) -> Result<bool, String> {
        match self.stage {
            0 => {
                let folder = match window.location(window.active()) {
                    Location::Local(path) => path,
                    _ => PathBuf::from("/"),
                };
                let archive = Location::local(folder.join("holiday-photos.zip"));
                crate::archives::archive_password::ask(window, &archive, wrong, None, |_| {});
                self.advance();
                Ok(false)
            }
            1 => Ok(self.waited(800)),
            _ => Ok(true),
        }
    }

    /// Three tabs in the left panel, a few marked files and the cursor on one.
    /// A right panel on a folder of photos shows thumbnails.
    fn main(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                let state = window.state_snapshot();
                let docs = match &state.panel(Side::Left).active_tab().location {
                    Location::Local(path) => path.clone(),
                    _ => return Err("The main scenario needs a local folder".into()),
                };
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                window.dispatch(Msg::OpenTabAt(Location::local(docs.join("Reports"))));
                window.dispatch(Msg::OpenTabAt(Location::local(docs.join("Invoices"))));
                window.dispatch(Msg::SelectTab {
                    side: Side::Left,
                    index: 0,
                });
                self.advance();
            }
            1 if self.waited(600) => {
                let state = window.state_snapshot();
                let entries = state.panel(Side::Left).active_tab().listing.entries.clone();
                for name in ["budget-2026.ods", "contacts.csv", "report-q3.docx"] {
                    if let Some(entry) = entries.iter().find(|entry| entry.name == name) {
                        window.dispatch(Msg::ToggleMarkEntry(entry.key()));
                    }
                }
                put_cursor(window, Side::Left, "archive-2025.tar.gz")?;
                let photos = matches!(
                    &state.panel(Side::Right).active_tab().location,
                    Location::Local(path) if path.ends_with("Photos")
                );
                if photos {
                    window.dispatch(Msg::SwitchActiveTo(Side::Right));
                    window.dispatch(Msg::SetViewMode("thumbnails".into()));
                    window.dispatch(Msg::SwitchActiveTo(Side::Left));
                }
                self.advance();
            }
            2 if self.waited(3000) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    /// Three tabs in the left panel: one locked, one locked with folder
    /// changes allowed and a plain one.
    fn locked_tabs(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                let state = window.state_snapshot();
                let docs = match &state.panel(Side::Left).active_tab().location {
                    Location::Local(path) => path.clone(),
                    _ => return Err("The locked-tabs scenario needs a local folder".into()),
                };
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                window.dispatch(Msg::ToggleTabLock(lcmd_core::TabLock::Fixed));
                window.dispatch(Msg::OpenTabAt(Location::local(docs.join("Photos"))));
                window.dispatch(Msg::ToggleTabLock(lcmd_core::TabLock::Roaming));
                window.dispatch(Msg::OpenTabAt(Location::local(docs.join("Invoices"))));
                self.advance();
            }
            1 if self.waited(600) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    fn palette(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                crate::commands::command_palette::open(window);
                self.advance();
            }
            1 if self.waited(300) => {
                let entry =
                    find_descendant::<gtk::Entry>(&window.palette_overlay(), "command-palette")
                        .ok_or("The command palette did not open")?;
                entry.set_text("view");
                self.advance();
            }
            2 if self.waited(500) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    #[allow(clippy::unnecessary_wraps)]
    fn thumbnails(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                gio::prelude::ActionGroupExt::activate_action(window, "thumbnails", None);
                self.advance();
            }
            1 if self.waited(3000) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    fn search(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                // Room for the form and a list of results.
                window.set_default_size(1270, 1000);
                let builder = crate::search::search_window::create(window, None);
                if let Ok(root) = std::env::var(SEARCH_ROOT_ENV) {
                    builder_widget::<gtk::Editable>(&builder, "root")?.set_text(&root);
                }
                builder_widget::<gtk::Editable>(&builder, "mask")?.set_text("*.pdf");
                builder_widget::<gtk::Button>(&builder, "start")?.emit_clicked();
                self.builder = Some(builder);
                self.advance();
            }
            1 if self.waited(500) => {
                let builder = self.builder.as_ref().ok_or("No search window")?;
                let results = builder_widget::<gtk::ColumnView>(builder, "results")?;
                let found = results.model().is_some_and(|model| model.n_items() > 0);
                let stopped = !builder_widget::<gtk::Button>(builder, "stop")?.is_sensitive();
                if found && stopped {
                    self.advance();
                }
            }
            2 if self.waited(400) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    fn rename_preview(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                let state = window.state_snapshot();
                let entries = &state.panel(Side::Left).active_tab().listing.entries;
                let photos = entries
                    .iter()
                    .filter(|entry| entry.name.to_string_lossy().starts_with("IMG_"))
                    .collect::<Vec<_>>();
                if photos.is_empty() {
                    return Err("The rename-preview scenario needs IMG_*.png files".into());
                }
                for entry in photos {
                    window.dispatch(Msg::ToggleMarkEntry(entry.key()));
                }
                window.operations().multi_rename();
                self.advance();
            }
            1 if self.waited(400) => {
                let tool =
                    crate::tools::multi_rename::current().ok_or("Multi-rename did not open")?;
                tool.widget::<gtk::Entry>("name_mask")
                    .set_text("Alps-[YYYY]-[C]");
                tool.flush();
                self.advance();
            }
            2 if self.waited(600) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    fn sync_results(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                let builder =
                    crate::sync_window::create(window, crate::sync_window::inline_wanted(window));
                builder_widget::<gtk::Button>(&builder, "compare")?.emit_clicked();
                self.builder = Some(builder);
                self.advance();
            }
            1 if self.waited(500) => {
                let builder = self.builder.as_ref().ok_or("No synchronize page")?;
                let compare = builder_widget::<gtk::Button>(builder, "compare")?;
                let synchronize = builder_widget::<gtk::Button>(builder, "synchronize")?;
                if compare.is_sensitive() && synchronize.is_sensitive() {
                    self.advance();
                }
            }
            2 if self.waited(500) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    /// A folder inside an archive in the right panel, beside the left one.
    fn archive(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                let text =
                    std::env::var(ARCHIVE_ENV).map_err(|_| format!("{ARCHIVE_ENV} is not set"))?;
                let (file, inner) = text.split_once('!').unwrap_or((&text, ""));
                window.dispatch(Msg::SwitchActiveTo(Side::Right));
                window.dispatch(Msg::Navigate(Location::Archive {
                    container: Box::new(Location::local(file)),
                    inner: ArchivePath(PathBuf::from(inner)),
                }));
                self.advance();
            }
            1 if self.waited(800) && !window.is_loading() => {
                let state = window.state_snapshot();
                let entries = &state.panel(Side::Right).active_tab().listing.entries;
                let entry = entries.first().ok_or("The archive is empty")?;
                window.dispatch(Msg::SetCursor(Some(entry.key())));
                self.advance();
            }
            2 if self.waited(500) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    /// Quick View of a picture of the left panel in place of the right one.
    fn quick_view(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            // The listing is there; give the panel time to show it.
            0 => self.advance(),
            1 if self.waited(600) => {
                window.dispatch(Msg::SwitchActiveTo(Side::Left));
                put_cursor(window, Side::Left, "IMG_4204.png")?;
                gio::prelude::ActionGroupExt::activate_action(window, "quick-view", None);
                self.advance();
            }
            2 if self.waited(2000) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    /// The Markdown preview of the viewer's text file.
    fn markdown(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => return self.viewer(window),
            1 if self.waited(1200) => {
                find_named::<gtk::ToggleButton>(window.upcast_ref(), "viewer-mode-preview")
                    .ok_or("The preview button was not found")?
                    .emit_clicked();
                self.advance();
            }
            2 if self.waited(800) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    /// A picture in full screen.
    fn full_screen(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => return self.viewer(window),
            1 if self.waited(1500) => {
                find_named::<gtk::Button>(window.upcast_ref(), "viewer-full-screen")
                    .ok_or("The full screen button was not found")?
                    .emit_clicked();
                self.advance();
            }
            2 if self.waited(1500) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    /// The Plugins page of Preferences.
    fn settings_plugins(&mut self, window: &LcmdWindow) -> bool {
        if self.stage == 0 {
            gio::prelude::ActionGroupExt::activate_action(
                window,
                "preferences-page",
                Some(&"plugins".to_variant()),
            );
            self.advance();
        }
        self.waited(1500)
    }

    fn viewer(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                let path = std::env::var_os(VIEW_FILE_ENV)
                    .map(PathBuf::from)
                    .ok_or_else(|| format!("{VIEW_FILE_ENV} is not set"))?;
                crate::viewer::viewer_integration::open_location(window, &Location::local(path));
                self.advance();
            }
            1 if self.waited(1200) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    #[cfg(embedded_terminal)]
    fn terminal(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        match self.stage {
            0 => {
                window.toggle_terminal();
                self.advance();
            }
            1 if self.waited(1500) => {
                let line = window.command_line().ok_or("No command line")?;
                line.entry().set_text(&terminal_demo_command(window));
                line.entry().emit_activate();
                self.advance();
            }
            2 if self.waited(500) => {
                let text = window.terminal_text_for_smoke().unwrap_or_default();
                if text.contains("Invoices") {
                    self.advance();
                }
            }
            3 if self.waited(500) => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    #[cfg(not(embedded_terminal))]
    #[allow(clippy::unused_self)] // same signature as the terminal build
    fn terminal(&mut self, _window: &LcmdWindow) -> Result<bool, String> {
        Err("The embedded terminal is not available in this build".into())
    }
}

/// The command of the terminal screenshot: coloured `ls` output, or its
/// counterpart for the Windows shells.
#[cfg(embedded_terminal)]
fn terminal_demo_command(window: &LcmdWindow) -> String {
    if !cfg!(windows) {
        return "ls -lgGh --color=always | head -9".to_owned();
    }
    let shell = window.config_snapshot().terminal.shell.to_lowercase();
    if shell.contains("cmd") {
        "dir & echo done".to_owned()
    } else {
        "Get-ChildItem | Select-Object -First 9 Mode,Length,Name | Format-Table; \
         Write-Host 'green' -ForegroundColor Green -NoNewline; \
         Write-Host ' red on yellow' -ForegroundColor Red -BackgroundColor Yellow"
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::parse_disk;

    #[test]
    fn the_made_up_disk_is_given_in_gib() {
        let disk = parse_disk("312:500").unwrap();
        assert_eq!((disk.available, disk.total), (312 << 30, 500 << 30));
        assert!(parse_disk("312").is_none());
        assert!(parse_disk("a:500").is_none());
    }
}
