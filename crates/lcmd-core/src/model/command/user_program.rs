//! A user command that runs an external program: its templates and how they
//! become a command to start.
//!
//! The arguments of a command are templates: text with placeholders in
//! braces (`{{` and `}}` are literal braces). Placeholders:
//!
//! | Placeholder | Value |
//! |---|---|
//! | `{path}`, `{name}`, `{stem}` | the file under the cursor of the active panel: full path, name, name without extension |
//! | `{marked}`, `{marked_names}` | the marked files, each its own argument, as full paths or as names; the file under the cursor when nothing is marked. Must be an argument by itself |
//! | `{marked_list}` | the path of a temporary file listing the marked files (as `{marked}`), one per line; deleted after the program ends |
//! | `{dir}`, `{other_dir}` | the folder of the active and of the other panel |
//! | `{other_path}`, `{other_name}`, `{other_stem}` | the file under the cursor of the other panel |
//! | `{ask:Prompt text}` | a value the user types when the command runs |
//!
//! The program gets the arguments as a list, never through a shell, so a name
//! cannot add arguments or shell syntax; a name that starts with `-` is
//! passed as it is (write `./{name}` to avoid an option). With the shell
//! option, every argument is quoted for the user's shell instead.
//!
//! Only local files are supported: a placeholder that needs the path of a
//! file in an archive or on a remote server is refused with a message.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::Location;
use crate::config::{UserCommandConfig, UserCommandKind, UserCommandProblem, WorkingFolder};
use crate::i18n::{Fill, gettext};
use crate::shells::{QuoteError, ShellFlavor};

/// One placeholder of a template.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Placeholder {
    Path,
    Name,
    Stem,
    Marked,
    MarkedNames,
    MarkedList,
    Dir,
    OtherDir,
    OtherPath,
    OtherName,
    OtherStem,
    Ask(String),
}

impl Placeholder {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "path" => Self::Path,
            "name" => Self::Name,
            "stem" => Self::Stem,
            "marked" => Self::Marked,
            "marked_names" => Self::MarkedNames,
            "marked_list" => Self::MarkedList,
            "dir" => Self::Dir,
            "other_dir" => Self::OtherDir,
            "other_path" => Self::OtherPath,
            "other_name" => Self::OtherName,
            "other_stem" => Self::OtherStem,
            _ => return None,
        })
    }

    /// Expands to several arguments.
    fn is_many(&self) -> bool {
        matches!(self, Self::Marked | Self::MarkedNames)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Text(String),
    Placeholder(Placeholder),
}

/// A template that does not parse; the text is not translated (it is shown
/// in the editor next to the argument).
fn template_problem(argument: usize, reason: impl Into<String>) -> UserCommandProblem {
    UserCommandProblem::Template {
        argument,
        reason: reason.into(),
    }
}

fn parse_template(source: &str, argument: usize) -> Result<Vec<Piece>, UserCommandProblem> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '}' => return Err(template_problem(argument, gettext("unmatched }"))),
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => name.push(c),
                        None => {
                            return Err(template_problem(argument, gettext("missing }")));
                        }
                    }
                }
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                let placeholder = if let Some(prompt) = name.strip_prefix("ask:") {
                    let prompt = prompt.trim();
                    if prompt.is_empty() {
                        return Err(template_problem(
                            argument,
                            gettext("{ask:…} needs a prompt text"),
                        ));
                    }
                    Placeholder::Ask(prompt.to_owned())
                } else {
                    Placeholder::named(name.trim()).ok_or_else(|| {
                        template_problem(
                            argument,
                            // Translators: {name} is the text between braces in a template.
                            gettext("unknown placeholder {name}").fill(&[("name", &name)]),
                        )
                    })?
                };
                pieces.push(Piece::Placeholder(placeholder));
            }
            other => text.push(other),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    if pieces.len() > 1
        && pieces
            .iter()
            .any(|piece| matches!(piece, Piece::Placeholder(p) if p.is_many()))
    {
        return Err(template_problem(
            argument,
            gettext("{marked} and {marked_names} must be an argument by themselves"),
        ));
    }
    Ok(pieces)
}

/// How much a command line may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArgLimits {
    /// All arguments together, in bytes (with a terminator each).
    pub total: usize,
    /// One argument.
    pub single: usize,
}

impl ArgLimits {
    /// Limits below what the system accepts: Linux allows about 2 MiB (and
    /// 128 KiB for one argument), Windows 32 767 characters per command line.
    #[must_use]
    pub const fn system() -> Self {
        if cfg!(windows) {
            Self {
                total: 30_000,
                single: 30_000,
            }
        } else {
            Self {
                total: 512 * 1024,
                single: 128 * 1024,
            }
        }
    }
}

