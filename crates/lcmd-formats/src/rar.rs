//! Read-only RAR support through an external tool.
//!
//! No RAR decoder is linked in. At runtime the first usable tool of this order is used:
//! `7zz`, `7z` (7-Zip; RAR5 needs 7-Zip 15 or newer), then `unrar`. Listing is tried with each
//! tool in turn, so an old `7z` that cannot read RAR5 falls back to `unrar`. The tool that
//! produced the listing is the one used to stream members. `bsdtar` is deliberately not used:
//! it has no machine-readable listing and cannot read most RAR5 archives.
//!
//! `unrar-free` (Debian's main archive) installs itself as `unrar` too, but has other commands
//! and another listing format: it is recognised by its version output and is no tool here
//! ([`detect_tools`]). A listing without members from a tool that does not also report the
//! archive it read is an error ([`UNKNOWN_LISTING_MESSAGE`]), never an empty folder.
//!
//! The process handling, tool discovery and the 7-Zip listing parser are shared with the 7z
//! format in [`crate::archive::tool`].
//!
//! Passwords: without one, 7-Zip gets `-p` (an empty password) and `unrar` gets `-p-`, so an
//! encrypted archive fails at once instead of waiting for one. A password is only ever given to
//! 7-Zip, on its standard input (see [`crate::archive::tool`]); `unrar` reads passwords
//! from the terminal or the command line (visible to every local user in `ps`), so encrypted
//! content read with `unrar` alone is refused with [`UNRAR_PASSWORD_MESSAGE`]. Archives with
//! encrypted names are listed without a password first, then again with one.
//!
//! Every name reported by a tool is treated as untrusted: callers validate it themselves and the
//! listing parsers reject ambiguous output (a file name containing a newline cannot forge extra
//! `Size =`/`Name:` lines because every record must contain each key exactly once).
//!
//! Names in a DOS code page: RAR 2.x and older (and later versions for names they could store
//! without the Unicode form) store member names as bytes in the OEM code page of the system that
//! made the archive. 7-Zip for Linux lists such a name as the stored bytes, which need not be
//! UTF-8: they are decoded with the code page of `archives.zip_name_encoding`
//! ([`tool::parse_slt_listing_bytes`]) and the member is selected by the stored bytes
//! ([`tool::member_name_arg`]). 7-Zip for Windows and `unrar` for Windows decode such names with
//! the system's OEM code page themselves and list UTF-8. `unrar` for Unix cuts such a name at
//! its first byte above 0x7F (it converts it with the locale's character set), so an archive with
//! such names is refused when only `unrar` can list it ([`UNRAR_DOS_NAMES_MESSAGE`]).
//!
//! Names `unrar` for Windows takes for one: it selects members without regard to case, and its
//! `p` ends after the first member with the whole name, so of `a.txt` and `A.txt` it always
//! prints the one stored first, with exit code 0 (seen with `UnRAR.exe` 7.30; the same for
//! `Dir/x` and `dir/x`; for a file `C` and a folder `c`, it prints the files of `c` stored before
//! `C` and then `C`). It compares names other than plain ASCII letters and digits with
//! `CompareString` of the user's locale, which finds much more equal than case: `ß` and `ss`,
//! `æ` and `ae`, a composed and a decomposed `é`, a soft hyphen and nothing. No table here could
//! follow that, so a name that is not ASCII counts as possibly equal to every other one.
//! [`Selections`] finds the members concerned from the listing. They are selected by their size
//! too (`-sl`, `-sm`), which tells twins of different sizes apart; when another candidate has
//! the same size, the data is compared with the listed CRC-32 before any of it is handed out,
//! and the member is refused ([`UNRAR_CASE_MESSAGE`]) when it is another one's or there is no
//! CRC-32. 7-Zip (`-ssc`, `-spd`) and `unrar` for Unix select by the exact name.
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;

use crate::Password;
use crate::archive::tool::{self, Record, ToolError, ToolText, ambiguous, path_arg};
use crate::code_page::CodePage;
use crate::n_;
use crate::vfs::CancelToken;

pub use crate::archive::tool::{
    ArchiveTool as RarTool, Listed, MemberStream, ToolKind, ToolStream, parse_time,
};

/// Shown when neither 7-Zip nor unrar can be found.
pub const NO_TOOL_MESSAGE: &str = n_!("RAR support needs unrar or 7-Zip installed");
/// Shown for every attempt to modify a RAR archive.
pub const READ_ONLY_MESSAGE: &str = n_!("RAR archives are read-only");
/// Shown when encrypted RAR content could only be read with `unrar`, which cannot be given a
/// password safely.
pub const UNRAR_PASSWORD_MESSAGE: &str =
    n_!("encrypted RAR content needs 7-Zip installed (unrar cannot be given a password safely)");
/// Shown when an archive with names in a DOS code page could only be listed with `unrar` for
/// Unix, which cuts such names.
// Translators: unrar and 7-Zip are names of programs; a DOS code page is the character
// set of old DOS systems (CP437, CP852, ...).
pub const UNRAR_DOS_NAMES_MESSAGE: &str = n_!(
    "the names in this RAR archive are in a DOS code page, which unrar cannot read on this \
     system; reading it needs 7-Zip installed"
);
/// Shown when `unrar` for Windows would print another member than the one asked for.
// Translators: unrar and 7-Zip are names of programs. Shown for a file in a RAR archive.
pub const UNRAR_CASE_MESSAGE: &str = n_!(
    "unrar cannot tell this file from another one in the archive whose name differs only in \
     case; reading it needs 7-Zip installed"
);
/// Shown when 7-Zip fails to read a volume set made by RAR 2.x or older (it fails the CRC check
/// of a member continued into the next volume) and `unrar` is not installed.
// Translators: unrar and 7-Zip are names of programs.
pub const OLD_VOLUMES_MESSAGE: &str =
    n_!("this old multi-volume RAR archive needs unrar installed (7-Zip cannot read it)");

/// Shown when 7-Zip fails with "Unsupported Method" on a RAR member and `unrar` is not
/// installed: 7-Zip without its RAR module (Debian's `7zip`, whose RAR code is in the
/// non-free `7zip-rar`) reads the structure of a RAR archive but not its packed members.
// Translators: unrar and 7-Zip are names of programs; RAR is an archive format.
pub const NO_DECODER_MESSAGE: &str = n_!(
    "this RAR archive needs unrar installed (this 7-Zip has no RAR module and cannot unpack it)"
);

/// Shown when a tool succeeds but its output is not a listing: no members, and nothing that
/// says it read an archive without any.
// Translators: RAR is an archive format.
pub const UNKNOWN_LISTING_MESSAGE: &str =
    n_!("the RAR tool did not list this archive in a way lcmd understands");

const TEXT: ToolText = ToolText {
    name: "the RAR tool",
};

/// The `unrar` switch for UTF-8 output. On Windows `-scu` means UTF-16 (the listing would
/// read as nothing but NUL bytes) and `-scf` UTF-8; on Unix `-scu` is UTF-8.
const UNRAR_UTF8: &str = if cfg!(windows) { "-scf" } else { "-scu" };

/// The RAR tools in order of preference.
const TOOLS: &[(&str, ToolKind)] = &[
    ("7zz", ToolKind::SevenZip),
    ("7z", ToolKind::SevenZip),
    ("unrar", ToolKind::Unrar),
];

#[derive(Debug)]
pub enum RarError {
    NoTool,
    Cancelled,
    Encrypted,
    Message(String),
}

impl std::fmt::Display for RarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTool => f.write_str(&crate::i18n::gettext(NO_TOOL_MESSAGE)),
            Self::Cancelled => f.write_str(&crate::i18n::gettext("operation cancelled")),
            Self::Encrypted => {
                f.write_str(&crate::i18n::gettext("the RAR archive needs a password"))
            }
            Self::Message(message) => f.write_str(message),
        }
    }
}

impl From<ToolError> for RarError {
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::NoTool => Self::NoTool,
            ToolError::Cancelled => Self::Cancelled,
            ToolError::Encrypted => Self::Encrypted,
            ToolError::Message(message) => Self::Message(message),
        }
    }
}

#[derive(Debug)]
pub struct Listing {
    pub tool: RarTool,
    pub entries: Vec<Listed>,
    /// A volume set made by RAR 2.x or older listed by 7-Zip because `unrar` is not installed:
    /// 7-Zip fails the CRC check of a member continued into the next volume, so a failure to
    /// read such an archive is reported as [`OLD_VOLUMES_MESSAGE`].
    pub needs_unrar: bool,
}

/// Whether the failure text of a tool is 7-Zip's "Unsupported Method" (it is made English
/// by [`tool::english_messages`]): a member packed with a method this 7-Zip has no decoder
/// for.
pub fn is_unsupported_method(text: &str) -> bool {
    text.contains("Unsupported Method")
}

