//! 7z archives through the external 7-Zip tool (see [`super::tool`]).
use std::any::Any;
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::code_page::CodePage;
use crate::config::ArchivesConfig;
use crate::n_;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::vfs::CancelToken;
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};
use crate::{Password, VfsError};

use super::tool::{
    self, ArchiveTool, Listed, MemberStream, ToolError, ToolKind, ToolStream, ToolText,
};
use super::tool_pass::{PassFile, ToolPasses};
use super::{
    ArchiveAccess, ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
    archive_traits, keys, property_descriptors,
};

/// The signature every 7z archive starts with.
pub const SEVEN_ZIP_MAGIC: &[u8] = b"7z\xBC\xAF\x27\x1C";
/// The 7-Zip programs that can read 7z archives, best first.
pub const SEVEN_ZIP_TOOLS: &[(&str, ToolKind)] = &[
    ("7zz", ToolKind::SevenZip),
    ("7z", ToolKind::SevenZip),
    ("7za", ToolKind::SevenZip),
];
/// Shown when no 7-Zip program can be found.
pub const NO_TOOL_MESSAGE: &str = n_!("7z browsing needs 7-Zip installed (7zz, 7z or 7za)");
/// Shown when no 7-Zip program can be found for a spanned ZIP archive.
pub const SPANNED_NO_TOOL_MESSAGE: &str =
    n_!("multipart ZIP archives need 7-Zip installed (7zz, 7z or 7za)");

const TEXT: ToolText = ToolText { name: "7-Zip" };

/// 7z archives (`archive/7z`), recognised by their signature (also after the
/// program of a self-extracting archive, [`super::sfx`]) and listed and read by
/// the external 7-Zip (`7zz`, `7z` or `7za`; no 7z decoder is linked in). Only local
/// files can be opened (the tool needs a path). Volumes (`name.7z.001`, `.002`, …)
/// are opened through the first one, which 7-Zip joins with the others
/// ([`super::volumes`]).
///
/// The tool always gets `-t7z` (it never guesses another format; for volumes
/// `-t7z.split`, a 7z archive in split volumes),
/// `TZ=UTC` (it prints times in the local zone), English messages and member names as
/// `-i!name` with wildcards off, so names starting with `-` or `@` are never switches
/// or list files. Without a password it gets `-p` (an empty password: an encrypted
/// archive fails at once instead of prompting) and standard input closed; encrypted
/// members, and archives with encrypted names, are read with the archive's password,
/// which goes to the tool's standard input only (see [`super::tool`]). An archive is
/// listed without a password first; only when its names are encrypted it is listed
/// again with the password. Names it reports are untrusted: control characters,
/// links, special files and anti-items are refused besides the checks of
/// [`IndexBuilder::add`].
///
/// Properties: `archive.method` and `archive.crc32` (also checked when a member is
/// read to its end), `archive.encrypted`, `unix.mode` when the archiver stored Unix
/// permissions (reported only, never applied), and `archive.compressed_size` only
/// where it is the member's own: 7-Zip reports the packed size of a solid block on its
/// first member, so the size is shown for members alone in their block (and empty
/// files). Modification times have 1 s resolution here.
#[derive(Clone, Debug, Default)]
pub struct SevenZipFormat {
    /// Where to look for the tools instead of `PATH`.
    search_path: Option<OsString>,
}

impl SevenZipFormat {
    /// Looks for the tools in `path` instead of `PATH` (tests simulate a missing tool).
    pub fn with_search_path(path: impl Into<OsString>) -> Self {
        Self {
            search_path: Some(path.into()),
        }
    }

    /// The installed 7-Zip programs this format would use, best first.
    pub fn tools(&self) -> Vec<ArchiveTool> {
        tool::detect_tools(SEVEN_ZIP_TOOLS, self.search_path.as_deref())
    }
}

/// Whether `name` is a numbered volume of a split 7z archive (`name.7z.001`).
pub(crate) fn is_split_volume(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, number)| {
        !number.is_empty()
            && number.bytes().all(|b| b.is_ascii_digit())
            && Path::new(stem)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("7z"))
    })
}

/// Listing output is bounded by the entry limit (a record with its longest name is
/// about 4.5 KiB), and never more than [`tool::MAX_LISTING_BYTES`].
fn listing_limit(config: &ArchivesConfig) -> u64 {
    (config.max_entries as u64)
        .saturating_add(1)
        .saturating_mul(8192)
        .min(tool::MAX_LISTING_BYTES)
}

/// The archive type 7-Zip gets for a 7z archive at `archive`: `-t7z.split`
/// for a volume (`name.7z.001`), else `-t7z` (also after a program).
fn seven_zip_type(archive: &Path) -> &'static str {
    let volume = archive
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_split_volume);
    if volume { "-t7z.split" } else { "-t7z" }
}

