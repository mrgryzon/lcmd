//! The shells installed on this system, for the shell picker in Preferences.
//!
//! On Unix the list comes from `/etc/shells`; on Windows it is PowerShell 7
//! (`pwsh.exe`), Windows PowerShell and the command interpreter, wherever they
//! are found. Each distribution of WSL is one more ([`crate::wsl`]).
//! The parsing and the search take the file system as a predicate,
//! so they are testable anywhere.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// An installed shell: the command that starts it and the name shown for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    /// The value for `terminal.shell`: a path to the executable.
    pub command: String,
    /// What the picker shows. A product name on Windows, the path on Unix.
    pub label: String,
}

/// Programs listed in `/etc/shells` that are not shells to work in.
const NOT_INTERACTIVE: [&str; 2] = ["nologin", "false"];

/// The shells named in the content of `/etc/shells`, in file order. Comments
/// and blank lines are skipped. `resolve` returns the canonical path of an
/// existing executable file, or `None`; entries resolving to the same file
/// are listed once (the first spelling wins, so `/bin/bash` and
/// `/usr/bin/bash` give one row).
pub fn parse_etc_shells(content: &str, resolve: &dyn Fn(&str) -> Option<PathBuf>) -> Vec<Shell> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut shells = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || !line.starts_with('/') {
            continue;
        }
        let name = Path::new(line)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if NOT_INTERACTIVE.contains(&name) {
            continue;
        }
        let Some(canonical) = resolve(line) else {
            continue;
        };
        if seen.contains(&canonical) {
            continue;
        }
        seen.push(canonical);
        shells.push(Shell {
            command: line.to_owned(),
            label: line.to_owned(),
        });
    }
    shells
}

/// Whether `path` is a regular file that can be executed (any execute bit on
/// Unix), returning its canonical path.
#[must_use]
pub fn executable_file(path: &str) -> Option<PathBuf> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    std::fs::canonicalize(path).ok()
}

