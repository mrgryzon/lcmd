use std::cell::RefCell;
use std::rc::Rc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{Location, Msg};
use libadwaita as adw;
use libadwaita::prelude::BinExt as _;

use super::LcmdWindow;
use crate::i18n::gettext;

#[cfg(embedded_terminal)]
use crate::i18n::Fill;

impl LcmdWindow {
    pub(super) fn install_command_surfaces(&self, config: &lcmd_core::Config) {
        let weak = self.downgrade();
        self.imp().panels.connect_orientation_notify(move |_| {
            let Some(window) = weak.upgrade() else {
                return;
            };
            // Panels one above the other: the window is narrow, the
            // function-key bar wraps and takes as little height as it can.
            if window.panels_orientation() == gtk::Orientation::Vertical {
                window.imp().button_slot.add_css_class("narrow-window");
            } else {
                window.imp().button_slot.remove_css_class("narrow-window");
            }
            if let Some(model) = window.imp().main_menu_button.menu_model() {
                lcmd_app::command_surfaces::update_panel_menu_labels(
                    &model,
                    window.panels_orientation(),
                );
            }
        });
        self.rebuild_command_surfaces(config);
        crate::commands::dynamic_run::follow_changes(self);
    }

    /// The list of commands added at run time changed: show it in the
    /// toolbar, function-key bar and menu, and bind the shortcuts of the new
    /// commands (and drop those of removed ones; the configuration keeps them).
    pub(crate) fn dynamic_commands_changed(&self) {
        let config = self.config_snapshot();
        crate::commands::shortcuts::install(self, &config.keymap.bindings);
        self.rebuild_command_surfaces(&config);
    }

    /// Types `input` (a command line ending in a line break) into the shell
    /// of the terminal panel, showing the panel; `finished` runs when the
    /// shell reports that the line ended.
    ///
    /// # Errors
    /// The terminal cannot start, or it is busy.
    #[cfg(embedded_terminal)]
    pub(crate) fn run_in_terminal_panel(
        &self,
        input: &str,
        finished: impl FnOnce(Option<i32>) + 'static,
    ) -> Result<(), String> {
        self.ensure_terminal()?;
        if !self.imp().shell_fullscreen.get() && !self.imp().terminal_slot.is_visible() {
            self.restore_terminal_height();
        }
        self.imp()
            .terminal
            .borrow()
            .as_ref()
            .ok_or_else(|| gettext("Terminal is unavailable"))?
            .feed_watched(input, finished)
            .map_err(|error| error.to_string())
    }

    /// The function-key buttons inside their slot.
    #[must_use]
    pub fn function_key_bar(&self) -> Option<adw::WrapBox> {
        self.imp().button_slot.child()?.downcast().ok()
    }