/// What the placeholders refer to when the command runs.
#[derive(Clone, Debug)]
pub struct ProgramContext {
    /// The folder of the active panel.
    pub folder: Location,
    /// The folder of the other panel.
    pub other_folder: Location,
    /// The file under the cursor of the active panel (none on the `..` row
    /// or in an empty folder).
    pub cursor: Option<Location>,
    /// The marked files of the active panel (empty when nothing is marked).
    pub marked: Vec<Location>,
    /// The file under the cursor of the other panel.
    pub other_cursor: Option<Location>,
}

/// Why a command cannot be started.
#[derive(Debug, Error)]
pub enum ExpandError {
    #[error("{0}")]
    Message(String),
}

impl ExpandError {
    fn new(message: String) -> Self {
        Self::Message(message)
    }
}

/// A temporary file with the paths of the marked files; deleted when dropped.
#[derive(Debug)]
pub struct ListFile {
    file: tempfile::NamedTempFile,
}

impl ListFile {
    /// Writes `paths`, one per line (UTF-8; on Unix the bytes of the names).
    fn create(paths: &[PathBuf]) -> Result<Self, ExpandError> {
        let failed = |error: &dyn std::fmt::Display| {
            ExpandError::new(
                // Translators: {error} is the reason, as reported by the system.
                gettext("Could not write the list of files: {error}").fill(&[("error", error)]),
            )
        };
        let mut file =
            lcmd_vfs::temp::file("lcmd-list-", ".txt").map_err(|error| failed(&error))?;
        for path in paths {
            let bytes = path_bytes(path.as_os_str());
            if bytes.contains(&b'\n') {
                return Err(ExpandError::new(
                    // Translators: {name} is a file name.
                    gettext("The name {name} has a line break and cannot go into a list of files")
                        .fill(&[("name", &path.display())]),
                ));
            }
            file.write_all(&bytes).map_err(|error| failed(&error))?;
            file.write_all(b"\n").map_err(|error| failed(&error))?;
        }
        file.flush().map_err(|error| failed(&error))?;
        Ok(Self { file })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// Keeps the file when this value is dropped: the caller (or the program
    /// that reads the list) deletes it. Returns its path.
    #[must_use]
    pub fn keep(self) -> Option<PathBuf> {
        self.file.keep().ok().map(|(_, path)| path)
    }
}

#[cfg(unix)]
fn path_bytes(path: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &OsStr) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

/// A command ready to start.
#[derive(Debug)]
pub struct Invocation {
    /// The program, or the shell when the command goes through the shell.
    pub program: OsString,
    pub args: Vec<OsString>,
    /// See [`crate::shells::ShellCommand::raw_tail`].
    pub raw_tail: Option<OsString>,
    /// The folder to start in.
    pub directory: PathBuf,
    /// The list of marked files, if a placeholder asked for one. Keep this
    /// value until the program ended: dropping it deletes the file.
    pub list_file: Option<ListFile>,
    /// The shell line, when the command goes through a shell (for the
    /// embedded terminal, the line is typed into the running shell).
    pub shell_line: Option<OsString>,
    /// The program and arguments as the user would read them, for messages.
    pub display: String,
}

/// A compiled `program` command.
#[derive(Clone, Debug)]
pub struct UserProgram {
    program: String,
    arguments: Vec<Vec<Piece>>,
    working_folder: WorkingFolder,
    folder: String,
    shell: bool,
    prompts: Vec<String>,
}

impl UserProgram {
    /// Parses the templates of `command`.
    ///
    /// # Errors
    /// The first problem of the command.
    pub fn compile(command: &UserCommandConfig) -> Result<Self, UserCommandProblem> {
        if command.kind != UserCommandKind::Program {
            return Err(UserCommandProblem::NoProgram);
        }
        if command.program.trim().is_empty() {
            return Err(UserCommandProblem::NoProgram);
        }
        if command.working_folder == WorkingFolder::Path && command.folder.trim().is_empty() {
            return Err(UserCommandProblem::NoFolder);
        }
        let mut arguments = Vec::new();
        let mut prompts: Vec<String> = Vec::new();
        for (index, source) in command.arguments.iter().enumerate() {
            let pieces = parse_template(source, index + 1)?;
            for piece in &pieces {
                if let Piece::Placeholder(Placeholder::Ask(prompt)) = piece
                    && !prompts.contains(prompt)
                {
                    prompts.push(prompt.clone());
                }
            }
            arguments.push(pieces);
        }
        Ok(Self {
            program: command.program.trim().to_owned(),
            arguments,
            working_folder: command.working_folder,
            folder: command.folder.trim().to_owned(),
            shell: command.shell,
            prompts,
        })
    }

