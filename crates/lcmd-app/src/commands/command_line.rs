//! Standalone command line for a local panel location.
//!
//! The location provider is queried on activation, and results are delivered
//! to the main thread through a callback.

use std::cell::RefCell;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::Location;

use crate::i18n::{Fill, gettext};

const HISTORY_LIMIT: usize = 100;
const OUTPUT_LIMIT: usize = 64 * 1024;
type CommandHandler = Box<dyn Fn(&str) -> Result<(), String>>;
type CdHandler = Box<dyn Fn(&CdTarget) -> Result<bool, String>>;
type SubmitHandler = Box<dyn Fn()>;

/// Target of a simple `cd` command typed in the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdTarget {
    /// `cd` or `cd ~`.
    Home,
    /// `cd -`.
    Previous,
    /// `cd ~/relative`.
    HomeRelative(PathBuf),
    /// An absolute path, or one relative to the current directory.
    Path(PathBuf),
}

/// Parse a simple `cd` command.
///
/// Supports no argument, `-`, `--`, `~` and `~/path`, single and double
/// quotes and backslash escapes. On Windows a backslash separates folders and
/// escapes nothing, and, as with `cmd`, a path with spaces needs no quotes.
/// Returns `None` for anything the application
/// cannot resolve itself (options, several arguments, `~user`, variables,
/// command substitution, globbing, redirections or compound commands); such
/// commands are left to the shell.
#[must_use]
pub fn parse_cd(command: &str) -> Option<CdTarget> {
    parse_cd_with(command, cfg!(windows))
}

/// [`parse_cd`] by the rules of Windows (`windows`) or of a POSIX shell.
fn parse_cd_with(command: &str, windows: bool) -> Option<CdTarget> {
    let words = split_words(command, windows)?;
    let (first, arguments) = words.split_first()?;
    if first.text != "cd" || first.quoted {
        return None;
    }
    let arguments = match arguments {
        [separator, rest @ ..] if separator.text == "--" && !separator.quoted => rest,
        _ => arguments,
    };
    match arguments {
        [] => Some(CdTarget::Home),
        [word] if word.text == "-" && !word.quoted => Some(CdTarget::Previous),
        [word] if word.text.is_empty() || (word.text.starts_with('-') && !word.quoted) => None,
        [word] if word.tilde => {
            let rest = word.text.strip_prefix('~')?;
            if rest.is_empty() {
                Some(CdTarget::Home)
            } else {
                let separators: &[char] = if windows { &['/', '\\'] } else { &['/'] };
                let rest = rest.strip_prefix(separators)?;
                let rest = rest.trim_start_matches(separators);
                Some(CdTarget::HomeRelative(PathBuf::from(rest)))
            }
        }
        [word] => Some(CdTarget::Path(PathBuf::from(&word.text))),
        // `cd C:\Program Files`, the spaces as typed. Not with a switch such
        // as `/d`, nor where quotes or `~` say that these are several words.
        [word, ..]
            if windows
                && !word.text.starts_with(['-', '/'])
                && arguments.iter().all(|word| !word.quoted && !word.tilde) =>
        {
            let rest = command.trim().strip_prefix("cd")?.trim_start();
            Some(CdTarget::Path(PathBuf::from(rest)))
        }
        _ => None,
    }
}

