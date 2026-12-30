use glib::subclass::prelude::*;

use super::LcmdWindow;

#[cfg(embedded_terminal)]
use crate::i18n::Fill;
#[cfg(embedded_terminal)]
use crate::i18n::gettext;
#[cfg(embedded_terminal)]
use gtk::prelude::*;
#[cfg(embedded_terminal)]
use lcmd_core::Location;
#[cfg(embedded_terminal)]
use lcmd_core::Msg;

impl LcmdWindow {
    pub(crate) fn shell_fullscreen(&self) -> bool {
        self.imp().shell_fullscreen.get()
    }

    /// Ctrl+O: show the shell over the whole content area (the header bar
    /// stays), or return to the panels and focus the active one.
    pub(crate) fn toggle_shell(&self) {
        #[cfg(embedded_terminal)]
        {
            let imp = self.imp();
            if imp.shell_fullscreen.get() {
                imp.shell_fullscreen.set(false);
                // The toast overlay holds the panels: hiding it lets the
                // terminal take the whole pane.
                imp.toast_overlay.set_visible(true);
                imp.panels.set_visible(true);
                let config = self.config_snapshot();
                imp.command_slot
                    .set_visible(config.appearance.show_command_line);
                imp.button_slot
                    .set_visible(config.appearance.show_button_bar);
                if imp.split_before_fullscreen.get() {
                    self.restore_terminal_height();
                } else {
                    imp.terminal_slot.set_visible(false);
                }
                self.focus_active_panel();
                return;
            }
            if let Err(error) = self.ensure_terminal() {
                self.show_setting_error(&error);
                return;
            }
            self.save_terminal_height();
            imp.split_before_fullscreen
                .set(imp.terminal_slot.is_visible());
            imp.shell_fullscreen.set(true);
            imp.toast_overlay.set_visible(false);
            imp.panels.set_visible(false);
            imp.command_slot.set_visible(false);
            imp.button_slot.set_visible(false);
            imp.terminal_slot.set_visible(true);
            if let Some(terminal) = imp.terminal.borrow().as_ref() {
                let _ = terminal.focus();
            }
        }
        #[cfg(not(embedded_terminal))]
        self.toggle_terminal();
    }

    pub fn command_line(&self) -> Option<&lcmd_app::command_line::CommandLine> {
        self.imp().command_line.get()
    }

    pub fn command_result(&self) -> Option<String> {
        self.imp().command_result.borrow().clone()
    }

    /// The visible text of the background shell, for the command-line smoke.
    /// The shell may run hidden (never realized), so it is read from the
    /// terminal's screen, not through the clipboard.
    #[cfg(embedded_terminal)]
    pub(crate) fn terminal_text_for_smoke(&self) -> Option<String> {
        self.imp().terminal.borrow().as_ref()?.text()
    }

    /// Whether the shell of the terminal panel is at its prompt.
    #[cfg(all(test, embedded_terminal))]
    pub(crate) fn terminal_is_idle(&self) -> bool {
        self.imp()
            .terminal
            .borrow()
            .as_ref()
            .is_some_and(lcmd_app::terminal::Terminal::is_idle)
    }

    /// What the terminal panel says instead of showing a shell.
    #[cfg(all(test, embedded_terminal))]
    pub(crate) fn terminal_missing_text(&self) -> Option<String> {
        let missing = self.imp().terminal_missing.borrow();
        missing.as_ref().map(|label| label.label().to_string())
    }

    /// What closing this window would stop in its terminal.
    #[cfg(embedded_terminal)]
    pub(crate) fn terminal_program(&self) -> Option<lcmd_app::terminal::Running> {
        self.imp().terminal.borrow().as_ref()?.running_program()
    }

    /// Ends the shell and what runs in it, as the user agreed to.
    #[cfg(embedded_terminal)]
    pub(crate) fn stop_terminal(&self) {
        if let Some(terminal) = self.imp().terminal.borrow_mut().take() {
            self.imp().terminal_slot.remove(terminal.widget());
            crate::window::logout::changed();
        }
    }

    #[cfg_attr(not(embedded_terminal), allow(clippy::unused_self))]
    pub(crate) fn terminal_has_focus(&self) -> bool {
        #[cfg(embedded_terminal)]
        {
            gtk::prelude::GtkWindowExt::focus(self).is_some_and(|focus| {
                focus == *self.imp().terminal_slot || focus.is_ancestor(&*self.imp().terminal_slot)
            })
        }
        #[cfg(not(embedded_terminal))]
        false
    }