/// What reading a member needs: the tool that listed the archive and the
/// switches it was listed with (the archive type, and for ZIP archives the
/// code page of names), so the member is asked for by the same name.
struct ListedWith {
    tool: ArchiveTool,
    switches: Vec<String>,
    passes: ToolPasses,
}

fn listed_with(state: Option<&(dyn Any + Send + Sync)>) -> Option<&ListedWith> {
    state?.downcast_ref()
}

/// A pass over the archive ([`ArchiveFormat::start_pass`]). Of the formats, only
/// 7z keeps a CRC-32 of the plain data of encrypted files.
fn start_pass(
    state: Option<&(dyn Any + Send + Sync)>,
    files: &[&Member],
    encrypted: bool,
    cancel: &CancelToken,
) -> Option<Arc<dyn Any + Send + Sync>> {
    let passes = &listed_with(state)?.passes;
    if passes.encrypted() && !encrypted {
        return None;
    }
    let places = files.iter().map(|member| member.offset);
    Some(passes.start(places, cancel)?)
}

fn list(
    tool: &ArchiveTool,
    archive: &Path,
    switches: &[String],
    builder: &IndexBuilder<'_>,
    password: Option<&Password>,
) -> Result<Vec<Listed>, ToolError> {
    let extra: Vec<&str> = std::iter::once("-ba")
        .chain(switches.iter().map(String::as_str))
        .collect();
    let command = tool::utc_times(tool::seven_zip_list_command_for(
        &tool.path,
        archive,
        &extra,
        password.is_some(),
    ));
    let text = tool::read_listing_with_password(
        command,
        builder.cancel(),
        // 1 is a warning (for example data after the end of the archive).
        &[0, 1],
        TEXT,
        listing_limit(builder.config()),
        password,
    )?;
    tool::parse_slt_listing(&text, false)
}

/// Lists `archive` with the first tool that can, without a password; when its names
/// are encrypted, again with the builder's password (if there is one).
fn list_archive(
    tools: &[ArchiveTool],
    archive: &Path,
    switches: &[String],
    no_tool: &str,
    builder: &mut IndexBuilder<'_>,
) -> Result<(ArchiveTool, Vec<Listed>), VfsError> {
    let map = |builder: &IndexBuilder<'_>, error| match error {
        ToolError::Cancelled => VfsError::Cancelled,
        ToolError::NoTool => VfsError::ToolMissing(no_tool.to_owned()),
        ToolError::Encrypted => builder.password_error(),
        ToolError::Message(message) => builder.invalid(&message),
    };
    match tool::list_with_fallback(tools, |tool| list(tool, archive, switches, builder, None)) {
        Err(ToolError::Encrypted) => {
            let Some(password) = builder.password() else {
                return Err(builder.password_error());
            };
            let listed = tool::list_with_fallback(tools, |tool| {
                list(tool, archive, switches, builder, Some(password))
            })
            .map_err(|error| map(builder, error))?;
            builder.mark_password_used();
            Ok(listed)
        }
        result => result.map_err(|error| map(builder, error)),
    }
}

/// Lists the archive `path` with 7-Zip (`tools`, best first) with
/// `switches` (the archive type `-t7z`, `-tzip`, …, and others) into
/// `builder`.
fn index_with(
    tools: &[ArchiveTool],
    path: &Path,
    switches: Vec<String>,
    no_tool: &str,
    builder: &mut IndexBuilder<'_>,
) -> Result<(), VfsError> {
    if tools.is_empty() {
        return Err(VfsError::ToolMissing(no_tool.to_owned()));
    }
    let (tool, entries) = list_archive(tools, path, &switches, no_tool, builder)?;
    if entries.len() > builder.config().max_entries {
        return Err(builder.invalid(crate::n_!("archive entry limit exceeded")));
    }
    // Members sharing a solid block share its packed size.
    let mut per_block = HashMap::new();
    for item in &entries {
        if let Some(block) = item.block {
            *per_block.entry(block).or_insert(0_usize) += 1;
        }
    }
    // The tool reads a member by its stored name: two of one name could not
    // be told apart.
    builder.refuse_same_raw_names();
    let compressed = builder.archive_size();
    let mut files = Vec::new();
    for item in &entries {
        builder.check_cancelled()?;
        if item.name.chars().any(char::is_control) {
            return Err(builder.invalid(crate::n_!("unsafe archive path")));
        }
        if item.link {
            return Err(builder.invalid(crate::n_!("archive links are not supported")));
        }
        if item.special {
            return Err(builder.invalid(crate::n_!("special files in archives are not supported")));
        }
        let method = item.method.as_deref().map(|method| builder.intern(method));
        let member = if item.is_dir {
            Member {
                modified: item.modified,
                encrypted: Some(item.encrypted),
                mode: item.mode,
                ..Member::directory()
            }
        } else {
            let own_block = match item.block {
                Some(block) => per_block.get(&block) == Some(&1),
                None => item.size == 0,
            };
            Member {
                modified: item.modified,
                encrypted: Some(item.encrypted),
                stored_size: item.packed_size.filter(|_| own_block),
                method,
                crc32: item.crc32,
                mode: item.mode,
                raw_name: Some(Arc::from(item.name.as_bytes())),
                offset: files.len() as u64,
                ..Member::file(item.size)
            }
        };
        if !item.is_dir {
            files.push(PassFile {
                size: item.size,
                crc32: item.crc32,
                encrypted: item.encrypted,
            });
        }
        builder.add(item.name.as_bytes(), member, compressed)?;
    }
    let solid = per_block.values().any(|&members| members > 1);
    builder.set_state(Arc::new(ListedWith {
        tool,
        switches,
        passes: ToolPasses::new(files).solid(solid),
    }));
    Ok(())
}

