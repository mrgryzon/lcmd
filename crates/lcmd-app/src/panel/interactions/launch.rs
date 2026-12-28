use std::path::Path;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::{BasicPlatform, Entry, EntryKind, Location, PlatformServices};
use lcmd_gio::default_open::OpenError;

#[cfg(test)]
use super::editor_seam;
use super::{
    EditorChoice, Interactions, editor_choice, folder_entry, launch_default_file,
    launch_default_text_editor, launch_default_uri, local_path, open_configured_association,
    open_with_shell, start_configured_command, uses_shell,
};
use crate::i18n::{Fill, gettext};
use crate::launch::slow_lookup::{Pending, before_start};
use crate::window::LcmdWindow;

impl Interactions {
    pub(crate) fn activate(&self, action: &str) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let selected = window.panel(side).selected_entry();
        match action {
            "clipboard-copy" => self.copy_to_clipboard(false),
            "clipboard-cut" => self.copy_to_clipboard(true),
            "clipboard-paste" => self.paste(),
            "copy-names" => self.copy_text(lcmd_core::clipboard_text::TextKind::Names),
            "copy-paths" => self.copy_text(lcmd_core::clipboard_text::TextKind::Paths),
            "context-open" | "context-enter" => window.activate_selected(),
            "context-rename" => {
                // Inline editing takes the focus: start it after the menu has
                // closed, or the popover's focus restore would end the edit.
                let weak = window.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(window) = weak.upgrade() {
                        window.operations().rename();
                    }
                });
            }
            "context-trash" => window.operations().delete(false),
            "context-delete" => window.operations().delete(true),
            "context-open-terminal" => window.open_terminal_here(),
            "context-folder-properties" => {
                let location = window.location(window.active());
                crate::properties::open(
                    &window,
                    vec![folder_entry(&location, window.registry().local().as_ref())],
                    window.active(),
                    crate::properties::Page::General,
                );
            }
            "context-paste-folder" => {
                if let Some(entry) = selected.filter(|entry| entry.is_dir_like()) {
                    self.paste_into(Some(entry.location.clone()));
                }
            }
            "context-properties" | "context-calculate-size" => {
                self.open_properties(crate::properties::Page::General);
            }
            "context-change-attributes" => {
                self.open_properties(crate::properties::Page::Permissions);
            }
            "external-editor" => {
                if let Some(entry) = selected {
                    self.open_editor(&entry);
                }
            }
            _ => {}
        }
    }

    pub fn open_default(&self, entry: &Entry) {
        if let Some(window) = self.window.upgrade()
            && crate::archives::archive_open::refuse_special(&window, entry)
        {
            return;
        }
        if entry.is_dir_like() {
            if let Some(window) = self.window.upgrade() {
                window.dispatch(lcmd_core::Msg::Navigate(entry.location.clone()));
            }
            return;
        }
        // No desktop application can open a cloud object by its URI: it opens
        // in lcmd's viewer (which reads it in ranges), like F3.
        if matches!(&entry.location, Location::Remote { uri } if lcmd_core::network::is_cloud_uri(uri))
        {
            if let Some(window) = self.window.upgrade() {
                crate::viewer::viewer_integration::open_viewer(&window);
            }
            return;
        }
        if self.open_association(entry) {
            return;
        }
        // A second Enter while the launch is under way opens nothing more.
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let what = format!("launch {}", entry.location);
        let Some(pending) = Pending::claim(&window, what) else {
            return;
        };
        let weak_window = self.window.clone();
        let opened = Arc::new(entry.clone());
        let completed = move |result: Result<(), OpenError>| {
            drop(pending);
            if let Err(error) = result {
                // Nothing is registered for the type: not an error, lcmd's own
                // "Open with" chooser lets the user pick an application.
                if matches!(error, OpenError::NoDefaultApplication { .. })
                    && let Some(window) = weak_window.upgrade()
                {
                    crate::launch::open_with::present_for(&window, opened);
                    return;
                }
                if let Some(window) = weak_window.upgrade() {
                    window.show_setting_error(
                        &gettext("Could not open file: {error}").fill(&[("error", &error)]),
                    );
                } else {
                    eprintln!("Could not open file: {error}");
                }
            }
        };
        match &entry.location {
            Location::Local(path) => {
                // Windows: the shell opens the file as Explorer does (GIO hands
                // the handler a forward-slash path, and fails on long paths).
                if uses_shell() {
                    open_with_shell(path, move |result| {
                        completed(result.map_err(OpenError::from));
                    });
                } else if BasicPlatform.capabilities().flatpak_sandbox {
                    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
                    launcher.launch(
                        self.window.upgrade().as_ref(),
                        None::<&gio::Cancellable>,
                        move |result| completed(result.map_err(OpenError::from)),
                    );
                } else {
                    let context = self.launch_context();
                    launch_default_file(path, context.as_ref(), completed);
                }
            }
            // No application can read a place of a plugin or a server of a
            // built-in client by its address: a temporary copy.
            Location::Remote { .. }
                if crate::archives::archive_open::only_through_copy(&entry.location) =>
            {
                if let Some(window) = self.window.upgrade() {
                    crate::archives::archive_open::open(&window, entry);
                }
            }
            Location::Remote { uri } => {
                let context = self.launch_context();
                launch_default_uri(uri, context.as_ref(), completed);
            }
            // A member of an archive or disk image: extracted to a temporary
            // folder first.
            Location::Archive { .. } => {
                if let Some(window) = self.window.upgrade() {
                    crate::archives::archive_open::open(&window, entry);
                }
            }
            Location::Virtual { .. } => {}
        }
    }

    /// The launch context for what the user just asked to open (see
    /// [`crate::launch::launch_context`]); `None` once the window is gone.
    pub(crate) fn launch_context(&self) -> Option<gio::AppLaunchContext> {
        self.window
            .upgrade()
            .map(|window| crate::launch::launch_context::for_widget(&window))
    }

    /// Starts the command of the file association that matches `entry`; false
    /// when none does.
    pub(super) fn open_association(&self, entry: &Entry) -> bool {
        let Some(path) = local_path(&entry.location) else {
            return false;
        };
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        // Read now, so a Preferences change applies to the next file opened.
        let associations = window.config_snapshot().associations;
        open_configured_association(&associations, path, |command, path| {
            start_configured_command(&window, command, path, |window, error| {
                window.interactions().show_error(
                    &gettext("Could not open file: {error}").fill(&[("error", &error)]),
                );
            });
            Ok(())
        })
        .is_some()
    }

    pub(super) fn open_editor(&self, entry: &Entry) {
        if !matches!(entry.kind, EntryKind::File | EntryKind::Symlink { .. }) {
            return;
        }
        if let Some(path) = local_path(&entry.location) {
            self.open_in_editor(path);
        } else {
            self.say_why_not_editable(entry);
        }
    }

    /// Says why the editor cannot open `entry`: in search results and other
    /// lists the command is enabled, whatever the file system of the row.
    fn say_why_not_editable(&self, entry: &Entry) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let folder = lcmd_core::parent_location(&entry.location);
        let info = window
            .registry()
            .info(folder.as_ref().unwrap_or(&entry.location));
        if let Err(denial) = lcmd_core::policy::check(
            lcmd_core::FsOperation::Edit,
            &lcmd_core::OpContext::new().source(&info),
        ) {
            window.show_denial(&denial);
        }
    }

    /// Opens a local file the way F4 does: in the configured editor command, else
    /// in the desktop's default text editor ([`editor_choice`]).
    pub(crate) fn open_in_editor(&self, path: &Path) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let configured = window.config_snapshot().general.editor_cmd;
        let choice = editor_choice(&configured);
        #[cfg(test)]
        editor_seam::record(&choice, path);
        match choice {
            EditorChoice::Command(command) => self.run_editor_command(&command, path),
            EditorChoice::DefaultTextEditor => self.open_in_text_editor(&window, path),
        }
    }

    /// Starts the configured editor command (in the GUI tests only when they
    /// allow it, `editor_seam::allow_start`).
    pub(super) fn run_editor_command(&self, command: &str, path: &Path) {
        #[cfg(test)]
        if !editor_seam::may_start() {
            return;
        }
        let Some(window) = self.window.upgrade() else {
            return;
        };
        start_configured_command(&window, command, path, |window, error| {
            window.interactions().show_error(
                &gettext("Could not launch editor: {error}").fill(&[("error", &error)]),
            );
        });
    }

    /// The default application for `text/plain`, whatever the file's own type.
    /// Inside a Flatpak sandbox the host's defaults cannot be read: the file
    /// launcher of the desktop portal opens the file with the application that
    /// the portal picks for the file itself, which is not always a text editor.
    pub(super) fn open_in_text_editor(&self, window: &LcmdWindow, path: &Path) {
        if BasicPlatform.capabilities().flatpak_sandbox {
            let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
            let weak = self.window.clone();
            launcher.launch(Some(window), None::<&gio::Cancellable>, move |result| {
                if let (Err(error), Some(window)) = (result, weak.upgrade()) {
                    window.notify(crate::window::notice::Notice::new(
                        gettext("Could not launch editor: {error}").fill(&[("error", &error)]),
                    ));
                }
            });
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let file = path.to_path_buf();
        before_start(window, &name, vec![file.clone()], move |window| {
            window.interactions().start_text_editor(window, &file);
        });
    }

    /// The launch of [`Self::open_in_text_editor`], once the file answers.
    fn start_text_editor(&self, window: &LcmdWindow, path: &Path) {
        let context = self.launch_context();
        match launch_default_text_editor(path, context.as_ref()) {
            Ok(()) => {}
            Err(lcmd_gio::default_open::TextEditorError::NoDefault) => {
                window.notify(
                    crate::window::notice::Notice::new(gettext("No default text editor is set"))
                        .high()
                        .action(gettext("Choose application"), |window| {
                            crate::launch::open_with::open_chooser(window);
                        }),
                );
            }
            Err(lcmd_gio::default_open::TextEditorError::Launch(error)) => {
                self.show_error(
                    &gettext("Could not launch editor: {error}").fill(&[("error", &error)]),
                );
            }
        }
    }

    pub(super) fn launch_with(&self, id: &str) {
        let Some(app) = self.open_with.borrow().get(id).cloned() else {
            return;
        };
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let Some(entry) = window.panel(window.active()).selected_entry() else {
            return;
        };
        // The marked files, as the chooser takes them, when the menu's
        // applications (those for the file under the cursor) are theirs too.
        let content_type = crate::launch::open_with::content_type_of(&entry);
        let mut files = crate::launch::open_with::targets(&window);
        if files
            .first()
            .is_none_or(|first| crate::launch::open_with::content_type_of(first) != content_type)
        {
            files = vec![entry];
        }
        let locations: Vec<Location> = files.iter().map(|file| file.location.clone()).collect();
        if let Some(message) = crate::launch::open_with::out_of_reach_message(&app, &locations) {
            self.show_error(&message);
            return;
        }
        let paths = crate::launch::open_with::start_paths(&app, &locations);
        before_start(&window, &app.display_name(), paths, move |window| {
            let context = crate::launch::launch_context::for_widget(window);
            let weak = window.downgrade();
            let opened = app.clone();
            lcmd_gio::GioPlatform::launch_async(&app, &locations, Some(&context), move |result| {
                if let (Err(error), Some(window)) = (result, weak.upgrade()) {
                    window.interactions().show_error(
                        // Translators: {app} is the name of an application, {error} the error message.
                        &gettext("Could not open with {app}: {error}")
                            .fill(&[("app", &opened.display_name()), ("error", &error)]),
                    );
                }
            });
        });
    }
}