/// Resolve a `cd` target to an existing directory, like a shell's logical `cd`.
///
/// `base` is the current local directory, if any; `previous` the directory
/// `cd -` returns to. `..` components are removed lexically.
///
/// # Errors
/// Returns a user-facing message for a missing previous directory, a relative
/// path without a local base, or a target that is not an existing directory.
pub fn resolve_cd(
    target: &CdTarget,
    base: Option<&Path>,
    home: &Path,
    previous: Option<&Path>,
) -> Result<PathBuf, String> {
    let path = match target {
        CdTarget::Home => home.to_owned(),
        CdTarget::Previous => previous
            .ok_or_else(|| gettext("cd: no previous folder"))?
            .to_owned(),
        CdTarget::HomeRelative(relative) => home.join(relative),
        CdTarget::Path(path) if path.is_absolute() => path.clone(),
        CdTarget::Path(path) => base
            .ok_or_else(|| {
                // Translators: "cd" is the shell command; {path} is the folder typed after it.
                gettext("cd: {path}: the current location is not a local folder")
                    .fill(&[("path", &path.display())])
            })?
            .join(path),
    };
    let path = normalize_lexically(&path);
    if path.is_dir() {
        Ok(path)
    } else if path.exists() {
        // Translators: "cd" is the shell command; {path} is a file or folder path.
        Err(gettext("cd: {path}: Not a folder").fill(&[("path", &path.display())]))
    } else {
        // Translators: "cd" is the shell command; {path} is a file or folder path.
        Err(gettext("cd: {path}: No such folder").fill(&[("path", &path.display())]))
    }
}

fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

/// The current and previous local directory, as a shell's `$PWD`/`$OLDPWD`.
#[derive(Debug, Default)]
pub struct DirectoryTracker {
    current: Option<PathBuf>,
    previous: Option<PathBuf>,
}

impl DirectoryTracker {
    /// Record the current directory; a change makes the old one `previous`.
    pub fn observe(&mut self, directory: &Path) {
        if self.current.as_deref() != Some(directory) {
            self.previous = self.current.replace(directory.to_owned());
        }
    }

    #[must_use]
    pub fn previous(&self) -> Option<&Path> {
        self.previous.as_deref()
    }
}

#[derive(Debug, Default)]
struct Word {
    text: String,
    quoted: bool,
    tilde: bool,
}

fn split_words(command: &str, windows: bool) -> Option<Vec<Word>> {
    let mut words = Vec::new();
    let mut word: Option<Word> = None;
    let mut chars = command.trim().chars();
    while let Some(character) = chars.next() {
        match character {
            ' ' | '\t' => {
                if let Some(word) = word.take() {
                    words.push(word);
                }
            }
            '\'' => {
                let current = word.get_or_insert_with(Word::default);
                current.quoted = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        other => current.text.push(other),
                    }
                }
            }
            '"' => {
                let current = word.get_or_insert_with(Word::default);
                current.quoted = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' if !windows => match chars.next()? {
                            escaped @ ('"' | '\\' | '$' | '`') => current.text.push(escaped),
                            other => {
                                current.text.push('\\');
                                current.text.push(other);
                            }
                        },
                        other => current.text.push(other),
                    }
                }
            }
            '\\' if !windows => {
                let current = word.get_or_insert_with(Word::default);
                current.quoted = true;
                match chars.next()? {
                    '\n' => return None,
                    escaped => current.text.push(escaped),
                }
            }
            ';' | '&' | '|' | '<' | '>' | '(' | ')' | '$' | '`' | '*' | '?' | '[' | ']' | '{'
            | '}' | '!' | '\n' | '\r' => return None,
            '#' if word.is_none() => return None,
            '~' if word.is_none() => {
                word = Some(Word {
                    text: "~".into(),
                    quoted: false,
                    tilde: true,
                });
            }
            other => word.get_or_insert_with(Word::default).text.push(other),
        }
    }
    words.extend(word);
    Some(words)
}

/// Completion of a shell command, or an explicit launch/read error.
#[derive(Debug)]
pub struct CommandResult {
    pub command: String,
    pub directory: Option<PathBuf>,
    pub outcome: Result<CommandOutput, String>,
}

