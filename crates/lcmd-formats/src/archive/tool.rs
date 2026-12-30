//! External archive tools (7-Zip, unrar), shared by the formats that need one: RAR
//! ([`crate::rar`]) and 7z ([`super::SevenZipFormat`]).
//!
//! No decoder for these formats is linked in. The tools are found on `PATH` at run time
//! and run without a shell. Without a password, standard input is closed and 7-Zip gets
//! `-p` (an empty password), so an encrypted archive fails at once instead of waiting
//! for a password on the terminal. With a password ([`ToolStream::spawn_with_password`]),
//! the `-p` switch is left out and the password is written to the tool's standard
//! input, which 7-Zip reads when it needs one (also when a terminal is attached): it is
//! never an argument (visible to every local user in `ps`), an environment variable or
//! a file. `unrar` reads passwords from the terminal (`getpass`), so it never gets one.
//! Tools print their messages in English ([`english_messages`]), so a refused password
//! is recognised ([`PasswordRefused`]). Every process is killed when its stream is
//! dropped or its [`CancelToken`] is cancelled.
//!
//! Everything a tool prints is untrusted. The listing parsers reject ambiguous records
//! (a file name containing a newline cannot forge extra `Size =` lines because each key
//! may appear once per record); callers validate names themselves (control characters,
//! [`super::safe_path`] through [`super::IndexBuilder::add`]) and refuse links and
//! special files.
use crate::i18n::{Fill, gettext};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use crate::Password;
use crate::vfs::CancelToken;

/// The most bytes of listing output read from a tool.
pub const MAX_LISTING_BYTES: u64 = 512 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    /// 7-Zip (`7zz`, `7z`, `7za`): `l -slt` listings, `e -so` member streams.
    SevenZip,
    /// RARLAB's `unrar`.
    Unrar,
}

/// One installed tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveTool {
    pub kind: ToolKind,
    pub path: PathBuf,
}

/// How a format names its tool in error messages.
#[derive(Clone, Copy, Debug)]
pub struct ToolText {
    /// "the RAR tool", "7-Zip".
    pub name: &'static str,
}

/// A tool complained about the password: it needs one (none was given) or refused
/// the one it got. The archive file system turns it into a
/// [`crate::PasswordError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "{}",
    crate::i18n::gettext("the archive tool refused the password or asked for one")
)]
pub struct PasswordRefused;

/// Makes `command` print its messages in English, so that a refused password can be
/// recognised whatever the user's language: `LC_MESSAGES=C`, and `LANGUAGE` removed.
/// A set `LC_ALL` (which overrides `LC_MESSAGES`) is moved to `LC_CTYPE`, so file
/// names keep their encoding.
pub fn english_messages(command: &mut Command) -> &mut Command {
    if let Some(all) = std::env::var_os("LC_ALL") {
        command.env_remove("LC_ALL").env("LC_CTYPE", all);
    }
    command.env("LC_MESSAGES", "C").env_remove("LANGUAGE")
}

/// Makes a tool print times as [`parse_time`] reads them: they are in the zone of
/// `TZ`, except on Windows.
pub fn utc_times(mut command: Command) -> Command {
    command.env("TZ", "UTC");
    command
}

/// Keeps `command` from opening a console window of its own on Windows: the release
/// build of lcmd is a GUI program without a console, so every console tool it starts
/// (7-Zip, unrar) would flash one. No effect elsewhere.
pub fn no_console_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[derive(Debug)]
pub enum ToolError {
    NoTool,
    Cancelled,
    Encrypted,
    Message(String),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTool => f.write_str(&crate::i18n::gettext("no archive tool is installed")),
            Self::Cancelled => f.write_str(&crate::i18n::gettext("operation cancelled")),
            Self::Encrypted => f.write_str(&crate::i18n::gettext(
                "encrypted archive content is not supported",
            )),
            Self::Message(message) => f.write_str(message),
        }
    }
}

/// The tools of `candidates` (program name and kind, best first) found in `search`
/// (or `PATH`).
pub fn detect_tools(candidates: &[(&str, ToolKind)], search: Option<&OsStr>) -> Vec<ArchiveTool> {
    let env_path = std::env::var_os("PATH");
    let search = search.or(env_path.as_deref());
    candidates
        .iter()
        .filter_map(|&(name, kind)| {
            find_executable(name, search).map(|path| ArchiveTool { kind, path })
        })
        .collect()
}

fn find_executable(name: &str, search: Option<&OsStr>) -> Option<PathBuf> {
    #[cfg(windows)]
    let names = [name.to_owned(), format!("{name}.exe")];
    #[cfg(not(windows))]
    let names = [name.to_owned()];
    std::env::split_paths(search?)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| {
            std::fs::metadata(candidate).is_ok_and(|m| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    m.is_file() && m.permissions().mode() & 0o111 != 0
                }
                #[cfg(not(unix))]
                {
                    m.is_file()
                }
            })
        })
}