    /// The values to ask the user for, in the order of the arguments, each
    /// prompt once.
    #[must_use]
    pub fn prompts(&self) -> &[String] {
        &self.prompts
    }

    /// Whether the command goes through the user's shell.
    #[must_use]
    pub fn uses_shell(&self) -> bool {
        self.shell
    }

    fn uses(&self, wanted: impl Fn(&Placeholder) -> bool) -> bool {
        self.arguments
            .iter()
            .flatten()
            .any(|piece| matches!(piece, Piece::Placeholder(p) if wanted(p)))
    }

    /// Builds the command to start.
    ///
    /// `answers` maps each prompt of [`Self::prompts`] to the typed value;
    /// `shell` is the shell for the shell option (a path or a name).
    ///
    /// # Errors
    /// A message naming what is missing or not supported: no file under the
    /// cursor, a file that is not local, too many files for one command
    /// line, a name the shell cannot quote.
    pub fn expand(
        &self,
        context: &ProgramContext,
        answers: &BTreeMap<String, String>,
        shell: &str,
        limits: ArgLimits,
    ) -> Result<Invocation, ExpandError> {
        let directory = self.working_directory(context)?;
        let mut list_file: Option<ListFile> = None;
        let mut values: Vec<OsString> = Vec::new();
        for pieces in &self.arguments {
            if let [Piece::Placeholder(many)] = pieces.as_slice()
                && many.is_many()
            {
                let paths = marked_paths(context)?;
                for path in paths {
                    values.push(if *many == Placeholder::Marked {
                        path.into_os_string()
                    } else {
                        file_name(&path).to_owned()
                    });
                }
                continue;
            }
            let mut value = OsString::new();
            for piece in pieces {
                match piece {
                    Piece::Text(text) => value.push(text),
                    Piece::Placeholder(placeholder) => {
                        push_value(&mut value, placeholder, context, answers, &mut list_file)?;
                    }
                }
            }
            values.push(value);
        }
        check_limits(&self.program, &values, limits)?;
        let display = display_line(&self.program, &values);
        if self.shell {
            let flavor = ShellFlavor::detect(shell);
            let line = crate::shells::command_line(flavor, &self.program, &values)
                .map_err(|error| quote_error(&error))?;
            check_limits(&self.program, std::slice::from_ref(&line), limits)?;
            let command =
                crate::shells::shell_command(shell, &line).map_err(|error| quote_error(&error))?;
            return Ok(Invocation {
                program: command.program,
                args: command.args,
                raw_tail: command.raw_tail,
                directory,
                list_file,
                shell_line: Some(line),
                display,
            });
        }
        Ok(Invocation {
            program: OsString::from(&self.program),
            args: values,
            raw_tail: None,
            directory,
            list_file,
            shell_line: None,
            display,
        })
    }

    fn working_directory(&self, context: &ProgramContext) -> Result<PathBuf, ExpandError> {
        match self.working_folder {
            WorkingFolder::ActivePanel => local_folder(&context.folder),
            WorkingFolder::OtherPanel => local_folder(&context.other_folder),
            WorkingFolder::Path => Ok(PathBuf::from(&self.folder)),
        }
    }