/// PowerShell 7, Windows PowerShell and cmd, in that order, as far as they
/// exist. `path` is the `PATH` variable, `program_files` the folders that
/// hold `PowerShell\7\pwsh.exe`, `system_root` the Windows folder and
/// `comspec` the `ComSpec` variable. `exists` tells whether a file exists
/// (without following links: the Store's `pwsh.exe` is an execution alias).
#[must_use]
pub fn windows_shells(
    path: Option<&std::ffi::OsStr>,
    program_files: &[PathBuf],
    system_root: Option<&Path>,
    comspec: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> Vec<Shell> {
    let on_path = |name: &str| {
        path.into_iter()
            .flat_map(std::env::split_paths)
            .map(|directory| directory.join(name))
            .find(|candidate| exists(candidate))
    };
    let mut shells = Vec::new();
    let mut add = |found: Option<PathBuf>, label: &str| {
        if let Some(found) = found {
            let command = found.to_string_lossy().into_owned();
            if !shells
                .iter()
                .any(|shell: &Shell| shell.command.eq_ignore_ascii_case(&command))
            {
                shells.push(Shell {
                    command,
                    label: label.to_owned(),
                });
            }
        }
    };
    let pwsh = on_path("pwsh.exe").or_else(|| {
        program_files
            .iter()
            .map(|folder| folder.join("PowerShell").join("7").join("pwsh.exe"))
            .find(|candidate| exists(candidate))
    });
    add(pwsh, "PowerShell 7");
    let system32 = system_root.map(|root| root.join("System32"));
    let powershell = on_path("powershell.exe").or_else(|| {
        system32
            .as_ref()
            .map(|folder| {
                folder
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe")
            })
            .filter(|candidate| exists(candidate))
    });
    add(powershell, "Windows PowerShell");
    let cmd = comspec
        .filter(|comspec| !comspec.is_empty())
        .map(PathBuf::from)
        .filter(|comspec| exists(comspec))
        .or_else(|| on_path("cmd.exe"))
        .or_else(|| {
            system32
                .map(|folder| folder.join("cmd.exe"))
                .filter(|candidate| exists(candidate))
        });
    add(cmd, "Command Prompt (cmd)");
    shells
}

/// The shells installed on this system (see the module documentation),
/// followed by the distributions of WSL.
#[must_use]
pub fn installed_shells() -> Vec<Shell> {
    let mut shells = system_shells();
    shells.extend(
        crate::wsl::installed()
            .into_iter()
            .map(|distribution| Shell {
                command: crate::wsl::setting_value(&distribution.name),
                label: format!("{} (WSL)", distribution.name),
            }),
    );
    shells
}

fn system_shells() -> Vec<Shell> {
    #[cfg(windows)]
    {
        let program_files = ["ProgramFiles", "ProgramW6432"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        windows_shells(
            std::env::var_os("PATH").as_deref(),
            &program_files,
            std::env::var_os("SystemRoot").map(PathBuf::from).as_deref(),
            std::env::var("ComSpec").ok().as_deref(),
            &|path| std::fs::symlink_metadata(path).is_ok(),
        )
    }
    #[cfg(not(windows))]
    {
        std::fs::read_to_string("/etc/shells")
            .map(|content| parse_etc_shells(&content, &executable_file))
            .unwrap_or_default()
    }
}

/// The family of a shell, which decides how its command lines are quoted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellFlavor {
    /// sh, bash, dash, zsh, ksh and every shell not named below.
    Posix,
    Fish,
    /// Windows PowerShell (5.1).
    PowerShell,
    /// `pwsh`, PowerShell 6 and newer.
    Pwsh,
    /// The Windows command interpreter.
    Cmd,
}

impl ShellFlavor {
    /// The flavor of the shell started by `program` (its name or path).
    #[must_use]
    pub fn detect(program: &str) -> Self {
        let name = program
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(program)
            .trim_start_matches('-')
            .to_ascii_lowercase();
        match name.strip_suffix(".exe").unwrap_or(&name) {
            "fish" => Self::Fish,
            "powershell" => Self::PowerShell,
            "pwsh" => Self::Pwsh,
            "cmd" => Self::Cmd,
            _ => Self::Posix,
        }
    }

    /// Windows PowerShell or `pwsh`.
    #[must_use]
    pub fn is_powershell(self) -> bool {
        matches!(self, Self::PowerShell | Self::Pwsh)
    }
}

/// Why a value cannot be put into a shell line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuoteError {
    /// The shell takes text only and the value is not valid Unicode.
    NotUnicode,
    /// The shell has no safe way to write the value (`cmd` and a quote, a
    /// percent sign, a caret or a line break).
    Unquotable(char),
}

/// The Unix bytes of `value`, where the platform has them.
#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the other platforms have no bytes"
)]
fn raw_bytes(value: &OsStr) -> Option<&[u8]> {
    use std::os::unix::ffi::OsStrExt;
    Some(value.as_bytes())
}

#[cfg(not(unix))]
fn raw_bytes(_value: &OsStr) -> Option<&[u8]> {
    None
}

#[cfg(unix)]
fn os_from_bytes(bytes: &[u8]) -> &OsStr {
    use std::os::unix::ffi::OsStrExt;
    OsStr::from_bytes(bytes)
}

#[cfg(not(unix))]
fn os_from_bytes(_bytes: &[u8]) -> &OsStr {
    OsStr::new("")
}