/// Whether the output of `7z i` lists a RAR decoder (`Rar1`, `Rar2`, `Rar3`, `Rar5`
/// among the codecs). Debian's `7zip` has none (its RAR module is the non-free
/// `7zip-rar`): such a 7-Zip lists RAR archives and reads their stored members only.
fn codecs_include_rar(text: &str) -> bool {
    text.lines()
        .skip_while(|line| line.trim() != "Codecs:")
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .any(|line| {
            line.split_whitespace()
                .last()
                .is_some_and(|name| name.starts_with("Rar"))
        })
}

/// Whether `tool` (7-Zip) has RAR decoders; `true` when that cannot be found out. Asked
/// once per program.
pub fn seven_zip_decodes_rar(tool: &RarTool) -> bool {
    use std::collections::HashMap;
    use std::process::Stdio;
    use std::sync::{Mutex, OnceLock};
    static KNOWN: OnceLock<Mutex<HashMap<std::path::PathBuf, bool>>> = OnceLock::new();
    let known = KNOWN.get_or_init(Mutex::default);
    if let Ok(known) = known.lock()
        && let Some(&answer) = known.get(&tool.path)
    {
        return answer;
    }
    let mut command = Command::new(&tool.path);
    crate::host_env::restore_host_env(&mut command);
    tool::english_messages(&mut command);
    tool::no_console_window(&mut command);
    let answer = command
        .arg("i")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_none_or(|output| codecs_include_rar(&String::from_utf8_lossy(&output.stdout)));
    if let Ok(mut known) = known.lock() {
        known.insert(tool.path.clone(), answer);
    }
    answer
}

/// RAR4 (`Rar!\x1a\x07\x00`) and RAR5 (`Rar!\x1a\x07\x01\x00`) share this prefix.
pub fn has_rar_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"Rar!\x1a\x07\x00") || bytes.starts_with(b"Rar!\x1a\x07\x01")
}

pub fn has_rar_extension(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("rar"))
}

/// True when the local file is a RAR archive, by magic bytes or (when the content is not
/// recognisably something else) by extension.
pub fn is_rar_file(path: &Path) -> bool {
    let mut magic = [0u8; 8];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut magic))
        .unwrap_or(0);
    let magic = &magic[..n];
    has_rar_magic(magic)
        || (has_rar_extension(&path.to_string_lossy())
            && !(magic.starts_with(b"PK")
                || magic.starts_with(&[0x1f, 0x8b])
                || magic.starts_with(b"7z")))
}

/// Finds the usable tools in `search` (or `PATH`), best first. An `unrar` that is
/// `unrar-free` is left out.
pub fn detect_tools(search: Option<&OsStr>) -> Vec<RarTool> {
    let mut tools = tool::detect_tools(TOOLS, search);
    tools.retain(|tool| tool.kind != ToolKind::Unrar || !is_unrar_free(&tool.path));
    tools
}

/// Whether the version output of an `unrar` is that of `unrar-free` (`unrar-free 0.3.1`).
/// RARLAB's `unrar` has no `--version` and complains about an unknown option.
fn is_unrar_free_version(text: &str) -> bool {
    text.lines().any(|line| line.starts_with("unrar-free "))
}

/// Whether the program `unrar` at `path` is `unrar-free`; `false` when it cannot be run.
/// Asked once per program: by the file `path` leads to and its modification time, so that
/// installing the real `unrar` (Debian switches the `unrar` link) is noticed while lcmd runs.
fn is_unrar_free(path: &Path) -> bool {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::sync::{Mutex, OnceLock};
    use std::time::SystemTime;
    type Program = (PathBuf, Option<SystemTime>);
    static KNOWN: OnceLock<Mutex<HashMap<Program, bool>>> = OnceLock::new();
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let modified = std::fs::metadata(&target)
        .and_then(|metadata| metadata.modified())
        .ok();
    let program = (target, modified);
    let known = KNOWN.get_or_init(Mutex::default);
    if let Ok(known) = known.lock()
        && let Some(&answer) = known.get(&program)
    {
        return answer;
    }
    let mut command = Command::new(path);
    crate::host_env::restore_host_env(&mut command);
    tool::english_messages(&mut command);
    tool::no_console_window(&mut command);
    let Ok(output) = command.arg("--version").stdin(Stdio::null()).output() else {
        return false;
    };
    let answer = is_unrar_free_version(&String::from_utf8_lossy(&output.stdout));
    if let Ok(mut known) = known.lock() {
        known.insert(program, answer);
    }
    answer
}

/// The member name `raw` (as the tool listed it) as an argument for `tool`; `None` when it
/// cannot be passed safely: `unrar` reads `@name` as a list file and expands `*` and `?`, and
/// gets UTF-8 names only (it lists nothing else). 7-Zip gets the name as the value of `-i!`
/// with wildcards off, so any name works that can be an argument at all
/// ([`tool::member_name_arg`]).
fn member_name_arg(tool: &RarTool, raw: &[u8]) -> Option<OsString> {
    member_name_arg_for(tool, raw, cfg!(windows))
}

/// [`member_name_arg`] for the tool for Windows (`windows`) or another system.
///
/// `unrar` for Windows lists `\` between the components, which the listing turns into `/`
/// ([`unrar_listed_name`]), and selects a member only by that form: `/` selects nothing
/// (checked with `UnRAR.exe` 7.30: `p a.rar docs\guide.txt` prints the member,
/// `p a.rar docs/guide.txt` ends with exit code 10, no files). So there the `/` of the name
/// goes back to `\`; a Windows name holds no other `\` or `/`. Elsewhere the name is passed
/// as listed.
fn member_name_arg_for(tool: &RarTool, raw: &[u8], windows: bool) -> Option<OsString> {
    match tool.kind {
        ToolKind::SevenZip => tool::member_name_arg_for(raw, windows),
        ToolKind::Unrar => {
            let name = std::str::from_utf8(raw).ok()?;
            if name.starts_with('@') || name.contains(['*', '?', '\0']) {
                return None;
            }
            Some(OsString::from(if windows {
                name.replace('/', "\\")
            } else {
                name.to_owned()
            }))
        }
    }
}

// ----------------------------------------------------------------------------- commands

/// Whether `tools` include 7-Zip, the only tool that gets passwords.
pub fn can_decrypt(tools: &[RarTool]) -> bool {
    tools.iter().any(|tool| tool.kind == ToolKind::SevenZip)
}

/// The archive type 7-Zip gets for a self-extracting RAR archive (`-trar` or
/// `-trar5`, so it reads the archive, not the program before it); none for
/// RAR files, whose type 7-Zip finds itself (also of volume sets).
fn seven_zip_type(archive: &Path) -> Vec<String> {
    crate::archive::sfx::seven_zip_type_switch(archive)
        .into_iter()
        .collect()
}

fn list_command(tool: &RarTool, archive: &Path, password: bool) -> Command {
    tool::utc_times(match tool.kind {
        ToolKind::SevenZip => {
            let types = seven_zip_type(archive);
            let types: Vec<&str> = types.iter().map(String::as_str).collect();
            tool::seven_zip_list_command_for(&tool.path, archive, &types, password)
        }
        ToolKind::Unrar => {
            let mut c = Command::new(&tool.path);
            tool::no_console_window(&mut c);
            // `-cfg-` ignores the user's configuration; `-sc…` forces UTF-8 output; `-p-`
            // means "no password, never prompt"; `-v` lists every volume of a
            // multipart archive (a file that starts in a later volume, the folders
            // RAR 5 stores in the last one).
            c.args(["vt", "-v", "-p-", "-cfg-", UNRAR_UTF8, "-y", "--"]);
            tool::english_messages(&mut c);
            c.arg(path_arg(archive));
            c
        }
    })
}

/// The command that prints one member. With `size`, `unrar` is to consider only members of
/// exactly that size ([`size_switches`]); 7-Zip selects by the exact name and ignores it.
fn member_command(
    tool: &RarTool,
    archive: &Path,
    name: &OsStr,
    size: Option<u64>,
    password: bool,
) -> Command {
    match tool.kind {
        ToolKind::SevenZip => {
            let types = seven_zip_type(archive);
            let types: Vec<&str> = types.iter().map(String::as_str).collect();
            tool::seven_zip_member_command_for(&tool.path, archive, name, &types, password)
        }
        ToolKind::Unrar => {
            let mut c = Command::new(&tool.path);
            tool::no_console_window(&mut c);
            tool::english_messages(&mut c);
            c.args(["p", "-inul", "-p-", "-cfg-", UNRAR_UTF8, "-y"]);
            c.args(size.map(size_switches).unwrap_or_default());
            c.arg("--").arg(path_arg(archive)).arg(name);
            c
        }
    }
}

/// The `unrar` switches that leave only members of exactly `size` bytes: `-sl` (smaller than)
/// and `-sm` (larger than), both in bytes.
fn size_switches(size: u64) -> Vec<String> {
    let below = size.checked_add(1).map(|limit| format!("-sl{limit}"));
    let above = size.checked_sub(1).map(|limit| format!("-sm{limit}"));
    below.into_iter().chain(above).collect()
}

// ----------------------------------------------------------------------------- selection