#[derive(Debug)]
pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl CommandResult {
    /// Render a result for a log or other text output surface.
    #[must_use]
    pub fn message(&self) -> String {
        let directory = self.directory.as_ref().map_or_else(
            || gettext("non-local location"),
            |path| path.display().to_string(),
        );
        match &self.outcome {
            Ok(output) => {
                let mut message = format!("{} ($ {})\n{}", directory, self.command, output.status);
                for (name, text, truncated) in [
                    ("stdout", &output.stdout, output.stdout_truncated),
                    ("stderr", &output.stderr, output.stderr_truncated),
                ] {
                    if !text.is_empty() || truncated {
                        message.push('\n');
                        message.push_str(name);
                        message.push_str(":\n");
                        message.push_str(text);
                        if truncated {
                            message.push_str(&gettext("\n[output truncated]"));
                        }
                    }
                }
                message
            }
            Err(error) => format!("{directory} ($ {}): {error}", self.command),
        }
    }
}

#[derive(Default)]
struct History {
    entries: Vec<String>,
    cursor: Option<usize>,
    draft: String,
}

impl History {
    fn record(&mut self, command: &str) {
        if self.entries.last().is_none_or(|last| last != command) {
            self.entries.push(command.to_owned());
            if self.entries.len() > HISTORY_LIMIT {
                self.entries.remove(0);
            }
        }
        self.cursor = None;
        self.draft.clear();
    }

    fn previous(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let index = if let Some(index) = self.cursor {
            index.saturating_sub(1)
        } else {
            current.clone_into(&mut self.draft);
            self.entries.len() - 1
        };
        self.cursor = Some(index);
        Some(self.entries[index].clone())
    }

    fn next(&mut self) -> Option<String> {
        let index = self.cursor?;
        if index + 1 < self.entries.len() {
            self.cursor = Some(index + 1);
            Some(self.entries[index + 1].clone())
        } else {
            self.cursor = None;
            Some(self.draft.clone())
        }
    }
}

/// GTK widget with in-memory history and asynchronous, non-interactive execution.
pub struct CommandLine {
    widget: gtk::Box,
    entry: gtk::Entry,
    cd_handler: Rc<RefCell<Option<CdHandler>>>,
    submit_handler: Rc<RefCell<Option<SubmitHandler>>>,
}

impl CommandLine {
    pub fn new(
        active_location: impl Fn() -> Location + 'static,
        on_result: impl Fn(CommandResult) + 'static,
    ) -> Self {
        Self::with_handler(active_location, on_result, None)
    }

    pub fn with_terminal(
        active_location: impl Fn() -> Location + 'static,
        on_result: impl Fn(CommandResult) + 'static,
        send_command: impl Fn(&str) -> Result<(), String> + 'static,
    ) -> Self {
        Self::with_handler(active_location, on_result, Some(Box::new(send_command)))
    }