/// `value` as one literal word of a line for a shell of `flavor`: nothing in
/// it is interpreted (no expansion, splitting, globbing or substitution).
///
/// # Errors
/// [`QuoteError`] for a value the shell cannot take literally.
pub fn quote_word(value: &OsStr, flavor: ShellFlavor) -> Result<OsString, QuoteError> {
    match flavor {
        ShellFlavor::Posix => quote_single(value, &[(b'\'', "'\\''")]),
        // fish also treats a backslash as an escape inside single quotes.
        ShellFlavor::Fish => quote_single(value, &[(b'\\', "\\\\"), (b'\'', "\\'")]),
        ShellFlavor::PowerShell | ShellFlavor::Pwsh => {
            let text = value.to_str().ok_or(QuoteError::NotUnicode)?;
            // What PowerShell hands to a program is the string with double
            // quotes around it if it holds a space (Windows PowerShell 5.1 and
            // `$PSNativeCommandArgumentPassing = 'Legacy'`), so the string is
            // already written for the program's own parser.
            let text = windows_argument(text, flavor)?;
            let mut quoted = String::with_capacity(text.len() + 2);
            quoted.push('\'');
            for c in text.chars() {
                quoted.push(c);
                // The typographic single quotes open and close strings too.
                if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
                    quoted.push(c);
                }
            }
            quoted.push('\'');
            Ok(OsString::from(quoted))
        }
        ShellFlavor::Cmd => {
            let text = value.to_str().ok_or(QuoteError::NotUnicode)?;
            // Inside double quotes cmd still expands %VAR%, and a quote, a caret
            // or a line break cannot be written safely there.
            if let Some(bad) = text
                .chars()
                .find(|c| matches!(c, '"' | '%' | '^' | '\r' | '\n' | '\0'))
            {
                return Err(QuoteError::Unquotable(bad));
            }
            let mut quoted = String::with_capacity(text.len() + 2);
            quoted.push('"');
            quoted.push_str(text);
            // Backslashes before the closing quote would escape it for the
            // program's own parser.
            let trailing = text.chars().rev().take_while(|c| *c == '\\').count();
            quoted.extend(std::iter::repeat_n('\\', trailing));
            quoted.push('"');
            Ok(OsString::from(quoted))
        }
    }
}

/// `text` as the command line parser of a Windows program reads one argument
/// when a shell adds double quotes around it only if it holds whitespace:
/// quotes are escaped, and so are the backslashes before the added closing
/// quote (`pwsh` does that part itself). An empty argument becomes two quotes
/// (the shell would drop it).
///
/// PowerShell adds the quotes when some whitespace has an even number of
/// double quotes before it (it counts every one, escaped or not). An
/// argument with whitespace only after an odd number of them gets none and
/// would be split by the program, so it cannot be written.
fn windows_argument(text: &str, flavor: ShellFlavor) -> Result<String, QuoteError> {
    if text.is_empty() {
        return Ok("\"\"".to_owned());
    }
    let mut quotes = 0_usize;
    let mut wrapped = false;
    let mut spaced = false;
    for c in text.chars() {
        if c == '"' {
            quotes += 1;
        } else if c.is_whitespace() {
            spaced = true;
            wrapped |= quotes.is_multiple_of(2);
        }
    }
    if spaced && !wrapped {
        return Err(QuoteError::Unquotable('"'));
    }
    let mut out = String::with_capacity(text.len() + 2);
    let mut backslashes = 0;
    for c in text.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                out.push(c);
            }
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes + 1));
                out.push(c);
                backslashes = 0;
            }
            _ => {
                backslashes = 0;
                out.push(c);
            }
        }
    }
    if wrapped && flavor != ShellFlavor::Pwsh {
        out.extend(std::iter::repeat_n('\\', backslashes));
    }
    Ok(out)
}

/// Single quotes around `value`, each ASCII byte listed in `escapes`
/// replaced by its text. Bytes that are not Unicode pass through (Unix).
fn quote_single(value: &OsStr, escapes: &[(u8, &str)]) -> Result<OsString, QuoteError> {
    let mut quoted = OsString::from("'");
    if let Some(text) = value.to_str() {
        for c in text.chars() {
            match escapes.iter().find(|(byte, _)| char::from(*byte) == c) {
                Some((_, replacement)) => quoted.push(replacement),
                None => quoted.push(c.to_string()),
            }
        }
    } else {
        let bytes = raw_bytes(value).ok_or(QuoteError::NotUnicode)?;
        let mut start = 0;
        for (at, byte) in bytes.iter().enumerate() {
            if let Some((_, replacement)) = escapes.iter().find(|(special, _)| special == byte) {
                quoted.push(os_from_bytes(&bytes[start..at]));
                quoted.push(replacement);
                start = at + 1;
            }
        }
        quoted.push(os_from_bytes(&bytes[start..]));
    }
    quoted.push("'");
    Ok(quoted)
}

