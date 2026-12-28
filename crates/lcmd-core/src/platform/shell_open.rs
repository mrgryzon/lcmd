//! Opening a local file or a web address with its default application through
//! the Windows shell.
//!
//! This is what Explorer does on Enter, so it honours the user's file type
//! associations, the "Open with" defaults and Office's own launch protocol
//! (`OneDrive` folders included). `GIO`'s launcher instead substitutes `%1` of the
//! registry command with the path in `GLib`'s spelling (forward slashes, no
//! extended-length form), which some handlers do not accept, and cannot start
//! every Store app for an address.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use super::{web_address, winpath};
use crate::i18n::gettext;

/// The path and the working directory handed to the shell: Windows' plain
/// spelling (backslashes, no `\\?\` unless the path is too long without it),
/// made absolute, and the folder that holds the file (which always exists
/// while the file does; a program started with a vanished or non-local
/// working directory fails with "file not found").
#[must_use]
pub fn shell_arguments(path: &Path) -> (PathBuf, Option<PathBuf>) {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let plain = PathBuf::from(winpath::normalize(&absolute.to_string_lossy()).into_owned());
    let directory = plain
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_owned);
    (plain, directory)
}

/// Why no other program is given `path`, or `None` when one may be. Windows
/// programs drop a dot or space at the end of a name, so they would open, edit
/// or overwrite the file named without it.
#[must_use]
pub fn refusal(path: &Path) -> Option<String> {
    (cfg!(windows) && winpath::needs_verbatim(&path.to_string_lossy())).then(|| {
        // Translators: shown when a file cannot be opened or edited.
        gettext("Other programs cannot open a name ending in a dot or a space; rename it first")
    })
}

/// Opens `path` with its default application (the `open` verb). A shortcut
/// gets its default verb, as in Explorer: only then does Windows ask for the
/// rights of one marked "Run as administrator".
///
/// Waits until the shell has started it, which can take long (a share of a
/// computer that is off): call it on a background thread.
///
/// # Errors
/// The shell's failure (no association, access denied, file not found) as an
/// [`io::Error`]; always an error on other platforms.
pub fn open(path: &Path) -> io::Result<()> {
    if let Some(reason) = refusal(path) {
        return Err(io::Error::other(reason));
    }
    #[cfg(windows)]
    {
        let (file, directory) = shell_arguments(path);
        windows::shell_execute(&file, directory.as_deref(), verb_for(&file))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// The shell verb that opens `file`; none for a shortcut.
#[cfg(any(windows, test))]
fn verb_for(file: &Path) -> Option<&'static str> {
    let shortcut = file
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"));
    (!shortcut).then_some("open")
}

/// Whether Windows refused to start a program because it asks for more rights
/// than lcmd has. Only the shell can ask the user for them ([`Elevation`]).
#[must_use]
pub fn needs_elevation(error: &io::Error) -> bool {
    const ELEVATION_REQUIRED: i32 = 740;
    cfg!(windows) && error.raw_os_error() == Some(ELEVATION_REQUIRED)
}

/// A program that [`std::process::Command`] could not start for lack of
/// rights ([`needs_elevation`]), to be started by the shell, which asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elevation {
    program: PathBuf,
    arguments: Vec<OsString>,
    directory: Option<PathBuf>,
}

impl Elevation {
    /// What `command` was to start, with its arguments and folder. `None` when
    /// the program is not an `.exe` or `.com` file that can be named in full:
    /// the shell would look for a bare name in the current folder first.
    ///
    /// Not for a command with raw arguments, which lose their spelling here.
    #[must_use]
    pub fn of(command: &std::process::Command) -> Option<Self> {
        let program = full_program(
            Path::new(command.get_program()),
            std::env::var_os("PATH").as_deref(),
        )?;
        Some(Self {
            program,
            arguments: command.get_args().map(OsStr::to_owned).collect(),
            directory: command.get_current_dir().map(Path::to_owned),
        })
    }

