use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::file_id::FileId;
use crate::fileops::left_out_links::target_unusable;
use crate::jobs::JobCtx;
use crate::{Location, Password, PasswordError, VfsError};

use super::conflicts::{Conflicts, Member};
use super::detect::archive_len;
use super::external_links::{Decided, Fate, StoredLink, decide, print_links};
use super::external_passes::{Staged, assign, contents, selection_switches};
use super::extract::{
    PendingLink, PlacedLinks, extract_regular, larger_than_declared, open_staged_folders,
};
use super::left_out::link_target;
use super::limits::{COPY_BUFFER, Limits, MAX_ARCHIVE_ENTRIES, ensure_free_space, volume_of};
use super::names::{
    ListedName, external_member, invalid, io_error, listed_member, selected_member, selected_path,
    slashed,
};
use super::pack::file_mode;
use super::tar_copies::Earlier;
use super::unpack::old_volumes_error;
use super::{PackFormat, Stored, browsed, zip_code_page};

/// `7z t` that never prompts: `-p` is an empty password, `-y` answers questions.
pub(super) fn test_seven_zip_arguments(archive: &Path) -> Vec<std::ffi::OsString> {
    ["t", "-y", "-bd", "-p", "--"]
        .map(std::ffi::OsString::from)
        .into_iter()
        .chain([crate::vfs::archive::tool::path_arg(archive)])
        .collect()
}

/// `unrar t` that never prompts: `-p-` means no password, `-cfg-` ignores user settings.
pub(super) fn test_unrar_arguments(archive: &Path) -> Vec<std::ffi::OsString> {
    ["t", "-p-", "-cfg-", "-idq", "-y", "--"]
        .map(std::ffi::OsString::from)
        .into_iter()
        .chain([crate::vfs::archive::tool::path_arg(archive)])
        .collect()
}

pub(super) fn run_external(
    program: &str,
    arguments: &[std::ffi::OsString],
    current: &Path,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    run_external_cwd(program, arguments, None, current, ctx)
}

pub(super) fn run_external_cwd(
    program: &str,
    arguments: &[std::ffi::OsString],
    working_directory: Option<&Path>,
    current: &Path,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    run_external_input(program, arguments, working_directory, None, current, ctx)
}

/// Runs `program`, optionally feeding `input` (a password) on its standard
/// input so that it never appears in the argument list.
pub(super) fn run_external_input(
    program: &str,
    arguments: &[std::ffi::OsString],
    working_directory: Option<&Path>,
    input: Option<&[u8]>,
    current: &Path,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    let mut command = Command::new(program);
    crate::platform::host_env::restore_host_env(&mut command);
    crate::vfs::archive::tool::no_console_window(&mut command);
    // The tool's messages go to a scratch file so that a refused password can be told apart
    // from other failures; they are never shown (they could echo names, never passwords).
    let messages = lcmd_vfs::temp::unnamed().map_err(|error| VfsError::from_io(&program, error))?;
    command
        .args(arguments)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            messages
                .try_clone()
                .map_err(|error| VfsError::from_io(&program, error))?,
        ));
    if let Some(directory) = working_directory {
        command.current_dir(directory);
    }
    let mut child = command
        .spawn()
        .map_err(|error| VfsError::from_io(&program, error))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // The program may exit before reading everything; that is not an error here.
        let _ = stdin.write_all(input).and_then(|()| stdin.flush());
    }
    loop {
        if ctx.cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(external_failure(
                    program,
                    status,
                    input.is_none(),
                    messages,
                    current,
                ));
            }
            Ok(None) => {
                let mut progress = ctx.progress();
                progress.current = Some(Location::local(current));
                ctx.set_progress(progress);
                thread::sleep(Duration::from_millis(100));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(VfsError::from_io(&program, error));
            }
        }
    }
}

/// The error for a tool that failed. When no password was supplied and the tool complained
/// about one, the message says the archive is encrypted instead of the bare exit status.
pub(super) fn external_failure(
    program: &str,
    status: std::process::ExitStatus,
    no_password: bool,
    mut messages: File,
    current: &Path,
) -> VfsError {
    let mut text = Vec::new();
    if no_password {
        let _ = messages.rewind();
        let _ = messages.take(64 * 1024).read_to_end(&mut text);
    }
    external_failure_text(program, status, no_password, &text, current)
}

pub(super) fn external_failure_text(
    program: &str,
    status: std::process::ExitStatus,
    no_password: bool,
    text: &[u8],
    current: &Path,
) -> VfsError {
    if no_password && mentions_password(&String::from_utf8_lossy(text)) {
        return invalid(current, ENCRYPTED_ARCHIVE_MESSAGE);
    }
    invalid(current, format!("{program} failed ({status})"))
}

/// Shown when a tool that never gets a password (a disc image test) asks for one.
pub(super) const ENCRYPTED_ARCHIVE_MESSAGE: &str = "the archive is encrypted";

pub(super) fn mentions_password(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    lowered.contains("password") || lowered.contains("encrypted")
}

/// Runs an archive tool that reads `archive` (`command`, with English messages and,
/// when `password` is given, without a password switch of its own: the password goes
/// to its standard input, see [`crate::vfs::archive::tool::send_password`]), with its
/// output in `stdout` (or discarded). A failure that the tool explains with a
/// password problem is a [`PasswordError`] for `archive` (`wrong` when a password was
/// given) if `takes_password` (7-Zip), else the refusal for `unrar`.
pub(super) fn run_archive_tool(
    mut command: Command,
    archive: &Path,
    password: Option<&Password>,
    takes_password: bool,
    stdout: Option<File>,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut messages =
        lcmd_vfs::temp::unnamed().map_err(|error| VfsError::from_io(&program, error))?;
    command
        .stdin(if password.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(stdout.map_or_else(Stdio::null, Stdio::from))
        .stderr(Stdio::from(
            messages
                .try_clone()
                .map_err(|error| VfsError::from_io(&program, error))?,
        ));
    let mut child = command
        .spawn()
        .map_err(|error| VfsError::from_io(&program, error))?;
    if let (Some(password), Some(stdin)) = (password, child.stdin.take())
        && let Err(error) = crate::vfs::archive::tool::send_password(stdin, password)
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(invalid(archive, error.to_string()));
    }
    loop {
        if ctx.cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                let mut text = Vec::new();
                let _ = messages.rewind();
                let _ = (&mut messages).take(64 * 1024).read_to_end(&mut text);
                let text = String::from_utf8_lossy(&text);
                if crate::vfs::rar::is_unsupported_method(&text) {
                    // A 7-Zip without RAR decoders (Debian's `7zip`) and no `unrar`.
                    return Err(invalid(archive, crate::vfs::rar::NO_DECODER_MESSAGE));
                }
                if !crate::vfs::archive::tool::mentions_password(&text) {
                    return Err(invalid(archive, format!("{program} failed ({status})")));
                }
                if !takes_password {
                    return Err(invalid(archive, crate::vfs::rar::UNRAR_PASSWORD_MESSAGE));
                }
                return Err(VfsError::Password(PasswordError {
                    archive: Location::local(archive),
                    wrong: password.is_some(),
                }));
            }
            Ok(None) => {
                let mut progress = ctx.progress();
                progress.current = Some(Location::local(archive));
                ctx.set_progress(progress);
                thread::sleep(Duration::from_millis(100));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(VfsError::from_io(&program, error));
            }
        }
    }
}