/// Lists with each tool in turn until one succeeds. Cancellation and encryption (a
/// property of the archive, not of the tool) end the search at once.
pub fn list_with_fallback<T>(
    tools: &[ArchiveTool],
    mut list: impl FnMut(&ArchiveTool) -> Result<T, ToolError>,
) -> Result<(ArchiveTool, T), ToolError> {
    let mut last_error = ToolError::NoTool;
    for tool in tools {
        match list(tool) {
            Ok(listing) => return Ok((tool.clone(), listing)),
            Err(error @ (ToolError::Cancelled | ToolError::Encrypted)) => return Err(error),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

// ----------------------------------------------------------------------------- commands

/// A path argument that cannot be read as a switch or a list file: relative paths get a
/// `./` prefix (on top of the `--` every command passes before its paths).
pub fn path_arg(path: &Path) -> OsString {
    if path.is_absolute() {
        path.as_os_str().to_os_string()
    } else {
        Path::new(".").join(path).into_os_string()
    }
}

/// `7z l -slt` of `archive` with UTF-8 output, no progress output and no questions: `-y`
/// answers them and `-p` sets an empty password, so an archive with encrypted headers
/// fails instead of prompting. `extra` switches go before the `--`.
pub fn seven_zip_list_command(tool: &Path, archive: &Path, extra: &[&str]) -> Command {
    seven_zip_list_command_for(tool, archive, extra, false)
}

/// [`seven_zip_list_command`]; with `password`, without the empty `-p`, so that 7-Zip
/// reads the password from its standard input
/// ([`ToolStream::spawn_with_password`]).
pub fn seven_zip_list_command_for(
    tool: &Path,
    archive: &Path,
    extra: &[&str],
    password: bool,
) -> Command {
    let mut command = Command::new(tool);
    crate::host_env::restore_host_env(&mut command);
    english_messages(&mut command);
    no_console_window(&mut command);
    command.args(["l", "-slt", "-sccUTF-8", "-bd", "-y"]);
    if !password {
        command.arg("-p");
    }
    command.args(extra).arg("--").arg(path_arg(archive));
    command
}

/// `7z e -so` of the member `name`. The member is selected with `-i!name` and wildcards
/// off (`-spd`): as the value of a switch, a name starting with `@` (a list file as a
/// plain argument) or `-` is just a name, and `*`/`?` match only themselves. `-i!` does
/// not recurse, so `b.txt` never selects `d/b.txt`. Case counts (`-ssc`; the default
/// everywhere but on Windows), so `A.txt` never selects `a.txt` as well.
pub fn seven_zip_member_command(
    tool: &Path,
    archive: &Path,
    name: &OsStr,
    extra: &[&str],
) -> Command {
    seven_zip_member_command_for(tool, archive, name, extra, false)
}

/// [`seven_zip_member_command`]; with `password`, without the empty `-p` (the password
/// goes to standard input, see [`ToolStream::spawn_with_password`]).
pub fn seven_zip_member_command_for(
    tool: &Path,
    archive: &Path,
    name: &OsStr,
    extra: &[&str],
    password: bool,
) -> Command {
    let mut include = OsString::from("-i!");
    include.push(name);
    let mut command = Command::new(tool);
    crate::host_env::restore_host_env(&mut command);
    english_messages(&mut command);
    no_console_window(&mut command);
    command.args(["e", "-so", "-y", "-bd"]);
    if !password {
        command.arg("-p");
    }
    command
        .args(["-spd", "-ssc", "-sccUTF-8"])
        .args(extra)
        .arg(include)
        .arg("--")
        .arg(path_arg(archive));
    command
}

/// `7z e -so` of the whole archive: the data of all its files, one after the
/// other in the order [`seven_zip_list_command_for`] lists them; nothing is
/// written to the disk. With `password`, as [`seven_zip_member_command_for`].
pub fn seven_zip_print_command(
    tool: &Path,
    archive: &Path,
    extra: &[&str],
    password: bool,
) -> Command {
    let mut command = Command::new(tool);
    crate::host_env::restore_host_env(&mut command);
    english_messages(&mut command);
    no_console_window(&mut command);
    command.args(["e", "-so", "-y", "-bd"]);
    if !password {
        command.arg("-p");
    }
    command
        .arg("-sccUTF-8")
        .args(extra)
        .arg("--")
        .arg(path_arg(archive));
    command
}

/// A member name as a tool listed it ([`Listed::raw_name`], or the name
/// itself), as an argument that selects the member ([`seven_zip_member_command`]).
/// `None` when the name cannot be an argument on this system.
pub fn member_name_arg(raw: &[u8]) -> Option<OsString> {
    member_name_arg_for(raw, cfg!(windows))
}

/// [`member_name_arg`] on Windows (`windows`) or another system.
///
/// UTF-8 names are passed as they are. Elsewhere the bytes are: Unix
/// arguments are bytes, and 7-Zip for Linux matches `-i!` against the
/// stored name byte by byte, which is how it selects a member of an old RAR
/// archive whose name is in a DOS code page (it lists such a name as the
/// stored bytes, see [`Listed::raw_name`]). Windows arguments are UTF-16, so
/// bytes that are not UTF-8 cannot be passed: such a name is refused. 7-Zip
/// for Windows never lists one (it decodes a stored DOS name with the
/// system's OEM code page and prints UTF-8), so this only guards the
/// contract.
pub fn member_name_arg_for(raw: &[u8], windows: bool) -> Option<OsString> {
    if raw.contains(&0) {
        return None;
    }
    if let Ok(name) = std::str::from_utf8(raw) {
        return Some(OsString::from(name));
    }
    if windows {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(OsStr::from_bytes(raw).to_os_string())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Writes `password` and a line end to `input` (a tool's standard input) and closes
/// it. A password with a line break cannot be sent this way and is refused.
pub fn send_password(mut input: impl io::Write, password: &Password) -> io::Result<()> {
    if password
        .as_bytes()
        .iter()
        .any(|&b| b == b'\n' || b == b'\r')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::gettext(
                "a password with a line break cannot be passed to the archive tool",
            ),
        ));
    }
    // Written in two parts, so no copy of the password is made. A tool that exits
    // before reading it (a closed pipe) is not an error here: its exit status says
    // what happened.
    let result = input
        .write_all(password.as_bytes())
        .and_then(|()| input.write_all(b"\n"))
        .and_then(|()| input.flush());
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

// ----------------------------------------------------------------------------- child streams

struct Shared {
    child: Mutex<Child>,
    done: AtomicBool,
}

impl Shared {
    fn kill(&self) {
        let _ = self
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .kill();
    }
}

/// The stdout of a tool process. Dropping it (or cancelling its token) kills the process, so
/// an abandoned preview or a cancelled job never leaves a tool running.
pub struct ToolStream {
    shared: Arc<Shared>,
    stdout: ChildStdout,
    stderr: Option<JoinHandle<Vec<u8>>>,
    watcher: Option<JoinHandle<()>>,
    cancel: CancelToken,
    status: Option<ExitStatus>,
    ok_codes: &'static [i32],
    text: ToolText,
    stderr_text: String,
}

impl ToolStream {
    /// Starts `command` with standard input closed. Exit codes in `ok_codes` are success.
    pub fn spawn(
        command: Command,
        cancel: &CancelToken,
        ok_codes: &'static [i32],
        text: ToolText,
    ) -> Result<Self, ToolError> {
        Self::spawn_with_password(command, cancel, ok_codes, text, None)
    }

    /// [`ToolStream::spawn`]; with a password, it is written to the tool's standard
    /// input (see [`send_password`]), which is closed afterwards. The command must not
    /// set a password of its own (7-Zip: no `-p`).
    pub fn spawn_with_password(
        mut command: Command,
        cancel: &CancelToken,
        ok_codes: &'static [i32],
        text: ToolText,
        password: Option<&Password>,
    ) -> Result<Self, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let mut child = command
            .stdin(if password.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => ToolError::NoTool,
                _ => ToolError::Message(format!("cannot start {}: {e}", text.name)),
            })?;
        if let (Some(password), Some(stdin)) = (password, child.stdin.take())
            && let Err(error) = send_password(stdin, password)
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolError::Message(error.to_string()));
        }
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ToolError::Message(format!("{} has no output stream", text.name)))?;
        let mut err = child.stderr.take();
        let shared = Arc::new(Shared {
            child: Mutex::new(child),
            done: AtomicBool::new(false),
        });
        let stderr = thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(err) = err.as_mut() {
                let _ = err.take(MAX_STDERR_BYTES as u64).read_to_end(&mut buf);
                // Keep draining so the tool never blocks on a full pipe.
                let _ = io::copy(err, &mut io::sink());
            }
            buf
        });
        let watcher = {
            let shared = shared.clone();
            let cancel = cancel.clone();
            thread::spawn(move || {
                while !shared.done.load(Ordering::Acquire) {
                    if cancel.is_cancelled() {
                        shared.kill();
                        break;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
            })
        };
        Ok(Self {
            shared,
            stdout,
            stderr: Some(stderr),
            watcher: Some(watcher),
            cancel: cancel.clone(),
            status: None,
            ok_codes,
            text,
            stderr_text: String::new(),
        })
    }

    /// Waits for the process and reports a failure exit status as an error.
    fn finish(&mut self) -> io::Result<()> {
        if self.status.is_none() {
            loop {
                if self.cancel.is_cancelled() {
                    return Err(io::Error::other(crate::i18n::gettext(
                        "archive read cancelled",
                    )));
                }
                let polled = self
                    .shared
                    .child
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .try_wait()?;
                if let Some(status) = polled {
                    self.status = Some(status);
                    break;
                }
                thread::sleep(Duration::from_millis(3));
            }
            if let Some(handle) = self.stderr.take() {
                self.stderr_text =
                    String::from_utf8_lossy(&handle.join().unwrap_or_default()).into_owned();
            }
        }
        match self.status {
            Some(status) if status.code().is_some_and(|c| self.ok_codes.contains(&c)) => Ok(()),
            Some(_) if mentions_password(&self.stderr_text) => {
                Err(io::Error::other(PasswordRefused))
            }
            Some(status) => Err(io::Error::other(describe_failure(
                status,
                &self.stderr_text,
                self.text,
            ))),
            None => Ok(()),
        }
    }

    pub fn stderr_text(&self) -> &str {
        &self.stderr_text
    }

    pub fn pid(&self) -> u32 {
        self.shared
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .id()
    }
}

impl Read for ToolStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other(crate::i18n::gettext(
                "archive read cancelled",
            )));
        }
        let n = self.stdout.read(buf)?;
        if n == 0 && !buf.is_empty() {
            self.finish()?;
        }
        Ok(n)
    }
}