    /// Has the shell start the program. Windows asks the user for the rights;
    /// a "no" is success. Waits for the answer: call it on a background
    /// thread.
    ///
    /// # Errors
    /// The shell's failure; always an error on other platforms.
    pub fn run(&self) -> io::Result<()> {
        #[cfg(windows)]
        {
            windows::shell_execute_program(
                &self.program,
                &parameters(&self.arguments),
                self.directory.as_deref(),
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (&self.program, &self.arguments, &self.directory);
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

/// The full path of the program that `program` names: itself, or for a bare
/// name what a folder of `search` (`PATH`) holds. Never the current folder.
fn full_program(program: &Path, search: Option<&OsStr>) -> Option<PathBuf> {
    let extension = program.extension();
    if extension.is_some_and(|found| {
        !found.eq_ignore_ascii_case("exe") && !found.eq_ignore_ascii_case("com")
    }) {
        return None;
    }
    let with_extension = |path: PathBuf| {
        if extension.is_some() {
            path
        } else {
            let mut name = path.into_os_string();
            name.push(".exe");
            PathBuf::from(name)
        }
    };
    if program.is_absolute() {
        let program = with_extension(program.to_owned());
        return program.is_file().then_some(program);
    }
    if program.components().count() != 1 {
        return None;
    }
    std::env::split_paths(search?)
        .filter(|folder| folder.is_absolute())
        .map(|folder| with_extension(folder.join(program)))
        .find(|candidate| candidate.is_file())
}

/// `arguments` as the one parameter string the shell takes, quoted as
/// [`std::process::Command`] quotes them for a program, so that each arrives as
/// one argument, whatever it holds.
#[cfg(any(windows, test))]
fn parameters(arguments: &[OsString]) -> Vec<u16> {
    let mut line = Vec::new();
    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            line.push(u16::from(b' '));
        }
        quote_into(&mut line, &wide_units(argument));
    }
    line
}

#[cfg(windows)]
fn wide_units(text: &OsStr) -> Vec<u16> {
    std::os::windows::ffi::OsStrExt::encode_wide(text).collect()
}

#[cfg(all(test, not(windows)))]
fn wide_units(text: &OsStr) -> Vec<u16> {
    text.to_string_lossy().encode_utf16().collect()
}

/// The rules of the C runtime (and `CommandLineToArgvW`): quotes around what
/// holds blanks or nothing, a quote after a backslash, and backslashes before
/// a quote doubled.
#[cfg(any(windows, test))]
fn quote_into(line: &mut Vec<u16>, argument: &[u16]) {
    const BACKSLASH: u16 = b'\\' as u16;
    const QUOTE: u16 = b'"' as u16;
    let quoted = argument.is_empty()
        || argument
            .iter()
            .any(|&unit| unit == u16::from(b' ') || unit == u16::from(b'\t'));
    if quoted {
        line.push(QUOTE);
    }
    let mut backslashes = 0;
    for &unit in argument {
        if unit == BACKSLASH {
            backslashes += 1;
        } else {
            if unit == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    if quoted {
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
}

/// Opens a web or mail address with its default application, a Store app or a
/// classic program. Only what [`web_address::shell_address`] lets through
/// reaches the shell, and never with parameters or a working directory.
///
/// Waits until the shell has handed the address over, which can take a while
/// (a program that starts slowly, a question which program to use): call it on
/// a background thread.
///
/// # Errors
/// The refused address ([`io::ErrorKind::InvalidInput`]) or the shell's
/// failure; always an error on other platforms.
pub fn open_web_address(address: &str) -> io::Result<()> {
    let address = web_address::shell_address(address)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    #[cfg(windows)]
    {
        windows::shell_execute_address(&address)
    }
    #[cfg(not(windows))]
    {
        let _ = address;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_NO_ASSOCIATION};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use crate::i18n::gettext;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    pub(super) fn shell_execute(
        file: &Path,
        directory: Option<&Path>,
        verb: Option<&str>,
    ) -> io::Result<()> {
        let file = wide(file);
        let directory = directory.map(wide);
        execute(verb, &file, None, directory.as_deref()).map_err(|error| {
            match error
                .raw_os_error()
                .and_then(|code| u32::try_from(code).ok())
            {
                Some(ERROR_NO_ASSOCIATION) => io::Error::other(describe(31)),
                Some(code @ (2 | 3 | 5)) => io::Error::other(describe(code)),
                _ => error,
            }
        })
    }

    /// `address` comes from [`super::web_address::shell_address`].
    pub(super) fn shell_execute_address(address: &str) -> io::Result<()> {
        let file: Vec<u16> = address.encode_utf16().chain([0]).collect();
        execute(Some("open"), &file, None, None).map_err(|error| {
            if error
                .raw_os_error()
                .and_then(|code| u32::try_from(code).ok())
                == Some(ERROR_NO_ASSOCIATION)
            {
                io::Error::other(gettext("No application is set for this kind of link"))
            } else {
                error
            }
        })
    }

    /// Starts the program `file` with `parameters`; see
    /// [`super::Elevation`].
    pub(super) fn shell_execute_program(
        file: &Path,
        parameters: &[u16],
        directory: Option<&Path>,
    ) -> io::Result<()> {
        let file = wide(file);
        let parameters: Vec<u16> = parameters.iter().copied().chain([0]).collect();
        let directory = directory.map(wide);
        execute(Some("open"), &file, Some(&parameters), directory.as_deref())
    }

    /// `verb` of the shell (else the default one) for `file` (NUL-terminated),
    /// started in `directory`. Success too when the user closed the shell's
    /// question.
    fn execute(
        verb: Option<&str>,
        file: &[u16],
        parameters: Option<&[u16]>,
        directory: Option<&[u16]>,
    ) -> io::Result<()> {
        let verb: Option<Vec<u16>> = verb.map(|verb| verb.encode_utf16().chain([0]).collect());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>())
                .map_err(io::Error::other)?,
            // The thread has no message loop and may end right after the call,
            // so the shell must finish first; lcmd reports errors itself.
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: verb.as_deref().map_or(std::ptr::null(), <[u16]>::as_ptr),
            lpFile: file.as_ptr(),
            lpParameters: parameters.map_or(std::ptr::null(), <[u16]>::as_ptr),
            lpDirectory: directory.map_or(std::ptr::null(), <[u16]>::as_ptr),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        // SAFETY: no pointers but the documented null. The thread is one of a
        // pool: a successful call is undone below.
        let initialised = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        } >= 0;
        // SAFETY: `info` has its size set, its strings are NUL-terminated
        // UTF-16 buffers that outlive the call, and all else is zero (no
        // parent window).
        let result = if unsafe { ShellExecuteExW(&raw mut info) } != 0 {
            Ok(())
        } else {
            let error = io::Error::last_os_error();
            match error
                .raw_os_error()
                .and_then(|code| u32::try_from(code).ok())
            {
                Some(ERROR_CANCELLED) => Ok(()),
                _ => Err(error),
            }
        };
        if initialised {
            // SAFETY: balances the successful `CoInitializeEx` of this thread.
            unsafe { CoUninitialize() };
        }
        result
    }

    fn describe(code: u32) -> String {
        match code {
            2 => "The file was not found".to_owned(),
            3 => "The folder was not found".to_owned(),
            5 => "Access is denied".to_owned(),
            31 => "No application is associated with this file type".to_owned(),
            other => format!("The shell could not open the file (error {other})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn names_ending_in_a_dot_are_not_given_to_other_programs() {
        let odd = Path::new(r"\\?\C:\dir\trail.");
        assert!(refusal(odd).is_some());
        assert!(open(odd).is_err());
        assert!(refusal(Path::new(r"C:\dir\trail")).is_none());
    }

    #[test]
    fn plain_arguments_for_a_folder_with_spaces() {
        let (file, directory) =
            shell_arguments(Path::new(r"C:\OneDrive - Company\My Docs\a b.docx"));
        if cfg!(windows) {
            assert_eq!(file, Path::new(r"C:\OneDrive - Company\My Docs\a b.docx"));
            assert_eq!(
                directory.as_deref(),
                Some(Path::new(r"C:\OneDrive - Company\My Docs"))
            );
        }
    }

    #[test]
    fn forward_slashes_and_extended_prefix_become_plain() {
        for input in [
            r"C:/Users/x/OneDrive - Co/a.docx",
            r"\\?\C:\Users\x\OneDrive - Co\a.docx",
        ] {
            let plain = winpath::normalize(input);
            assert_eq!(plain, r"C:\Users\x\OneDrive - Co\a.docx", "{input}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn unsupported_off_windows() {
        assert!(open(Path::new("/tmp/x")).is_err());
        assert_eq!(
            open_web_address("https://example.org").unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn only_a_shortcut_gets_its_default_verb() {
        assert_eq!(verb_for(Path::new("a.LNK")), None);
        assert_eq!(verb_for(Path::new("a.lnk.txt")), Some("open"));
        assert_eq!(verb_for(Path::new("setup.exe")), Some("open"));
    }

    #[test]
    fn only_a_refusal_for_lack_of_rights_needs_them() {
        let needs = |code| needs_elevation(&io::Error::from_raw_os_error(code));
        assert_eq!(needs(740), cfg!(windows));
        assert!(!needs(5));
    }

    fn line(arguments: &[&str]) -> String {
        let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        String::from_utf16(&parameters(&arguments)).unwrap()
    }

    #[test]
    fn each_argument_stays_one_argument() {
        assert_eq!(line(&["a", "b c", ""]), r#"a "b c" """#);
        assert_eq!(line(&[r"C:\dir with space\"]), r#""C:\dir with space\\""#);
        assert_eq!(line(&[r"C:\dir\"]), r"C:\dir\");
        assert_eq!(line(&[r#"say "hi""#]), r#""say \"hi\"""#);
        assert_eq!(line(&[r#"a\"b"#]), r#"a\\\"b"#);
        assert_eq!(line(&["", "x & del y"]), r#""" "x & del y""#);
    }

    proptest::proptest! {
        /// What `CommandLineToArgvW` makes of the string are the arguments.
        #[test]
        fn a_program_reads_the_arguments_back(
            arguments in proptest::collection::vec("[ab \\\\\"\t&^%]{0,8}", 0..5)
        ) {
            let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
            proptest::prop_assert_eq!(split(&parameters(&arguments)), arguments);
        }
    }

    /// The reader's side of the rules.
    fn split(line: &[u16]) -> Vec<OsString> {
        let mut arguments = Vec::new();
        let mut units = line.iter().copied().peekable();
        let backslash = u16::from(b'\\');
        let quote = u16::from(b'"');
        let blank = |unit: u16| unit == u16::from(b' ') || unit == u16::from(b'\t');
        while units.peek().is_some() {
            let mut argument = Vec::new();
            let mut quoted = false;
            while let Some(unit) = units.next() {
                if unit == backslash {
                    let mut count = 1;
                    while units.next_if_eq(&backslash).is_some() {
                        count += 1;
                    }
                    if units.peek() == Some(&quote) {
                        argument.extend(std::iter::repeat_n(backslash, count / 2));
                        if count % 2 == 1 {
                            argument.extend(units.next());
                        }
                    } else {
                        argument.extend(std::iter::repeat_n(backslash, count));
                    }
                } else if unit == quote {
                    quoted = !quoted;
                } else if blank(unit) && !quoted {
                    break;
                } else {
                    argument.push(unit);
                }
            }
            arguments.push(OsString::from(String::from_utf16(&argument).unwrap()));
        }
        arguments
    }

    #[test]
    fn a_bare_name_is_looked_for_on_the_path_only() {
        let folder = tempfile::tempdir().unwrap();
        let tool = folder.path().join("tool.exe");
        std::fs::write(&tool, b"x").unwrap();
        let path = std::env::join_paths([Path::new("relative"), folder.path()]).unwrap();
        let find = |name: &str| full_program(Path::new(name), Some(&path));
        assert_eq!(find("tool"), Some(tool.clone()));
        assert_eq!(find("tool.exe"), Some(tool.clone()));
        assert_eq!(full_program(&tool, None), Some(tool));
        assert_eq!(find("other"), None);
        assert_eq!(find("sub/tool.exe"), None);
        // Nothing but a program file: a script would be opened, not run.
        std::fs::write(folder.path().join("run.bat"), b"x").unwrap();
        assert_eq!(find("run.bat"), None);
    }

    /// Refused before the shell is asked, so this is safe to run on Windows.
    #[test]
    fn only_web_and_mail_addresses_reach_the_shell() {
        for address in [
            r"C:\missing.exe",
            r"\\host\share",
            "file:///a",
            "mailto:a b",
        ] {
            assert_eq!(
                open_web_address(address).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{address}"
            );
        }
    }
}