/// One shell line: `program` as typed, then each of `arguments` quoted.
///
/// # Errors
/// The first argument that cannot be quoted.
pub fn command_line(
    flavor: ShellFlavor,
    program: &str,
    arguments: &[OsString],
) -> Result<OsString, QuoteError> {
    let mut line = OsString::from(program);
    for argument in arguments {
        line.push(" ");
        line.push(quote_word(argument, flavor)?);
    }
    if flavor.is_powershell() {
        // The arguments are written for the legacy way of passing them to a
        // program (the only one Windows PowerShell has); newer PowerShell
        // must not apply its own escaping on top. The block keeps the
        // setting from leaking into a session that stays open.
        let mut block = OsString::from("& { $PSNativeCommandArgumentPassing = 'Legacy'; ");
        block.push(line);
        block.push(" }");
        return Ok(block);
    }
    Ok(line)
}

/// A shell started with one command line to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// Text for the end of the command line that must reach the shell as it
    /// is (Windows `cmd`, which parses its line itself); pass it with
    /// `CommandExt::raw_arg`.
    pub raw_tail: Option<OsString>,
}

/// The command that makes the shell `shell` run `line`.
///
/// # Errors
/// [`QuoteError::NotUnicode`] when PowerShell or cmd get text that is not Unicode.
pub fn shell_command(shell: &str, line: &OsStr) -> Result<ShellCommand, QuoteError> {
    let program = OsString::from(shell);
    Ok(match ShellFlavor::detect(shell) {
        ShellFlavor::Posix | ShellFlavor::Fish => ShellCommand {
            program,
            args: vec!["-c".into(), line.to_owned()],
            raw_tail: None,
        },
        ShellFlavor::PowerShell | ShellFlavor::Pwsh => {
            use base64::Engine as _;
            let text = line.to_str().ok_or(QuoteError::NotUnicode)?;
            let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            ShellCommand {
                program,
                args: vec![
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-EncodedCommand".into(),
                    base64::engine::general_purpose::STANDARD
                        .encode(bytes)
                        .into(),
                ],
                raw_tail: None,
            }
        }
        ShellFlavor::Cmd => {
            let mut tail = OsString::from("\"");
            tail.push(line);
            tail.push("\"");
            ShellCommand {
                program,
                args: vec!["/d".into(), "/s".into(), "/c".into()],
                raw_tail: Some(tail),
            }
        }
    })
}