/// `7z <arguments> [-p] -- <archive>` with the host environment and English
/// messages; the empty `-p` (never prompt) only without a password.
pub(super) fn seven_zip_command(
    arguments: &[std::ffi::OsString],
    archive: &Path,
    password: bool,
) -> Command {
    seven_zip_tool_command(Path::new("7z"), arguments, archive, password)
}

/// [`seven_zip_command`] with the 7-Zip program `program`.
pub(super) fn seven_zip_tool_command(
    program: &Path,
    arguments: &[std::ffi::OsString],
    archive: &Path,
    password: bool,
) -> Command {
    let mut command = Command::new(program);
    crate::platform::host_env::restore_host_env(&mut command);
    crate::vfs::archive::tool::english_messages(&mut command);
    crate::vfs::archive::tool::no_console_window(&mut command);
    command.args(arguments);
    if !password {
        command.arg("-p");
    }
    // A self-extracting archive: the archive after the program, not the program.
    command.args(crate::vfs::archive::sfx::seven_zip_type_switch(archive));
    command
        .arg("--")
        .arg(crate::vfs::archive::tool::path_arg(archive));
    command
}

/// The remembered password of the local archive `archive`.
pub(super) fn remembered_password(archive: &Path, ctx: &JobCtx) -> Option<Password> {
    ctx.registry
        .archives()
        .password_for(&Location::local(archive))
}

pub(super) fn copy_cancellable<R: Read, W: Write>(
    input: &mut R,
    output: &mut W,
    current: &Path,
    ctx: &JobCtx,
) -> Result<u64, VfsError> {
    let mut buffer = vec![0_u8; COPY_BUFFER];
    let mut copied = 0_u64;
    loop {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let count = input
            .read(&mut buffer)
            .map_err(|error| io_error(current, error))?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|error| io_error(current, error))?;
        copied = copied.saturating_add(count as u64);
        let mut progress = ctx.progress();
        progress.bytes_done = progress.bytes_done.saturating_add(count as u64);
        progress.current = Some(Location::local(current));
        progress.current_bytes_done = progress.current_bytes_done.saturating_add(count as u64);
        ctx.set_progress(progress);
    }
    Ok(copied)
}

pub(super) fn advance_file(ctx: &JobCtx, current: &Path) {
    let mut progress = ctx.progress();
    progress.files_done = progress.files_done.saturating_add(1);
    progress.current = Some(Location::local(current));
    progress.current_bytes_done = 0;
    progress.current_bytes_total = 0;
    ctx.set_progress(progress);
}

#[derive(Clone, Debug)]
pub(super) struct ExternalEntry {
    pub(super) path: PathBuf,
    /// `path` is not the stored name, which Windows does not allow
    /// ([`super::names::ListedName::renamed`]).
    pub(super) renamed: bool,
    /// A link of any kind (or a named stream), not a file of its own.
    pub(super) symlink: bool,
    pub(super) dir: bool,
    pub(super) size: u64,
    /// The name as the tool listed it, when `path` was decoded from it with a
    /// DOS code page (RAR names, see [`crate::vfs::rar`]): the tool writes
    /// the member under these bytes into the staging folder.
    pub(super) stored: Option<Vec<u8>>,
    /// Set for links, which are looked at before the tool runs (see
    /// [`super::external_links`]).
    pub(super) link: Option<StoredLink>,
    /// The tool cannot be told this name: it has stored bytes or a line break.
    pub(super) odd_name: bool,
    /// The time of the member, for links and folders lcmd makes itself (files
    /// have it in the staging folder).
    pub(super) modified: Option<SystemTime>,
}

/// Whether the tool cannot be told the listed name `name` ([`ExternalEntry::odd_name`]).
fn odd_name(name: &str) -> bool {
    name.contains(['\n', '\r'])
}

/// What a `7z l -slt` listing says about one entry.
#[derive(Default)]
struct ListedEntry {
    path: String,
    size: u64,
    size_seen: bool,
    folder: bool,
    /// Marked as a symbolic link by its mode or by a target.
    soft_link: bool,
    link_target: Option<String>,
    hard_link: Option<String>,
    /// Marked as a reparse point of Windows.
    reparse: bool,
    modified: Option<SystemTime>,
}

impl ListedEntry {
    fn finish(self, archive: &Path, windows: bool) -> Result<ExternalEntry, VfsError> {
        if !self.size_seen && !self.folder {
            return Err(invalid(archive, "external archive entry has no size"));
        }
        let link = if let Some(target) = self.hard_link {
            Some(StoredLink::Hard(target))
        } else if self.soft_link {
            Some(StoredLink::symbolic(self.link_target.as_deref(), self.size))
        } else {
            (self.reparse && self.size > 0).then_some(StoredLink::Reparse)
        };
        let ListedName { path, renamed } = listed_member(&self.path, archive, windows)?;
        Ok(ExternalEntry {
            path,
            renamed,
            symlink: link
                .as_ref()
                .is_some_and(|link| *link != StoredLink::Reparse),
            dir: self.folder && link.is_none(),
            size: self.size,
            stored: None,
            link,
            odd_name: odd_name(&self.path),
            modified: self.modified,
        })
    }
}

/// The entries of the `7z l -slt` listing of `archive` read from `reader`
/// (stored in the file `listing`): names checked by `safe_member`, every file
/// with its size (folders of UDF images have an empty one).
pub(super) fn parse_external_listing(
    reader: impl BufRead,
    archive: &Path,
    listing: &Path,
    cancel: &crate::CancelToken,
) -> Result<Vec<ExternalEntry>, VfsError> {
    parse_external_listing_for(reader, archive, listing, cancel, cfg!(windows))
}