    #[allow(clippy::too_many_lines)]
    fn with_handler(
        active_location: impl Fn() -> Location + 'static,
        on_result: impl Fn(CommandResult) + 'static,
        send_command: Option<CommandHandler>,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        // System monospace unless `appearance.fonts.terminal` says otherwise
        // (the main binary styles `lcmd-command-line`).
        entry.add_css_class("lcmd-command-line");
        entry.set_placeholder_text(Some(&gettext("Enter a shell command")));
        // The working directory is shown in the tooltip, not before the entry.
        entry.set_tooltip_text(Some(&working_directory_tooltip(&active_location())));
        entry.update_property(&[gtk::accessible::Property::Label(&gettext("Shell command"))]);
        widget.append(&entry);

        let history = Rc::new(RefCell::new(History::default()));
        Self::install_history_keys(&entry, &history);

        let on_result = Rc::new(on_result);
        let cd_handler: Rc<RefCell<Option<CdHandler>>> = Rc::default();
        let activate_cd_handler = Rc::clone(&cd_handler);
        let submit_handler: Rc<RefCell<Option<SubmitHandler>>> = Rc::default();
        let activate_submit_handler = Rc::clone(&submit_handler);
        let submitted = move || {
            if let Some(handler) = activate_submit_handler.borrow().as_ref() {
                handler();
            }
        };
        entry.connect_activate(move |entry| {
            let command = entry.text().to_string();
            if command.trim().is_empty() {
                return;
            }
            match handle_cd(&activate_cd_handler, &command) {
                Some(Ok(())) => {
                    history.borrow_mut().record(&command);
                    entry.set_text("");
                    submitted();
                    return;
                }
                Some(Err(error)) => {
                    let directory = match active_location() {
                        Location::Local(directory) => Some(directory),
                        _ => None,
                    };
                    on_result(CommandResult {
                        command,
                        directory,
                        outcome: Err(error),
                    });
                    return;
                }
                None => {}
            }
            if let Some(send_command) = &send_command {
                match send_command(&command) {
                    Ok(()) => {
                        history.borrow_mut().record(&command);
                        entry.set_text("");
                        submitted();
                    }
                    Err(error) => on_result(CommandResult {
                        command,
                        directory: None,
                        outcome: Err(error),
                    }),
                }
                return;
            }
            let location = active_location();
            let Location::Local(directory) = location else {
                on_result(CommandResult {
                    command,
                    directory: None,
                    // Translators: {location} is a place such as an archive or a network folder.
                    outcome: Err(gettext(
                        "Cannot execute commands in {location}: not a local folder",
                    )
                    .fill(&[("location", &location)])),
                });
                return;
            };
            let (sender, receiver) = mpsc::channel();
            let worker_command = command.clone();
            let worker_directory = directory.clone();
            let spawned = std::thread::Builder::new()
                .name("command-line".into())
                .spawn(move || {
                    let outcome = execute(&worker_command, &worker_directory);
                    let _ = sender.send(CommandResult {
                        command: worker_command,
                        directory: Some(worker_directory),
                        outcome,
                    });
                });
            if let Err(error) = spawned {
                on_result(CommandResult {
                    command,
                    directory: Some(directory),
                    // Translators: {error} is the reason, as reported by the system.
                    outcome: Err(
                        gettext("Cannot start command worker: {error}").fill(&[("error", &error)])
                    ),
                });
                return;
            }
            history.borrow_mut().record(&command);
            entry.set_text("");
            submitted();
            let on_result = Rc::clone(&on_result);
            glib::timeout_add_local(Duration::from_millis(30), move || {
                match receiver.try_recv() {
                    Ok(result) => {
                        on_result(result);
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        on_result(CommandResult {
                            command: command.clone(),
                            directory: Some(directory.clone()),
                            outcome: Err(gettext("Command worker stopped unexpectedly")),
                        });
                        glib::ControlFlow::Break
                    }
                }
            });
        });

        Self {
            widget,
            entry,
            cd_handler,
            submit_handler,
        }
    }

    /// Handle simple `cd` commands (see [`parse_cd`]) in the application.
    ///
    /// The handler returns `Ok(true)` when it changed directory, `Ok(false)`
    /// to run the command normally, or an error to report without running it.
    pub fn set_cd_handler(&self, handler: impl Fn(&CdTarget) -> Result<bool, String> + 'static) {
        *self.cd_handler.borrow_mut() = Some(Box::new(handler));
    }

    /// Called after a command was accepted: a `cd` handled in the
    /// application, a command sent to the shell (possibly queued until it is
    /// ready) or started in the background. Not called for empty input or
    /// when the command is rejected (its error goes to `on_result`).
    pub fn set_submit_handler(&self, handler: impl Fn() + 'static) {
        *self.submit_handler.borrow_mut() = Some(Box::new(handler));
    }

