mod clipboard;
mod drops;
mod launch;
mod menus;
pub(crate) mod system_menu;
#[cfg(test)]
#[path = "tests/unit_tests.rs"]
mod tests;
#[cfg(windows)]
mod windows_clipboard;
#[cfg(windows)]
mod windows_drag;

mod smoke;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{AssociationConfig, Entry, Location, Mask, Side};
use lcmd_gio::default_open::OpenError;

pub(crate) use self::smoke::Smoke;
use crate::i18n::gettext;
use crate::window::LcmdWindow;

pub(crate) const DRAG_ACTIONS: gtk::gdk::DragAction =
    gtk::gdk::DragAction::COPY.union(gtk::gdk::DragAction::MOVE);

pub struct Interactions {
    window: glib::WeakRef<LcmdWindow>,
    open_with: RefCell<HashMap<String, gio::AppInfo>>,
    /// The open context menu, if any.
    context_popover: RefCell<Option<glib::WeakRef<gtk::PopoverMenu>>>,
    /// While the context menu of an unmarked row is open although other rows
    /// are marked: the menu acts on this row only.
    cursor_only: RefCell<Option<(Side, lcmd_core::EntryKey)>>,
    /// The drag over a panel of this window, if any.
    hover: RefCell<Option<drops::Hover>>,
    /// Which local folders the user can add to, as asked during the drag;
    /// `None` while the answer is on its way.
    folder_access: RefCell<HashMap<std::path::PathBuf, Option<bool>>>,
    /// The menu of the system, on Windows.
    system_menu: system_menu::SystemMenus,
}

/// The context menu items that split a file and join the parts of one.
fn append_split_items(section: &gio::Menu, entry: &Entry) {
    // Nothing is cut up or joined in the trash, where items are only restored,
    // copied out or deleted.
    if entry.is_dir_like() || lcmd_core::trash::is_trash(&entry.location) {
        return;
    }
    section.append(Some(&gettext("Split file…")), Some("win.split"));
    if lcmd_core::split::is_part_or_crc_name(&entry.name.to_string_lossy()) {
        section.append(Some(&gettext("Combine files…")), Some("win.combine"));
    }
}

impl Interactions {}

/// An entry describing a folder that is shown in a panel, for its properties.
fn folder_entry(location: &Location, local: &dyn lcmd_core::Vfs) -> Entry {
    if matches!(location, Location::Local(_))
        && let Ok(mut entry) = local.stat(location)
    {
        if entry.name.is_empty() {
            entry.name = location.to_string().into();
        }
        return entry;
    }
    let metadata = local_path(location).and_then(|path| std::fs::metadata(path).ok());
    Entry {
        name: match location {
            Location::Local(path) => path.file_name().map(std::ffi::OsStr::to_os_string),
            Location::Archive { inner, .. } => {
                inner.0.file_name().map(std::ffi::OsStr::to_os_string)
            }
            _ => None,
        }
        .unwrap_or_else(|| location.to_string().into()),
        location: location.clone(),
        kind: lcmd_core::EntryKind::Dir,
        size: None,
        modified: metadata.as_ref().and_then(|data| data.modified().ok()),
        created: metadata.as_ref().and_then(|data| data.created().ok()),
        attrs: lcmd_core::Attrs::default(),
        content_type: None,
        extra: lcmd_core::Properties::default(),
    }
}

fn local_path(location: &Location) -> Option<&Path> {
    match location {
        Location::Local(path) => Some(path),
        _ => None,
    }
}

/// The `x-special/gnome-copied-files` clipboard text: the action, then one
/// URI per line, separated by plain newlines and without a final one.
/// Nautilus does not accept the CR LF of `text/uri-list` here (it would
/// try to open a file whose name ends in a carriage return).
#[cfg(any(not(windows), test))]
fn gnome_copied_files(uris: &[String], cut: bool) -> String {
    let mut text = String::from(if cut { "cut" } else { "copy" });
    for uri in uris {
        text.push('\n');
        text.push_str(uri);
    }
    text
}

/// Clipboard format KDE applications use to tell a cut ("1") from a copy.
const KDE_CUT_SELECTION: &str = "application/x-kde-cutselection";

fn parse_clipboard_uris(contents: &str, mime_type: &str) -> (Vec<PathBuf>, bool) {
    let mut lines = contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let first = lines.next();
    let moving = mime_type == "x-special/gnome-copied-files" && first == Some("cut");
    let mut uris = Vec::new();
    if (mime_type != "x-special/gnome-copied-files" || !matches!(first, Some("copy" | "cut")))
        && let Some(first) = first
    {
        uris.push(first);
    }
    uris.extend(lines);
    let paths = uris
        .into_iter()
        .filter(|uri| uri.starts_with("file://"))
        .filter_map(|uri| lcmd_gio::file_for_uri(uri).path())
        .collect();
    (paths, moving)
}