impl Drop for ToolStream {
    fn drop(&mut self) {
        self.shared.done.store(true, Ordering::Release);
        {
            let mut child = self
                .shared
                .child
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.watcher.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr.take() {
            let _ = handle.join();
        }
    }
}

/// Whether a tool's message is about a password (needed, wrong) or encryption.
pub fn mentions_password(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    lowered.contains("password") || lowered.contains("encrypted")
}

fn describe_failure(status: ExitStatus, stderr: &str, text: ToolText) -> String {
    let all: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let detail = all
        .iter()
        .find(|l| l.contains("ERROR"))
        .or(all.first())
        .copied()
        .unwrap_or("");
    if detail.is_empty() {
        // Translators: {tool} is the name of an archive program, {status} how it ended
        // (for example "exit status: 2").
        gettext("{tool} failed ({status})").fill(&[("tool", &text.name), ("status", &status)])
    } else {
        // Translators: {tool} is the name of an archive program, {detail} the error
        // line it printed (in English).
        gettext("{tool} failed: {detail}").fill(&[("tool", &text.name), ("detail", &detail)])
    }
}

/// Runs a listing command and returns its output: at most `limit` bytes of UTF-8.
pub fn read_listing(
    command: Command,
    cancel: &CancelToken,
    ok_codes: &'static [i32],
    text: ToolText,
    limit: u64,
) -> Result<String, ToolError> {
    read_listing_with_password(command, cancel, ok_codes, text, limit, None)
}

/// [`read_listing`] with a password on standard input (see
/// [`ToolStream::spawn_with_password`]). A tool that refuses the password (or asks
/// for one) is [`ToolError::Encrypted`].
pub fn read_listing_with_password(
    command: Command,
    cancel: &CancelToken,
    ok_codes: &'static [i32],
    text: ToolText,
    limit: u64,
    password: Option<&Password>,
) -> Result<String, ToolError> {
    listing_text(
        read_listing_bytes(command, cancel, ok_codes, text, limit, password)?,
        text,
    )
}

/// [`read_listing_with_password`] as the bytes the tool printed, which need
/// not be UTF-8 (7-Zip for Linux prints the stored bytes of a name in a DOS
/// code page, see [`parse_slt_listing_bytes`]).
pub fn read_listing_bytes(
    command: Command,
    cancel: &CancelToken,
    ok_codes: &'static [i32],
    text: ToolText,
    limit: u64,
    password: Option<&Password>,
) -> Result<Vec<u8>, ToolError> {
    let mut stream = ToolStream::spawn_with_password(command, cancel, ok_codes, text, password)?;
    let mut raw = Vec::new();
    let result = (&mut stream)
        .take(limit.saturating_add(1))
        .read_to_end(&mut raw);
    if cancel.is_cancelled() {
        return Err(ToolError::Cancelled);
    }
    if let Err(error) = result {
        let message = error.to_string();
        let refused = error.get_ref().is_some_and(
            <dyn std::error::Error + std::marker::Send + std::marker::Sync + 'static>::is::<
                PasswordRefused,
            >,
        );
        return Err(
            if refused || mentions_password(&message) || mentions_password(stream.stderr_text()) {
                ToolError::Encrypted
            } else {
                ToolError::Message(message)
            },
        );
    }
    if raw.len() as u64 > limit {
        return Err(ToolError::Message(format!(
            "the listing of {} is too large",
            text.name
        )));
    }
    Ok(raw)
}

/// The listing `raw` as text; refused when it is not UTF-8.
pub fn listing_text(raw: Vec<u8>, text: ToolText) -> Result<String, ToolError> {
    String::from_utf8(raw)
        .map_err(|_| ToolError::Message(format!("{} produced a non-UTF-8 listing", text.name)))
}

// ----------------------------------------------------------------------------- listings

/// One listed archive member, exactly as reported by the tool (not yet validated).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    /// The name exactly as the tool printed it, when that was not UTF-8 and
    /// `name` was decoded from it with a DOS code page
    /// ([`parse_slt_listing_bytes`]). The member is selected by these bytes.
    pub raw_name: Option<Vec<u8>>,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub encrypted: bool,
    /// `Solid` (7-Zip) or `solid` among the `Flags` (`unrar`): RAR data that
    /// is decoded after that of the files before.
    pub solid: bool,
    /// A symbolic, hard or copy link, or an alternate data stream.
    pub link: bool,
    /// A symbolic link or a junction: one of the kinds of `link`.
    pub symlink: bool,
    /// `Symbolic Link` (7-Zip) or `Target` (`unrar`): the target of a symbolic link. 7-Zip
    /// lists it for formats that keep it in the member's header (RAR 5); in others (7z, ZIP,
    /// RAR 4) it is the member's data.
    pub link_target: Option<String>,
    /// `Hard Link` or `Copy Link` (7-Zip), or the `Target` of these (`unrar`): the member
    /// whose data this one shares.
    pub hard_link_target: Option<String>,
    /// A device, FIFO or socket, or a 7z anti-item (a deletion marker).
    pub special: bool,
    /// `Packed Size` (7-Zip): for a solid block, the size of the whole block, reported on
    /// its first member only.
    pub packed_size: Option<u64>,
    /// `Method` (7-Zip), e.g. `LZMA2:24` or `LZMA2:24 7zAES:19`.
    pub method: Option<String>,
    /// `CRC` (7-Zip) or `CRC32` (`unrar`): CRC-32 of the uncompressed data.
    pub crc32: Option<u32>,
    /// `Block` (7-Zip): the solid block holding the data.
    pub block: Option<u64>,
    /// File type and permission bits from the Unix part of `Attributes` (7-Zip). For
    /// display only: never applied to copied or extracted files.
    pub mode: Option<u32>,
}

pub(crate) fn ambiguous() -> ToolError {
    ToolError::Message("the archive listing is ambiguous or malformed".to_owned())
}

/// Accumulates one record and rejects ambiguous ones. Keys that matter for safety or
/// reading (name, type, size, packed size, CRC, attributes) may appear once per record.
#[derive(Default)]
// For the optional keys, the outer `Option` says whether the key was seen (to refuse a
// second one) and the inner one whether it had a value.
#[allow(clippy::option_option)]
pub(crate) struct Record {
    pub(crate) name: Option<String>,
    /// The printed bytes `name` was decoded from ([`Listed::raw_name`]).
    raw_name: Option<Vec<u8>>,
    pub(crate) dir: Option<bool>,
    pub(crate) size: Option<u64>,
    /// A `Size =` line with no value (UDF folders), meaning no data.
    size_blank: bool,
    pub(crate) modified: Option<SystemTime>,
    pub(crate) encrypted: bool,
    pub(crate) solid: bool,
    pub(crate) link: bool,
    link_target: Option<Option<String>>,
    hard_link_target: Option<String>,
    pub(crate) symlink: bool,
    /// The target `unrar` lists for a link of any kind.
    pub(crate) target: Option<String>,
    pub(crate) special: bool,
    pub(crate) started: bool,
    packed_size: Option<Option<u64>>,
    method: Option<Option<String>>,
    pub(crate) crc32: Option<Option<u32>>,
    block: Option<Option<u64>>,
    attributes: Option<Attributes>,
}

impl Record {
    pub(crate) fn set<T>(slot: &mut Option<T>, value: T) -> Result<(), ToolError> {
        if slot.replace(value).is_some() {
            return Err(ambiguous());
        }
        Ok(())
    }

    /// Ends the previous record (if any) and starts one for `name`.
    pub(crate) fn start(&mut self, name: &str, out: &mut Vec<Listed>) -> Result<(), ToolError> {
        std::mem::take(self).finish(out)?;
        self.started = true;
        self.name = Some(name.to_owned());
        Ok(())
    }