/// How one member is read so that the tool cannot return another one's data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    /// By its name, which the tool takes for no other member's.
    #[default]
    ByName,
    /// By its name and size: every member the tool may take for this one has another size.
    BySize { crc32: Option<u32> },
    /// By its name and size, and the data is checked before it is handed out: a member the tool
    /// may take for this one has the same size.
    Checked { crc32: u32 },
    /// Not at all ([`UNRAR_CASE_MESSAGE`]): as `Checked`, without a CRC-32 to check with.
    Refused,
}

/// The members of a listing that are not read [`Selection::ByName`], by the name the tool
/// listed. Empty but for `unrar` for Windows (see the module documentation).
#[derive(Clone, Debug, Default)]
pub struct Selections(HashMap<String, Selection>);

impl Selections {
    pub fn new(tool: &RarTool, entries: &[Listed]) -> Self {
        Self::new_for(tool, entries, cfg!(windows))
    }

    /// [`Selections::new`] for the tool for Windows (`windows`) or another system.
    fn new_for(tool: &RarTool, entries: &[Listed], windows: bool) -> Self {
        if tool.kind != ToolKind::Unrar || !windows {
            return Self::default();
        }
        // Folders print nothing, so only files matter.
        let files = || entries.iter().filter(|entry| !entry.is_dir);
        // By folded name: how many members `unrar` finds under it, of any size and by size.
        let mut any_size: HashMap<String, usize> = HashMap::new();
        let mut by_size: HashMap<(String, u64), usize> = HashMap::new();
        // Files of each size, all of them and those with a name that is not ASCII.
        let mut sizes: HashMap<u64, (usize, usize)> = HashMap::new();
        let mut has_other_names = false;
        for file in files() {
            let folded = file.name.to_ascii_lowercase();
            *any_size.entry(folded.clone()).or_default() += 1;
            *by_size.entry((folded, file.size)).or_default() += 1;
            let of_size = sizes.entry(file.size).or_default();
            of_size.0 += 1;
            if !file.name.is_ascii() {
                of_size.1 += 1;
                has_other_names = true;
            }
        }
        // The name of a file also selects everything in a folder of that name.
        for file in files() {
            let folded = file.name.to_ascii_lowercase();
            for (end, _) in folded.match_indices('/') {
                let parent = &folded[..end];
                if let Some(count) = any_size.get_mut(parent) {
                    *count += 1;
                    *by_size.entry((parent.to_owned(), file.size)).or_default() += 1;
                }
            }
        }
        let mut selections = HashMap::new();
        for file in files() {
            let folded = file.name.to_ascii_lowercase();
            let ascii = file.name.is_ascii();
            if !(has_other_names || any_size.get(&folded).is_some_and(|&count| count > 1)) {
                continue;
            }
            let (all, other_names) = sizes.get(&file.size).copied().unwrap_or_default();
            // Files without data are all the same.
            let same_size = file.size != 0
                && if ascii {
                    other_names > 0
                        || by_size
                            .get(&(folded, file.size))
                            .is_some_and(|&count| count > 1)
                } else {
                    all > 1
                };
            let selection = match (same_size, file.crc32) {
                (false, crc32) => Selection::BySize { crc32 },
                (true, Some(crc32)) => Selection::Checked { crc32 },
                (true, None) => Selection::Refused,
            };
            selections.insert(file.name.clone(), selection);
        }
        Self(selections)
    }

    /// How to read the member the tool listed as `name`.
    pub fn get(&self, name: &[u8]) -> Selection {
        std::str::from_utf8(name)
            .ok()
            .and_then(|name| self.0.get(name))
            .copied()
            .unwrap_or_default()
    }
}

/// The command that extracts the whole archive into `destination` (which must exist).
pub fn extract_all_command(tool: &RarTool, archive: &Path, destination: &Path) -> Command {
    extract_all_command_for(tool, archive, destination, false, false)
}

/// [`extract_all_command`]; with `password` (7-Zip only), without the empty `-p`, so that the
/// tool reads the password from its standard input. With `skip_links` (`unrar` only) the tool
/// makes no symbolic links; one too old to know the switch still makes those it finds harmless.
pub fn extract_all_command_for(
    tool: &RarTool,
    archive: &Path,
    destination: &Path,
    password: bool,
    skip_links: bool,
) -> Command {
    let mut c = Command::new(&tool.path);
    crate::host_env::restore_host_env(&mut c);
    tool::english_messages(&mut c);
    tool::no_console_window(&mut c);
    match tool.kind {
        ToolKind::SevenZip => {
            let mut out = OsString::from("-o");
            out.push(destination);
            c.args(["x", "-y", "-bd"]);
            if !password {
                c.arg("-p");
            }
            c.args(seven_zip_type(archive));
            c.arg(out).arg("--");
            c.arg(path_arg(archive));
        }
        ToolKind::Unrar => {
            let mut dest = destination.as_os_str().to_os_string();
            dest.push("/");
            c.args(["x", "-p-", "-cfg-", "-idq", "-ierr", "-y", "-o+"]);
            if skip_links {
                c.arg("-ol-");
            }
            c.arg("--").arg(path_arg(archive)).arg(dest);
        }
    }
    c
}

// ----------------------------------------------------------------------------- listing

fn run_listing(
    tool: &RarTool,
    archive: &Path,
    code_page: CodePage,
    cancel: &CancelToken,
    password: Option<&Password>,
) -> Result<(Vec<Listed>, bool), ToolError> {
    let ok: &'static [i32] = if tool.kind == ToolKind::SevenZip {
        &[0, 1]
    } else {
        &[0]
    };
    let raw = tool::read_listing_bytes(
        list_command(tool, archive, password.is_some()),
        cancel,
        ok,
        TEXT,
        tool::MAX_LISTING_BYTES,
        password,
    )?;
    match tool.kind {
        ToolKind::SevenZip => {
            let text = String::from_utf8_lossy(&raw);
            let old_volumes = seven_zip_old_volumes(&text);
            let entries = tool::parse_slt_listing_bytes(&raw, true, code_page)?;
            require_listing(&entries, ToolKind::SevenZip, &text)?;
            Ok((entries, old_volumes))
        }
        ToolKind::Unrar => {
            let text = tool::listing_text(raw, TEXT)?;
            let entries = parse_unrar(&text)?;
            require_listing(&entries, ToolKind::Unrar, &text)?;
            if !cfg!(windows) && has_dos_names(archive, cancel) {
                return Err(ToolError::Message(UNRAR_DOS_NAMES_MESSAGE.to_owned()));
            }
            Ok((entries, false))
        }
    }
}

/// Refuses a listing without members unless the output says that the tool read an archive:
/// an empty one. 7-Zip then still prints the line of dashes that starts the members, `unrar`
/// the `Archive:` and `Details:` lines of the archive.
fn require_listing(entries: &[Listed], kind: ToolKind, text: &str) -> Result<(), ToolError> {
    let has = |start: &str| text.lines().any(|line| line.starts_with(start));
    let read = match kind {
        ToolKind::SevenZip => has("----------"),
        ToolKind::Unrar => has("Archive:") && has("Details:"),
    };
    if entries.is_empty() && !read {
        return Err(ToolError::Message(UNKNOWN_LISTING_MESSAGE.to_owned()));
    }
    Ok(())
}

/// The most block headers [`file_has_dos_names`] reads in one file: as many as the members
/// an archive may have ([`crate::ArchivesConfig::max_entries`]).
const MAX_SCANNED_HEADERS: usize = 1_000_000;

/// Whether the RAR archive `archive` (any of its volumes) stores a member name in a DOS code
/// page: a name that is not UTF-8 and has no Unicode form. Read for listings made
/// with `unrar` for Unix, which cuts such names. An archive (or volume) that cannot be read
/// this far counts as having none: its listing then stays as `unrar` made it, whose names get
/// the same checks as any other.
fn has_dos_names(archive: &Path, cancel: &CancelToken) -> bool {
    let paths = match crate::archive::volumes::open(archive) {
        Ok(Some(set)) => {
            let main = set.main_path();
            set.volumes()
                .iter()
                .map(|volume| main.with_file_name(&volume.name))
                .collect()
        }
        _ => vec![archive.to_path_buf()],
    };
    paths
        .iter()
        .any(|path| !cancel.is_cancelled() && file_has_dos_names(path).unwrap_or(false))
}