/// Streams `member` of the archive `input` (a local path) with the tool that
/// listed it, with the switches it was listed with.
fn open_with(
    input: &ArchiveInput<'_>,
    no_tool: &str,
    member: &Member,
    context: &OpenContext<'_>,
) -> io::Result<Box<dyn Read + Send>> {
    let listed = listed_with(context.state);
    let (Some(path), Some(listed), Some(name)) = (
        input.local_path(),
        listed,
        member.raw_name.as_deref().and_then(tool::member_name_arg),
    ) else {
        return Err(io::Error::other(crate::i18n::gettext(no_tool)));
    };
    let switches: Vec<&str> = listed.switches.iter().map(String::as_str).collect();
    let failed = |error| match error {
        ToolError::Cancelled => io::Error::other(crate::i18n::gettext("archive read cancelled")),
        ToolError::NoTool => io::Error::other(crate::i18n::gettext(no_tool)),
        ToolError::Encrypted => context.password_error(context.password.is_some()),
        ToolError::Message(message) => io::Error::other(message),
    };
    let start = |command| {
        ToolStream::spawn_with_password(command, context.cancel, &[0], TEXT, context.password)
            .map_err(failed)
    };
    if let Some(pass) = listed.passes.find(context.cancel) {
        let from_pass = pass.open(member.offset, context.password, || {
            start(tool::seven_zip_print_command(
                &listed.tool.path,
                path,
                &switches,
                context.password.is_some(),
            ))
        })?;
        if let Some(reader) = from_pass {
            return Ok(Box::new(reader));
        }
    }
    let command = tool::utc_times(tool::seven_zip_member_command_for(
        &listed.tool.path,
        path,
        &name,
        &switches,
        context.password.is_some(),
    ));
    Ok(Box::new(MemberStream::new(start(command)?, member.size)))
}

impl ArchiveFormat for SevenZipFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/7z")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("7-Zip archive"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".7z"])
    }

    /// By the signature, also after the program of a self-extracting archive.
    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.magic.starts_with(SEVEN_ZIP_MAGIC)
            || matches!(probe.sfx, Some(super::sfx::Payload::SevenZip { .. }))
    }

    fn access(&self) -> ArchiveAccess {
        ArchiveAccess::LocalPath
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let Some(path) = input.local_path() else {
            return Err(builder.invalid(&self.nested_message()));
        };
        index_with(
            &self.tools(),
            path,
            vec![seven_zip_type(path).to_owned()],
            NO_TOOL_MESSAGE,
            builder,
        )
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        open_with(&input, NO_TOOL_MESSAGE, member, context)
    }

    fn gains_from_order(&self) -> bool {
        true
    }

    fn start_pass(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        _all: bool,
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        start_pass(state, files, true, cancel)
    }

    fn start_pass_in_any_order(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        let places = files.iter().map(|member| member.offset);
        Some(listed_with(state)?.passes.start_keeping(places, cancel)?)
    }

    fn traits(&self) -> FsTraits {
        let mut traits = archive_traits(PermissionModel::Posix, Duration::from_secs(1));
        traits.names.forbid_control_chars = true;
        traits
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            keys::COMPRESSED_SIZE,
            keys::METHOD,
            keys::CRC32,
            keys::ENCRYPTED,
            standard_keys::UNIX_MODE,
        ])
    }

    fn encrypted_message(&self, _: Option<&(dyn Any + Send + Sync)>) -> Option<Cow<'static, str>> {
        None
    }

    fn nested_message(&self) -> Cow<'static, str> {
        Cow::Borrowed(crate::n_!(
            "a 7z archive inside another archive must be unpacked first"
        ))
    }
}