    pub(crate) fn finish(self, out: &mut Vec<Listed>) -> Result<(), ToolError> {
        if !self.started {
            return Ok(());
        }
        let attributes = self.attributes.unwrap_or_default();
        let Some(name) = self.name else {
            return Err(ambiguous());
        };
        let Some(is_dir) = self.dir.or(attributes.dir) else {
            return Err(ambiguous());
        };
        if self.size_blank && (self.size.is_some() || !is_dir) {
            return Err(ambiguous());
        }
        let Some(size) = self.size.or(is_dir.then_some(0)) else {
            return Err(ambiguous());
        };
        if is_dir && size != 0 {
            return Err(ambiguous());
        }
        let mut link_target = self.link_target.flatten();
        let mut hard_link_target = self.hard_link_target;
        let symlink = self.symlink || link_target.is_some() || attributes.link;
        if let Some(target) = self.target {
            if symlink {
                link_target = Some(target);
            } else {
                hard_link_target = Some(target);
            }
        }
        out.push(Listed {
            name,
            raw_name: self.raw_name,
            is_dir,
            size,
            modified: self.modified,
            encrypted: self.encrypted,
            solid: self.solid,
            link: self.link || attributes.link,
            symlink,
            link_target,
            hard_link_target,
            special: self.special || attributes.special,
            packed_size: self.packed_size.flatten(),
            method: self.method.flatten(),
            crc32: self.crc32.flatten(),
            block: self.block.flatten(),
            mode: attributes.mode,
        });
        Ok(())
    }
}

/// What the `Attributes` value of a 7-Zip listing says: Windows attribute letters
/// (`D` for directories) and, when the archiver stored them, the Unix type and
/// permissions as `ls` shows them (`drwxr-xr-x`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Attributes {
    dir: Option<bool>,
    link: bool,
    special: bool,
    mode: Option<u32>,
}

fn parse_attributes(value: &str) -> Attributes {
    let mut attributes = Attributes::default();
    for token in value.split_whitespace() {
        if token.bytes().all(|b| b.is_ascii_uppercase()) {
            attributes.dir = Some(attributes.dir.unwrap_or(false) || token.contains('D'));
        } else if let Some(mode) = parse_mode(token) {
            match mode & 0o170_000 {
                0o040_000 => attributes.dir = Some(true),
                0o100_000 => {
                    attributes.dir.get_or_insert(false);
                }
                0o120_000 => attributes.link = true,
                _ => attributes.special = true,
            }
            attributes.mode = Some(mode);
        } else if token.starts_with('l') {
            // Not a well-formed mode string, but a link all the same.
            attributes.link = true;
        }
    }
    attributes
}

/// `drwxr-xr-x`-style text to mode bits (type included).
fn parse_mode(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 {
        return None;
    }
    let mut mode = match bytes[0] {
        b'-' => 0o100_000,
        b'd' => 0o040_000,
        b'l' => 0o120_000,
        b'c' => 0o020_000,
        b'b' => 0o060_000,
        b'p' => 0o010_000,
        b's' => 0o140_000,
        _ => return None,
    };
    // (permission bit, the special bit an `s`/`t` in an execute position adds)
    let special = [0o4000, 0o2000, 0o1000];
    for (i, &c) in bytes[1..].iter().enumerate() {
        let bit = 0o400 >> i;
        let expected = b"rwx"[i % 3];
        match c {
            b'-' => {}
            c if c == expected => mode |= bit,
            b's' | b't' if i % 3 == 2 && (c == b't') == (i == 8) => mode |= bit | special[i / 3],
            b'S' | b'T' if i % 3 == 2 && (c == b'T') == (i == 8) => mode |= special[i / 3],
            _ => return None,
        }
    }
    Some(mode)
}

fn optional<T>(value: &str, parse: impl FnOnce(&str) -> Option<T>) -> Result<Option<T>, ToolError> {
    if value.is_empty() {
        Ok(None)
    } else {
        parse(value).map(Some).ok_or_else(ambiguous)
    }
}

/// A member name as 7-Zip listed it, with `/` between the components.
///
/// 7-Zip for Windows (`windows`) prints `\` there (`Path = boot\bcd`). No Windows
/// file name can hold a `\`, so there it is always a separator and becomes `/`.
/// This happens before any check: the name then goes through the same strict
/// checks as every other archive name ([`super::safe_path`], `safe_member` of
/// Unpack), which refuse what was a Windows traversal or absolute path before the
/// change (`..\x` and `a\..\..\x` hold a `..` component, `\x`, `\\server\share`
/// and `\\?\C:\x` start with `/`, `C:\x` and `C:x` have a `:` in a component).
///
/// Elsewhere 7-Zip prints `/` and a `\` is an ordinary name character, which the
/// strict check refuses: the name is kept as listed.
///
/// The name sent back to 7-Zip (`-i!`, [`seven_zip_member_command`]) is this one:
/// 7-Zip for Windows takes `/` as a separator there as well (checked with 7-Zip
/// 26.06: `-i!sub/a.txt` and `-i!sub\a.txt` select the same member).
pub fn seven_zip_listed_name(raw: &str, windows: bool) -> std::borrow::Cow<'_, str> {
    if windows && raw.contains('\\') {
        std::borrow::Cow::Owned(raw.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(raw)
    }
}

/// Parses 7-Zip's `l -slt` output. With `headers`, everything up to the `----------` line
/// (the archive's own properties) is skipped; without (`-ba` listings) every line belongs
/// to a member record.
pub fn parse_slt_listing(text: &str, headers: bool) -> Result<Vec<Listed>, ToolError> {
    parse_slt_listing_for(text.as_bytes(), headers, None, cfg!(windows))
}

/// [`parse_slt_listing`] of output that need not be UTF-8: 7-Zip for Linux
/// prints the name of a member of an old RAR archive (RAR 2.x and older, or a
/// later one without the Unicode name) as the stored bytes, which are in the
/// DOS code page of the system that made the archive. A `Path` value that is
/// not UTF-8 is decoded with `code_page` (a byte it leaves undefined becomes
/// U+FFFD) and its bytes are kept in [`Listed::raw_name`] to select the member
/// with. Decoding keeps ASCII and maps no other byte to ASCII
/// ([`CodePage`](crate::code_page::CodePage)), so `/`, `.` and the structure
/// of the path stay as printed, and the decoded name goes through every check
/// a UTF-8 name does. Any other line that is not UTF-8 makes the listing
/// ambiguous.
///
/// A stored name whose bytes happen to be valid UTF-8 is taken as UTF-8, as
/// for ZIP names without the UTF-8 flag (`zip_member_name`).
pub fn parse_slt_listing_bytes(
    raw: &[u8],
    headers: bool,
    code_page: crate::code_page::CodePage,
) -> Result<Vec<Listed>, ToolError> {
    parse_slt_listing_for(raw, headers, Some(code_page), cfg!(windows))
}