#[cfg(unix)]
fn descendants(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut result = Vec::new();
    let mut pending = vec![root.as_ref().clone().upcast::<gtk::Widget>()];
    while let Some(widget) = pending.pop() {
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            pending.push(current);
        }
        result.push(widget);
    }
    result
}

fn same_filesystem(source: &Path, target: &Location) -> bool {
    let Some(target) = local_path(target) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        source
            .metadata()
            .ok()
            .zip(target.metadata().ok())
            .is_some_and(|(source, target)| source.dev() == target.dev())
    }
    #[cfg(windows)]
    {
        source.components().next() == target.components().next()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (source, target);
        false
    }
}

fn open_configured_association(
    associations: &[AssociationConfig],
    path: &Path,
    launch: impl FnOnce(&str, &Path) -> Result<(), std::io::Error>,
) -> Option<Result<(), std::io::Error>> {
    let name = path.file_name()?.to_string_lossy();
    for association in associations {
        if association.mask.trim().is_empty() {
            continue;
        }
        let Ok(mask) = Mask::parse(&association.mask) else {
            continue;
        };
        if mask.matches(&name) {
            return Some(launch(&association.command, path));
        }
    }
    None
}

/// Starts the configured `command` for `path`. `failed_later` is told what went
/// wrong after Windows was asked for the program's rights
/// ([`lcmd_gio::default_open::spawn_or_ask`]).
pub(crate) fn run_configured_command(
    command: &str,
    path: &Path,
    context: Option<&gio::AppLaunchContext>,
    failed_later: impl FnOnce(std::io::Error) + 'static,
) -> Result<(), std::io::Error> {
    let mut args = split_command(command);
    if args.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "command is empty",
        ));
    }
    let file = path.as_os_str();
    let mut inserted = false;
    let program = args.remove(0);
    let mut arguments: Vec<std::ffi::OsString> = args
        .iter()
        .map(|argument| {
            inserted |= argument.contains("%f") || argument.contains("{}");
            fill_placeholders(argument, file)
        })
        .collect();
    if !inserted && !program.contains("%f") && !program.contains("{}") {
        arguments.push(file.to_owned());
    }
    let mut command = Command::new(fill_placeholders(&program, file));
    lcmd_core::platform::host_env::restore_host_env(&mut command);
    if let Some(context) = context {
        crate::launch::launch_context::give_activation(&mut command, context);
    }
    command.args(arguments);
    lcmd_gio::default_open::spawn_or_ask(&mut command, move |error| {
        failed_later(std::io::Error::other(error.message().to_owned()));
    })
    .map(|_| ())
}

/// [`run_configured_command`] once the program and the file answer (off the
/// main thread); `failed` is told why it could not be started.
pub(crate) fn start_configured_command(
    window: &LcmdWindow,
    command: &str,
    path: &Path,
    failed: impl FnOnce(&LcmdWindow, std::io::Error) + 'static,
) {
    let program = split_command(command)
        .first()
        .map(|program| PathBuf::from(fill_placeholders(program, path.as_os_str())))
        .unwrap_or_default();
    let name = program
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let command = command.to_owned();
    let path = path.to_path_buf();
    crate::launch::slow_lookup::before_start(
        window,
        &name,
        vec![program, path.clone()],
        move |window| {
            let context = crate::launch::launch_context::for_widget(window);
            // Told once: now, or when the question for rights is answered.
            let failed = Rc::new(Cell::new(Some(failed)));
            let later = {
                let failed = Rc::clone(&failed);
                let weak = window.downgrade();
                move |error| {
                    if let (Some(window), Some(failed)) = (weak.upgrade(), failed.take()) {
                        failed(&window, error);
                    }
                }
            };
            if let Err(error) = run_configured_command(&command, &path, Some(&context), later)
                && let Some(failed) = failed.take()
            {
                failed(window, error);
            }
        },
    );
}

/// `argument` with every `%f` and `{}` replaced by `file`, in one pass: a file
/// name that holds a placeholder itself stays as it is.
pub(crate) fn fill_placeholders(argument: &str, file: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut filled = std::ffi::OsString::new();
    let mut rest = argument;
    while let Some(at) = ["%f", "{}"]
        .iter()
        .filter_map(|placeholder| rest.find(placeholder))
        .min()
    {
        filled.push(&rest[..at]);
        filled.push(file);
        rest = &rest[at + 2..];
    }
    filled.push(rest);
    filled
}