/// The switches 7-Zip lists and reads a spanned ZIP archive with: `-tzip`
/// and the code page of names without the UTF-8 flag (`-mcp=852`), the one
/// lcmd's own ZIP reader uses. 7-Zip for Windows decodes names with it; 7-Zip
/// for Linux accepts it but passes such names on as stored.
pub(crate) fn spanned_zip_switches(code_page: CodePage) -> Vec<String> {
    vec!["-tzip".to_owned(), format!("-mcp={}", code_page.number())]
}

/// Spanned ZIP archives (`archive/zip-spanned`): `name.z01`, `name.z02`, …,
/// `name.zip` as `zip -s` and `WinZip` write them, opened through `name.zip`
/// ([`super::volumes::VolumeKind::ZipSpanned`]). The `zip` crate reads one
/// file only, so 7-Zip lists and reads them (`-tzip`; it finds the other
/// volumes itself), with everything [`SevenZipFormat`] does for 7z archives:
/// untrusted names checked, passwords on standard input only.
#[derive(Clone, Debug, Default)]
pub struct SpannedZipFormat {
    /// Where to look for the tools instead of `PATH`.
    search_path: Option<OsString>,
}

impl SpannedZipFormat {
    /// Looks for the tools in `path` instead of `PATH` (tests simulate a missing tool).
    pub fn with_search_path(path: impl Into<OsString>) -> Self {
        Self {
            search_path: Some(path.into()),
        }
    }
}

impl ArchiveFormat for SpannedZipFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/zip-spanned")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("Multipart ZIP archive"))
    }

    /// None: `name.zip` is a [`super::ZipFormat`] archive by name; only its
    /// volumes make it one of these.
    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.volumes == Some(super::volumes::VolumeKind::ZipSpanned)
    }

    fn access(&self) -> ArchiveAccess {
        ArchiveAccess::LocalPath
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let Some(path) = input.local_path() else {
            return Err(builder.invalid(&self.nested_message()));
        };
        let tools = tool::detect_tools(SEVEN_ZIP_TOOLS, self.search_path.as_deref());
        let switches = spanned_zip_switches(builder.config().zip_code_page());
        index_with(&tools, path, switches, SPANNED_NO_TOOL_MESSAGE, builder)
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        open_with(&input, SPANNED_NO_TOOL_MESSAGE, member, context)
    }

    fn gains_from_order(&self) -> bool {
        true
    }

    fn start_pass(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        _all: bool,
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        start_pass(state, files, false, cancel)
    }

    fn traits(&self) -> FsTraits {
        let mut traits = archive_traits(PermissionModel::Posix, Duration::from_secs(2));
        traits.names.forbid_control_chars = true;
        traits
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[
            keys::COMPRESSED_SIZE,
            keys::METHOD,
            keys::CRC32,
            keys::ENCRYPTED,
            standard_keys::UNIX_MODE,
        ])
    }

    fn encrypted_message(&self, _: Option<&(dyn Any + Send + Sync)>) -> Option<Cow<'static, str>> {
        None
    }

    fn nested_message(&self) -> Cow<'static, str> {
        Cow::Borrowed(crate::n_!(
            "a multipart ZIP archive inside another archive must be unpacked first"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_volumes_are_recognised_by_name() {
        assert!(is_split_volume("backup.7z.001"));
        assert!(is_split_volume("Backup.7Z.002"));
        assert!(!is_split_volume("backup.7z"));
        assert!(!is_split_volume(".7z.001"));
        assert!(!is_split_volume("backup.2024"));
        assert!(!is_split_volume("backup.7z.part"));
    }

    #[test]
    fn spanned_zip_archives_get_the_zip_code_page() {
        assert_eq!(spanned_zip_switches(CodePage::Cp852), ["-tzip", "-mcp=852"]);
        assert_eq!(spanned_zip_switches(CodePage::Cp437), ["-tzip", "-mcp=437"]);
    }

    #[test]
    fn volumes_get_the_split_archive_type() {
        assert_eq!(seven_zip_type(Path::new("/a/backup.7z.001")), "-t7z.split");
        assert_eq!(seven_zip_type(Path::new("/a/backup.7z")), "-t7z");
        assert_eq!(seven_zip_type(Path::new("/a/setup.exe")), "-t7z");
    }

    #[test]
    fn listing_limit_follows_the_entry_limit() {
        let config = ArchivesConfig {
            max_entries: 10,
            ..ArchivesConfig::default()
        };
        assert_eq!(listing_limit(&config), 11 * 8192);
        assert_eq!(
            listing_limit(&ArchivesConfig {
                max_entries: usize::MAX,
                ..ArchivesConfig::default()
            }),
            tool::MAX_LISTING_BYTES
        );
    }
}