/// [`has_dos_names`] of one file: walks the block headers of the RAR 1.5 to 4.x format (the
/// one RAR 2.x writes) from its signature (at the start, or after the program of a
/// self-extracting archive). RAR 5 archives store UTF-8 names only: `false`.
///
/// Bounded: at most [`MAX_SCANNED_HEADERS`] headers of at most 64 KiB each (their size field
/// has 16 bits), every step moves forward by at least a header, and offsets are checked
/// against the file length.
fn file_has_dos_names(path: &Path) -> std::io::Result<bool> {
    const RAR4_MAGIC: &[u8] = b"Rar!\x1a\x07\x00";
    const MAIN_HEADER: u8 = 0x73;
    const FILE_HEADER: u8 = 0x74;
    const END_HEADER: u8 = 0x7b;
    const MAIN_ENCRYPTED: u16 = 0x0080;
    const FILE_LARGE: u16 = 0x0100;
    const FILE_UNICODE: u16 = 0x0200;
    const LONG_BLOCK: u16 = 0x8000;
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut magic = [0_u8; 7];
    let start = if file.read_exact(&mut magic).is_ok() && magic == RAR4_MAGIC {
        0
    } else {
        match crate::archive::sfx::scan(&mut file, len)? {
            Some(crate::archive::sfx::Payload::Rar {
                offset,
                rar5: false,
            }) => offset,
            _ => return Ok(false),
        }
    };
    let mut reader = BufReader::new(file);
    let mut position = start.saturating_add(7);
    let u16_at = |bytes: &[u8], at: usize| {
        bytes
            .get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |bytes: &[u8], at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    for _ in 0..MAX_SCANNED_HEADERS {
        if position.checked_add(7).is_none_or(|end| end > len) {
            break;
        }
        reader.seek(SeekFrom::Start(position))?;
        let mut head = [0_u8; 7];
        reader.read_exact(&mut head)?;
        let kind = head[2];
        let flags = u16::from_le_bytes([head[3], head[4]]);
        let size = usize::from(u16::from_le_bytes([head[5], head[6]]));
        if size < head.len() {
            break;
        }
        // The rest of the header: at most 64 KiB.
        let mut body = vec![0_u8; size - head.len()];
        reader.read_exact(&mut body)?;
        // Offsets in `body` are those of the format minus the 7 bytes of `head`.
        let data = match kind {
            MAIN_HEADER if flags & MAIN_ENCRYPTED != 0 => return Ok(false),
            FILE_HEADER => {
                let Some(packed) = u32_at(&body, 0) else {
                    break;
                };
                let Some(name_len) = u16_at(&body, 19).map(usize::from) else {
                    break;
                };
                let (high, name_at) = if flags & FILE_LARGE == 0 {
                    (0, 25)
                } else {
                    let Some(high) = u32_at(&body, 25) else {
                        break;
                    };
                    (high, 33)
                };
                let Some(name) = body.get(name_at..name_at + name_len) else {
                    break;
                };
                // `unrar` reads a stored name that is UTF-8 (RAR for Unix in a UTF-8
                // locale) correctly in a UTF-8 locale; only other bytes are cut.
                if flags & FILE_UNICODE == 0 && std::str::from_utf8(name).is_err() {
                    return Ok(true);
                }
                (u64::from(high) << 32) | u64::from(packed)
            }
            END_HEADER => break,
            _ if flags & LONG_BLOCK != 0 => match u32_at(&body, 0) {
                Some(added) => u64::from(added),
                None => break,
            },
            _ => 0,
        };
        match position
            .checked_add(size as u64)
            .and_then(|next| next.checked_add(data))
        {
            Some(next) => position = next,
            None => break,
        }
    }
    Ok(false)
}

/// Whether the `7z l -slt` listing `text` is of a volume set made by RAR 2.x or older (the
/// `Version` of the members, their "unpack version", is below 29, that of RAR 3). 7-Zip
/// reads those, but fails the CRC check of a member that continues into the next volume
/// (the data it writes is right), so reading such a member with it ends in an error.
fn seven_zip_old_volumes(text: &str) -> bool {
    text.lines().any(|line| line == "Multivolume = +")
        && text.lines().any(|line| {
            line.strip_prefix("Version = ")
                .and_then(|version| version.trim().parse::<u32>().ok())
                .is_some_and(|version| version < 29)
        })
}

/// Lists `archive` with the first tool that can read it.
///
/// Names 7-Zip lists as bytes that are not UTF-8 (names in a DOS code page) are decoded with
/// `code_page` ([`crate::ArchivesConfig::zip_code_page`]).
pub fn list_archive(
    archive: &Path,
    tools: &[RarTool],
    code_page: CodePage,
    cancel: &CancelToken,
) -> Result<Listing, RarError> {
    list_archive_with_password(archive, tools, code_page, cancel, None)
}

/// Lists `archive` with the first tool that can read it; with `password` (an archive with
/// encrypted names), with 7-Zip only. `Err(Encrypted)` when the names are encrypted and no
/// password was given (or 7-Zip refused it).
pub fn list_archive_with_password(
    archive: &Path,
    tools: &[RarTool],
    code_page: CodePage,
    cancel: &CancelToken,
    password: Option<&Password>,
) -> Result<Listing, RarError> {
    if tools.is_empty() {
        return Err(RarError::NoTool);
    }
    let usable: Vec<RarTool> = tools
        .iter()
        .filter(|tool| password.is_none() || tool.kind == ToolKind::SevenZip)
        .cloned()
        .collect();
    if usable.is_empty() {
        return Err(RarError::Message(UNRAR_PASSWORD_MESSAGE.to_owned()));
    }
    let (tool, (entries, old_volumes)) = tool::list_with_fallback(&usable, |tool| {
        run_listing(tool, archive, code_page, cancel, password)
    })?;
    let needs_unrar = old_volumes
        && tool.kind == ToolKind::SevenZip
        && !tools.iter().any(|t| t.kind == ToolKind::Unrar);
    if password.is_none()
        && tool.kind == ToolKind::SevenZip
        && !entries.iter().any(|entry| entry.raw_name.is_some())
        && let Some(unrar) = usable.iter().find(|t| t.kind == ToolKind::Unrar)
        && (old_volumes || !seven_zip_decodes_rar(&tool))
        && let Ok((entries, _)) = run_listing(unrar, archive, code_page, cancel, None)
    {
        // `unrar` reads every member of such a volume set, and every packed member that a
        // 7-Zip without RAR decoders cannot (but for names in a DOS code page, which
        // `unrar` for Unix cuts: those stay with 7-Zip, which reads them, and fails only
        // the CRC check of a member continued into the next volume).
        return Ok(Listing {
            tool: unrar.clone(),
            entries,
            needs_unrar: false,
        });
    }
    Ok(Listing {
        tool,
        entries,
        needs_unrar,
    })
}

/// Data up to this size is kept in memory while it is checked ([`Selection::Checked`]); for
/// more, the tool runs a second time.
const MAX_CHECKED_IN_MEMORY: u64 = 8 * 1024 * 1024;

/// Streams the `size` bytes (as listed) of one member, decrypted with `password` (7-Zip only:
/// `unrar` is refused with [`UNRAR_PASSWORD_MESSAGE`]). `name` is the member's name as the tool
/// listed it ([`Listed::raw_name`], or its name), `selection` what [`Selections::get`] says
/// about it.
pub fn open_member(
    tool: &RarTool,
    archive: &Path,
    (name, size): (&[u8], u64),
    selection: Selection,
    cancel: &CancelToken,
    password: Option<&Password>,
) -> Result<Box<dyn Read + Send>, RarError> {
    if password.is_some() && tool.kind != ToolKind::SevenZip {
        return Err(RarError::Message(UNRAR_PASSWORD_MESSAGE.to_owned()));
    }
    let Some(name) = member_name_arg(tool, name) else {
        return Err(RarError::Message(
            "this member name cannot be unpacked safely with the available RAR tool".to_owned(),
        ));
    };
    let open = |size_switch: Option<u64>| {
        let command = member_command(tool, archive, &name, size_switch, password.is_some());
        ToolStream::spawn_with_password(command, cancel, &[0], TEXT, password)
            .map(|stream| MemberStream::new(stream, size))
    };
    match selection {
        Selection::ByName => Ok(Box::new(open(None)?)),
        Selection::BySize { crc32: None } => Ok(Box::new(open(Some(size))?)),
        Selection::BySize { crc32: Some(crc32) } => {
            Ok(Box::new(CrcStream::new(open(Some(size))?, size, crc32)))
        }
        Selection::Checked { crc32 } => {
            let mut checked = CrcStream::new(open(Some(size))?, size, crc32);
            let mut data = Vec::new();
            let read = if size <= MAX_CHECKED_IN_MEMORY {
                checked.read_to_end(&mut data).map(|_| ())
            } else {
                io::copy(&mut checked, &mut io::sink()).map(|_| ())
            };
            if let Err(error) = read {
                return Err(if cancel.is_cancelled() {
                    RarError::Cancelled
                } else if error.kind() == io::ErrorKind::InvalidData {
                    // Another member's data, or more than one member's.
                    RarError::Message(crate::i18n::gettext(UNRAR_CASE_MESSAGE))
                } else {
                    RarError::Message(error.to_string())
                });
            }
            if size <= MAX_CHECKED_IN_MEMORY {
                return Ok(Box::new(io::Cursor::new(data)));
            }
            Ok(Box::new(CrcStream::new(open(Some(size))?, size, crc32)))
        }
        Selection::Refused => Err(RarError::Message(crate::i18n::gettext(UNRAR_CASE_MESSAGE))),
    }
}

/// The data of all files of the archive, one after the other in the order
/// [`list_archive`] gives them; nothing is written to the disk. A password as for
/// [`open_member`].
pub(crate) fn print_all(
    tool: &RarTool,
    archive: &Path,
    cancel: &CancelToken,
    password: Option<&Password>,
) -> Result<ToolStream, RarError> {
    if password.is_some() && tool.kind != ToolKind::SevenZip {
        return Err(RarError::Message(UNRAR_PASSWORD_MESSAGE.to_owned()));
    }
    let command = print_all_command(tool, archive, password.is_some());
    Ok(ToolStream::spawn_with_password(
        command,
        cancel,
        &[0],
        TEXT,
        password,
    )?)
}

fn print_all_command(tool: &RarTool, archive: &Path, password: bool) -> Command {
    match tool.kind {
        ToolKind::SevenZip => {
            let types = seven_zip_type(archive);
            let types: Vec<&str> = types.iter().map(String::as_str).collect();
            tool::seven_zip_print_command(&tool.path, archive, &types, password)
        }
        ToolKind::Unrar => {
            let mut c = Command::new(&tool.path);
            tool::no_console_window(&mut c);
            tool::english_messages(&mut c);
            c.args(["p", "-inul", "-p-", "-cfg-", UNRAR_UTF8, "-y", "--"]);
            c.arg(path_arg(archive));
            c
        }
    }
}

/// The `size` bytes of a member whose CRC-32 is checked before the last of them are returned.
/// Other data is another member's (the tool itself fails on damaged data):
/// [`UNRAR_CASE_MESSAGE`].
struct CrcStream<R> {
    inner: R,
    remaining: u64,
    hasher: crc32fast::Hasher,
    crc32: u32,
}

impl<R: Read> CrcStream<R> {
    fn new(inner: R, size: u64, crc32: u32) -> Self {
        Self {
            inner,
            remaining: size,
            hasher: crc32fast::Hasher::new(),
            crc32,
        }
    }
}

impl<R: Read> Read for CrcStream<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.remaining = self.remaining.saturating_sub(n as u64);
        if n > 0 && self.remaining == 0 && self.hasher.clone().finalize() != self.crc32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::gettext(UNRAR_CASE_MESSAGE),
            ));
        }
        Ok(n)
    }
}