#[cfg(not(test))]
fn launch_default_text_editor(
    path: &Path,
    context: Option<&gio::AppLaunchContext>,
) -> Result<(), lcmd_gio::default_open::TextEditorError> {
    lcmd_gio::default_open::launch_text_editor(path, context)
}

#[cfg(not(test))]
fn launch_default_file(
    path: &Path,
    context: Option<&gio::AppLaunchContext>,
    completed: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    lcmd_gio::default_open::launch_default_file_async(path, context, completed);
}

/// Windows: opens a local file as Explorer does, off the main thread.
#[cfg(not(test))]
fn open_with_shell(path: &Path, completed: impl FnOnce(Result<(), glib::Error>) + 'static) {
    lcmd_gio::default_open::launch_shell_file_async(path, completed);
}

/// The shell gets no launch context, so the tests see the path it was given
/// (`launch_seam::take_shell_opened`). One that hangs runs like the real one,
/// off the main thread (`launch_seam::hang_shell`).
#[cfg(test)]
fn open_with_shell(path: &Path, completed: impl FnOnce(Result<(), glib::Error>) + 'static) {
    launch_seam::record_shell_opened(path);
    match launch_seam::hanging_shell() {
        Some(call) => lcmd_gio::default_open::launch_off_thread(call, completed),
        None => completed(Ok(())),
    }
}

#[cfg(not(test))]
fn launch_default_uri(
    uri: &str,
    context: Option<&gio::AppLaunchContext>,
    completed: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    lcmd_gio::default_open::launch_default_uri_async(uri, context, completed);
}

/// The GUI tests never start programs: they record the context each launch
/// would have got.
#[cfg(test)]
fn launch_default_file(
    path: &Path,
    context: Option<&gio::AppLaunchContext>,
    completed: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    let name = path.file_name().map(|name| name.to_string_lossy());
    seam_launch(name.as_deref().unwrap_or_default(), context, completed);
}

/// What the real launch decides before it starts anything: no registered
/// application means [`OpenError::NoDefaultApplication`]. The tests choose
/// which names count as unhandled (`launch_seam::set_unhandled`); the host's
/// MIME database does not matter to them.
#[cfg(test)]
fn seam_launch(
    name: &str,
    context: Option<&gio::AppLaunchContext>,
    completed: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    if launch_seam::unhandled(name) {
        let (content_type, _) = gio::content_type_guess(Some(name), None);
        completed(Err(OpenError::NoDefaultApplication {
            content_type: content_type.to_string(),
        }));
        return;
    }
    launch_seam::record_launched(name);
    crate::launch::launch_context::seam::record(context);
    completed(Ok(()));
}

/// Whether local files are opened by the Windows shell.
fn uses_shell() -> bool {
    #[cfg(test)]
    if launch_seam::shell_in_use() {
        return true;
    }
    cfg!(windows)
}

#[cfg(test)]
fn launch_default_uri(
    uri: &str,
    context: Option<&gio::AppLaunchContext>,
    completed: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    let name = uri.rsplit('/').next().unwrap_or_default();
    seam_launch(name, context, completed);
}

#[cfg(test)]
fn launch_default_text_editor(
    _path: &Path,
    context: Option<&gio::AppLaunchContext>,
) -> Result<(), lcmd_gio::default_open::TextEditorError> {
    crate::launch::launch_context::seam::record(context);
    if editor_seam::no_default() {
        Err(lcmd_gio::default_open::TextEditorError::NoDefault)
    } else {
        Ok(())
    }
}

/// Test seam for the editor launch: what F4 and "New file" would have started.
#[cfg(test)]
pub(crate) mod editor_seam {
    use super::{EditorChoice, Path, PathBuf};
    use std::cell::{Cell, RefCell};

    thread_local! {
        static LAUNCHES: RefCell<Vec<(EditorChoice, PathBuf)>> = const { RefCell::new(Vec::new()) };
        static NO_DEFAULT: Cell<bool> = const { Cell::new(false) };
        static MAY_START: Cell<bool> = const { Cell::new(false) };
    }

    /// Whether the configured editor command is really started.
    pub(super) fn may_start() -> bool {
        MAY_START.with(Cell::get)
    }

    pub(crate) fn allow_start() {
        MAY_START.with(|flag| flag.set(true));
    }

    pub(super) fn record(choice: &EditorChoice, path: &Path) {
        LAUNCHES.with(|launches| {
            launches
                .borrow_mut()
                .push((choice.clone(), path.to_path_buf()));
        });
    }