/// The lines of `raw`, without the `\r` of a `\r\n` line end (an empty
/// line after the last line end is skipped by the parser like any other).
fn byte_lines(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    raw.split(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

/// [`parse_slt_listing`] of the output of 7-Zip for Windows (`windows`) or for
/// another system (see [`seven_zip_listed_name`]); with `code_page`, names
/// that are not UTF-8 are decoded ([`parse_slt_listing_bytes`]), without,
/// output that is not UTF-8 is refused.
fn parse_slt_listing_for(
    raw: &[u8],
    headers: bool,
    code_page: Option<crate::code_page::CodePage>,
    windows: bool,
) -> Result<Vec<Listed>, ToolError> {
    let non_utf8 =
        || ToolError::Message("the archive tool produced a non-UTF-8 listing".to_owned());
    let mut out = Vec::new();
    let mut record = Record::default();
    let mut in_records = !headers;
    for bytes in byte_lines(raw) {
        let Ok(line) = std::str::from_utf8(bytes) else {
            let Some(code_page) = code_page else {
                return Err(non_utf8());
            };
            if !in_records {
                // The archive's own properties: only its path (`Path = `,
                // `Listing archive: `) can hold such bytes, and it is skipped.
                if bytes.starts_with(b"Listing archive:") || bytes.starts_with(b"Path = ") {
                    continue;
                }
                return Err(non_utf8());
            }
            let Some(stored) = bytes.strip_prefix(b"Path = ") else {
                return Err(non_utf8());
            };
            let decoded = code_page.decode_lossy(stored);
            record.start(&seven_zip_listed_name(&decoded, windows), &mut out)?;
            record.raw_name = Some(stored.to_vec());
            continue;
        };
        if !in_records {
            if line.starts_with("----------") {
                in_records = true;
            } else if !(line.starts_with("Listing archive:") || line.starts_with("Path = ")) {
                // The lines that echo the archive path are skipped: a path such as
                // "password/encrypted.rar" is not a complaint of the tool.
                let lowered = line.to_ascii_lowercase();
                if lowered.contains("encrypted") && lowered.contains("password") {
                    return Err(ToolError::Encrypted);
                }
            }
            continue;
        }
        let Some((key, value)) = line
            .split_once(" = ")
            .or_else(|| line.strip_suffix(" =").map(|key| (key, "")))
        else {
            continue;
        };
        apply_slt_field(&mut record, &mut out, key, value, windows)?;
    }
    record.finish(&mut out)?;
    Ok(out)
}

fn apply_slt_field(
    record: &mut Record,
    out: &mut Vec<Listed>,
    key: &str,
    value: &str,
    windows: bool,
) -> Result<(), ToolError> {
    match key {
        "Path" => record.start(&seven_zip_listed_name(value, windows), out)?,
        "Folder" => Record::set(&mut record.dir, value == "+")?,
        "Size" if value.is_empty() => {
            if std::mem::replace(&mut record.size_blank, true) {
                return Err(ambiguous());
            }
        }
        "Size" => Record::set(&mut record.size, value.parse().map_err(|_| ambiguous())?)?,
        "Packed Size" => Record::set(
            &mut record.packed_size,
            optional(value, |v| v.parse().ok())?,
        )?,
        "Modified" => record.modified = parse_time(value),
        "Method" => Record::set(&mut record.method, optional(value, |v| Some(v.to_owned()))?)?,
        "CRC" => Record::set(
            &mut record.crc32,
            optional(value, |v| {
                (v.len() == 8)
                    .then(|| u32::from_str_radix(v, 16).ok())
                    .flatten()
            })?,
        )?,
        "Block" => Record::set(&mut record.block, optional(value, |v| v.parse().ok())?)?,
        "Encrypted" => record.encrypted |= value == "+",
        // RAR: the data continues that of the files before.
        "Solid" => record.solid |= value == "+",
        "Symbolic Link" => {
            record.link |= !value.is_empty();
            Record::set(
                &mut record.link_target,
                optional(value, |v| Some(v.to_owned()))?,
            )?;
        }
        "Hard Link" | "Copy Link" if !value.is_empty() => {
            record.link = true;
            Record::set(&mut record.hard_link_target, value.to_owned())?;
        }
        "Alternate Stream" => record.link |= value == "+",
        "Anti" => record.special |= value == "+",
        "Attributes" => Record::set(&mut record.attributes, parse_attributes(value))?,
        _ => {}
    }
    Ok(())
}

/// A time a tool printed: `YYYY-MM-DD HH:MM:SS[.fraction|,fraction]`; the fraction is
/// dropped. The tools print local time; [`utc_times`] makes that UTC, but those for
/// Windows do not look at it.
pub fn parse_time(value: &str) -> Option<SystemTime> {
    if cfg!(windows) {
        parse_time_at(value, crate::time::local_utc_offset)
    } else {
        parse_time_at(value, |_| 0)
    }
}

fn parse_time_at(value: &str, offset: impl Fn(i64) -> i64) -> Option<SystemTime> {
    let (date, clock) = value.trim().split_once(' ')?;
    let mut date = date.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let clock = clock.split(['.', ',']).next()?;
    let mut clock = clock.split(':').map(|p| p.parse::<i64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    if !(0..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let days =
        crate::time::days_from_civil(year, u8::try_from(month).ok()?, u8::try_from(day).ok()?);
    crate::time::wall_time(days * 86_400 + hour * 3600 + minute * 60 + second, offset)
}

// ----------------------------------------------------------------------------- reader

/// Exactly `size` bytes of one member. Truncated, oversized or failing tool output is an error,
/// and the tool's exit status is checked before the last chunk is returned, so a corrupt member
/// is never reported as copied successfully.
pub struct MemberStream {
    inner: ToolStream,
    remaining: u64,
    verified: bool,
}

impl MemberStream {
    pub fn new(inner: ToolStream, size: u64) -> Self {
        Self {
            inner,
            remaining: size,
            verified: false,
        }
    }

    fn verify_end(&mut self) -> io::Result<()> {
        if self.verified {
            return Ok(());
        }
        let mut probe = [0u8; 1];
        if self.inner.read(&mut probe)? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} produced more data than the listed size",
                    self.inner.text.name
                ),
            ));
        }
        self.verified = true;
        Ok(())
    }
}