/// Parses `7z l -slt` output.
pub fn parse_7z_listing(text: &str) -> Result<Vec<Listed>, RarError> {
    Ok(tool::parse_slt_listing(text, true)?)
}

/// Parses `unrar vt` output.
pub fn parse_unrar_listing(text: &str) -> Result<Vec<Listed>, RarError> {
    Ok(parse_unrar(text)?)
}

/// A member name as `unrar` listed it, with `/` between the components.
///
/// `unrar` for Windows (`windows`) prints `\` there (`Name: docs\guide.txt`), as 7-Zip for
/// Windows does, and the name is changed the same way ([`tool::seven_zip_listed_name`]):
/// before any check, so the strict checks of every archive name ([`crate::archive::safe_path`],
/// the index, `external_member` and `safe_member` of Unpack) see the changed name and refuse
/// what was a Windows traversal or absolute path (`..\x`, `\x`, `\\server\share`, `C:\x`).
/// Elsewhere `\` is an ordinary name character, which the strict checks refuse.
fn unrar_listed_name(raw: &str, windows: bool) -> std::borrow::Cow<'_, str> {
    tool::seven_zip_listed_name(raw, windows)
}

fn parse_unrar(text: &str) -> Result<Vec<Listed>, ToolError> {
    parse_unrar_for(text, cfg!(windows))
}