    pub(super) fn no_default() -> bool {
        NO_DEFAULT.with(Cell::get)
    }

    /// Simulates a desktop without a default text editor.
    pub(crate) fn set_no_default(value: bool) {
        NO_DEFAULT.with(|flag| flag.set(value));
    }

    /// The launches since the last call.
    pub(crate) fn take() -> Vec<(EditorChoice, PathBuf)> {
        LAUNCHES.with(|launches| std::mem::take(&mut *launches.borrow_mut()))
    }
}

/// What F4 opens a file with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditorChoice {
    /// The command of Preferences > External editor command.
    Command(String),
    /// No command configured: the desktop's default application for `text/plain`.
    DefaultTextEditor,
}

/// The editor for the configured command (`general.editor_cmd`): a non-blank
/// command wins, an empty one means the default text editor.
pub(crate) fn editor_choice(configured: &str) -> EditorChoice {
    if configured.trim().is_empty() {
        EditorChoice::DefaultTextEditor
    } else {
        EditorChoice::Command(configured.to_owned())
    }
}

/// Splits a command line into words: whitespace separates, single and double
/// quotes group, and a backslash escapes the next character, except on Windows,
/// where it is an ordinary character so that `"C:\Program Files\x\x.exe"` and
/// `C:\tools\open.cmd` keep their separators.
pub(crate) fn split_command(command: &str) -> Vec<String> {
    split_command_with(command, cfg!(windows))
}

fn split_command_with(command: &str, backslash_is_literal: bool) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for character in command.chars() {
        if escaped {
            current.push(character);
            escaped = false;
        } else if character == '\\' && quote != Some('\'') && !backslash_is_literal {
            escaped = true;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if quote.is_none() && character.is_whitespace() {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if escaped {
        current.push('\\');
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

/// Rows of a duplicate search: the helpers that pick the files to delete.
fn append_duplicate_marks(section: &gio::Menu, entry: &Entry) {
    if lcmd_core::duplicates::group_of(entry).is_some() {
        section.append(
            Some(&gettext("Mark all but the first in each group")),
            Some("win.mark-duplicates-but-first"),
        );
        section.append(
            Some(&gettext("Mark all but the newest in each group")),
            Some("win.mark-duplicates-but-newest"),
        );
    }
}

/// Test control of which file names have no default application, and what the
/// Windows shell would have opened.
#[cfg(test)]
pub(crate) mod launch_seam {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    type ShellCall = Box<dyn FnOnce() -> std::io::Result<()> + Send>;

    thread_local! {
        static HANGING: RefCell<Option<ShellCall>> = const { RefCell::new(None) };
        static SHELL_OPENED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        static UNHANDLED_SUFFIXES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static LAUNCHED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn record_launched(name: &str) {
        LAUNCHED.with(|list| list.borrow_mut().push(name.to_owned()));
    }

    /// The names of the files given to their default application since the last
    /// call.
    pub(crate) fn take_launched() -> Vec<String> {
        LAUNCHED.with(|list| std::mem::take(&mut *list.borrow_mut()))
    }

    /// File names ending in one of these have no default application.
    pub(crate) fn set_unhandled(suffixes: &[&str]) {
        UNHANDLED_SUFFIXES.with(|list| {
            *list.borrow_mut() = suffixes.iter().map(|s| (*s).to_owned()).collect();
        });
    }

    /// Files are opened by the shell (also off Windows), and its next call
    /// runs `call`.
    pub(crate) fn hang_shell(call: impl FnOnce() -> std::io::Result<()> + Send + 'static) {
        HANGING.with(|hanging| *hanging.borrow_mut() = Some(Box::new(call)));
    }

    /// Whether a call of [`hang_shell`] is waiting to be made.
    pub(super) fn shell_in_use() -> bool {
        HANGING.with(|hanging| hanging.borrow().is_some())
    }

    pub(super) fn hanging_shell() -> Option<ShellCall> {
        HANGING.with(|hanging| hanging.borrow_mut().take())
    }

    pub(super) fn record_shell_opened(path: &Path) {
        SHELL_OPENED.with(|list| list.borrow_mut().push(path.to_path_buf()));
    }

    /// The files given to the Windows shell since the last call.
    pub(crate) fn take_shell_opened() -> Vec<PathBuf> {
        SHELL_OPENED.with(|list| std::mem::take(&mut *list.borrow_mut()))
    }

    pub(super) fn unhandled(name: &str) -> bool {
        UNHANDLED_SUFFIXES.with(|list| list.borrow().iter().any(|s| name.ends_with(s.as_str())))
    }
}