    /// Whether the command needs the marked files or the cursor file of the
    /// active panel (so a caller can tell the user what is missing early).
    #[must_use]
    pub fn needs_files(&self) -> bool {
        self.uses(|p| {
            matches!(
                p,
                Placeholder::Path
                    | Placeholder::Name
                    | Placeholder::Stem
                    | Placeholder::Marked
                    | Placeholder::MarkedNames
                    | Placeholder::MarkedList
            )
        })
    }
}

fn push_value(
    value: &mut OsString,
    placeholder: &Placeholder,
    context: &ProgramContext,
    answers: &BTreeMap<String, String>,
    list_file: &mut Option<ListFile>,
) -> Result<(), ExpandError> {
    match placeholder {
        Placeholder::Path => value.push(cursor_path(context.cursor.as_ref(), false)?),
        Placeholder::Name => {
            value.push(file_name(&cursor_path(context.cursor.as_ref(), false)?));
        }
        Placeholder::Stem => {
            value.push(file_stem(&cursor_path(context.cursor.as_ref(), false)?));
        }
        Placeholder::OtherPath => value.push(cursor_path(context.other_cursor.as_ref(), true)?),
        Placeholder::OtherName => {
            value.push(file_name(&cursor_path(
                context.other_cursor.as_ref(),
                true,
            )?));
        }
        Placeholder::OtherStem => {
            value.push(file_stem(&cursor_path(
                context.other_cursor.as_ref(),
                true,
            )?));
        }
        Placeholder::Dir => value.push(local_folder(&context.folder)?),
        Placeholder::OtherDir => value.push(local_folder(&context.other_folder)?),
        Placeholder::MarkedList => {
            if list_file.is_none() {
                *list_file = Some(ListFile::create(&marked_paths(context)?)?);
            }
            if let Some(list) = list_file {
                value.push(list.path());
            }
        }
        Placeholder::Ask(prompt) => match answers.get(prompt) {
            Some(answer) => value.push(answer),
            None => {
                return Err(ExpandError::new(
                    // Translators: {prompt} is the text asked for.
                    gettext("No value was given for “{prompt}”").fill(&[("prompt", prompt)]),
                ));
            }
        },
        Placeholder::Marked | Placeholder::MarkedNames => {}
    }
    Ok(())
}

pub(crate) fn quote_error(error: &QuoteError) -> ExpandError {
    ExpandError::new(match error {
        QuoteError::NotUnicode => {
            gettext("This shell cannot take a name that is not valid Unicode")
        }
        QuoteError::Unquotable(c) => {
            // Translators: {character} is a character that cannot be quoted.
            gettext("This shell cannot take the character {character} in a name safely")
                .fill(&[("character", &c.escape_default())])
        }
    })
}

fn display_line(program: &str, values: &[OsString]) -> String {
    let mut line = program.to_owned();
    for value in values.iter().take(8) {
        line.push(' ');
        line.push_str(&value.to_string_lossy());
    }
    if values.len() > 8 {
        line.push_str(" …");
    }
    line
}

fn check_limits(program: &str, values: &[OsString], limits: ArgLimits) -> Result<(), ExpandError> {
    let total: usize = values
        .iter()
        .map(|value| value.len() + 1)
        .sum::<usize>()
        .saturating_add(program.len() + 1);
    if let Some(longest) = values.iter().map(|value| value.as_os_str().len()).max()
        && longest > limits.single
    {
        return Err(ExpandError::new(
            // Translators: {count} is a number of bytes.
            gettext("An argument is {count} bytes long, more than the system allows")
                .fill(&[("count", &longest)]),
        ));
    }
    if total > limits.total {
        return Err(ExpandError::new(
            // Translators: {count} is a number of arguments; {size} and {limit} are numbers of bytes.
            gettext(
                "Too many files for one command line ({count} arguments, {size} bytes; the \
                 limit is {limit}). Use {marked_list} to pass them in a file.",
            )
            .fill(&[
                ("count", &values.len()),
                ("size", &total),
                ("limit", &limits.total),
            ]),
        ));
    }
    Ok(())
}

fn local_folder(location: &Location) -> Result<PathBuf, ExpandError> {
    match location {
        Location::Local(path) => Ok(path.clone()),
        other => Err(not_local(other)),
    }
}

pub(crate) fn not_local(location: &Location) -> ExpandError {
    ExpandError::new(
        // Translators: {location} is a place such as an archive or a network folder.
        gettext("{location} is not a local folder; user commands work on local files only")
            .fill(&[("location", location)]),
    )
}

fn cursor_path(location: Option<&Location>, other: bool) -> Result<PathBuf, ExpandError> {
    match location {
        Some(Location::Local(path)) => Ok(path.clone()),
        Some(other_location) => Err(not_local(other_location)),
        None if other => Err(ExpandError::new(gettext(
            "There is no file under the cursor in the other panel",
        ))),
        None => Err(ExpandError::new(gettext(
            "There is no file under the cursor",
        ))),
    }
}

fn marked_paths(context: &ProgramContext) -> Result<Vec<PathBuf>, ExpandError> {
    let locations: Vec<&Location> = if context.marked.is_empty() {
        context.cursor.iter().collect()
    } else {
        context.marked.iter().collect()
    };
    if locations.is_empty() {
        return Err(ExpandError::new(gettext(
            "There is no file under the cursor and nothing is marked",
        )));
    }
    locations
        .into_iter()
        .map(|location| match location {
            Location::Local(path) => Ok(path.clone()),
            other => Err(not_local(other)),
        })
        .collect()
}

fn file_name(path: &Path) -> &OsStr {
    path.file_name().unwrap_or(path.as_os_str())
}

fn file_stem(path: &Path) -> &OsStr {
    path.file_stem().unwrap_or(path.as_os_str())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
fn tests_context(cursor: &str) -> ProgramContext {
    ProgramContext {
        folder: Location::local("/work/active"),
        other_folder: Location::local("/work/other"),
        cursor: Some(Location::local(cursor)),
        marked: Vec::new(),
        other_cursor: None,
    }
}