    fn install_history_keys(entry: &gtk::Entry, history: &Rc<RefCell<History>>) {
        let keys = gtk::EventControllerKey::new();
        let history = Rc::clone(history);
        let weak_entry = entry.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if modifiers.intersects(
                gtk::gdk::ModifierType::SHIFT_MASK
                    | gtk::gdk::ModifierType::CONTROL_MASK
                    | gtk::gdk::ModifierType::ALT_MASK
                    | gtk::gdk::ModifierType::SUPER_MASK
                    | gtk::gdk::ModifierType::META_MASK
                    | gtk::gdk::ModifierType::HYPER_MASK,
            ) {
                return glib::Propagation::Proceed;
            }
            let Some(entry) = weak_entry.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let text = match key {
                gtk::gdk::Key::Up => history.borrow_mut().previous(&entry.text()),
                gtk::gdk::Key::Down => history.borrow_mut().next(),
                _ => return glib::Propagation::Proceed,
            };
            if let Some(text) = text {
                entry.set_text(&text);
                entry.set_position(-1);
            }
            glib::Propagation::Stop
        });
        entry.add_controller(keys);
    }

    #[must_use]
    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    #[must_use]
    pub fn entry(&self) -> &gtk::Entry {
        &self.entry
    }

    pub fn update_location(&self, location: &Location) {
        self.entry
            .set_tooltip_text(Some(&working_directory_tooltip(location)));
    }
}

fn working_directory_tooltip(location: &Location) -> String {
    // Translators: tooltip of the command line; {location} is the folder commands run in.
    gettext("Runs in {location}").fill(&[("location", location)])
}

/// Run the `cd` handler for a simple `cd` command; `None` when the command
/// is not one or the handler leaves it to the shell.
fn handle_cd(handler: &RefCell<Option<CdHandler>>, command: &str) -> Option<Result<(), String>> {
    let target = parse_cd(command)?;
    match handler.borrow().as_ref()?(&target) {
        Ok(true) => Some(Ok(())),
        Ok(false) => None,
        Err(error) => Some(Err(error)),
    }
}

fn read_output(mut reader: impl Read) -> io::Result<(String, bool)> {
    let mut retained = Vec::new();
    let mut truncated = false;
    let mut buffer = [0; 8192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let keep = count.min(OUTPUT_LIMIT - retained.len());
        retained.extend_from_slice(&buffer[..keep]);
        truncated |= keep < count;
    }
    Ok((String::from_utf8_lossy(&retained).into_owned(), truncated))
}

fn execute(command: &str, directory: &Path) -> Result<CommandOutput, String> {
    #[cfg(windows)]
    let mut shell = Command::new("cmd");
    #[cfg(not(windows))]
    let mut shell = Command::new("sh");
    lcmd_core::platform::host_env::restore_host_env(&mut shell);
    #[cfg(windows)]
    shell.arg("/c");
    #[cfg(not(windows))]
    shell.arg("-c");
    let mut child = shell
        .arg(command)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            // Translators: {error} is the reason, as reported by the system.
            gettext("Cannot start shell: {error}").fill(&[("error", &error)])
        })?;

    // Both pipes must be drained concurrently to avoid blocking the child.
    std::thread::scope(|scope| {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| gettext("Shell stdout pipe unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| gettext("Shell stderr pipe unavailable"))?;
        let out = scope.spawn(|| read_output(stdout));
        let err = scope.spawn(|| read_output(stderr));
        let status = child.wait().map_err(|error| {
            // Translators: {error} is the reason, as reported by the system.
            gettext("Cannot wait for shell: {error}").fill(&[("error", &error)])
        })?;
        let (stdout, stdout_truncated) = out
            .join()
            .map_err(|_| gettext("Shell stdout reader failed"))?
            .map_err(|error| {
                // Translators: {error} is the reason, as reported by the system.
                gettext("Cannot read shell stdout: {error}").fill(&[("error", &error)])
            })?;
        let (stderr, stderr_truncated) = err
            .join()
            .map_err(|_| gettext("Shell stderr reader failed"))?
            .map_err(|error| {
                // Translators: {error} is the reason, as reported by the system.
                gettext("Cannot read shell stderr: {error}").fill(&[("error", &error)])
            })?;
        Ok(CommandOutput {
            status,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
        })
    })
}