/// [`parse_unrar`] of the output of `unrar` for Windows (`windows`) or another system
/// ([`unrar_listed_name`]).
fn parse_unrar_for(text: &str, windows: bool) -> Result<Vec<Listed>, ToolError> {
    let mut out = Vec::new();
    let mut record = Record::default();
    // Where each volume after the first starts in `out` (`Archive:` lines).
    let mut volume_starts = Vec::new();
    let mut windows_target = false;
    for line in text.lines() {
        if line.starts_with("Archive:") {
            std::mem::take(&mut record).finish(&mut out)?;
            if !out.is_empty() {
                volume_starts.push(out.len());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        // Fields are indented; the banner and `Archive:` / `Details:` lines are not.
        if !key.starts_with(' ') {
            continue;
        }
        let (key, value) = (key.trim(), value.trim_start());
        match key {
            "Name" => record.start(&unrar_listed_name(value, windows), &mut out)?,
            // Service headers (the recovery record `RR`, the authenticity
            // record `AV`, a comment `CMT`, …) are no members: dropped, so
            // one in every volume neither conflicts nor separates the
            // entries of a file continued into the next volume.
            "Type" if value.eq_ignore_ascii_case("service") => record.started = false,
            "Type" => {
                let lowered = value.to_ascii_lowercase();
                Record::set(&mut record.dir, lowered == "directory")?;
                // `Unix symbolic link`, `Windows symbolic link`, `NTFS junction point`,
                // `Hard link`, `File reference` (a copy of another member).
                record.symlink = lowered.contains("symbolic") || lowered.contains("junction");
                record.link |=
                    record.symlink || lowered.contains("link") || lowered.contains("stream");
                windows_target = lowered.contains("windows") || lowered.contains("junction");
            }
            // After the type. The target of a link made on Windows has `\`.
            "Target" => Record::set(
                &mut record.target,
                if windows_target || windows {
                    value.replace('\\', "/")
                } else {
                    value.to_owned()
                },
            )?,
            "Size" => Record::set(&mut record.size, value.parse().map_err(|_| ambiguous())?)?,
            // Unix `unrar` prints `mtime`, the Windows one `Modified`.
            "mtime" | "Modified" => record.modified = parse_time(value),
            "Flags" => {
                record.encrypted |= value.contains("encrypted");
                record.solid |= value.split_whitespace().any(|flag| flag == "solid");
            }
            // Of the whole file only: the part of a split file in a volume that is continued
            // has a `Pack-CRC32`, encrypted data may have a `CRC32 MAC`.
            "CRC32" => Record::set(
                &mut record.crc32,
                u32::from_str_radix(value.trim(), 16).ok(),
            )?,
            _ => {}
        }
    }
    record.finish(&mut out)?;
    // A file split over volumes is listed again first in each volume it
    // continues into: one member.
    for &start in volume_starts.iter().rev() {
        let continued = match (
            start.checked_sub(1).and_then(|at| out.get(at)),
            out.get(start),
        ) {
            (Some(previous), Some(next)) => {
                !next.is_dir && next.name == previous.name && next.size == previous.size
            }
            _ => false,
        };
        if continued {
            // The last part has the CRC-32 of the whole file.
            let part = out.remove(start);
            out[start - 1].crc32 = part.crc32;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_commands_never_carry_a_password() {
        for kind in [ToolKind::SevenZip, ToolKind::Unrar] {
            let tool = RarTool {
                kind,
                path: std::path::PathBuf::from("/usr/bin/tool"),
            };
            for password in [false, true] {
                let command = extract_all_command_for(
                    &tool,
                    Path::new("a.rar"),
                    Path::new("/out"),
                    password,
                    false,
                );
                let args: Vec<_> = command
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                let flags: Vec<_> = args.iter().filter(|a| a.starts_with("-p")).collect();
                match (kind, password) {
                    (ToolKind::SevenZip, false) => assert_eq!(flags, ["-p"]),
                    (ToolKind::SevenZip, true) => assert!(flags.is_empty(), "{args:?}"),
                    // unrar is never given a password: `-p-` (never prompt) always.
                    (ToolKind::Unrar, _) => assert_eq!(flags, ["-p-"]),
                }
            }
        }
    }

    #[test]
    fn magic_and_extension_detection() {
        assert!(has_rar_magic(b"Rar!\x1a\x07\x00rest"));
        assert!(has_rar_magic(b"Rar!\x1a\x07\x01\x00rest"));
        assert!(!has_rar_magic(b"Rar!\x1a\x07\x02"));
        assert!(!has_rar_magic(b"PK\x03\x04"));
        assert!(has_rar_extension("A.RAR"));
        assert!(has_rar_extension("movie.part1.rar"));
        assert!(!has_rar_extension("a.rar.txt"));
    }

    #[test]
    fn seven_zip_listing_parses_and_rejects_forged_records() {
        let good = "7-Zip\n\nPath = a.rar\nType = Rar\n\n----------\nPath = d\nFolder = +\nSize = 0\nModified = 2024-03-14 12:30:20\nEncrypted = -\n\nPath = d/f.txt\nFolder = -\nSize = 5\nModified = \nEncrypted = +\nSymbolic Link = \n";
        let entries = parse_7z_listing(good).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_dir && entries[0].modified.is_some());
        assert_eq!(entries[1].name, "d/f.txt");
        assert!(entries[1].encrypted && !entries[1].link && entries[1].modified.is_none());
        // A name containing a newline tries to inject a smaller size.
        let forged = "----------\nPath = x\nSize = 1\nFolder = -\nSize = 99\nModified = \n";
        assert!(parse_7z_listing(forged).is_err());
        let forged = "----------\nPath = x\nPath = y\nFolder = -\nSize = 99\nModified = \n";
        assert!(parse_7z_listing(forged).is_err());
        let links =
            "----------\nPath = l\nFolder = -\nSize = 1\nModified = \nSymbolic Link = target\n";
        assert!(parse_7z_listing(links).unwrap()[0].link);
    }

    #[test]
    fn times_are_listed_in_utc() {
        for kind in [ToolKind::SevenZip, ToolKind::Unrar] {
            let tool = RarTool {
                path: "tool".into(),
                kind,
            };
            let command = list_command(&tool, Path::new("/x.rar"), false);
            let zone = command.get_envs().find(|(name, _)| *name == "TZ");
            assert_eq!(zone, Some(("TZ".as_ref(), Some("UTC".as_ref()))));
        }
    }

    #[test]
    fn unrar_listing_of_windows_names_the_time_modified() {
        let text = "\nUNRAR 7.30 x64 freeware\n\nArchive: a.rar\nDetails: RAR 5\n\n        Name: f.txt\n        Type: File\n        Size: 6\n    Modified: 2024-03-14 12:30:20,000000000\n";
        let entries = parse_unrar_listing(text).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].modified.is_some());
    }

    /// `unrar vt -v` of `UnRAR.exe` 7.30 for Windows (`rar5.rar` of the fixtures, shortened):
    /// `\\` between the components.
    const UNRAR_WINDOWS_LISTING: &str = "\nUNRAR 7.30 x64 freeware      Copyright (c) 1993-2026 Alexander Roshal\n\nArchive: rar5.rar\nDetails: RAR 5\n\n        Name: readme.txt\n        Type: File\n        Size: 10\n Packed size: 10\n       Ratio: 100%\n    Modified: 2024-03-14 13:30:20,000000000\n  Attributes: ..A....\n       CRC32: B180D29D\n Original OS: Windows\n Compression: RAR 5.0(v50) -m0 -md=128k\n\n        Name: docs\n        Type: Directory\n    Modified: 2024-03-14 13:30:20,000000000\n  Attributes: ...D...\n Original OS: Windows\n Compression: RAR 5.0(v50) -m0\n\n        Name: docs\\guide.txt\n        Type: File\n        Size: 11\n Packed size: 11\n       Ratio: 100%\n    Modified: 2024-03-14 13:30:20,000000000\n  Attributes: ..A....\n       CRC32: 8985AE7B\n Original OS: Windows\n Compression: RAR 5.0(v50) -m0 -md=128k\n\n        Name: docs\\deep\n        Type: Directory\n    Modified: 2024-03-14 13:30:20,000000000\n  Attributes: ...D...\n Original OS: Windows\n Compression: RAR 5.0(v50) -m0\n\n        Name: docs\\deep\\nested.txt\n        Type: File\n        Size: 12\n Packed size: 12\n       Ratio: 100%\n    Modified: 2024-03-14 13:30:20,000000000\n  Attributes: ..A....\n       CRC32: 22945282\n Original OS: Windows\n Compression: RAR 5.0(v50) -m0 -md=128k\n";

    fn unrar_names(text: &str, windows: bool) -> Vec<String> {
        parse_unrar_for(text, windows)
            .unwrap()
            .into_iter()
            .map(|item| item.name)
            .collect()
    }

    #[test]
    fn unrar_listing_of_windows_separators_becomes_slashes() {
        assert_eq!(
            unrar_names(UNRAR_WINDOWS_LISTING, true),
            [
                "readme.txt",
                "docs",
                "docs/guide.txt",
                "docs/deep",
                "docs/deep/nested.txt"
            ]
        );
        for name in unrar_names(UNRAR_WINDOWS_LISTING, true) {
            assert!(crate::archive::safe_path(name.as_bytes()).is_ok(), "{name}");
        }
        // With CR LF line ends, as the Windows tool may write them.
        assert_eq!(
            unrar_names(&UNRAR_WINDOWS_LISTING.replace('\n', "\r\n"), true),
            unrar_names(UNRAR_WINDOWS_LISTING, true)
        );
        // Elsewhere `\\` is a name character, which the strict check refuses as before.
        let names = unrar_names(UNRAR_WINDOWS_LISTING, false);
        assert_eq!(names[2], "docs\\guide.txt");
        assert!(crate::archive::safe_path(names[2].as_bytes()).is_err());
        // A file continued into the next volume is still one member after the change.
        let volumes = "Archive: a.part1.rar\n\n        Name: docs\\big.bin\n        Type: File\n        Size: 9\n\nArchive: a.part2.rar\n\n        Name: docs\\big.bin\n        Type: File\n        Size: 9\n\n        Name: docs\n        Type: Directory\n";
        assert_eq!(unrar_names(volumes, true), ["docs/big.bin", "docs"]);
    }

    #[test]
    fn unrar_windows_traversal_names_are_refused_after_the_separator_change() {
        for raw in [
            "..\\x",
            "..\\evil.txt",
            "sub\\..\\..\\evil.txt",
            "sub\\..",
            "C:\\x",
            "C:x",
            "c:\\Windows\\evil.dll",
            "\\abs.txt",
            "\\\\server\\x",
            "\\\\server\\share\\x",
            "\\\\?\\C:\\x",
            "\\\\.\\PhysicalDrive0",
            "sub\\C:x",
            "/x",
            "../x",
        ] {
            for windows in [false, true] {
                let text = format!("        Name: {raw}\n        Type: File\n        Size: 1\n");
                let entries = parse_unrar_for(&text, windows).unwrap();
                let name = &entries[0].name;
                assert!(!windows || !name.contains('\\'), "{raw:?} gave {name:?}");
                assert!(
                    crate::archive::safe_path(name.as_bytes()).is_err(),
                    "{raw:?} (windows: {windows}) was accepted as {name:?}"
                );
                // The checks of Unpack (`external_member`) refuse it too.
                let refused = crate::archive::member_names::normalize(name.as_bytes(), true)
                    .map_or(true, |normalized| {
                        normalized.changed || normalized.path.as_os_str().is_empty()
                    });
                assert!(
                    refused,
                    "{raw:?} (windows: {windows}) normalized as {name:?}"
                );
            }
        }
    }

    #[test]
    fn unrar_member_arguments_use_the_separator_of_the_tool() {
        let unrar = RarTool {
            kind: ToolKind::Unrar,
            path: "unrar".into(),
        };
        let arg = |raw: &[u8], windows: bool| member_name_arg_for(&unrar, raw, windows);
        // unrar for Windows selects `docs\\guide.txt` only (`docs/guide.txt`: no files).
        assert_eq!(
            arg(b"docs/deep/nested.txt", true),
            Some(OsString::from("docs\\deep\\nested.txt"))
        );
        assert_eq!(arg(b"readme.txt", true), Some(OsString::from("readme.txt")));
        assert_eq!(
            arg(b"docs/guide.txt", false),
            Some(OsString::from("docs/guide.txt"))
        );
        // What unrar would interpret stays refused on both.
        for windows in [false, true] {
            assert!(arg(b"docs/@list", windows).is_some());
            assert_eq!(arg(b"@list", windows), None);
            assert_eq!(arg(b"docs/*.txt", windows), None);
            assert_eq!(arg(b"a?b", windows), None);
        }
        // 7-Zip takes `/` on Windows too: the name is passed as listed.
        let seven = RarTool {
            kind: ToolKind::SevenZip,
            path: "7z".into(),
        };
        assert_eq!(
            member_name_arg_for(&seven, b"docs/guide.txt", true),
            Some(OsString::from("docs/guide.txt"))
        );
    }

    fn unrar_tool() -> RarTool {
        RarTool {
            kind: ToolKind::Unrar,
            path: "unrar".into(),
        }
    }

    fn file(name: &str, size: u64, crc32: Option<u32>) -> Listed {
        Listed {
            name: name.to_owned(),
            size,
            crc32,
            ..Listed::default()
        }
    }

    fn folder(name: &str) -> Listed {
        Listed {
            name: name.to_owned(),
            is_dir: true,
            ..Listed::default()
        }
    }

    #[test]
    fn members_unrar_for_windows_takes_for_another_are_found() {
        use Selection::{ByName, BySize, Checked, Refused};
        let sized = |crc32| BySize { crc32: Some(crc32) };
        let checked = |crc32| Checked { crc32 };
        for (entries, expected) in [
            // No twin: only the name, whatever the size.
            (
                vec![
                    file("a.txt", 3, Some(1)),
                    file("b.txt", 3, Some(2)),
                    file("d/a.txt", 3, Some(3)),
                    file("a.txt.bak", 3, Some(4)),
                ],
                vec![ByName; 4],
            ),
            // Twins of different and of the same size, with and without a CRC-32.
            (
                vec![
                    file("a.txt", 3, Some(1)),
                    file("A.txt", 5, Some(2)),
                    file("other", 3, Some(3)),
                ],
                vec![sized(1), sized(2), ByName],
            ),
            (
                vec![
                    file("Dir/x", 3, Some(1)),
                    file("dir/x", 3, Some(2)),
                    file("DIR/X", 4, None),
                ],
                vec![checked(1), checked(2), BySize { crc32: None }],
            ),
            (
                vec![file("a", 3, None), file("A", 3, Some(2))],
                vec![Refused, checked(2)],
            ),
            // Files without data are all the same.
            (
                vec![file("a", 0, None), file("A", 0, None)],
                vec![BySize { crc32: None }; 2],
            ),
            // A file and a folder of one name: the files in the folder count, at any depth.
            (
                vec![
                    file("c/in", 3, Some(1)),
                    file("c/sub/in", 4, Some(2)),
                    file("C", 4, Some(3)),
                ],
                vec![ByName, ByName, checked(3)],
            ),
            (vec![folder("a"), file("A", 4, Some(3))], vec![ByName; 2]),
            // Any name that is not ASCII may be equal to any other (`ß` is to `ss`).
            (
                vec![
                    file("p/ß", 3, Some(1)),
                    file("p/ss", 3, Some(2)),
                    file("p/É", 4, Some(3)),
                    file("p/z", 5, Some(4)),
                ],
                vec![checked(1), checked(2), sized(3), sized(4)],
            ),
        ] {
            let of = |tool: &RarTool, windows| -> Vec<Selection> {
                let selections = Selections::new_for(tool, &entries, windows);
                entries
                    .iter()
                    .map(|entry| selections.get(entry.name.as_bytes()))
                    .collect()
            };
            assert_eq!(of(&unrar_tool(), true), expected, "{entries:?}");
            // The other tools select by the exact name.
            let seven = RarTool {
                kind: ToolKind::SevenZip,
                path: "7z".into(),
            };
            let by_name = vec![ByName; entries.len()];
            assert_eq!(of(&unrar_tool(), false), by_name);
            assert_eq!(of(&seven, true), by_name);
        }
    }

    #[test]
    fn unrar_gets_the_size_only_for_a_member_with_a_twin() {
        let args = |size| -> Vec<String> {
            member_command(
                &unrar_tool(),
                Path::new("a.rar"),
                OsStr::new("x"),
                size,
                false,
            )
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
        };
        let plain = args(None);
        assert_eq!(plain[..5], ["p", "-inul", "-p-", "-cfg-", UNRAR_UTF8]);
        assert_eq!(plain[5..7], ["-y", "--"]);
        // Before `--`, which ends the switches.
        assert_eq!(args(Some(5))[5..9], ["-y", "-sl6", "-sm4", "--"]);
        assert_eq!(args(Some(0))[5..8], ["-y", "-sl1", "--"]);
        assert_eq!(size_switches(u64::MAX), [format!("-sm{}", u64::MAX - 1)]);
    }

    #[test]
    fn unrar_listings_give_the_crc_of_whole_files_only() {
        // `unrar vt -v` 7.30 of a file split over volumes, and of encrypted data.
        let text = "Archive: a.part1.rar\n\n        Name: big\n        Type: File\n        Size: 9\n  Pack-CRC32: 11111111\n\nArchive: a.part2.rar\n\n        Name: big\n        Type: File\n        Size: 9\n  Pack-CRC32: 22222222\n\nArchive: a.part3.rar\n\n        Name: big\n        Type: File\n        Size: 9\n       CRC32: 928878A1\n\n        Name: secret\n        Type: File\n        Size: 9\n   CRC32 MAC: 33333333\n";
        let entries = parse_unrar_listing(text).unwrap();
        let sums: Vec<_> = entries.iter().map(|entry| entry.crc32).collect();
        assert_eq!(sums, [Some(0x9288_78A1), None]);
        let forged = "        Name: f\n        Type: File\n        Size: 1\n       CRC32: 00000001\n       CRC32: 00000002\n";
        assert!(parse_unrar_listing(forged).is_err());
    }

    #[test]
    fn unrar_listing_parses_and_rejects_forged_records() {
        let good = "\nUNRAR 7\n\nArchive: a.rar\nDetails: RAR 5\n\n        Name: f.txt\n        Type: File\n        Size: 6\n Packed size: 6\n       mtime: 2024-03-14 12:30:20,000000000\n       Flags: encrypted \n\n        Name: d\n        Type: Directory\n        Size: 0\n       mtime: 2024-03-14 12:30:20,000000000\n";
        let entries = parse_unrar_listing(good).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].encrypted && !entries[0].is_dir);
        assert!(entries[1].is_dir);
        let forged = "        Name: f\n        Type: File\n        Size: 1\n        Size: 2\n       mtime: 2024-03-14 12:30:20\n";
        assert!(parse_unrar_listing(forged).is_err());
    }

    #[test]
    fn unrar_listing_gives_the_kind_and_the_target_of_links() {
        let member = |name: &str, kind: &str, target: &str| {
            format!(
                "        Name: {name}\n        Type: {kind}\n      Target: {target}\n        Size: 0\n\n"
            )
        };
        let text = [
            member("unix", "Unix symbolic link", "../a\\b"),
            member("windows", "Windows symbolic link", "..\\a"),
            member("junction", "NTFS junction point", "\\??\\C:\\x"),
            member("hard", "Hard link", "dir/file"),
            member("copy", "File reference", "dir/file"),
        ]
        .concat();
        let listed: Vec<_> = parse_unrar_for(&text, false)
            .unwrap()
            .into_iter()
            .map(|entry| (entry.symlink, entry.link_target, entry.hard_link_target))
            .collect();
        let to = |target: &str| Some(target.to_owned());
        assert_eq!(
            listed,
            [
                (true, to("../a\\b"), None),
                (true, to("../a"), None),
                (true, to("/??/C:/x"), None),
                (false, None, to("dir/file")),
                (false, None, to("dir/file")),
            ]
        );
        let twice = member("x", "Hard link", "a").trim_end().to_owned() + "\n      Target: b\n";
        assert!(parse_unrar_for(&twice, false).is_err());
    }

    #[test]
    fn seven_zip_listing_gives_the_target_of_hard_links() {
        let text = "----------\nPath = a\nFolder = -\nSize = 0\nHard Link = dir/file\n\nPath = b\nFolder = -\nSize = 0\nCopy Link = dir/file\n\nPath = c\nFolder = -\nSize = 0\nHard Link = \nCopy Link = \n";
        let entries = parse_7z_listing(text).unwrap();
        let targets: Vec<_> = entries
            .iter()
            .map(|entry| entry.hard_link_target.as_deref())
            .collect();
        assert_eq!(targets, [Some("dir/file"), Some("dir/file"), None]);
    }

    #[test]
    fn only_unrar_is_told_to_make_no_links() {
        for (kind, skip_links, told) in [
            (ToolKind::Unrar, true, true),
            (ToolKind::Unrar, false, false),
            (ToolKind::SevenZip, true, false),
        ] {
            let tool = RarTool {
                kind,
                path: std::path::PathBuf::from("/usr/bin/tool"),
            };
            let command = extract_all_command_for(
                &tool,
                Path::new("a.rar"),
                Path::new("/out"),
                false,
                skip_links,
            );
            let args: Vec<_> = command.get_args().collect();
            let switch = args.iter().position(|arg| *arg == "-ol-");
            assert_eq!(switch.is_some(), told);
            let end = args.iter().position(|arg| *arg == "--");
            assert!(switch.is_none_or(|at| at < end.unwrap()));
        }
    }

    #[test]
    fn unrar_free_is_known_by_its_version_output() {
        // `unrar --version` of `unrar-free` 0.3.1 (Debian 13) and 0.1.3 (Debian 12).
        assert!(is_unrar_free_version("unrar-free 0.3.1\n"));
        assert!(is_unrar_free_version("unrar-free 0.1.3\n"));
        // And of RARLAB's `unrar` 7.12.
        assert!(!is_unrar_free_version(
            "\nERROR: Unknown option: -version\n"
        ));
        assert!(!is_unrar_free_version(""));
    }

    #[test]
    fn a_listing_without_members_needs_a_sign_of_an_archive() {
        // As `unrar` 7.12 and 7-Zip 25.01 list an empty archive.
        let unrar = "\nUNRAR 7.12 freeware\n\nArchive: ./empty5.rar\nDetails: RAR 5\n\n";
        let seven = "Listing archive: ./empty5.rar\n\n--\nType = Rar5\n\n----------\n";
        assert!(require_listing(&[], ToolKind::Unrar, unrar).is_ok());
        assert!(require_listing(&[], ToolKind::SevenZip, seven).is_ok());
        for kind in [ToolKind::Unrar, ToolKind::SevenZip] {
            for text in ["", "RAR archive /fx/a.rar\n\n inside.txt\n"] {
                assert!(
                    require_listing(&[], kind, text).is_err(),
                    "{kind:?} {text:?}"
                );
            }
        }
    }

    #[test]
    fn unrar_volume_listings_list_a_split_file_once() {
        let text = "Archive: a.part1.rar\nDetails: RAR 5, volume\n\n        Name: readme.txt\n        Type: File\n        Size: 12\n\n        Name: docs/guide.txt\n        Type: File\n        Size: 2250\n\nArchive: a.part2.rar\nDetails: RAR 5, volume\n\n        Name: docs/guide.txt\n        Type: File\n        Size: 2250\n\nArchive: a.part3.rar\n\n        Name: docs/guide.txt\n        Type: File\n        Size: 2250\n\n        Name: docs\n        Type: Directory\n\n        Name: later.txt\n        Type: File\n        Size: 3\n";
        let entries = parse_unrar_listing(text).unwrap();
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["readme.txt", "docs/guide.txt", "docs", "later.txt"]);
    }

    #[test]
    fn rar_decoders_are_found_in_the_codec_list_of_7zip() {
        let without = "Libs:\n 0 : 25.01 : /usr/lib/7zip/7z.so\n\nFormats:\n 0  ..  Rar  rar r00  R a r !\n\nCodecs:\n 0 ED     40202 BZip2\n 0 ED        21 LZMA2\n\nHashers:\n 0 CRC32\n";
        assert!(!codecs_include_rar(without));
        let with = without.replace(
            " 0 ED        21 LZMA2\n",
            " 0 ED        21 LZMA2\n 0 D     40303 Rar3\n",
        );
        assert!(codecs_include_rar(&with));
        // A format named Rar is not a decoder; nothing to read means no decoder.
        assert!(!codecs_include_rar(""));
        assert!(is_unsupported_method(
            "the RAR tool failed: ERROR: Unsupported Method : A.TXT"
        ));
        assert!(!is_unsupported_method(
            "the RAR tool failed: ERROR: CRC Failed : A.TXT"
        ));
    }

    #[test]
    fn seven_zip_listings_of_old_volume_sets_are_recognised() {
        let listing = |multivolume: &str, version: u32| {
            format!(
                "Path = a.rar\nType = Rar\nMultivolume = {multivolume}\n\n----------\nPath = x\nFolder = -\nSize = 1\nVersion = {version}\n"
            )
        };
        // The DOS RAR 2.01 writes version 20; RAR 3 and 4 29, RAR 5 50.
        assert!(seven_zip_old_volumes(&listing("+", 20)));
        assert!(seven_zip_old_volumes(&listing("+", 15)));
        assert!(!seven_zip_old_volumes(&listing("+", 29)));
        assert!(!seven_zip_old_volumes(&listing("+", 50)));
        assert!(!seven_zip_old_volumes(&listing("-", 20)));
    }

    #[test]
    fn unrar_service_records_are_no_members() {
        // As unrar lists an old locked RAR set with recovery records: the
        // service records end every volume, and one more may start one.
        let service = |name: &str| {
            format!(
                "        Name: {name}\n        Type: Service\n        Size: 0\n  Attributes: .B\n\n"
            )
        };
        let file = |name: &str, size: u32| {
            format!("        Name: {name}\n        Type: File\n        Size: {size}\n\n")
        };
        let text = [
            "Archive: a.part1.exe\nDetails: RAR 1.5, SFX, volume, recovery record, lock\n\n"
                .to_owned(),
            file("one.txt", 5),
            file("big.bin", 304_512),
            service("AV"),
            service("RR"),
            "Archive: a.part2.rar\nDetails: RAR 1.5, volume, recovery record, lock\n\n".to_owned(),
            service("AV"),
            file("big.bin", 304_512),
            file("two.txt", 3),
            service("AV"),
            service("RR"),
        ]
        .concat();
        let entries = parse_unrar_listing(&text).unwrap();
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["one.txt", "big.bin", "two.txt"]);
    }

    #[test]
    fn member_names_that_tools_would_interpret_are_refused() {
        let seven = RarTool {
            kind: ToolKind::SevenZip,
            path: "7z".into(),
        };
        let unrar = RarTool {
            kind: ToolKind::Unrar,
            path: "unrar".into(),
        };
        let usable = |tool: &RarTool, name: &[u8]| member_name_arg(tool, name).is_some();
        assert!(usable(&seven, b"a*b.txt"));
        assert!(!usable(&unrar, b"a*b.txt"));
        // 7-Zip gets the name as `-i!@list`, never as a list file.
        assert!(usable(&seven, b"@list"));
        assert!(!usable(&unrar, b"@list"));
        assert!(usable(&seven, b"-dash.txt"));
        assert!(usable(&unrar, b"-dash.txt"));
        assert!(!usable(&seven, b"a\0b"));
        assert!(!usable(&unrar, b"a\0b"));
        // A name in a DOS code page (7-Zip for Linux lists the stored bytes): 7-Zip is
        // given the same bytes on Unix; unrar never lists one.
        assert_eq!(usable(&seven, b"D\x88R/\x87\x81.TXT"), cfg!(unix));
        assert!(!usable(&unrar, b"D\x88R/\x87\x81.TXT"));
    }

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/rar")
            .join(name)
    }

    /// A RAR 1.5 archive (marker, main header, one stored file header and its data,
    /// end header) with `name` stored under `flags`. Only the main header has its CRC
    /// (self-extracting archives are found by it); the scan checks none.
    fn rar4_with(name: &[u8], flags: u16) -> Vec<u8> {
        let mut out = b"Rar!\x1a\x07\x00".to_vec();
        let main = [0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0];
        let crc = u16::try_from(crc32fast::hash(&main) & 0xffff).unwrap();
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&main);
        let size = u16::try_from(32 + name.len()).unwrap();
        out.extend_from_slice(&[0, 0, 0x74]);
        out.extend_from_slice(&(flags | 0x8000).to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&3_u32.to_le_bytes()); // packed size
        out.extend_from_slice(&3_u32.to_le_bytes()); // unpacked size
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 0x30]);
        out.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&[0x20, 0, 0, 0]);
        out.extend_from_slice(name);
        out.extend_from_slice(b"abc");
        out.extend_from_slice(&[0, 0, 0x7b, 0, 0, 7, 0]);
        out
    }

    fn scan_bytes(bytes: &[u8]) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rar");
        std::fs::write(&path, bytes).unwrap();
        file_has_dos_names(&path).unwrap_or(false)
    }

    #[test]
    fn names_in_a_dos_code_page_are_found_in_the_headers() {
        let cancel = CancelToken::default();
        for (name, expected) in [
            ("dos-cp437.rar", true),
            ("dos-cp852.rar", true),
            ("dos-plain.rar", false),
            ("dos-vol.rar", false),
            ("dos-sfx.exe", false),
            ("rar4.rar", false),
            ("rar5.rar", false),
            ("rar4-encrypted.rar", false),
        ] {
            assert_eq!(has_dos_names(&fixture(name), &cancel), expected, "{name}");
        }
        assert!(scan_bytes(&rar4_with(b"A\x88B.TXT", 0)));
        assert!(!scan_bytes(&rar4_with(b"ABC.TXT", 0)));
        // A UTF-8 name without the Unicode form (RAR for Unix): unrar reads it.
        assert!(!scan_bytes(&rar4_with("AêB.TXT".as_bytes(), 0)));
        // With the Unicode form (`LHD_UNICODE`): unrar decodes that one.
        assert!(!scan_bytes(&rar4_with(b"A\x88B.TXT\0\x00\x41\x00", 0x0200)));
        // Behind a self-extracting program: as `dos-sfx.exe`, found after it.
        let mut sfx = std::fs::read(fixture("dos-sfx.exe")).unwrap();
        let Some(crate::archive::sfx::Payload::Rar { offset, .. }) =
            crate::archive::sfx::scan_file(&fixture("dos-sfx.exe"))
        else {
            panic!("dos-sfx.exe holds no RAR archive");
        };
        sfx.truncate(usize::try_from(offset).unwrap());
        sfx.extend_from_slice(&rar4_with(b"A\x88B.TXT", 0));
        assert!(scan_bytes(&sfx));
        // A cancelled scan finds nothing.
        let cancelled = CancelToken::default();
        cancelled.cancel();
        assert!(!has_dos_names(&fixture("dos-cp437.rar"), &cancelled));
    }

    proptest::proptest! {
        /// The scan survives any damage to a header walk: no panic, and it ends (every
        /// step moves forward and offsets are checked).
        #[test]
        fn the_header_scan_survives_damaged_archives(
            flips in proptest::collection::vec((0_usize..512, proptest::num::u8::ANY), 0..16),
            cut in 0_usize..512,
            base in proptest::sample::select(vec!["dos-cp437.rar", "dos-plain.rar", "rar4.rar"]),
        ) {
            let mut bytes = std::fs::read(fixture(base)).unwrap();
            for (at, value) in flips {
                if let Some(byte) = bytes.get_mut(at) {
                    *byte = value;
                }
            }
            bytes.truncate(cut.max(7));
            let _ = scan_bytes(&bytes);
        }
    }

    #[test]
    fn missing_tools_are_reported() {
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(detect_tools(Some(empty.path().as_os_str())).len(), 0);
        let err = list_archive(
            Path::new("/nonexistent.rar"),
            &[],
            CodePage::Cp437,
            &CancelToken::default(),
        );
        assert!(matches!(err, Err(RarError::NoTool)));
        assert!(RarError::NoTool.to_string().contains("unrar or 7-Zip"));
    }
}