    /// Gives the keyboard to the terminal panel.
    #[cfg(embedded_terminal)]
    pub(crate) fn focus_terminal_panel(&self) {
        if let Some(terminal) = self.imp().terminal.borrow().as_ref() {
            let _ = terminal.focus();
        }
    }

    pub(crate) fn toggle_terminal(&self) {
        #[cfg(embedded_terminal)]
        {
            if self.imp().shell_fullscreen.get() {
                // Shrink the full-size shell to the split terminal.
                self.imp().split_before_fullscreen.set(true);
                self.toggle_shell();
                if let Some(terminal) = self.imp().terminal.borrow().as_ref() {
                    let _ = terminal.focus();
                }
            } else if self.imp().terminal_slot.is_visible() {
                self.save_terminal_height();
                self.imp().terminal_slot.set_visible(false);
                self.focus_active_panel();
            } else if let Err(error) = self.show_terminal() {
                self.show_setting_error(&error);
            }
        }
        #[cfg(not(embedded_terminal))]
        if let Err(error) = lcmd_app::external_terminal::open(
            &self.location(self.active()),
            &self.config_snapshot().terminal,
        ) {
            self.show_setting_error(&error);
        }
    }

    /// Whether the split terminal is shown, for tests.
    #[cfg(all(test, embedded_terminal))]
    pub(crate) fn terminal_visible(&self) -> bool {
        self.imp().terminal_slot.is_visible()
    }

    /// "Open terminal here": show the terminal (never hide it) and change it
    /// to the active panel's folder. Without the embedded terminal an external
    /// one is started there.
    pub(crate) fn open_terminal_here(&self) {
        #[cfg(embedded_terminal)]
        {
            if let Err(error) = self.show_terminal() {
                self.show_setting_error(&error);
                return;
            }
            let location = self.location(self.active());
            if let Some(terminal) = self.imp().terminal.borrow().as_ref() {
                // Directly, so that it works with "follow the active panel" off.
                if let Err(error) = terminal.update_location(&location) {
                    self.show_setting_error(&error.to_string());
                }
            }
            *self.imp().terminal_location.borrow_mut() = Some(location);
        }
        #[cfg(not(embedded_terminal))]
        self.toggle_terminal();
    }