/// Quotes `word` for the shell. Names made only of characters that are never
/// special stay as they are; anything else (spaces, quotes, `$`, glob
/// characters, a leading `~`, `!`, an empty name, ...) is wrapped in single
/// quotes by `shell_integration::quote` (POSIX shells write an embedded single
/// quote as `'\''`; fish uses backslash escapes).
#[must_use]
pub fn shell_quote(word: &str, kind: crate::shell_integration::ShellKind) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_owned();
    }
    crate::shell_integration::quote(word, kind)
}

/// Appends `word` (already quoted) to the command line `text`: a single
/// separating space is added first unless `text` is empty or already ends in
/// whitespace, and one trailing space follows the word. Existing text is never
/// replaced, so repeated insertions accumulate.
#[must_use]
pub fn append_word(text: &str, word: &str) -> String {
    let separator = if text.is_empty() || text.ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    format!("{text}{separator}{word} ")
}

/// Text inserted by the "insert full path" command: the filesystem path for a
/// local item; for archive and remote items the location as shown in the
/// panel header (`container!inner/path` or the URI), since a shell cannot use
/// a path inside an archive directly.
#[must_use]
pub fn full_path_text(location: &Location) -> String {
    match location {
        Location::Local(path) => path.to_string_lossy().into_owned(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell_quote_posix(word: &str) -> String {
        shell_quote(word, crate::shell_integration::ShellKind::Bash)
    }

    #[test]
    fn fish_quoting_escapes_backslash_and_quote() {
        let fish = crate::shell_integration::ShellKind::Fish;
        assert_eq!(shell_quote("plain", fish), "plain");
        assert_eq!(shell_quote("it's a\\b", fish), "'it\\'s a\\\\b'");
    }

    #[test]
    fn shell_quote_leaves_plain_names_and_quotes_the_rest() {
        assert_eq!(shell_quote_posix("report.txt"), "report.txt");
        assert_eq!(
            shell_quote_posix("/a/b-c_d/e+f@1,2:3=4%"),
            "/a/b-c_d/e+f@1,2:3=4%"
        );
        assert_eq!(shell_quote_posix("my file"), "'my file'");
        assert_eq!(shell_quote_posix("it's"), "'it'\\''s'");
        assert_eq!(shell_quote_posix(""), "''");
        for name in [
            "$HOME", "a*b", "a?b", "[x]", "~", "!x", "a;b", "a&b", "a|b", "`x`", "a\\\\b", "(x)",
            "{a,b}", "#c", "a\"b", "a<b", "a\nb", "é",
        ] {
            assert_eq!(shell_quote_posix(name), format!("'{name}'"), "{name:?}");
        }
    }

    #[test]
    fn append_word_appends_with_single_spaces() {
        assert_eq!(append_word("", "a"), "a ");
        assert_eq!(append_word("ls", "a"), "ls a ");
        assert_eq!(append_word("ls ", "a"), "ls a ");
        assert_eq!(append_word("ls\t", "a"), "ls\ta ");
        assert_eq!(append_word(&append_word("ls", "a"), "b"), "ls a b ");
    }

    #[test]
    fn full_path_text_uses_paths_locally_and_display_elsewhere() {
        assert_eq!(full_path_text(&Location::local("/tmp/a b")), "/tmp/a b");
        let remote = Location::Remote {
            uri: "sftp://h/x".into(),
        };
        assert_eq!(full_path_text(&remote), "sftp://h/x");
        let archive = Location::Archive {
            container: Box::new(Location::local("/t/a.zip")),
            inner: lcmd_core::location::ArchivePath("d/f".into()),
        };
        assert_eq!(full_path_text(&archive), "/t/a.zip!d/f");
    }

    #[test]
    fn history_preserves_draft_and_bounds() {
        let mut history = History::default();
        assert_eq!(history.previous("draft"), None);
        history.record("one");
        history.record("two");
        history.record("two");
        assert_eq!(history.previous("draft").as_deref(), Some("two"));
        assert_eq!(history.previous("ignored").as_deref(), Some("one"));
        assert_eq!(history.previous("ignored").as_deref(), Some("one"));
        assert_eq!(history.next().as_deref(), Some("two"));
        assert_eq!(history.next().as_deref(), Some("draft"));
        assert_eq!(history.next(), None);
        for index in 0..=HISTORY_LIMIT {
            history.record(&format!("command {index}"));
        }
        assert_eq!(history.entries.len(), HISTORY_LIMIT);
        assert_eq!(history.entries[0], "command 1");
    }

    #[test]
    fn shell_uses_requested_directory_and_reports_failure() {
        let directory = std::env::temp_dir();
        #[cfg(not(windows))]
        let command = "pwd; printf problem >&2; exit 7";
        #[cfg(windows)]
        let command = "cd & echo problem 1>&2 & exit /b 7";
        let output = execute(command, &directory).expect("shell should run");
        let actual = PathBuf::from(output.stdout.trim());
        assert_eq!(
            actual.canonicalize().unwrap(),
            directory.canonicalize().unwrap()
        );
        assert!(output.stderr.contains("problem"));
        assert_eq!(output.status.code(), Some(7));
        assert!(
            execute(
                command,
                &directory.join("lcmd-nonexistent-directory-for-test")
            )
            .is_err()
        );
    }

    #[test]
    fn parses_simple_cd_commands() {
        let path = |text: &str| Some(CdTarget::Path(PathBuf::from(text)));
        let parse_cd = |command: &str| parse_cd_with(command, false);
        assert_eq!(parse_cd("cd"), Some(CdTarget::Home));
        assert_eq!(parse_cd("  cd  "), Some(CdTarget::Home));
        assert_eq!(parse_cd("cd ~"), Some(CdTarget::Home));
        assert_eq!(parse_cd("cd -"), Some(CdTarget::Previous));
        assert_eq!(parse_cd("cd .."), path(".."));
        assert_eq!(parse_cd("cd\t../x"), path("../x"));
        assert_eq!(parse_cd("cd -- -dir"), None);
        assert_eq!(parse_cd("cd -- dir"), path("dir"));
        assert_eq!(parse_cd("cd /tmp"), path("/tmp"));
        assert_eq!(
            parse_cd("cd ~/Music//Rock"),
            Some(CdTarget::HomeRelative(PathBuf::from("Music//Rock")))
        );
        assert_eq!(parse_cd("cd '~'"), path("~"));
        assert_eq!(parse_cd("cd a~b"), path("a~b"));
        assert_eq!(parse_cd("cd 'two words'"), path("two words"));
        assert_eq!(parse_cd("cd \"two words\""), path("two words"));
        assert_eq!(parse_cd("cd two\\ words"), path("two words"));
        assert_eq!(parse_cd("cd 'it'\\''s'"), path("it's"));
        assert_eq!(parse_cd("cd \"a\\\"b\\n\""), path("a\"b\\n"));
        assert_eq!(parse_cd("cd zażółć"), path("zażółć"));
        for forwarded in [
            "ls",
            "cdx",
            "\\cd dir",
            "echo cd",
            "cd a b",
            "cd -P dir",
            "cd ~user",
            "cd ''",
            "cd $HOME",
            "cd \"$HOME\"",
            "cd $(pwd)",
            "cd `pwd`",
            "cd dir; ls",
            "cd dir && ls",
            "cd dir | cat",
            "cd *",
            "cd {a,b}",
            "cd 'unterminated",
            "cd trailing\\",
            "# cd dir",
        ] {
            assert_eq!(parse_cd(forwarded), None, "{forwarded}");
        }
    }

    #[test]
    fn a_backslash_separates_folders_in_windows_cd_commands() {
        let path = |text: &str| Some(CdTarget::Path(PathBuf::from(text)));
        for (command, folder) in [
            (r"cd C:\Windows", r"C:\Windows"),
            (r"cd ..\x", r"..\x"),
            (r"cd \\server\share", r"\\server\share"),
            (r"cd \", r"\"),
            (r"cd C:\Windows\", r"C:\Windows\"),
            (r#"cd "C:\Program Files""#, r"C:\Program Files"),
            (r#"cd "C:\Program Files\""#, r"C:\Program Files\"),
            (r#"cd "\\server\share""#, r"\\server\share"),
            (r"cd 'C:\a b\'", r"C:\a b\"),
            (r"cd C:\Program Files", r"C:\Program Files"),
            ("cd  two  spaces ", "two  spaces"),
        ] {
            assert_eq!(parse_cd_with(command, true), path(folder), "{command}");
        }
        assert_eq!(
            parse_cd_with(r"cd ~\Music", true),
            Some(CdTarget::HomeRelative(PathBuf::from("Music")))
        );
        for forwarded in [
            r"cd /d D:\x",
            r#"cd "a" b"#,
            r"cd a & dir",
            r#"cd "a\""#.trim_end_matches('"'),
        ] {
            assert_eq!(parse_cd_with(forwarded, true), None, "{forwarded}");
        }
        // Elsewhere it goes on escaping.
        assert_eq!(parse_cd_with(r"cd C:\Windows", false), path("C:Windows"));
        assert_eq!(parse_cd_with(r"cd a b", false), None);
    }

    #[test]
    fn resolves_cd_targets_against_local_directories() {
        let root = std::env::temp_dir().join(format!("lcmd-cd-resolve-{}", std::process::id()));
        let home = root.join("home");
        let nested = root.join("a b").join("c");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.join("file"), "").unwrap();
        let base = root.join("a b");
        let resolve = |command: &str, base: Option<&Path>| {
            let target = parse_cd_with(command, false).unwrap();
            resolve_cd(&target, base, &home, Some(&root))
        };
        assert_eq!(resolve("cd", Some(&base)).unwrap(), home);
        assert_eq!(resolve("cd -", Some(&base)).unwrap(), root);
        assert_eq!(resolve("cd c", Some(&base)).unwrap(), nested);
        assert_eq!(resolve("cd ./c/..", Some(&base)).unwrap(), base);
        assert_eq!(resolve("cd ..", Some(&base)).unwrap(), root);
        assert_eq!(resolve("cd ~/../a\\ b", None).unwrap(), base);
        assert_eq!(
            resolve(&format!("cd '{}'", nested.display()), None).unwrap(),
            nested
        );
        assert!(
            resolve("cd c", None)
                .unwrap_err()
                .contains("not a local folder")
        );
        assert!(
            resolve("cd missing", Some(&base))
                .unwrap_err()
                .contains("No such folder")
        );
        assert!(
            resolve("cd ../file", Some(&base))
                .unwrap_err()
                .contains("Not a folder")
        );
        assert!(
            resolve_cd(&CdTarget::Previous, Some(&base), &home, None)
                .unwrap_err()
                .contains("no previous folder")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directory_tracker_keeps_previous_directory() {
        let mut tracker = DirectoryTracker::default();
        assert_eq!(tracker.previous(), None);
        tracker.observe(Path::new("/a"));
        assert_eq!(tracker.previous(), None);
        tracker.observe(Path::new("/a"));
        assert_eq!(tracker.previous(), None);
        tracker.observe(Path::new("/b"));
        assert_eq!(tracker.previous(), Some(Path::new("/a")));
        tracker.observe(Path::new("/b"));
        assert_eq!(tracker.previous(), Some(Path::new("/a")));
        tracker.observe(Path::new("/a"));
        assert_eq!(tracker.previous(), Some(Path::new("/b")));
    }

    #[test]
    fn output_is_bounded_and_drained() {
        let data = vec![b'x'; OUTPUT_LIMIT + 1];
        let (text, truncated) = read_output(data.as_slice()).unwrap();
        assert_eq!(text.len(), OUTPUT_LIMIT);
        assert!(truncated);
    }
}