/// [`parse_external_listing`] of the tool for Windows (`windows`) or another
/// system.
pub(super) fn parse_external_listing_for(
    reader: impl BufRead,
    archive: &Path,
    listing: &Path,
    cancel: &crate::CancelToken,
    windows: bool,
) -> Result<Vec<ExternalEntry>, VfsError> {
    let mut entries = Vec::new();
    let mut after_separator = false;
    let mut current = None::<ListedEntry>;
    for line in reader.lines() {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let line = line.map_err(|error| io_error(listing, error))?;
        if line.starts_with("----------") {
            after_separator = true;
            continue;
        }
        if !after_separator {
            continue;
        }
        if let Some(value) = line.strip_prefix("Path = ") {
            let next = ListedEntry {
                path: value.to_owned(),
                ..ListedEntry::default()
            };
            if let Some(entry) = current.replace(next) {
                entries.push(entry.finish(archive, windows)?);
            }
            continue;
        }
        let Some(entry) = &mut current else { continue };
        if line == "Folder = +" {
            entry.folder = true;
        } else if let Some(value) = line.strip_prefix("Size = ") {
            // Folders of UDF images are listed with an empty size.
            if !value.is_empty() {
                entry.size = value
                    .parse()
                    .map_err(|_| invalid(archive, "external archive has an invalid entry size"))?;
                entry.size_seen = true;
            }
        } else if let Some(value) = line.strip_prefix("Modified = ") {
            entry.modified = crate::vfs::archive::tool::parse_time(value);
        } else if let Some(target) = line.strip_prefix("Symbolic Link = ") {
            if !target.is_empty() {
                entry.soft_link = true;
                entry.link_target = Some(target.to_owned());
            }
        } else if let Some(target) = line
            .strip_prefix("Hard Link = ")
            .or_else(|| line.strip_prefix("Copy Link = "))
        {
            if !target.is_empty() {
                entry.hard_link = Some(target.to_owned());
            }
        } else if let Some(attributes) = line.strip_prefix("Attributes = ") {
            // "D drwxr-xr-x", "D", "A -rw-r--r--", "A lrwxrwxrwx", "DAL".
            for attribute in attributes.split_whitespace() {
                entry.soft_link |= attribute.starts_with('l');
                // Only the letters of Windows have an upper case L.
                entry.reparse |= attribute.contains('L') && !attribute.contains('-');
                entry.folder |= attribute.starts_with('d')
                    || (attribute.contains('D')
                        && attribute
                            .bytes()
                            .all(|byte| byte.is_ascii_uppercase() || byte == b'_'));
            }
        }
    }
    if let Some(entry) = current {
        entries.push(entry.finish(archive, windows)?);
    }
    Ok(entries)
}

/// The code page switch (`-mcp=852`) 7-Zip gets for `archive` when it is a
/// spanned ZIP archive (the code page the archive browser decodes names
/// with, see [`crate::vfs::archive::SpannedZipFormat`]); nothing for other
/// archives.
pub(super) fn code_page_switches(archive: &Path, ctx: &JobCtx) -> Vec<std::ffi::OsString> {
    use crate::vfs::archive::volumes;
    match volumes::open(archive) {
        Ok(Some(set)) if set.kind() == volumes::VolumeKind::ZipSpanned => {
            vec![format!("-mcp={}", zip_code_page(ctx).number()).into()]
        }
        _ => Vec::new(),
    }
}

/// Lists a 7z archive (or a disc image) with `7z l`. Without a password the tool gets an
/// empty one, so an archive with encrypted names fails at once (a [`PasswordError`])
/// instead of waiting for one on the terminal.
pub(super) fn external_entries(
    archive: &Path,
    scratch: &Path,
    password: Option<&Password>,
    limits: Limits,
    ctx: &JobCtx,
) -> Result<Vec<ExternalEntry>, VfsError> {
    let listing = scratch.join("external-list.txt");
    let output = File::create(&listing).map_err(|error| io_error(&listing, error))?;
    let mut arguments = ["l", "-slt", "-sccUTF-8", "-bd", "-y"]
        .map(std::ffi::OsString::from)
        .to_vec();
    arguments.extend(code_page_switches(archive, ctx));
    let command = crate::vfs::archive::tool::utc_times(seven_zip_command(
        &arguments,
        archive,
        password.is_some(),
    ));
    run_archive_tool(command, archive, password, true, Some(output), ctx)?;
    let file = File::open(&listing).map_err(|error| io_error(&listing, error))?;
    let entries = parse_external_listing(BufReader::new(file), archive, &listing, &ctx.cancel)?;
    let compressed_size = archive_len(archive)?;
    check_external_entries(archive, &entries, compressed_size, limits)?;
    fs::remove_file(&listing).map_err(|error| io_error(&listing, error))?;
    Ok(entries)
}

/// The paths of an archive's members, no two of which may be the same: except a
/// link and a folder, as a link that is left out leaves its place to the folder
/// ([`decide`] refuses the others).
#[derive(Default)]
struct MemberPaths {
    /// Whether a link, a folder or both have the path.
    seen: HashMap<PathBuf, (bool, bool)>,
}

impl MemberPaths {
    fn add(&mut self, entry: &ExternalEntry, archive: &Path) -> Result<(), VfsError> {
        let (link, folder) = (entry.link.is_some(), entry.dir);
        let new = match self.seen.get(&entry.path) {
            None => (link, folder),
            Some((true, false)) if folder => (true, true),
            Some((false, true)) if link => (true, true),
            Some(_) => return Err(invalid(archive, "archive contains duplicate member paths")),
        };
        self.seen.insert(entry.path.clone(), new);
        Ok(())
    }
}

/// Checks what 7-Zip listed of `archive` (`compressed_size` bytes): the entry
/// limit, duplicate paths and the [`Limits`] of the declared total (which has
/// no absolute cap: a disc image's 7 GB member is as fine as a small one).
pub(super) fn check_external_entries(
    archive: &Path,
    entries: &[ExternalEntry],
    compressed_size: u64,
    limits: Limits,
) -> Result<(), VfsError> {
    if entries.len() > MAX_ARCHIVE_ENTRIES {
        return Err(invalid(archive, "archive entry limit exceeded"));
    }
    let mut total_size = 0_u64;
    let mut names = MemberPaths::default();
    for entry in entries {
        // Changed names may meet; the browser then tells them apart.
        if !entry.renamed {
            names.add(entry, archive)?;
        }
        total_size = total_size
            .checked_add(entry.size)
            .ok_or_else(|| invalid(archive, "archive size overflow"))?;
        limits.check(archive, total_size, compressed_size)?;
    }
    Ok(())
}