/// Input for a shell that is already running (the embedded terminal): runs
/// `line` in `directory` without leaving the shell there, then deletes
/// `cleanup` (a temporary file) if given, and ends with a line break.
///
/// # Errors
/// A `directory` or `cleanup` the shell cannot take literally.
pub fn terminal_input(
    flavor: ShellFlavor,
    directory: &str,
    line: &str,
    cleanup: Option<&str>,
) -> Result<String, QuoteError> {
    let quote = |text: &str| -> Result<String, QuoteError> {
        Ok(quote_word(OsStr::new(text), flavor)?
            .to_string_lossy()
            .into_owned())
    };
    let directory = quote(directory)?;
    let cleanup = cleanup.map(quote).transpose()?;
    let mut input = match flavor {
        ShellFlavor::Posix => format!("(cd -- {directory} && {line})"),
        ShellFlavor::Fish => format!("if pushd {directory}; {line}; popd; end"),
        ShellFlavor::PowerShell | ShellFlavor::Pwsh => format!(
            "Push-Location -LiteralPath {directory}; try {{ {line} }} finally {{ Pop-Location }}"
        ),
        ShellFlavor::Cmd => format!("pushd {directory} && {line} & popd"),
    };
    if let Some(cleanup) = cleanup {
        match flavor {
            ShellFlavor::Posix | ShellFlavor::Fish => {
                let _ = write!(input, "; rm -f -- {cleanup}");
            }
            ShellFlavor::PowerShell | ShellFlavor::Pwsh => {
                let _ = write!(
                    input,
                    "; Remove-Item -LiteralPath {cleanup} -ErrorAction SilentlyContinue"
                );
            }
            ShellFlavor::Cmd => {
                let _ = write!(input, " & del {cleanup}");
            }
        }
    }
    input.push('\n');
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver(
        files: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<PathBuf> {
        move |path| {
            files
                .iter()
                .find(|(listed, _)| *listed == path)
                .map(|(_, canonical)| PathBuf::from(canonical))
        }
    }

    #[test]
    fn etc_shells_skips_comments_blanks_missing_and_duplicates() {
        let content = "# /etc/shells: valid login shells\n\n/bin/sh\n  /bin/bash  \n\
                       /usr/bin/bash\n/bin/missing\n/usr/sbin/nologin\n/bin/false\n\
                       relative/zsh\n/usr/bin/zsh # not a comment form\n/usr/bin/fish\n";
        let shells = parse_etc_shells(
            content,
            &resolver(&[
                ("/bin/sh", "/usr/bin/dash"),
                ("/bin/bash", "/usr/bin/bash"),
                ("/usr/bin/bash", "/usr/bin/bash"),
                ("/usr/sbin/nologin", "/usr/sbin/nologin"),
                ("/usr/bin/fish", "/usr/bin/fish"),
            ]),
        );
        let commands = shells
            .iter()
            .map(|s| s.command.as_str())
            .collect::<Vec<_>>();
        assert_eq!(commands, ["/bin/sh", "/bin/bash", "/usr/bin/fish"]);
    }

    #[test]
    fn etc_shells_empty_content_gives_no_shells() {
        assert_eq!(parse_etc_shells("", &|_| None).len(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn executable_file_needs_an_executable_regular_file() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("sh");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        let text = program.to_str().unwrap();
        assert!(executable_file(text).is_none(), "no execute bit");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(executable_file(text).is_some());
        assert!(executable_file(directory.path().to_str().unwrap()).is_none());
        assert!(executable_file("/nonexistent/shell").is_none());
    }

    #[test]
    fn windows_shells_find_pwsh_powershell_and_cmd() {
        let exists = |path: &Path| {
            path.file_name().is_some_and(|name| {
                ["pwsh.exe", "powershell.exe", "cmd.exe"]
                    .iter()
                    .any(|n| *n == name)
            })
        };
        let program_files = [PathBuf::from(r"C:\Program Files")];
        let shells = windows_shells(
            None,
            &program_files,
            Some(Path::new(r"C:\Windows")),
            Some(r"C:\Windows\System32\cmd.exe"),
            &exists,
        );
        let labels = shells.iter().map(|s| s.label.as_str()).collect::<Vec<_>>();
        assert_eq!(
            labels,
            ["PowerShell 7", "Windows PowerShell", "Command Prompt (cmd)"]
        );
        let none = windows_shells(None, &[], None, None, &|_| false);
        assert_eq!(none.len(), 0);
    }

    fn quoted(value: &str, flavor: ShellFlavor) -> String {
        quote_word(OsStr::new(value), flavor)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn flavors_are_detected_by_name() {
        for (program, flavor) in [
            ("/bin/bash", ShellFlavor::Posix),
            ("sh", ShellFlavor::Posix),
            ("-zsh", ShellFlavor::Posix),
            ("/usr/bin/fish", ShellFlavor::Fish),
            (r"C:\Program Files\PowerShell\7\pwsh.exe", ShellFlavor::Pwsh),
            ("powershell.exe", ShellFlavor::PowerShell),
            (r"C:\Windows\System32\CMD.EXE", ShellFlavor::Cmd),
            ("unknown-shell", ShellFlavor::Posix),
        ] {
            assert_eq!(ShellFlavor::detect(program), flavor, "{program}");
        }
    }

    #[test]
    fn posix_quoting_is_literal() {
        let flavor = ShellFlavor::Posix;
        assert_eq!(quoted("plain", flavor), "'plain'");
        assert_eq!(quoted("", flavor), "''");
        assert_eq!(quoted("a b", flavor), "'a b'");
        assert_eq!(quoted("it's", flavor), r"'it'\''s'");
        assert_eq!(
            quoted("$(rm -rf ~)`x`;&|<>*?", flavor),
            "'$(rm -rf ~)`x`;&|<>*?'"
        );
        assert_eq!(quoted("line\nbreak", flavor), "'line\nbreak'");
        assert_eq!(quoted("-rf", flavor), "'-rf'");
    }

    #[test]
    fn fish_quoting_escapes_backslash_and_quote() {
        assert_eq!(quoted(r"a\b'c", ShellFlavor::Fish), r"'a\\b\'c'");
        assert_eq!(quoted("$HOME (x)", ShellFlavor::Fish), "'$HOME (x)'");
    }

    #[test]
    fn powershell_quoting_doubles_single_quotes() {
        let flavor = ShellFlavor::PowerShell;
        assert_eq!(quoted("it's", flavor), "'it''s'");
        assert_eq!(
            quoted("\u{2018}x\u{2019}", flavor),
            "'\u{2018}\u{2018}x\u{2019}\u{2019}'"
        );
        assert_eq!(quoted("$(calc) `n; \"", flavor), "'$(calc) `n; \\\"'");
    }

    /// The text is written for the program's parser, because PowerShell adds
    /// quotes around an argument with a space and escapes nothing.
    #[test]
    fn powershell_quoting_writes_arguments_for_the_program() {
        let flavor = ShellFlavor::PowerShell;
        assert_eq!(quoted("", flavor), "'\"\"'");
        assert_eq!(quoted("a b", flavor), "'a b'");
        assert_eq!(quoted("dir\\", flavor), "'dir\\'");
        assert_eq!(quoted("a dir\\", flavor), "'a dir\\\\'");
        assert_eq!(quoted("q\"d", flavor), "'q\\\"d'");
        assert_eq!(quoted("a\\\"b", flavor), "'a\\\\\\\"b'");
        assert_eq!(quoted("say \"hi\"", flavor), "'say \\\"hi\\\"'");
        // pwsh escapes the backslashes before the quote it adds.
        assert_eq!(quoted("a dir\\", ShellFlavor::Pwsh), "'a dir\\'");
        assert_eq!(quoted("q\"d", ShellFlavor::Pwsh), "'q\\\"d'");
        // The space comes after one quote: PowerShell would not wrap it.
        assert!(matches!(
            quote_word(OsStr::new("x\"y z"), flavor),
            Err(QuoteError::Unquotable('"'))
        ));
    }

    #[test]
    fn powershell_lines_keep_the_legacy_argument_passing_to_themselves() {
        let line = command_line(ShellFlavor::PowerShell, "tool", &[OsString::from("a b")]).unwrap();
        assert_eq!(
            line,
            OsString::from("& { $PSNativeCommandArgumentPassing = 'Legacy'; tool 'a b' }")
        );
    }

    #[test]
    fn cmd_quoting_refuses_what_it_cannot_write_safely() {
        let flavor = ShellFlavor::Cmd;
        assert_eq!(quoted("a b&c|d", flavor), "\"a b&c|d\"");
        assert_eq!(quoted("C:\\dir\\", flavor), "\"C:\\dir\\\\\"");
        for bad in ["a\"b", "%PATH%", "x^y", "a\nb"] {
            assert!(
                matches!(
                    quote_word(OsStr::new(bad), flavor),
                    Err(QuoteError::Unquotable(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn posix_and_fish_pass_names_that_are_not_unicode() {
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"a\xff'\\b");
        assert_eq!(
            quote_word(name, ShellFlavor::Posix).unwrap().as_bytes(),
            b"'a\xff'\\''\\b'"
        );
        assert_eq!(
            quote_word(name, ShellFlavor::Fish).unwrap().as_bytes(),
            b"'a\xff\\'\\\\b'"
        );
        assert_eq!(
            quote_word(name, ShellFlavor::PowerShell),
            Err(QuoteError::NotUnicode)
        );
    }

    #[test]
    fn command_lines_and_shell_commands() {
        let args = [OsString::from("a b"), OsString::from("c'd")];
        let line = command_line(ShellFlavor::Posix, "tool --x", &args).unwrap();
        assert_eq!(line, OsString::from(r"tool --x 'a b' 'c'\''d'"));
        let posix = shell_command("/bin/sh", &line).unwrap();
        assert_eq!(posix.args, [OsString::from("-c"), line.clone()]);
        assert_eq!(posix.raw_tail, None);
        let cmd = shell_command("cmd.exe", OsStr::new("dir \"a b\"")).unwrap();
        assert_eq!(cmd.args, ["/d", "/s", "/c"].map(OsString::from));
        assert_eq!(cmd.raw_tail, Some(OsString::from("\"dir \"a b\"\"")));
        let powershell = shell_command("pwsh", OsStr::new("echo 1")).unwrap();
        // "echo 1" in UTF-16LE, base64.
        assert_eq!(powershell.args[2], "-EncodedCommand");
        assert_eq!(powershell.args[3], "ZQBjAGgAbwAgADEA");
    }

    #[test]
    fn terminal_input_changes_directory_only_for_the_command() {
        assert_eq!(
            terminal_input(ShellFlavor::Posix, "/a b", "tool 'x'", Some("/tmp/l")).unwrap(),
            "(cd -- '/a b' && tool 'x'); rm -f -- '/tmp/l'\n"
        );
        assert_eq!(
            terminal_input(ShellFlavor::Fish, "/a", "tool", None).unwrap(),
            "if pushd '/a'; tool; popd; end\n"
        );
        assert!(
            terminal_input(ShellFlavor::PowerShell, "C:\\a", "tool", None)
                .unwrap()
                .starts_with("Push-Location -LiteralPath 'C:\\a'; try { tool }")
        );
        assert!(
            terminal_input(ShellFlavor::Cmd, "C:\\a", "tool", Some("C:\\l"))
                .unwrap()
                .ends_with("popd & del \"C:\\l\"\n")
        );
    }
}

/// Real Windows shells: the quoting is the injection boundary there, so the
/// generated command lines are run by `cmd`, Windows PowerShell and `pwsh`
/// and a probe program reports the arguments it receives.
#[cfg(all(test, windows))]
pub(crate) mod windows_probe {
    use super::*;
    use std::os::windows::process::CommandExt as _;
    use std::path::Path;
    use std::process::Command;
    use std::sync::OnceLock;

    /// A program (built with `rustc` once per test run) that writes its
    /// arguments, each followed by a NUL, to the file named by `ARGV_OUT`.
    pub(crate) fn probe() -> &'static Path {
        static PROBE: OnceLock<PathBuf> = OnceLock::new();
        PROBE.get_or_init(|| {
            let directory = std::env::temp_dir().join(format!("lcmd-argv-probe-{}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let source = directory.join("probe.rs");
            std::fs::write(
                &source,
                "fn main() { let mut o = String::new(); \
                 for a in std::env::args_os().skip(1) { o.push_str(&a.to_string_lossy()); o.push('\\0'); } \
                 std::fs::write(std::env::var(\"ARGV_OUT\").unwrap(), o).unwrap(); }",
            )
            .unwrap();
            let exe = directory.join("probe.exe");
            let status = Command::new("rustc")
                .arg(&source)
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap();
            assert!(status.success(), "rustc failed to build the probe");
            exe
        })
    }

    /// The shells present on this machine (name or path, as the app stores it).
    pub(crate) fn shells() -> Vec<&'static str> {
        let mut found = vec!["cmd.exe", "powershell.exe"];
        if Command::new("pwsh.exe")
            .args(["-NoProfile", "-Command", "exit 0"])
            .status()
            .is_ok_and(|s| s.success())
        {
            found.push("pwsh.exe");
        }
        found
    }

    /// Runs `line` in `shell` in `directory`; returns the arguments the probe got.
    pub(crate) fn run_line(shell: &str, line: &OsStr, directory: &Path) -> Vec<String> {
        let command = shell_command(shell, line).unwrap();
        let out = directory.join("argv.out");
        let _ = std::fs::remove_file(&out);
        let mut process = Command::new(&command.program);
        process.args(&command.args);
        if let Some(tail) = &command.raw_tail {
            process.raw_arg(tail);
        }
        let output = process
            .current_dir(directory)
            .env("ARGV_OUT", &out)
            .env("LCMD_PROBE_VAR", "EXPANDED")
            .output()
            .unwrap();
        let text = std::fs::read_to_string(&out).unwrap_or_else(|_| {
            panic!(
                "{shell}: probe did not run for {}: {}{}",
                line.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        text.split_terminator('\0').map(str::to_owned).collect()
    }

    /// Arguments that Windows file names can hold and that every shell must
    /// pass through unchanged.
    pub(crate) const FILE_NAMES: &[&str] = &[
        "a b",
        "it's",
        "a&b",
        "a|b",
        "a<b",
        "a>b",
        "a&echo pwned>pwned",
        "!LCMD_PROBE_VAR!",
        "$(New-Item pwned)",
        "$env:LCMD_PROBE_VAR",
        "`New-Item pwned`",
        "x;New-Item pwned",
        "(paren)",
        "{brace}",
        "-n",
        "--flag=value",
        "@splat",
        "#hash",
        "\u{141}\u{f3}d\u{17a} \u{65e5}\u{672c}\u{8a9e} \u{fc}",
        "dir with space\\",
        "dir\\",
        "back\\slash",
        "\u{2018}smart\u{2019}",
    ];

    #[test]
    fn real_shells_receive_file_names_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        for shell in shells() {
            let flavor = ShellFlavor::detect(shell);
            let arguments: Vec<OsString> = FILE_NAMES.iter().map(OsString::from).collect();
            let line = command_line(flavor, &probe().to_string_lossy(), &arguments).unwrap();
            let got = run_line(shell, &line, directory.path());
            assert_eq!(got, FILE_NAMES, "{shell}");
            assert!(!directory.path().join("pwned").exists(), "{shell}");
        }
    }

    /// Each name on its own, so a failure names the culprit.
    #[test]
    fn real_shells_receive_each_file_name_alone() {
        let directory = tempfile::tempdir().unwrap();
        for shell in shells() {
            let flavor = ShellFlavor::detect(shell);
            for name in FILE_NAMES {
                let line =
                    command_line(flavor, &probe().to_string_lossy(), &[OsString::from(name)])
                        .unwrap();
                let got = run_line(shell, &line, directory.path());
                assert_eq!(got, [*name], "{shell}: {name:?}");
                assert!(
                    !directory.path().join("pwned").exists(),
                    "{shell}: {name:?}"
                );
            }
        }
    }

    /// Names that PowerShell can take only with a quote that Windows
    /// PowerShell 5.1 would mangle on the way to a program, or that cmd cannot
    /// take at all: they are either passed unchanged or refused, never altered.
    #[test]
    fn hard_names_are_passed_unchanged_or_refused() {
        let directory = tempfile::tempdir().unwrap();
        let hard = [
            "q\"d",
            "say \"hi\"",
            "50%",
            "%LCMD_PROBE_VAR%",
            "a^b",
            "new\nline",
            "\"",
            "\\\"",
            "tab\tx",
            "no\u{a0}break\\",
            "em\u{2003}space\\",
            "q \"d\" \\",
            "a\\\"b c",
            "",
        ];
        for shell in shells() {
            let flavor = ShellFlavor::detect(shell);
            for name in hard {
                match command_line(flavor, &probe().to_string_lossy(), &[OsString::from(name)]) {
                    Err(QuoteError::Unquotable(_)) => {
                        // PowerShell refuses only a quote with whitespace after it.
                        assert!(
                            flavor == ShellFlavor::Cmd
                                || (name.contains('"') && name.contains(char::is_whitespace)),
                            "{shell}: {name:?}"
                        );
                    }
                    Err(other) => panic!("{shell}: {name:?}: {other:?}"),
                    Ok(line) => {
                        let got = run_line(shell, &line, directory.path());
                        assert_eq!(got, [name], "{shell}: {name:?}");
                        assert!(!directory.path().join("pwned").exists());
                    }
                }
            }
        }
    }

    /// Without a shell the standard library's quoting must deliver the names.
    #[test]
    fn a_program_started_directly_receives_names_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let out = directory.path().join("argv.out");
        let mut names: Vec<&str> = FILE_NAMES.to_vec();
        names.extend([
            "q\"d",
            "%LCMD_PROBE_VAR%",
            "a^b",
            "50%",
            "new\nline",
            "trailing\\",
        ]);
        Command::new(probe())
            .args(&names)
            .env("ARGV_OUT", &out)
            .status()
            .unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        let got: Vec<&str> = text.split_terminator('\0').collect();
        assert_eq!(got, names);
    }
}