    pub(super) fn rebuild_command_surfaces(&self, config: &lcmd_core::Config) {
        match lcmd_app::command_surfaces::build(config) {
            Ok(surfaces) => {
                lcmd_app::command_surfaces::update_panel_menu_labels(
                    &surfaces.menu_model,
                    self.panels_orientation(),
                );
                self.imp()
                    .main_menu_button
                    .set_menu_model(Some(&surfaces.menu_model));
                self.imp().toolbar_slot.set_child(Some(&surfaces.toolbar));
                self.imp().button_slot.set_child(Some(&surfaces.button_bar));
                self.refresh_view_menu();
                self.refresh_policy_actions();
            }
            Err(error) => {
                eprintln!("{error}");
                self.notify(crate::window::notice::Notice::new(error).high());
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn install_command_line(&self) {
        let weak = self.downgrade();
        let result_window = weak.clone();
        let location = move || {
            weak.upgrade().map_or_else(
                || Location::Remote {
                    uri: "window unavailable".into(),
                },
                |window| window.location(window.active()),
            )
        };
        let on_result = move |result: lcmd_app::command_line::CommandResult| {
            let message = result.message();
            eprintln!("{message}");
            if let Some(window) = result_window.upgrade() {
                *window.imp().command_result.borrow_mut() = Some(message);
                let summary = match &result.outcome {
                    Ok(output) if output.status.success() => {
                        gettext("Command completed; output in log")
                    }
                    Ok(_) => gettext("Command failed; output in log"),
                    Err(error) => error.clone(),
                };
                let notice = crate::window::notice::Notice::new(summary)
                    .anywhere()
                    .replacing("command-result");
                window.notify(
                    if matches!(&result.outcome, Ok(output) if output.status.success()) {
                        notice
                    } else {
                        notice.high()
                    },
                );
            }
        };
        #[cfg(embedded_terminal)]
        let command_line = {
            let weak = self.downgrade();
            lcmd_app::command_line::CommandLine::with_terminal(
                location,
                on_result,
                move |command| {
                    let window = weak
                        .upgrade()
                        .ok_or_else(|| gettext("Window is unavailable"))?;
                    let location = window.location(window.active());
                    // The policy says whether the terminal works here (and why not).
                    if let Some(info) = window.panel_fs_info(window.active())
                        && let Err(denial) = lcmd_core::policy::check(
                            lcmd_core::FsOperation::OpenTerminal,
                            &lcmd_core::OpContext::at(&info),
                        )
                    {
                        return Err(denial.reason);
                    }
                    // Structural (and the fallback while the info is unknown): the
                    // shell needs a native directory.
                    if !matches!(location, Location::Local(_)) {
                        // Translators: {location} is a folder path or address.
                        return Err(gettext(
                            "Cannot execute commands in {location}: not a local folder",
                        )
                        .fill(&[("location", &location)]));
                    }
                    // The command runs in the background shell; its output stays
                    // in the terminal until it is shown (Ctrl+O), or until
                    // `terminal.command_line_output` shows it.
                    window.ensure_terminal()?;
                    let changes_folder = lcmd_app::command_line::parse_cd(command).is_some();
                    let refusal = window
                        .imp()
                        .terminal
                        .borrow()
                        .as_ref()
                        .and_then(|terminal| terminal.refusal(&location, changes_folder));
                    if let Some(refusal) = refusal {
                        return Err(refusal);
                    }
                    let finished_window = weak.clone();
                    window
                        .imp()
                        .terminal
                        .borrow()
                        .as_ref()
                        .ok_or_else(|| gettext("Terminal is unavailable"))?
                        .feed_watched(&format!("{command}\n"), move |status| {
                            if let Some(window) = finished_window.upgrade() {
                                window.command_line_finished(status);
                            }
                        })
                        .map_err(|error| error.to_string())
                },
            )
        };
        #[cfg(not(embedded_terminal))]
        let command_line = lcmd_app::command_line::CommandLine::new(location, on_result);
        let weak = self.downgrade();
        command_line.set_cd_handler(move |target| {
            weak.upgrade()
                .map_or(Ok(false), |window| window.change_directory(target))
        });
        let weak = self.downgrade();
        command_line.set_submit_handler(move || {
            if let Some(window) = weak.upgrade()
                && !window.config_snapshot().terminal.keep_command_line_focus
            {
                window.focus_active_panel();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if key != gtk::gdk::Key::Escape || !modifiers.is_empty() {
                return glib::Propagation::Proceed;
            }
            // The typed text and cursor stay; Ctrl+E returns to them.
            if let Some(window) = weak.upgrade() {
                window.focus_active_panel();
            }
            glib::Propagation::Stop
        });
        command_line.entry().add_controller(keys);
        self.imp().command_slot.append(command_line.widget());
        self.imp().command_line.set(command_line).ok();
    }

    /// A command from the command line ended in the terminal's shell with
    /// `status` (`None`: not known): show the terminal as
    /// `terminal.command_line_output` says. The focus stays where it is.
    #[cfg(embedded_terminal)]
    pub(super) fn command_line_finished(&self, status: Option<i32>) {
        if !self
            .config_snapshot()
            .terminal
            .command_line_output
            .shows(status)
            || self.imp().shell_fullscreen.get()
            || self.imp().terminal_slot.is_visible()
        {
            return;
        }
        self.restore_terminal_height();
    }

    /// `cd` typed in the command line: navigate the active panel.
    ///
    /// Returns `Ok(false)` to leave the command to the shell when directory
    /// following is disabled, so the panel and shell stay independent.
    pub(super) fn change_directory(
        &self,
        target: &lcmd_app::command_line::CdTarget,
    ) -> Result<bool, String> {
        #[cfg(embedded_terminal)]
        if !self.config_snapshot().terminal.follow_active_directory {
            return Ok(false);
        }
        // The paths of a distribution are its own: its shell reads them, and
        // the panel follows its report.
        #[cfg(embedded_terminal)]
        if self.panel_shell_in_wsl() && matches!(self.location(self.active()), Location::Local(_)) {
            return Ok(false);
        }
        let base = match self.location(self.active()) {
            Location::Local(path) => Some(path),
            #[cfg(embedded_terminal)]
            _ => match self.imp().terminal_location.borrow().as_ref() {
                Some(Location::Local(path)) => Some(path.clone()),
                _ => None,
            },
            #[cfg(not(embedded_terminal))]
            _ => None,
        };
        let directory = lcmd_app::command_line::resolve_cd(
            target,
            base.as_deref(),
            &glib::home_dir(),
            self.imp().directories.borrow().previous(),
        )?;
        self.dispatch(Msg::Navigate(Location::local(directory)));
        Ok(true)
    }

    /// Show the command line if hidden and focus it.
    pub(crate) fn focus_command_line(&self) {
        if self.imp().shell_fullscreen.get() {
            self.toggle_shell();
        }
        if !self.imp().command_slot.is_visible() {
            gio::prelude::ActionGroupExt::activate_action(self, "show-command-line", None);
        }
        if let Some(command_line) = self.command_line() {
            // Keep the text and cursor position (grab_focus selects all).
            command_line.entry().grab_focus_without_selecting();
        }
    }

    /// Ctrl+Enter / Ctrl+Shift+Enter: append the name (or full path) of the
    /// item under the panel cursor to the command line, shell-quoted and
    /// followed by one space. Text is always appended at the end, never
    /// replaced, and focus stays in the panel. A hidden command line is shown
    /// (without taking focus). The `..` row has no entry and is ignored.
    pub(crate) fn insert_into_command_line(&self, full_path: bool) {
        use lcmd_app::command_line::{append_word, full_path_text, shell_quote};
        let Some(entry) = self.panel(self.active()).selected_entry() else {
            return;
        };
        if !self.imp().command_slot.is_visible() {
            gio::prelude::ActionGroupExt::activate_action(self, "show-command-line", None);
        }
        let Some(command_line) = self.command_line() else {
            return;
        };
        let word = if full_path {
            full_path_text(&entry.location)
        } else {
            entry.name.to_string_lossy().into_owned()
        };
        let line = command_line.entry();
        // The command line types into the embedded terminal.
        #[cfg(embedded_terminal)]
        let shell = self.embedded_shell().unwrap_or_default();
        #[cfg(not(embedded_terminal))]
        let shell = Some(self.config_snapshot().terminal.shell.clone())
            .filter(|shell| !shell.is_empty())
            .or_else(|| std::env::var("SHELL").ok())
            .unwrap_or_default();
        let kind = lcmd_app::shell_integration::ShellKind::detect(&shell);
        #[cfg(embedded_terminal)]
        let (word, kind) = if self.panel_shell_in_wsl() {
            match self.word_for_distribution(&entry, full_path) {
                Ok(word) => word,
                Err(error) => {
                    self.show_setting_error(&error);
                    return;
                }
            }
        } else {
            (word, kind)
        };
        let text = append_word(&line.text(), &shell_quote(&word, kind));
        line.set_text(&text);
        line.set_position(-1);
    }

    /// The name (or full path) of `entry` as the shell of a distribution
    /// knows it, and that shell's kind.
    #[cfg(embedded_terminal)]
    fn word_for_distribution(
        &self,
        entry: &lcmd_core::Entry,
        full_path: bool,
    ) -> Result<(String, lcmd_app::shell_integration::ShellKind), String> {
        // Its drives are what it has mounted: the shell has to say.
        self.ensure_terminal()?;
        let terminal = self.imp().terminal.borrow();
        let terminal = terminal
            .as_ref()
            .ok_or_else(|| gettext("Terminal is unavailable"))?;
        let word = match &entry.location {
            Location::Local(path) if full_path => terminal
                .path_in_distribution(path)
                .map_err(|error| error.to_string())?,
            location if full_path => location.to_string(),
            _ => lcmd_core::wsl::linux_name(&entry.name.to_string_lossy()),
        };
        // Keys that the line editor would act on.
        if word.chars().any(char::is_control) {
            return Err(gettext("This name cannot be typed into a shell"));
        }
        Ok((word, terminal.kind()))
    }

    /// After an in-window dialog closes, GTK restores the focus to the widget
    /// that had it when the dialog opened. For a dialog started from a popup
    /// menu (the context menu, the main menu) that widget lives in the popover
    /// and is gone by then, so the focus falls back to the first focusable
    /// widget in the header and the arrows walk the menus. A dialog opened
    /// while the window itself has no focus widget (the popover holds it) thus
    /// gives the focus back to the active panel when it closes. Dialogs opened
    /// by a shortcut keep the default restore.
    pub(super) fn keep_focus_after_dialogs(&self) {
        // The popup-opened dialogs whose `closed` handler is already connected.
        let watched: Rc<RefCell<Vec<glib::WeakRef<adw::Dialog>>>> = Rc::default();
        // The last focus widget outside any dialog (None: nothing had focus).
        // The focus may already be inside the dialog when `visible-dialog`
        // changes, or still report none, so the focus at that moment cannot
        // tell where the dialog came from.
        let outside: Rc<RefCell<Option<glib::WeakRef<gtk::Widget>>>> = Rc::default();
        let record = outside.clone();
        // The last widget with the focus outside dialogs and popovers: where a
        // dialog over a tool page gives it back.
        let last: Rc<RefCell<Option<glib::WeakRef<gtk::Widget>>>> = Rc::default();
        let remember = last.clone();
        gtk::prelude::GtkWindowExt::connect_focus_widget_notify(self, move |window| {
            let focus = gtk::prelude::GtkWindowExt::focus(window);
            if focus
                .as_ref()
                .is_some_and(|focus| focus.ancestor(adw::Dialog::static_type()).is_some())
            {
                return;
            }
            if let Some(focus) = focus.as_ref().filter(|focus| !in_popover(focus)) {
                *remember.borrow_mut() = Some(focus.downgrade());
            }
            *record.borrow_mut() = focus.map(|focus| focus.downgrade());
        });
        adw::prelude::AdwApplicationWindowExt::connect_visible_dialog_notify(self, move |window| {
            let Some(dialog) = adw::prelude::AdwApplicationWindowExt::visible_dialog(window) else {
                return;
            };
            watched.borrow_mut().retain(|w| w.upgrade().is_some());
            let over_page = crate::window::inline_host::any_active(window);
            let known = watched
                .borrow()
                .iter()
                .any(|w| w.upgrade().as_ref() == Some(&dialog));
            // Over the panels only the first dialog of a stack can come from
            // the popup; the focus is then None. Stacked dialogs add nothing:
            // the first one closes last, or its close ends the whole stack.
            // Over a tool page every dialog is watched: one that follows
            // another (an answer asks again) would restore the focus to it.
            let from_popup = outside
                .borrow()
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
                .is_none_or(|focus| in_popover(&focus));
            if known || (!over_page && !watched.borrow().is_empty()) {
                return;
            }
            watched.borrow_mut().push(dialog.downgrade());
            let weak = window.downgrade();
            let last = last.clone();
            let closed_list = watched.clone();
            let handler = Rc::new(RefCell::new(None::<glib::SignalHandlerId>));
            let slot = handler.clone();
            let id = adw::prelude::AdwDialogExt::connect_closed(&dialog, move |dialog| {
                if let Some(id) = slot.borrow_mut().take() {
                    glib::prelude::ObjectExt::disconnect(dialog, id);
                }
                closed_list
                    .borrow_mut()
                    .retain(|w| w.upgrade().as_ref() != Some(dialog));
                let weak = weak.clone();
                let before = last.borrow().clone();
                // After libadwaita restored the focus to the vanished widget.
                glib::idle_add_local_once(move || {
                    let Some(window) = weak.upgrade() else {
                        return;
                    };
                    if adw::prelude::AdwApplicationWindowExt::visible_dialog(&window).is_some() {
                        return;
                    }
                    // A page hides the panels: never focus them behind it.
                    if crate::window::inline_host::any_active(&window) {
                        window.restore_page_focus(before.as_ref());
                    } else if window.terminal_has_focus() {
                        // Back in the terminal, where the user was typing.
                    } else if from_popup && window.is_active() {
                        window.focus_active_panel();
                    } else {
                        window.focus_on_cursor_row();
                    }
                });
            });
            *handler.borrow_mut() = Some(id);
        });
    }

    /// After a dialog over a tool page: keeps the focus if it is on a usable
    /// widget, else puts it back where it was (`before`) or, when that is
    /// gone, where the page wants it.
    fn restore_page_focus(&self, before: Option<&glib::WeakRef<gtk::Widget>>) {
        let usable = |widget: &gtk::Widget| {
            widget.is_mapped() && widget.is_sensitive() && !in_popover(widget)
        };
        if gtk::prelude::GtkWindowExt::focus(self).is_some_and(|focus| usable(&focus)) {
            return;
        }
        let before = before.and_then(glib::WeakRef::upgrade);
        if before.is_some_and(|widget| usable(&widget) && widget.grab_focus()) {
            return;
        }
        let Some(page) = crate::window::inline_host::top_id(self) else {
            return;
        };
        crate::window::inline_host::focus_page(self, page);
        // The page's choice can be the very widget that went away.
        if !gtk::prelude::GtkWindowExt::focus(self).is_some_and(|focus| usable(&focus))
            && let Some(content) = crate::window::inline_host::content(self, page)
        {
            focus_first(&content);
        }
    }

    pub(crate) fn focus_active_panel(&self) {
        let panel = self.panel(self.active());
        let brief = if panel.is_mapped() {
            panel.grid().is_mapped()
        } else {
            panel.is_brief()
        };
        if brief {
            panel.grid().grab_focus();
        } else {
            panel.view().grab_focus();
        }
        self.focus_on_cursor_row();
    }

    /// If the active panel's list has the focus, moves it to the cursor row.
    /// A list that was read again while a page or a dialog had the focus
    /// otherwise gets it back on its first row.
    pub(crate) fn focus_on_cursor_row(&self) {
        let panel = self.panel(self.active());
        if panel.list_holds_focus_widget() {
            panel.focus_cursor_row();
        }
    }
}

fn in_popover(widget: &gtk::Widget) -> bool {
    widget.is::<gtk::Popover>() || widget.ancestor(gtk::Popover::static_type()).is_some()
}

/// Gives the focus to the first widget below `widget` that takes it. (Tab
/// traversal from a widget that was just hidden finds none.)
fn focus_first(widget: &gtk::Widget) -> bool {
    if !widget.is_mapped() || !widget.is_sensitive() {
        return false;
    }
    if widget.is_focusable() && widget.grab_focus() {
        return true;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if focus_first(&current) {
            return true;
        }
        child = current.next_sibling();
    }
    false
}