/// Lists a RAR archive for unpacking and applies the same limits and name checks as the other
/// external formats. Encrypted content needs 7-Zip (the only tool that gets a password, on its
/// standard input): it is refused up front when the archive was listed with `unrar`. Returns
/// the entries, the tool and whether the archive is an old volume set that needs `unrar`
/// ([`crate::vfs::rar::Listing::needs_unrar`], see [`old_volumes_error`]).
pub(super) fn rar_entries(
    archive: &Path,
    password: Option<&Password>,
    limits: Limits,
    ctx: &JobCtx,
) -> Result<(Vec<ExternalEntry>, crate::vfs::rar::RarTool, bool), VfsError> {
    use crate::vfs::rar;
    let tools = rar::detect_tools(None);
    let map = |error| match error {
        rar::RarError::Cancelled => VfsError::Cancelled,
        rar::RarError::Encrypted if rar::can_decrypt(&tools) => VfsError::Password(PasswordError {
            archive: Location::local(archive),
            wrong: password.is_some(),
        }),
        rar::RarError::Encrypted => invalid(archive, rar::UNRAR_PASSWORD_MESSAGE),
        other => invalid(archive, other.to_string()),
    };
    let code_page = zip_code_page(ctx);
    let (listing, hidden_names) = match rar::list_archive(archive, &tools, code_page, &ctx.cancel) {
        Err(rar::RarError::Encrypted) if password.is_some() && rar::can_decrypt(&tools) => (
            rar::list_archive_with_password(archive, &tools, code_page, &ctx.cancel, password)
                .map_err(map)?,
            true,
        ),
        result => (result.map_err(map)?, false),
    };
    let encrypted = hidden_names || listing.entries.iter().any(|item| item.encrypted);
    if encrypted && listing.tool.kind != rar::ToolKind::SevenZip {
        return Err(invalid(archive, rar::UNRAR_PASSWORD_MESSAGE));
    }
    if listing.entries.len() > MAX_ARCHIVE_ENTRIES {
        return Err(invalid(archive, "archive entry limit exceeded"));
    }
    let compressed_size = archive_len(archive)?;
    let mut total_size = 0_u64;
    let mut names = MemberPaths::default();
    let mut entries = Vec::new();
    let unrar = listing.tool.kind == rar::ToolKind::Unrar;
    for item in &listing.entries {
        if item.name.chars().any(char::is_control) {
            return Err(invalid(archive, "unsafe archive member name"));
        }
        let link = if let Some(target) = &item.hard_link_target {
            Some(StoredLink::Hard(target.clone()))
        } else if item.symlink {
            // `unrar` lists every target.
            let size = if unrar { 0 } else { item.size };
            Some(StoredLink::symbolic(item.link_target.as_deref(), size))
        } else {
            None
        };
        let ListedName { path, renamed } = listed_member(&item.name, archive, cfg!(windows))?;
        let entry = ExternalEntry {
            path,
            renamed,
            symlink: item.link || link.is_some(),
            dir: item.is_dir && link.is_none(),
            size: item.size,
            stored: item.raw_name.clone(),
            link,
            odd_name: item.raw_name.is_some() || odd_name(&item.name),
            modified: item.modified,
        };
        if !renamed {
            names.add(&entry, archive)?;
        }
        total_size = total_size
            .checked_add(item.size)
            .ok_or_else(|| invalid(archive, "archive size overflow"))?;
        limits.check(archive, total_size, compressed_size)?;
        entries.push(entry);
    }
    Ok((entries, listing.tool, listing.needs_unrar))
}

/// Where the tool writes the members whose names it listed as stored bytes
/// ([`ExternalEntry::stored`]): their paths under the staging folder (and
/// those of their folders, which need not be listed) mapped to the decoded
/// paths the browser shows, which they are unpacked to. Decoding a code page
/// keeps ASCII and maps no other byte to it, so a stored name has as many
/// components as its decoded path, which was checked like any other
/// ([`external_member`]); one that does not, or two stored paths that would
/// end up in different places for the same folder, refuse the archive.
pub(super) fn staged_names(
    entries: &[ExternalEntry],
    archive: &Path,
) -> Result<HashMap<PathBuf, PathBuf>, VfsError> {
    let mut staged = HashMap::new();
    for entry in entries {
        let Some(stored) = &entry.stored else {
            continue;
        };
        let decoded: Vec<_> = entry.path.components().collect();
        let parts: Vec<&[u8]> = stored.split(|&byte| byte == b'/').collect();
        if parts.len() != decoded.len() {
            return Err(invalid(archive, "unsafe archive path"));
        }
        let mut stored_path = PathBuf::new();
        let mut decoded_path = PathBuf::new();
        for (part, component) in parts.into_iter().zip(decoded) {
            let Component::Normal(component) = component else {
                return Err(invalid(archive, "unsafe archive path"));
            };
            let part = crate::vfs::archive::tool::member_name_arg(part)
                .filter(|part| !part.is_empty() && part != "." && part != "..")
                .ok_or_else(|| invalid(archive, "unsafe archive path"))?;
            stored_path.push(part);
            decoded_path.push(component);
            match staged.get(&stored_path) {
                Some(known) if *known != decoded_path => {
                    return Err(invalid(archive, "duplicate or conflicting archive path"));
                }
                Some(_) => {}
                None => {
                    staged.insert(stored_path.clone(), decoded_path.clone());
                }
            }
        }
    }
    Ok(staged)
}

/// The files a 7z or RAR tool left in its staging directory. A tool could
/// create a hard link to a file elsewhere on the same file system (a member
/// "hard link" to `~/.ssh/id_rsa`, say); copying that out would publish the
/// file's contents. A staged file is only accepted if it is on the staging
/// directory's device and, when it has several links, all of them are inside
/// the staging directory, so they all came from the archive.
pub(super) struct StagedFiles {
    /// The device (Unix) or volume (Windows) of the staging directory.
    device: u64,
    /// For every staged regular file with several links: how many of its
    /// links are in the staging directory.
    links: HashMap<FileId, u64>,
}