impl Read for MemberStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            self.verify_end()?;
            return Ok(0);
        }
        let len = buf
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..len])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated archive member",
            ));
        }
        self.remaining -= n as u64;
        if self.remaining == 0 {
            self.verify_end()?;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;

    fn arguments(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn commands_with_a_password_read_it_from_stdin_and_carry_none() {
        let tool = Path::new("/usr/bin/7z");
        let archive = Path::new("a.7z");
        for password in [false, true] {
            for command in [
                seven_zip_list_command_for(tool, archive, &[], password),
                seven_zip_member_command_for(tool, archive, OsStr::new("x.txt"), &[], password),
            ] {
                let args = arguments(&command);
                // `-p` alone means "no password, never prompt"; with a password
                // there is no `-p` at all (7-Zip then reads it from stdin).
                assert_eq!(args.iter().any(|a| a == "-p"), !password, "{args:?}");
                assert!(
                    !args.iter().any(|a| a.starts_with("-p") && a.len() > 2),
                    "{args:?}"
                );
                // Messages in English, so "Wrong password" is recognised.
                assert!(
                    command
                        .get_envs()
                        .any(|(key, value)| key == "LC_MESSAGES" && value == Some("C".as_ref())),
                    "{:?}",
                    command.get_envs().collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn a_password_is_sent_as_one_line_and_line_breaks_are_refused() {
        let mut sent = Vec::new();
        send_password(&mut sent, &Password::new("pa ss")).unwrap();
        assert_eq!(sent, b"pa ss\n");
        for bad in ["a\nb", "a\rb"] {
            let mut sent = Vec::new();
            assert!(send_password(&mut sent, &Password::new(bad)).is_err());
            assert_eq!(sent, [] as [u8; 0]);
        }
        assert!(mentions_password("ERROR: Wrong password : a.txt"));
        assert!(mentions_password(
            "Data Error in encrypted file. Wrong password?"
        ));
        assert!(!mentions_password("ERROR: Unexpected end of archive"));
    }

    #[test]
    fn parses_times() {
        let t = parse_time("2024-03-14 12:30:20.0000000").unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_710_419_420
        );
        assert_eq!(parse_time("2024-03-14 12:30:20,000000000"), Some(t));
        assert_eq!(parse_time(""), None);
        assert_eq!(parse_time("2024-13-14 12:30:20"), None);
        assert_eq!(parse_time("9223372036854775807-01-14 12:30:20"), None);
    }

    #[test]
    fn times_of_tools_for_windows_are_local() {
        // Warsaw in 2026: summer time from 29 March, 01:00 UTC, to 25 October, 01:00 UTC.
        let warsaw = |time: i64| {
            let summer = (1_774_746_000..1_792_890_000).contains(&time);
            if summer { 7200 } else { 3600 }
        };
        for (local, utc) in [
            ("2026-12-24 17:14:34.9211957", "2026-12-24 16:14:34"),
            ("2026-07-01 00:30:00", "2026-06-30 22:30:00"),
            ("2026-03-29 01:59:58", "2026-03-29 00:59:58"),
            ("2026-03-29 03:00:00", "2026-03-29 01:00:00"),
            ("2026-10-25 03:00:00", "2026-10-25 02:00:00"),
        ] {
            let time = parse_time_at(local, warsaw);
            assert!(time.is_some());
            assert_eq!(time, parse_time_at(utc, |_| 0), "{local}");
        }
    }

    #[test]
    fn listing_with_headers_parses_and_rejects_forged_records() {
        let good = "7-Zip\n\nPath = a.rar\nType = Rar\n\n----------\nPath = d\nFolder = +\nSize = 0\nModified = 2024-03-14 12:30:20\nEncrypted = -\n\nPath = d/f.txt\nFolder = -\nSize = 5\nModified = \nEncrypted = +\nSymbolic Link = \n";
        let entries = parse_slt_listing(good, true).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_dir && entries[0].modified.is_some());
        assert_eq!(entries[1].name, "d/f.txt");
        assert!(entries[1].encrypted && !entries[1].link && entries[1].modified.is_none());
        // A name containing a newline tries to inject a smaller size.
        let forged = "----------\nPath = x\nSize = 1\nFolder = -\nSize = 99\nModified = \n";
        assert!(parse_slt_listing(forged, true).is_err());
        let forged = "----------\nPath = x\nPath = y\nFolder = -\nSize = 99\nModified = \n";
        assert!(parse_slt_listing(forged, true).is_err());
        let links =
            "----------\nPath = l\nFolder = -\nSize = 1\nModified = \nSymbolic Link = target\n";
        assert!(parse_slt_listing(links, true).unwrap()[0].link);
        let encrypted = "Path = a.7z\nERROR: Can not open encrypted archive. Wrong password?\n";
        assert!(matches!(
            parse_slt_listing(encrypted, true),
            Err(ToolError::Encrypted)
        ));
    }

    /// `7z l -slt -ba` of 7-Zip 26.06 for Windows: `\` between the components.
    const WINDOWS_LISTING: &str = "Path = boot\nSize = 0\nModified = 2026-12-20 16:19:00.5193778\nAttributes = D\nCRC = \nEncrypted = -\nMethod = \nBlock = \n\nPath = boot\\bcd\nSize = 5\nPacked Size = 14\nModified = 2026-12-20 16:19:00.5391626\nAttributes = A\nCRC = AAD764A5\nEncrypted = -\nMethod = LZMA2:12\nBlock = 0\n\nPath = sub\\a.txt\nSize = 5\nPacked Size = \nModified = 2026-12-20 16:19:00.5391626\nAttributes = A\nCRC = FD840FC2\nEncrypted = -\nMethod = LZMA2:12\nBlock = 0\n";

    fn listed_paths(text: &str, windows: bool) -> Vec<std::io::Result<PathBuf>> {
        parse_slt_listing_for(text.as_bytes(), false, None, windows)
            .unwrap()
            .iter()
            .map(|item| crate::archive::safe_path(item.name.as_bytes()))
            .collect()
    }

    #[test]
    fn windows_listing_separators_become_slashes() {
        let entries = parse_slt_listing_for(WINDOWS_LISTING.as_bytes(), false, None, true).unwrap();
        let names: Vec<_> = entries.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["boot", "boot/bcd", "sub/a.txt"]);
        let paths: Vec<_> = listed_paths(WINDOWS_LISTING, true)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            paths,
            [
                Path::new("boot").to_path_buf(),
                Path::new("boot").join("bcd"),
                Path::new("sub").join("a.txt"),
            ]
        );
        // Elsewhere `\` is a name character, which the strict check refuses as before.
        let names: Vec<_> = parse_slt_listing_for(WINDOWS_LISTING.as_bytes(), false, None, false)
            .unwrap()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(names, ["boot", "boot\\bcd", "sub\\a.txt"]);
        let refused: Vec<_> = listed_paths(WINDOWS_LISTING, false)
            .iter()
            .map(Result::is_err)
            .collect();
        assert_eq!(refused, [false, true, true]);
    }

    #[test]
    fn windows_traversal_names_are_refused_after_the_separator_change() {
        for raw in [
            "..\\evil",
            "sub\\..\\..\\evil",
            "sub\\..",
            "C:\\x",
            "C:x",
            "c:\\Windows\\evil.dll",
            "\\x",
            "\\\\srv\\s\\x",
            "\\\\?\\C:\\x",
            "\\\\.\\PhysicalDrive0",
            "sub\\C:x",
            "/x",
            "../x",
        ] {
            for windows in [false, true] {
                let name = seven_zip_listed_name(raw, windows);
                assert!(
                    crate::archive::safe_path(name.as_bytes()).is_err(),
                    "{raw:?} (windows: {windows}) was accepted as {name:?}"
                );
                let text = format!("Path = {raw}\nSize = 1\nAttributes = A\n");
                assert!(
                    listed_paths(&text, windows)[0].is_err(),
                    "{raw:?} (windows: {windows})"
                );
            }
        }
        // A name without `\` is kept as listed on both.
        for windows in [false, true] {
            assert!(matches!(
                seven_zip_listed_name("d/a.txt", windows),
                std::borrow::Cow::Borrowed("d/a.txt")
            ));
        }
    }

    proptest::proptest! {
        /// Whatever 7-Zip for Windows prints, a name the strict check accepts after the
        /// separator change is relative and made of plain components without `\`, `/` or
        /// `:`; elsewhere a name with a `\` is never accepted.
        #[test]
        fn listed_names_never_escape_after_the_separator_change(
            parts in proptest::collection::vec(
                proptest::sample::select(vec![
                    "a", "b.txt", "..", ".", "", "C:", "c:x", "?", " ", "...", ".. ", "\\", "/",
                ]),
                0..8,
            ),
            separators in proptest::collection::vec(proptest::bool::ANY, 8),
        ) {
            let mut raw = String::new();
            for (index, part) in parts.iter().enumerate() {
                if index > 0 {
                    raw.push(if separators[index] { '\\' } else { '/' });
                }
                raw.push_str(part);
            }
            for windows in [false, true] {
                let name = seven_zip_listed_name(&raw, windows);
                proptest::prop_assert!(!windows || !name.contains('\\'));
                let Ok(path) = crate::archive::safe_path(name.as_bytes()) else {
                    continue;
                };
                proptest::prop_assert!(windows || !raw.contains('\\'), "{raw:?} accepted");
                for component in path.components() {
                    let std::path::Component::Normal(part) = component else {
                        return Err(proptest::test_runner::TestCaseError::fail(
                            format!("{raw:?} (windows: {windows}) gave {path:?}"),
                        ));
                    };
                    let part = part.to_string_lossy();
                    proptest::prop_assert!(
                        part != ".." && !part.contains(['\\', '/', ':']),
                        "{raw:?} (windows: {windows}) gave {path:?}"
                    );
                }
            }
        }
    }

    const SEVEN_ZIP: &str = "Path = d\nSize = 0\nPacked Size = 0\nModified = 2024-03-14 12:30:20.8897330\nAttributes = D drwxr-xr-x\nCRC = \nEncrypted = -\nMethod = \nBlock = \n\nPath = d/a.txt\nSize = 6\nPacked Size = 26\nModified = 2024-03-14 12:30:20.8897330\nAttributes = A -rw-r--r--\nCRC = 363A3020\nEncrypted = -\nMethod = LZMA2:12\nBlock = 0\n\nPath = plain\nSize = 2\nPacked Size = \nModified = \nAttributes = A\nCRC = 5FF1395E\nEncrypted = +\nMethod = LZMA2:12 7zAES:19\nBlock = 0\n";

    #[test]
    fn udf_listing_with_blank_folder_size_and_no_attributes() {
        // 7-Zip prints `Size = ` (no value) for UDF folders and has no `Attributes`.
        let text = "Path = a.jpg\nFolder = -\nSize = 5\nPacked Size = 2048\nModified = 2012-02-29 17:14:46.000000\nCreated = \nLinks = 1\n\nPath = Gal\nFolder = +\nSize = \nPacked Size = \nModified = 2012-06-25 23:13:34.000000\nLinks = 1\n\nPath = Gal/b.jpg\nFolder = -\nSize = 7\nPacked Size = 2048\nModified = \n";
        let entries = parse_slt_listing(text, false).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries[1].is_dir && entries[1].size == 0 && entries[1].mode.is_none());
        assert_eq!(entries[2].size, 7);
        // A file with no size, or a size given twice, stays ambiguous.
        assert!(parse_slt_listing("Path = f\nFolder = -\nSize = \n", false).is_err());
        assert!(parse_slt_listing("Path = d\nFolder = +\nSize = \nSize = 0\n", false).is_err());
        assert!(parse_slt_listing("Path = d\nFolder = +\nSize = \nSize = \n", false).is_err());
    }

    #[test]
    fn archive_path_in_the_header_is_not_an_encryption_complaint() {
        let text = "7-Zip\n\nListing archive: /tmp/password-test/encrypted.rar\n\n--\nPath = /tmp/password-test/encrypted.rar\nType = Rar\n\n----------\nPath = d\nFolder = +\nSize = 0\nModified = 2024-03-14 12:30:20\nEncrypted = -\n";
        assert!(parse_slt_listing(text, true).is_ok());
        let complaint = "ERROR: Can not open encrypted archive. Wrong password?\n----------\n";
        assert!(matches!(
            parse_slt_listing(complaint, true),
            Err(ToolError::Encrypted)
        ));
    }

    #[test]
    fn seven_zip_records_without_headers() {
        let entries = parse_slt_listing(SEVEN_ZIP, false).unwrap();
        assert_eq!(entries.len(), 3);
        let (dir, file, plain) = (&entries[0], &entries[1], &entries[2]);
        assert!(dir.is_dir && dir.mode == Some(0o040_755) && dir.crc32.is_none());
        assert_eq!(dir.method, None);
        assert!(!file.is_dir && !file.link && !file.special && !file.encrypted);
        assert_eq!(file.size, 6);
        assert_eq!(file.packed_size, Some(26));
        assert_eq!(file.crc32, Some(0x363A_3020));
        assert_eq!(file.method.as_deref(), Some("LZMA2:12"));
        assert_eq!(file.block, Some(0));
        assert_eq!(file.mode, Some(0o100_644));
        assert!(file.modified.is_some());
        assert!(!plain.is_dir && plain.encrypted && plain.mode.is_none());
        assert_eq!(plain.packed_size, None);
        assert!(plain.modified.is_none());
    }

    #[test]
    fn seven_zip_records_reject_ambiguity_links_and_special_files() {
        let record = |attributes: &str, extra: &str| {
            format!("Path = x\nSize = 1\nAttributes = {attributes}\nCRC = 00000001\n{extra}")
        };
        let parse = |text: &str| parse_slt_listing(text, false);
        assert!(parse(&record("A lrwxrwxrwx", "")).unwrap()[0].link);
        // The target of a symbolic link, when the format keeps it in the header.
        let linked = |extra: &str| {
            let listed = parse(&record("A lrwxrwxrwx", extra)).unwrap().remove(0);
            (listed.link, listed.symlink, listed.link_target)
        };
        assert_eq!(linked(""), (true, true, None));
        assert_eq!(linked("Symbolic Link = \n"), (true, true, None));
        assert_eq!(
            linked("Symbolic Link = ../a = b\n"),
            (true, true, Some("../a = b".to_owned()))
        );
        let hard = &parse(&record("A", "Symbolic Link = \nHard Link = y\n")).unwrap()[0];
        assert!(hard.link && !hard.symlink && hard.link_target.is_none());
        for special in ["crw-rw-rw-", "brw-rw----", "prw-r--r--", "srwxr-xr-x"] {
            assert!(parse(&record(&format!("A {special}"), "")).unwrap()[0].special);
        }
        assert!(parse(&record("A", "Anti = +\n")).unwrap()[0].special);
        // Every safety-relevant key once per record.
        for duplicate in [
            "Size = 1\n",
            "CRC = 00000002\n",
            "Attributes = A\n",
            "Packed Size = 3\nPacked Size = 4\n",
            "Method = Copy\nMethod = LZMA\n",
            "Block = 1\nBlock = 2\n",
            "Symbolic Link = a\nSymbolic Link = b\n",
        ] {
            assert!(parse(&record("A", duplicate)).is_err(), "{duplicate}");
        }
        // A directory with data, a malformed number or CRC, a record of unknown type.
        assert!(parse(&record("D", "")).is_err());
        assert!(parse("Path = x\nSize = 1x\nAttributes = A\n").is_err());
        assert!(parse("Path = x\nSize = 1\nAttributes = A\nCRC = 12\n").is_err());
        assert!(parse("Path = x\nSize = 1\nAttributes = A\nPacked Size = -1\n").is_err());
        assert!(parse("Path = x\nSize = 1\n").is_err());
        // A name with a newline that forges a second record leaves the first one
        // without a type.
        assert!(parse("Path = a\nPath = b\nSize = 1\nAttributes = A\n").is_err());
        // Traversal names are listed as reported: the index rejects them.
        assert_eq!(
            parse("Path = ../evil\nSize = 1\nAttributes = A\n").unwrap()[0].name,
            "../evil"
        );
    }

    #[test]
    fn mode_strings() {
        assert_eq!(parse_mode("-rwsr-sr-t"), Some(0o107_755));
        assert_eq!(parse_mode("-rwSr-Sr-T"), Some(0o100_000 | 0o7644));
        assert_eq!(parse_mode("drwxr-xr-x"), Some(0o040_755));
        assert_eq!(parse_mode("-rw-r--r--"), Some(0o100_644));
        assert_eq!(parse_mode("-rw-r--r"), None);
        assert_eq!(parse_mode("xrw-r--r--"), None);
        assert_eq!(parse_mode("-wr-r--r--"), None);
        assert_eq!(parse_mode("-rwtr--r--"), None, "t only for others");
    }

    #[test]
    fn names_in_a_dos_code_page_are_decoded_and_keep_their_stored_bytes() {
        use crate::code_page::CodePage;
        // As 7-Zip for Linux lists `dos-cp437.rar` (the archive path is not UTF-8 either).
        let raw: &[u8] = b"7-Zip\n\nListing archive: /t/\xff.rar\n\nPath = /t/\xff.rar\nType = Rar\n\n----------\nPath = D\x88R\nFolder = +\nSize = 0\n\nPath = D\x88R/\x87\x81.TXT\r\nFolder = -\r\nSize = 5\r\n\nPath = PLAIN.TXT\nFolder = -\nSize = 7\n";
        let entries = parse_slt_listing_bytes(raw, true, CodePage::Cp437).unwrap();
        let names: Vec<_> = entries.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["DêR", "DêR/çü.TXT", "PLAIN.TXT"]);
        let stored: Vec<_> = entries
            .iter()
            .map(|item| item.raw_name.as_deref())
            .collect();
        assert_eq!(
            stored,
            [
                Some(&b"D\x88R"[..]),
                Some(&b"D\x88R/\x87\x81.TXT"[..]),
                None
            ]
        );
        assert_eq!(entries[1].size, 5);
        let entries = parse_slt_listing_bytes(raw, true, CodePage::Cp852).unwrap();
        assert_eq!(entries[1].name, "DłR/çü.TXT");
        // Without a code page (7z archives, UDF images) such output is refused as before.
        assert!(parse_slt_listing_for(raw, true, None, false).is_err());
        // Bytes that are not UTF-8 anywhere but in a member's `Path` are refused.
        for bad in [
            &b"----------\nPath = x\nFolder = -\nSize = 1\nMethod = \x88\n"[..],
            b"----------\n\x88Path = x\nFolder = -\nSize = 1\n",
            b"----------\nPath = x\nFolder = -\nSize\x88 = 1\n",
            b"7-Zip\n\x88\n----------\nPath = x\nFolder = -\nSize = 1\n",
        ] {
            assert!(
                parse_slt_listing_bytes(bad, true, CodePage::Cp437).is_err(),
                "{bad:?}"
            );
        }
        // A stored name cannot forge a second record any more than a UTF-8 one.
        let forged = b"----------\nPath = a\x88\nSize = 1\nFolder = -\nSize = 99\n";
        assert!(parse_slt_listing_bytes(forged, true, CodePage::Cp437).is_err());
    }

    #[test]
    fn member_names_as_arguments_on_windows_and_elsewhere() {
        // Windows: arguments are UTF-16, so only UTF-8 names (7-Zip for Windows decodes
        // a stored DOS name with the OEM code page and lists it as UTF-8).
        assert_eq!(
            member_name_arg_for("DêR/çü.TXT".as_bytes(), true),
            Some(OsString::from("DêR/çü.TXT"))
        );
        assert_eq!(member_name_arg_for(b"D\x88R/\x87\x81.TXT", true), None);
        assert_eq!(member_name_arg_for(b"a\0b", true), None);
        assert_eq!(member_name_arg_for(b"a\0b", false), None);
        let name = member_name_arg_for("DêR/çü.TXT".as_bytes(), true).unwrap();
        let command = seven_zip_member_command_for(
            Path::new("C:/Program Files/7-Zip/7z.exe"),
            Path::new("C:/a.rar"),
            &name,
            &[],
            false,
        );
        let args = arguments(&command);
        assert!(args.contains(&"-i!DêR/çü.TXT".to_owned()), "{args:?}");
        assert!(args.contains(&"-spd".to_owned()), "{args:?}");
        // Elsewhere the stored bytes themselves.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let name = member_name_arg_for(b"D\x88R/\x87\x81.TXT", false).unwrap();
            assert_eq!(name.as_bytes(), b"D\x88R/\x87\x81.TXT");
            let command =
                seven_zip_member_command(Path::new("7z"), Path::new("/a.rar"), &name, &[]);
            let include: Vec<_> = command
                .get_args()
                .filter(|arg| arg.as_bytes().starts_with(b"-i!"))
                .map(|arg| arg.as_bytes().to_vec())
                .collect();
            assert_eq!(include, [b"-i!D\x88R/\x87\x81.TXT".to_vec()]);
        }
    }

    proptest::proptest! {
        /// Decoding a stored name changes no byte that gives a path its structure: every
        /// ASCII byte stays where it was and no other byte becomes ASCII, so a name the
        /// strict check accepts after decoding had only plain components before.
        #[test]
        fn decoded_names_keep_their_structure(
            parts in proptest::collection::vec(
                proptest::sample::select(vec![
                    &b"a"[..], b"..", b".", b"", b"\x88", b"\x88\x87", b".\x88", b"\x2e\x2e\xff",
                    b"\\", b"C:", b"\xd5", b"\x9f.TXT", b"\x80\xfe",
                ]),
                1..8,
            ),
            page in proptest::sample::select(crate::code_page::CodePage::ALL.to_vec()),
        ) {
            let raw = parts.join(&b'/');
            let mut listing = b"----------\nPath = ".to_vec();
            listing.extend_from_slice(&raw);
            listing.extend_from_slice(b"\nFolder = -\nSize = 1\n");
            let entries = parse_slt_listing_bytes(&listing, true, page).unwrap();
            let name = &entries[0].name;
            // 7-Zip for Windows prints `\` as the separator, which becomes `/`
            // (`seven_zip_listed_name`); elsewhere it is an ordinary byte.
            let listed = |byte: u8| if cfg!(windows) && byte == b'\\' { b'/' } else { byte };
            let expected: Vec<u8> = raw.iter().copied().map(listed).collect();
            if std::str::from_utf8(&raw).is_ok() {
                proptest::prop_assert!(entries[0].raw_name.is_none());
                proptest::prop_assert_eq!(name.as_bytes(), &expected[..]);
                return Ok(());
            }
            proptest::prop_assert_eq!(entries[0].raw_name.as_deref(), Some(&raw[..]));
            proptest::prop_assert_eq!(name.chars().count(), raw.len());
            for (byte, decoded) in raw.iter().zip(name.chars()) {
                proptest::prop_assert_eq!(byte.is_ascii(), decoded.is_ascii());
                if byte.is_ascii() {
                    proptest::prop_assert_eq!(char::from(listed(*byte)), decoded);
                }
            }
            // The strict check accepts what it would accept of the same structure in
            // UTF-8 (`a/./b` is `a/b`), never a traversal, an absolute path or a
            // component with `\\` or `:`.
            if let Ok(path) = crate::archive::safe_path(name.as_bytes()) {
                proptest::prop_assert!(parts.len() == 1 || !parts[0].is_empty(),
                    "{:?} accepted as {:?}", raw, path);
                for part in &parts {
                    // (a `\` part is a separator on Windows: it adds an empty component)
                    proptest::prop_assert!(
                        !matches!(*part, b".." | b"C:") && (cfg!(windows) || *part != b"\\"),
                        "{:?} accepted as {:?}", raw, path);
                }
                for component in path.components() {
                    proptest::prop_assert!(
                        matches!(component, std::path::Component::Normal(_)),
                        "{:?} accepted as {:?}", raw, path
                    );
                }
            }
        }
    }

    #[test]
    fn path_arguments_cannot_become_switches() {
        // `Path::join` uses the platform's separator after the dot.
        let dotted = |name: &str| Path::new(".").join(name).into_os_string();
        assert_eq!(path_arg(Path::new("-x.7z")), dotted("-x.7z"));
        assert_eq!(path_arg(Path::new("@list")), dotted("@list"));
        #[cfg(unix)]
        assert_eq!(path_arg(Path::new("/a/@b")), OsString::from("/a/@b"));
        #[cfg(windows)]
        assert_eq!(path_arg(Path::new(r"C:\a\@b")), OsString::from(r"C:\a\@b"));
        let command = seven_zip_member_command(
            Path::new("7z"),
            Path::new("/a.7z"),
            OsStr::new("@names.txt"),
            &["-t7z"],
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "e",
                "-so",
                "-y",
                "-bd",
                "-p",
                "-spd",
                "-ssc",
                "-sccUTF-8",
                "-t7z",
                "-i!@names.txt",
                "--",
                "/a.7z"
            ]
        );
    }

    #[test]
    fn fallback_stops_on_cancel_and_encryption() {
        let tools = [
            ArchiveTool {
                kind: ToolKind::SevenZip,
                path: "a".into(),
            },
            ArchiveTool {
                kind: ToolKind::SevenZip,
                path: "b".into(),
            },
        ];
        let mut calls = 0;
        let result = list_with_fallback(&tools, |tool| {
            calls += 1;
            if tool.path == Path::new("a") {
                Err(ToolError::Message("broken".into()))
            } else {
                Ok(1)
            }
        });
        assert_eq!(result.unwrap().0.path, Path::new("b"));
        assert_eq!(calls, 2);
        let mut calls = 0;
        let result = list_with_fallback(&tools, |_| -> Result<(), _> {
            calls += 1;
            Err(ToolError::Encrypted)
        });
        assert!(matches!(result, Err(ToolError::Encrypted)));
        assert_eq!(calls, 1);
        assert!(matches!(
            list_with_fallback(&[], |_| Ok(())),
            Err(ToolError::NoTool)
        ));
    }
}