    /// Before a drive goes away: if the terminal's shell sits in a folder for
    /// which `on_mount` is true, sends it to `to` (when it is idle; a running
    /// program is not interrupted, which is reported as `Busy`).
    #[cfg_attr(not(embedded_terminal), allow(clippy::unused_self))]
    pub(crate) fn leave_terminal_dir(
        &self,
        on_mount: &dyn Fn(&std::path::Path) -> bool,
        to: &std::path::Path,
    ) -> crate::places::drives::TerminalLeave {
        // What a shell of WSL has open is only in its reports.
        #[cfg(embedded_terminal)]
        if self.running_distribution().is_some() {
            return self.leave_reported_dir(on_mount, to);
        }
        // The shell's folder is read from /proc (Linux).
        #[cfg(all(target_os = "linux", embedded_terminal))]
        {
            use crate::places::drives::TerminalLeave;
            let terminal = self.imp().terminal.borrow();
            let Some(terminal) = terminal.as_ref() else {
                return TerminalLeave::NotThere;
            };
            let Some(pid) = terminal.shell_pid() else {
                return TerminalLeave::NotThere;
            };
            let Ok(cwd) = std::fs::read_link(format!("/proc/{pid}/cwd")) else {
                return TerminalLeave::NotThere;
            };
            if !on_mount(&cwd) {
                return TerminalLeave::NotThere;
            }
            if !terminal.is_idle() {
                return TerminalLeave::Busy;
            }
            let quoted = to.to_string_lossy().replace('\'', "'\\''");
            match terminal.feed(&format!("cd -- '{quoted}'\n")) {
                Ok(()) => {
                    *self.imp().terminal_location.borrow_mut() =
                        Some(Location::Local(to.to_path_buf()));
                    TerminalLeave::Moved
                }
                Err(_) => TerminalLeave::Busy,
            }
        }
        // Windows: from what the shell itself reports.
        #[cfg(all(windows, embedded_terminal))]
        {
            self.leave_reported_dir(on_mount, to)
        }
        #[cfg(not(any(
            all(target_os = "linux", embedded_terminal),
            all(windows, embedded_terminal)
        )))]
        {
            let _ = (on_mount, to);
            crate::places::drives::TerminalLeave::NotThere
        }
    }

    /// [`Self::leave_terminal_dir`] for a shell that reports its folder.
    #[cfg(embedded_terminal)]
    fn leave_reported_dir(
        &self,
        on_mount: &dyn Fn(&std::path::Path) -> bool,
        to: &std::path::Path,
    ) -> crate::places::drives::TerminalLeave {
        use crate::places::drives::TerminalLeave;
        use lcmd_app::terminal::Leave;
        let terminal = self.imp().terminal.borrow();
        let Some(terminal) = terminal.as_ref() else {
            return TerminalLeave::NotThere;
        };
        // cmd cannot `cd` into a network folder.
        let home = glib::home_dir();
        let to = if to.to_string_lossy().starts_with(r"\\") {
            home.as_path()
        } else {
            to
        };
        match terminal.leave_folders(on_mount, to) {
            Leave::NotThere => TerminalLeave::NotThere,
            Leave::Busy => TerminalLeave::Busy,
            Leave::Sent(folder) => {
                // Not always `to`: recording another folder than the
                // shell's would skip the `cd` of a later visit there.
                *self.imp().terminal_location.borrow_mut() = Some(Location::Local(folder));
                TerminalLeave::Moved
            }
        }
    }

    /// The distribution of WSL whose shell runs in the terminal panel.
    #[cfg_attr(not(embedded_terminal), allow(clippy::unused_self))]
    pub(crate) fn running_distribution(&self) -> Option<String> {
        #[cfg(embedded_terminal)]
        return self
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .filter(|terminal| !terminal.is_stopped())
            .and_then(lcmd_app::terminal::Terminal::distribution);
        #[cfg(not(embedded_terminal))]
        None
    }

    /// Whether the terminal panel's shell is, or would be, one of WSL.
    pub(crate) fn panel_shell_in_wsl(&self) -> bool {
        #[cfg(embedded_terminal)]
        return self
            .embedded_shell()
            .is_ok_and(|shell| lcmd_core::wsl::distribution_in(&shell).is_some());
        #[cfg(not(embedded_terminal))]
        false
    }

    /// The panel shows a folder the shell of `distribution` cannot reach.
    #[cfg(embedded_terminal)]
    fn terminal_cannot_reach(&self, distribution: &str, folder: &std::path::Path) {
        if !self.imp().terminal_slot.is_visible() {
            return;
        }
        // Translators: {location} is a folder path, {name} a Linux distribution of WSL.
        let message =
            gettext("{location} is not reachable from {name}: the terminal stays where it is")
                .fill(&[("location", &folder.display()), ("name", &distribution)]);
        self.notify(
            crate::window::notice::Notice::new(message)
                .anywhere()
                .replacing("terminal-unreachable"),
        );
    }

    /// Whether the shell has still to run the `cd` of
    /// [`Self::leave_terminal_dir`] (only Windows waits for it).
    #[cfg_attr(not(embedded_terminal), allow(clippy::unused_self))]
    pub(crate) fn terminal_is_leaving(&self) -> bool {
        #[cfg(embedded_terminal)]
        return self
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .is_some_and(lcmd_app::terminal::Terminal::is_leaving);
        #[cfg(not(embedded_terminal))]
        false
    }

    /// Gives the open terminal the configured terminal font (None: system default).
    #[cfg(embedded_terminal)]
    pub(super) fn apply_terminal_font(&self) {
        if let Some(terminal) = self.imp().terminal.borrow().as_ref() {
            terminal.set_font(crate::appearance::font_settings::terminal_description().as_ref());
        }
    }

    /// Start the shell if it is not running, without showing it.
    #[cfg(embedded_terminal)]
    pub(super) fn ensure_terminal(&self) -> Result<(), String> {
        let needs_shell = self
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .is_none_or(lcmd_app::terminal::Terminal::is_stopped);
        if needs_shell {
            if let Some(old) = self.imp().terminal.borrow_mut().take() {
                self.imp().terminal_slot.remove(old.widget());
            }
            if let Some(old) = self.imp().terminal_missing.take() {
                self.imp().terminal_slot.remove(&old);
            }
            let location = self.location(self.active());
            let mut config = self.config_snapshot().terminal;
            // The window gates following so changes to the setting apply to the existing shell.
            config.follow_active_directory = true;
            let weak = self.downgrade();
            let terminal = lcmd_app::terminal::Terminal::new(&config, &location, move |error| {
                if let Some(window) = weak.upgrade() {
                    window.show_setting_error(&error.to_string());
                }
            })
            .map_err(|error| {
                let message = error.to_string();
                if matches!(error, lcmd_app::terminal::TerminalError::NoDistribution(_)) {
                    self.show_terminal_missing(&message);
                }
                message
            })?;
            let weak = self.downgrade();
            terminal.connect_unreachable(move |distribution, folder| {
                if let Some(window) = weak.upgrade() {
                    window.terminal_cannot_reach(distribution, folder);
                }
            });
            let weak = self.downgrade();
            terminal.connect_directory_changed(move |directory| {
                if let Some(window) = weak.upgrade() {
                    window.shell_directory_changed(directory);
                }
            });
            terminal.connect_activity(crate::window::logout::changed);
            self.imp().terminal_slot.append(terminal.widget());
            *self.imp().terminal.borrow_mut() = Some(terminal);
            self.apply_terminal_font();
            *self.imp().terminal_location.borrow_mut() = Some(location);
        }
        Ok(())
    }

    /// Says in the terminal panel why it has no shell. No other one is
    /// started in its place.
    #[cfg(embedded_terminal)]
    fn show_terminal_missing(&self, message: &str) {
        let label = gtk::Label::builder()
            .label(message)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .hexpand(true)
            .vexpand(true)
            .margin_start(12)
            .margin_end(12)
            .build();
        self.imp().terminal_slot.append(&label);
        self.imp().terminal_missing.replace(Some(label));
        self.restore_terminal_height();
    }

    /// The program of the shell in the terminal panel, or of the one that will
    /// be started there.
    #[cfg(embedded_terminal)]
    pub(crate) fn embedded_shell(&self) -> Result<String, String> {
        if let Some(terminal) = self.imp().terminal.borrow().as_ref()
            && !terminal.is_stopped()
        {
            return Ok(terminal.shell().to_owned());
        }
        lcmd_app::terminal::shell_program(&self.config_snapshot().terminal)
            .map_err(|error| error.to_string())
    }

    #[cfg(embedded_terminal)]
    pub(super) fn show_terminal(&self) -> Result<(), String> {
        self.ensure_terminal()?;
        if !self.imp().terminal_slot.is_visible() {
            self.restore_terminal_height();
        }
        if let Some(terminal) = self.imp().terminal.borrow().as_ref() {
            let _ = terminal.focus();
        }
        Ok(())
    }

    /// Show the split terminal with its saved height.
    #[cfg(embedded_terminal)]
    pub(super) fn restore_terminal_height(&self) {
        self.imp().terminal_slot.set_visible(true);
        let height = i32::try_from(self.config_snapshot().terminal.height).unwrap_or(i32::MAX);
        self.imp().terminal_pane.add_tick_callback(move |pane, _| {
            if pane.end_child().is_none_or(|child| !child.is_visible()) {
                return glib::ControlFlow::Break;
            }
            if pane.height() <= 0 {
                return glib::ControlFlow::Continue;
            }
            pane.set_position((pane.height() - height).max(0));
            glib::ControlFlow::Break
        });
    }

    /// The shell changed its directory by itself (OSC 7): follow it with the
    /// active panel. Its `follow_terminal_location` echo is then a no-op.
    #[cfg(embedded_terminal)]
    pub(super) fn shell_directory_changed(&self, directory: &std::path::Path) {
        if !self.config_snapshot().terminal.follow_active_directory {
            return;
        }
        let location = Location::local(directory);
        *self.imp().terminal_location.borrow_mut() = Some(location.clone());
        // Looking at a folder of a distribution may block; its shell is there.
        if self.location(self.active()) != location
            && (directory.to_str().is_some_and(lcmd_core::wsl::is_share) || directory.is_dir())
        {
            self.dispatch(Msg::Navigate(location));
        }
    }

    #[cfg(embedded_terminal)]
    pub(super) fn save_terminal_height(&self) {
        // The full-size shell does not have the split terminal's height.
        if self.imp().terminal_slot.is_visible() && !self.imp().shell_fullscreen.get() {
            let height = self.imp().terminal_slot.height();
            if height > 0
                && u32::try_from(height).ok() != Some(self.config_snapshot().terminal.height)
                && let Err(error) =
                    self.save_config_setting("terminal.height", &height.cast_unsigned())
            {
                self.show_setting_error(
                    &gettext("Could not save terminal height: {error}").fill(&[("error", &error)]),
                );
            }
        }
    }

    #[cfg(embedded_terminal)]
    pub(super) fn follow_terminal_location(&self, location: &Location) {
        if !self.config_snapshot().terminal.follow_active_directory
            || self.imp().terminal_location.borrow().as_ref() == Some(location)
        {
            return;
        }
        if let Some(terminal) = self.imp().terminal.borrow().as_ref() {
            match terminal.update_location(location) {
                Ok(()) => *self.imp().terminal_location.borrow_mut() = Some(location.clone()),
                Err(error) => {
                    *self.imp().terminal_location.borrow_mut() = Some(location.clone());
                    self.show_setting_error(&error.to_string());
                }
            }
        }
    }
}