impl StagedFiles {
    pub(super) fn scan(staging: &Path, cancel: &crate::CancelToken) -> Result<Self, VfsError> {
        let metadata = fs::symlink_metadata(staging).map_err(|error| io_error(staging, error))?;
        let device = FileId::of(staging, &metadata)
            .map_err(|error| io_error(staging, error))?
            .device();
        let mut links = HashMap::new();
        for result in walkdir::WalkDir::new(staging).follow_links(false) {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let entry = result.map_err(|error| {
                io_error(
                    error.path().unwrap_or(staging),
                    io::Error::other(error.to_string()),
                )
            })?;
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|error| io_error(entry.path(), error))?;
            if metadata.is_file() {
                let (id, count) = FileId::with_link_count(entry.path(), &metadata)
                    .map_err(|error| io_error(entry.path(), error))?;
                if count > 1 {
                    *links.entry(id).or_insert(0) += 1;
                }
            }
        }
        Ok(Self { device, links })
    }

    /// The identity of a staged regular file (`symlink_metadata` gave
    /// `metadata`) if it may be copied out: it is on the staging directory's
    /// device and all its links are in the staging directory.
    fn contained(&self, path: &Path, metadata: &fs::Metadata) -> Result<Option<FileId>, VfsError> {
        let (id, count) =
            FileId::with_link_count(path, metadata).map_err(|error| io_error(path, error))?;
        let contained = id.device() == self.device
            && (count <= 1 || self.links.get(&id).copied() == Some(count));
        Ok(contained.then_some(id))
    }

    /// Opens a staged regular file after checking it, and makes sure the
    /// file opened is the one that was checked. `None` for a hard link to a
    /// file outside.
    pub(super) fn open(
        &self,
        path: &Path,
        metadata: &fs::Metadata,
        archive: &Path,
    ) -> Result<Option<File>, VfsError> {
        let Some(checked) = self.contained(path, metadata)? else {
            return Ok(None);
        };
        let file = File::open(path).map_err(|error| io_error(path, error))?;
        let opened = file.metadata().map_err(|error| io_error(path, error))?;
        let id = FileId::of_file(&file).map_err(|error| io_error(path, error))?;
        if !opened.is_file() || id != checked {
            return Err(invalid(archive, "staged archive member changed"));
        }
        Ok(Some(file))
    }
}

/// Unpacks a 7z or RAR archive (or a UDF image) with the external tool, asking for the
/// archive's password when it needs one (again after a wrong one). Everything is extracted
/// into a staging directory first and checked there, so a wrong password (noticed by the
/// tool while extracting) leaves nothing in `target`.
///
/// An archive with names Windows does not allow is not left to the tool, which
/// would write the members itself, under names of its own: it is read through the
/// archive browser, which gives them the names it shows.
#[allow(clippy::too_many_arguments)]
pub(super) fn extract_external(
    archive: &Path,
    format: PackFormat,
    target: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    limits: Limits,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<(u64, u64), VfsError> {
    let unpacked = ctx.with_archive_password(|| {
        let password = remembered_password(archive, ctx);
        extract_external_with(
            archive,
            format,
            target,
            selected,
            conflicts,
            password.as_ref(),
            limits,
            ctx,
            skipped,
        )
    })?;
    match unpacked {
        Extracted::Written(files, bytes) => Ok((files, bytes)),
        Extracted::NotByTheTool => {
            let plan = browsed::plan(archive, selected, ctx)?;
            ensure_free_space(ctx, target, plan.bytes)?;
            browsed::extract(archive, target, selected, conflicts, ctx, skipped)
        }
    }
}

/// How [`extract_external_with`] ended.
pub(super) enum Extracted {
    /// These many files and bytes were written.
    Written(u64, u64),
    /// Nothing was unpacked: the tool must not write the members of this archive.
    NotByTheTool,
}

/// Whether the tool may write these members ([`ExternalEntry::renamed`]). An
/// archive that also has links is refused: the browser reads none with links.
pub(super) fn tool_may_write(entries: &[ExternalEntry], archive: &Path) -> Result<bool, VfsError> {
    if !entries.iter().any(|entry| entry.renamed) {
        return Ok(true);
    }
    if entries
        .iter()
        .any(|entry| entry.symlink || entry.link.is_some())
    {
        return Err(invalid(archive, "unsafe archive path"));
    }
    Ok(false)
}

/// 7-Zip's switch for extracting into `folder`.
fn output_switch(folder: &Path) -> std::ffi::OsString {
    let mut switch = std::ffi::OsString::from("-o");
    switch.push(folder);
    switch
}

/// One run of the tool over the archive.
struct Pass {
    /// The entries whose files it is to leave in the staging folder, by index.
    members: Vec<usize>,
    /// It extracts only what it is told by name (no folders), instead of all
    /// but the members named.
    only: bool,
    /// Files it extracts for the hard links among the members, which another
    /// pass unpacks.
    sources: Vec<usize>,
}

/// The runs of the tool that extract the members `decided` leaves to it.
struct Passes {
    passes: Vec<Pass>,
    /// Hard links that end up in another pass than their file.
    apart: Vec<usize>,
}

/// Plans the runs over `entries` (`seven_zip`: 7-Zip can be told names, `unrar`
/// cannot); where the staging folder ignores case (`folding`), members whose
/// names meet there get runs of their own.
fn plan_passes(
    entries: &[ExternalEntry],
    decided: &Decided,
    seven_zip: bool,
    folding: bool,
    archive: &Path,
) -> Result<Passes, VfsError> {
    let mut groups = [Vec::new(), Vec::new()];
    for (index, fate) in decided.fates.iter().enumerate() {
        match fate {
            Fate::Rescued if seven_zip && entries[index].dir => {}
            Fate::Rescued if seven_zip => groups[1].push(index),
            Fate::Tool | Fate::Rescued => groups[0].push(index),
            Fate::Made | Fate::LeftOut => {}
        }
    }
    // A link whose name the tool cannot be told to leave out: it is told what
    // to take instead.
    let by_name = seven_zip
        && entries
            .iter()
            .zip(&decided.fates)
            .any(|(entry, fate)| entry.odd_name && matches!(fate, Fate::Made | Fate::LeftOut));
    let mut passes: Vec<Pass> = Vec::new();
    for (group, members) in groups.into_iter().enumerate() {
        if group > 0 && members.is_empty() {
            continue;
        }
        let (assigned, count) = if folding {
            let members: Vec<_> = members.iter().map(|&index| &entries[index]).collect();
            assign(&members, archive)?
        } else {
            (vec![0; members.len()], 1)
        };
        let first = passes.len();
        passes.extend((0..count).map(|pass| Pass {
            members: Vec::new(),
            only: by_name || first + pass > 0,
            sources: Vec::new(),
        }));
        for (index, pass) in members.into_iter().zip(assigned) {
            passes[first + pass].members.push(index);
        }
    }
    let mut pass_of = HashMap::new();
    for (pass, planned) in passes.iter().enumerate() {
        pass_of.extend(planned.members.iter().map(|&index| (index, pass)));
    }
    // The tool makes a hard link only with its file, in the same run.
    let mut apart = Vec::new();
    for (pass, planned) in passes.iter_mut().enumerate() {
        let mut taken: HashSet<_> = if folding {
            planned
                .members
                .iter()
                .map(|&index| super::fold_path(&entries[index].path))
                .collect()
        } else {
            HashSet::new()
        };
        let mut added = HashSet::new();
        let mut sources = Vec::new();
        planned.members.retain(|&index| {
            let mut link = index;
            while let Some(&source) = decided.sources.get(&link) {
                if pass_of.get(&source) != Some(&pass) && !added.contains(&source) {
                    let free = !folding || taken.insert(super::fold_path(&entries[source].path));
                    if !planned.only || !free {
                        apart.push(index);
                        return false;
                    }
                    added.insert(source);
                    sources.push(source);
                }
                link = source;
            }
            true
        });
        planned.sources = sources;
    }
    Ok(Passes { passes, apart })
}

/// The files among the entries `members` that `unrar`, which failed, did not
/// write into `folder` as listed.
fn incomplete_files<'a>(
    entries: &'a [ExternalEntry],
    members: &[usize],
    folder: &Path,
) -> Vec<&'a ExternalEntry> {
    members
        .iter()
        .map(|&index| &entries[index])
        .filter(|entry| {
            !entry.dir
                && !fs::symlink_metadata(folder.join(&entry.path)).is_ok_and(|metadata| {
                    entry.symlink || (metadata.is_file() && metadata.len() == entry.size)
                })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_external_with(
    archive: &Path,
    format: PackFormat,
    target: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    password: Option<&Password>,
    limits: Limits,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<Extracted, VfsError> {
    let staging =
        lcmd_vfs::temp::staging("lcmd-unpack-").map_err(|error| io_error(archive, error))?;
    let (entries, rar_tool) = if format == PackFormat::Rar {
        let (entries, tool, needs_unrar) = rar_entries(archive, password, limits, ctx)?;
        (entries, Some((tool, needs_unrar)))
    } else {
        (
            external_entries(archive, staging.path(), password, limits, ctx)?,
            None,
        )
    };
    if !tool_may_write(&entries, archive)? {
        return Ok(Extracted::NotByTheTool);
    }
    let bytes_total = entries.iter().map(|entry| entry.size).sum();
    ctx.set_progress(crate::JobProgress {
        // Folders are not items, as in the plan of the other formats.
        files_total: entries
            .iter()
            .filter(|entry| !entry.dir && selected_path(selected, &entry.path))
            .count() as u64,
        bytes_total,
        current: Some(Location::local(archive)),
        ..crate::JobProgress::default()
    });
    if let Some(selected) = selected {
        for selected in selected {
            let selected = selected_member(selected, archive)?;
            if !entries
                .iter()
                .any(|entry| entry.path == selected || entry.path.starts_with(&selected))
            {
                return Err(invalid(archive, "selected archive member was not found"));
            }
        }
    }
    // The 7-Zip that unpacks the archive and whether an old volume set would
    // need `unrar`; none when `unrar` does it.
    let seven_zip = match &rar_tool {
        None => Some((Path::new("7z"), false)),
        Some((tool, needs_unrar)) => (tool.kind == crate::vfs::rar::ToolKind::SevenZip)
            .then_some((tool.path.as_path(), *needs_unrar)),
    };
    // The list files for the tool are in the staging folder, next to the
    // folders it writes into.
    let list = staging.path().join("members.txt");
    let beneath_list = staging.path().join("beneath.txt");
    let mut decided = decide(
        &entries,
        &|path| selected_path(selected, path),
        archive,
        &mut |links| {
            let Some((program, needs_unrar)) = seven_zip else {
                return Err(VfsError::Unsupported);
            };
            print_links(
                program,
                archive,
                links,
                [&list, &beneath_list],
                password,
                ctx,
            )
            .map_err(|error| old_volumes_error(error, needs_unrar, archive))
        },
    )?;
    let mut links = std::mem::take(&mut decided.links);
    let left_out = std::mem::take(&mut decided.left_out);
    let folding = conflicts.folding().folds(staging.path());
    let Passes { passes, apart } =
        plan_passes(&entries, &decided, seven_zip.is_some(), folding, archive)?;
    // The links that are lcmd's to make or to leave out; the other entries are
    // left to the tool.
    let own_links: HashMap<&Path, Fate> = entries
        .iter()
        .zip(&decided.fates)
        .filter(|(_, fate)| matches!(fate, Fate::Made | Fate::LeftOut))
        .map(|(entry, fate)| (entry.path.as_path(), *fate))
        .collect();
    let to_unpack = || {
        entries
            .iter()
            .zip(&decided.fates)
            .filter(|(_, fate)| matches!(fate, Fate::Tool | Fate::Rescued))
            .map(|(entry, _)| entry)
    };
    // The tool unpacks every other member into the staging folder, then the selected
    // ones are copied into the target: both need room for what they get.
    let staged_total = to_unpack()
        .chain(
            passes
                .iter()
                .flat_map(|pass| pass.sources.iter().map(|&index| &entries[index])),
        )
        .map(|entry| entry.size)
        .fold(0, u64::saturating_add);
    let selected_total = to_unpack()
        .filter(|entry| !entry.symlink && selected_path(selected, &entry.path))
        .map(|entry| entry.size)
        .fold(0, u64::saturating_add);
    if volume_of(staging.path()).is_some_and(|device| Some(device) == volume_of(target)) {
        ensure_free_space(ctx, target, staged_total.saturating_add(selected_total))?;
    } else {
        ensure_free_space(ctx, staging.path(), staged_total)?;
        ensure_free_space(ctx, target, selected_total)?;
    }
    // What the tool wrote is copied out no larger than the listing declared:
    // a file no larger than its member, all of them (a file with several
    // links in the staging folder counted once) no more than all members.
    let declared = to_unpack()
        .filter(|entry| !entry.symlink)
        .map(|entry| (entry.path.as_path(), entry.size))
        .collect::<HashMap<_, _>>();
    // The tool gives a file whose member has no time the current one.
    let undated = to_unpack()
        .filter(|entry| entry.modified.is_none())
        .map(|entry| entry.path.as_path())
        .collect::<HashSet<_>>();
    let mut copied = HashSet::new();
    let mut copied_total = 0_u64;
    let staged_names = staged_names(&entries, archive)?;
    // An archive without links, or without names that meet in the staging folder
    // (nearly every one), is extracted by one plain command. `unrar` always is.
    let whole =
        passes.len() == 1 && (seven_zip.is_none() || (own_links.is_empty() && apart.is_empty()));
    let folders = if whole {
        vec![staging.path().to_path_buf()]
    } else {
        (0..passes.len())
            .map(|pass| staging.path().join(pass.to_string()))
            .collect()
    };
    // The folders are opened after a failure too, so the staging folder can be
    // removed.
    let run = |command, password: Option<&Password>, takes_password, folder: &Path| {
        let result = run_archive_tool(command, archive, password, takes_password, None, ctx);
        let opened = open_staged_folders(folder);
        result.and(opened)
    };
    // Files a tool that failed at a link did not write, or not whole.
    let mut incomplete = HashSet::new();
    if whole {
        if let Some((tool, needs_unrar)) = &rar_tool {
            // The tool that listed the archive is the one that extracts it (7-Zip when the
            // archive is encrypted, see `rar_entries`).
            let seven_zip = tool.kind == crate::vfs::rar::ToolKind::SevenZip;
            let password = password.filter(|_| seven_zip);
            let command = crate::vfs::rar::extract_all_command_for(
                tool,
                archive,
                staging.path(),
                password.is_some(),
                !own_links.is_empty(),
            );
            let result = run(command, password, seven_zip, staging.path())
                .map_err(|error| old_volumes_error(error, *needs_unrar, archive));
            match result {
                // `unrar` refuses hard links that lead out (and an old one
                // symbolic links, too) and says so by failing.
                Err(error @ VfsError::InvalidArchive { .. })
                    if own_links.values().any(|fate| *fate == Fate::LeftOut) =>
                {
                    let members = &passes[0].members;
                    let failed = incomplete_files(&entries, members, staging.path());
                    if failed.len() == members.iter().filter(|&&index| !entries[index].dir).count()
                    {
                        return Err(error);
                    }
                    incomplete.extend(failed.into_iter().map(|entry| entry.path.as_path()));
                }
                result => result?,
            }
        } else {
            let mut arguments = vec!["x".into(), "-y".into(), "-bd".into()];
            arguments.push(output_switch(staging.path()));
            arguments.extend(code_page_switches(archive, ctx));
            let command = seven_zip_command(&arguments, archive, password.is_some());
            run(command, password, true, staging.path())?;
        }
    } else {
        // `unrar` matches the names given to it without case on Windows and
        // unanchored elsewhere, so it cannot be told which of them to take.
        let Some((program, needs_unrar)) = seven_zip else {
            return Err(invalid(
                archive,
                crate::n_!("unpacking members whose names differ only in case needs 7-Zip here"),
            ));
        };
        for (pass, folder) in passes.iter().zip(&folders) {
            fs::create_dir(folder).map_err(|error| io_error(folder, error))?;
            let members: Vec<_> = if pass.only {
                // A name that cannot be given is reported as not extracted.
                pass.members
                    .iter()
                    .map(|&index| &entries[index])
                    .filter(|entry| !entry.dir && selected_path(selected, &entry.path))
                    .chain(pass.sources.iter().map(|&index| &entries[index]))
                    .filter(|entry| !entry.odd_name)
                    .collect()
            } else {
                // Everything but the links and what other passes take.
                // (An odd name beneath a link is left out with it.)
                let others = passes[1..]
                    .iter()
                    .flat_map(|pass| &pass.members)
                    .filter(|&&index| {
                        !(entries[index].odd_name && decided.fates[index] == Fate::Rescued)
                    });
                entries
                    .iter()
                    .filter(|entry| own_links.contains_key(entry.path.as_path()) && !entry.dir)
                    .chain(others.chain(&apart).map(|&index| &entries[index]))
                    .collect()
            };
            if members.is_empty() && pass.only {
                continue;
            }
            let mut arguments = vec!["x".into(), "-y".into(), "-bd".into()];
            arguments.push(output_switch(folder));
            arguments.extend(selection_switches(
                members.into_iter(),
                pass.only,
                &list,
                archive,
            )?);
            arguments.extend(code_page_switches(archive, ctx));
            let command = seven_zip_tool_command(program, &arguments, archive, password.is_some());
            run(command, password, true, folder)
                .map_err(|error| old_volumes_error(error, needs_unrar, archive))?;
        }
    }
    // Only now: a wrong password repeats what is above.
    conflicts.links.append(left_out);
    for path in &incomplete {
        if selected_path(selected, path) {
            conflicts.not_extracted(&target.join(path));
        }
    }
    for entry in apart.iter().map(|&index| &entries[index]) {
        if selected_path(selected, &entry.path) {
            conflicts.not_extracted(&target.join(&entry.path));
        }
    }
    // What the tool was to write into each folder, by name. A member that is
    // not there is reported: a tool can succeed without having written it.
    let named = passes.len() > 1 || passes[0].only;
    let staged_passes = passes
        .iter()
        .zip(&folders)
        .map(|(pass, folder)| {
            let members = pass.members.iter().map(|&index| &entries[index]);
            let expected = Staged::new(members, folding);
            let found: Vec<_> = contents(folder)
                .into_iter()
                .map(|path| staged_names.get(&path).cloned().unwrap_or(path))
                .collect();
            let mut missing = expected.missing(folder, &found, archive)?;
            if !named {
                // Only files the tool was to write; those left out on purpose,
                // and named streams, are not.
                missing.retain(|entry| {
                    !entry.symlink
                        && !own_links.contains_key(entry.path.as_path())
                        && !incomplete.contains(entry.path.as_path())
                        && !apart.iter().any(|&index| entries[index].path == entry.path)
                });
                not_renamed(&mut missing, &expected, folder, &found);
            }
            for entry in missing {
                if selected_path(selected, &entry.path) {
                    conflicts.not_extracted(&target.join(&entry.path));
                }
            }
            Ok((pass, folder, (folding || pass.only).then_some(expected)))
        })
        .collect::<Result<Vec<_>, VfsError>>()?;
    let made_folders = entries.iter().zip(&decided.fates).filter(|(entry, fate)| {
        entry.dir
            && selected_path(selected, &entry.path)
            && match fate {
                Fate::Rescued => seven_zip.is_some(),
                Fate::Tool => passes[0].only,
                Fate::Made | Fate::LeftOut => false,
            }
    });
    let made_folders = made_folders.map(|(entry, _)| entry);
    fs::create_dir_all(target).map_err(|error| io_error(target, error))?;
    // Folders the tool was not asked for, as they are beneath a left out link
    // (or in its place). Their mode is not in the listing.
    for entry in made_folders {
        let Some(destination) = conflicts.place(target, &entry.path, archive, ctx, skipped)? else {
            continue;
        };
        if conflicts.parent(target, &destination)? {
            let stored = Stored {
                mode: 0o755,
                times: entry.modified.into(),
            };
            conflicts.directory(&destination, Some(stored))?;
        }
    }
    let mut progress = (0_u64, 0_u64);
    for (pass, folder, expected) in &staged_passes {
        let staged = StagedFiles::scan(folder, &ctx.cancel)?;
        for result in walkdir::WalkDir::new(folder)
            .follow_links(false)
            .min_depth(1)
        {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            ctx.wait_if_paused();
            let entry = result.map_err(|error| {
                error.io_error().map_or(VfsError::Unsupported, |io| {
                    io_error(
                        error.path().unwrap_or(folder),
                        io::Error::other(io.to_string()),
                    )
                })
            })?;
            let relative = entry.path().strip_prefix(folder).map_err(|_| {
                invalid(entry.path(), "external backend escaped its staging folder")
            })?;
            // A name the tool listed as stored bytes is unpacked under its decoded
            // name; any other name that is not UTF-8 was not listed and is never
            // written under a name the browser does not show.
            let relative = if let Some(decoded) = staged_names.get(relative) {
                decoded.clone()
            } else {
                let Some(relative) = relative.to_str() else {
                    return Err(invalid(archive, "unsafe archive member name"));
                };
                external_member(&slashed(relative), archive)?
            };
            // A folder or file the file system kept under another spelling goes
            // where it was listed; a file of another pass is not taken here.
            if pass.only && entry.file_type().is_dir() {
                // Folders are not asked for by name; here they only hold the files.
                continue;
            }
            let relative = match expected {
                None => relative,
                Some(expected) => match expected.listed(&relative) {
                    Some(entry) => entry.path.clone(),
                    None if pass.only => continue,
                    None => relative,
                },
            };
            // Whatever the tool left in the place of a link is not taken, but
            // for a folder in that of a link that is not made.
            let in_place_of_link = match own_links.get(relative.as_path()) {
                Some(Fate::LeftOut) => !entry.file_type().is_dir(),
                Some(_) => true,
                None => false,
            };
            if !selected_path(selected, &relative)
                || in_place_of_link
                || incomplete.contains(relative.as_path())
            {
                continue;
            }
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|error| io_error(entry.path(), error))?;
            if metadata.file_type().is_symlink() {
                // One the listing did not show as a link.
                let stored =
                    fs::read_link(entry.path()).map_err(|error| io_error(entry.path(), error))?;
                match link_target(&relative, stored.as_os_str().as_encoded_bytes()) {
                    Ok(target) => links.push(PendingLink {
                        member: relative,
                        target,
                        modified: metadata.modified().ok(),
                        earlier: Earlier::default(),
                    }),
                    Err(reason) => {
                        conflicts.links.add(&relative, reason);
                    }
                }
                continue;
            }
            let Some(destination) = conflicts.place(target, &relative, archive, ctx, skipped)?
            else {
                continue;
            };
            if !metadata.is_file() && !metadata.is_dir() {
                // A FIFO, device or socket the tool created in the staging
                // directory: never opened, never created in `target`.
                skipped.push(Location::local(&destination));
                continue;
            }
            if !conflicts.parent(target, &destination)? {
                continue;
            }
            let mode = file_mode(&metadata);
            let modified = metadata
                .modified()
                .ok()
                .filter(|_| !undated.contains(relative.as_path()));
            if metadata.is_dir() {
                let stored = Stored {
                    mode,
                    times: modified.into(),
                };
                conflicts.directory(&destination, Some(stored))?;
            } else {
                let Some(input) = staged.open(entry.path(), &metadata, archive)? else {
                    conflicts.links.add(&relative, target_unusable());
                    continue;
                };
                if let Some(&size) = declared.get(relative.as_path()) {
                    if metadata.len() > size {
                        return Err(larger_than_declared(archive));
                    }
                    // Cut short by a tool that did not say so: whatever is at
                    // the destination stays.
                    if metadata.len() < size {
                        conflicts.not_extracted_whole(&destination);
                        continue;
                    }
                }
                let id = FileId::of_file(&input).map_err(|error| io_error(entry.path(), error))?;
                if copied.insert(id) {
                    copied_total = copied_total.saturating_add(metadata.len());
                    if copied_total > staged_total {
                        return Err(larger_than_declared(archive));
                    }
                }
                extract_regular(
                    input,
                    metadata.len(),
                    &destination,
                    target,
                    archive,
                    &relative,
                    mode,
                    modified,
                    conflicts,
                    ctx,
                    &mut progress,
                    skipped,
                )?;
            }
        }
    }
    if folding {
        // Of folders that differ only in case, the staging folder kept one.
        for entry in to_unpack().filter(|entry| entry.dir) {
            // What is left out was reported when its members were met.
            let Some(destination) =
                conflicts.place(target, &entry.path, archive, ctx, &mut Vec::new())?
            else {
                continue;
            };
            if selected_path(selected, &entry.path)
                && fs::symlink_metadata(&destination).is_err()
                && conflicts.parent(target, &destination)?
            {
                conflicts.directory(&destination, None)?;
            }
        }
    }
    let mut placed = PlacedLinks::default();
    for link in links {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let Some(destination) = conflicts.place(target, &link.member, archive, ctx, skipped)?
        else {
            continue;
        };
        if !conflicts.parent(target, &destination)? {
            continue;
        }
        let Some(destination) = conflicts.destination(
            &destination,
            &Member {
                archive,
                path: &link.member,
                size: None,
                modified: link.modified,
            },
            ctx,
            skipped,
        )?
        else {
            continue;
        };
        if !destination.free
            && fs::symlink_metadata(&*destination).is_ok_and(|metadata| metadata.is_dir())
        {
            return Err(invalid(
                &destination,
                "cannot overwrite a folder with a symlink",
            ));
        }
        // The archive need not list the link's folders as entries of their own.
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        if !placed.place(
            target,
            &link.target,
            &destination,
            link.modified,
            &mut conflicts.errors,
        )? {
            continue;
        }
        advance_file(ctx, &destination);
    }
    placed.settle(target, ctx)?;
    conflicts.finish_folders()?;
    Ok(Extracted::Written(progress.1, progress.0))
}

/// Takes out of `missing` what the tool wrote under another name (it changes
/// those the file system refuses): for each file in `folder` that no member
/// accounts for, one missing member of its size.
fn not_renamed(
    missing: &mut Vec<&ExternalEntry>,
    expected: &Staged<'_>,
    folder: &Path,
    found: &[PathBuf],
) {
    if missing.is_empty() {
        return;
    }
    for path in found.iter().filter(|path| expected.listed(path).is_none()) {
        let Ok(metadata) = fs::symlink_metadata(folder.join(path)) else {
            continue;
        };
        if metadata.is_file()
            && let Some(at) = missing
                .iter()
                .position(|entry| entry.size == metadata.len())
        {
            missing.remove(at);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn a_failed_tool_is_reported_without_doubled_words() {
        let status = std::process::ExitStatus::from_raw(2 << 8);
        let error = external_failure_text("7z", status, false, b"", Path::new("/a.7z"));
        assert!(
            error.to_string().ends_with("7z failed (exit status: 2)"),
            "{error}"
        );
    }
}
