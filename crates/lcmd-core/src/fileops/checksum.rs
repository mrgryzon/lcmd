//! Checksums: streaming hashes of files read through the VFS, the text formats
//! of checksum files (`sha256sum` style and BSD style) and the jobs that create
//! and verify such files.
//!
//! Everything here is GTK-free. [`hash_reader`] and [`hash_location`] stream any
//! [`Vfs`] file (local, archive member, remote) with progress and cancellation;
//! later features (duplicate finder, split and join) build on them.
//!
//! # Checksum files
//!
//! [`parse`] reads the GNU coreutils format (`<hex>  <name>`, `*` instead of the
//! second space for binary mode, `\` in front of the line for an escaped name)
//! and the BSD format (`SHA256 (name) = <hex>`, also OpenSSL's
//! `SHA2-256(name)= <hex>`). Blank lines and `#` comments are skipped; CRLF line
//! ends are accepted. Names must be relative paths that stay inside the checksum
//! file's folder: an absolute name or one with a `..` component is reported as an
//! invalid line and never read, so a checksum file cannot make a verification
//! read elsewhere on the disk.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};

use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, JobProgress, Operation, Outcome, Plan};
use crate::policy::FsOperation;
use crate::vfs::{CancelToken, Vfs};
use crate::{Location, VfsError};

/// Largest checksum file that is read (a list of a few hundred thousand files).
pub const MAX_CHECKSUM_FILE_BYTES: u64 = 64 * 1024 * 1024;

const BUFFER: usize = 256 * 1024;

/// A hash algorithm. All come from audited `RustCrypto` crates (and `blake3`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Algorithm {
    #[default]
    Sha256,
    Sha1,
    Sha512,
    Md5,
    Blake3,
}

impl Algorithm {
    /// Every algorithm, in the order the create dialog lists them.
    pub const ALL: [Self; 5] = [
        Self::Sha256,
        Self::Sha512,
        Self::Sha1,
        Self::Md5,
        Self::Blake3,
    ];

    /// The name shown to the user.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA-256",
            Self::Sha1 => "SHA-1",
            Self::Sha512 => "SHA-512",
            Self::Md5 => "MD5",
            Self::Blake3 => "BLAKE3",
        }
    }

    /// The tag of the BSD format (`SHA256 (file) = ...`).
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA256",
            Self::Sha1 => "SHA1",
            Self::Sha512 => "SHA512",
            Self::Md5 => "MD5",
            Self::Blake3 => "BLAKE3",
        }
    }

    /// The file extension of checksum files (without the dot).
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha1 => "sha1",
            Self::Sha512 => "sha512",
            Self::Md5 => "md5",
            Self::Blake3 => "b3",
        }
    }

    /// Length of the digest in bytes.
    #[must_use]
    pub fn digest_bytes(self) -> usize {
        match self {
            Self::Sha256 | Self::Blake3 => 32,
            Self::Sha1 => 20,
            Self::Sha512 => 64,
            Self::Md5 => 16,
        }
    }

    /// Length of the hex digest in characters.
    #[must_use]
    pub fn hex_len(self) -> usize {
        self.digest_bytes() * 2
    }

    /// The algorithm a BSD tag names (case-insensitive; also `SHA2-256`, `SHA-256`).
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        let normalized: String = tag
            .chars()
            .filter(|character| !matches!(character, '-' | '_' | ' '))
            .map(|character| character.to_ascii_uppercase())
            .collect();
        Some(match normalized.as_str() {
            "SHA256" | "SHA2256" => Self::Sha256,
            "SHA1" => Self::Sha1,
            "SHA512" | "SHA2512" => Self::Sha512,
            "MD5" => Self::Md5,
            "BLAKE3" => Self::Blake3,
            _ => return None,
        })
    }

    /// The algorithm of a checksum file extension (`sha256`, `sha256sum`, ...).
    #[must_use]
    pub fn from_extension(extension: &str) -> Option<Self> {
        let lower = extension.to_ascii_lowercase();
        let base = lower.strip_suffix("sum").unwrap_or(&lower);
        Some(match base {
            "sha256" => Self::Sha256,
            "sha1" => Self::Sha1,
            "sha512" => Self::Sha512,
            "md5" => Self::Md5,
            "b3" | "blake3" => Self::Blake3,
            _ => return None,
        })
    }

    /// The algorithm a hex digest of `length` characters can only be, preferring
    /// `hint` where several fit (SHA-256 and BLAKE3 digests have the same length).
    fn from_hex_len(length: usize, hint: Option<Self>) -> Option<Self> {
        if let Some(hint) = hint
            && hint.hex_len() == length
        {
            return Some(hint);
        }
        Self::ALL
            .into_iter()
            .find(|algorithm| algorithm.hex_len() == length)
    }
}

/// An incremental hasher of one [`Algorithm`].
pub enum Hasher {
    Sha256(sha2::Sha256),
    Sha1(sha1::Sha1),
    Sha512(sha2::Sha512),
    Md5(md5::Md5),
    Blake3(Box<blake3::Hasher>),
}

impl Hasher {
    #[must_use]
    pub fn new(algorithm: Algorithm) -> Self {
        use sha2::Digest;
        match algorithm {
            Algorithm::Sha256 => Self::Sha256(sha2::Sha256::new()),
            Algorithm::Sha1 => Self::Sha1(sha1::Sha1::new()),
            Algorithm::Sha512 => Self::Sha512(sha2::Sha512::new()),
            Algorithm::Md5 => Self::Md5(md5::Md5::new()),
            Algorithm::Blake3 => Self::Blake3(Box::new(blake3::Hasher::new())),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        use sha2::Digest;
        match self {
            Self::Sha256(hasher) => hasher.update(data),
            Self::Sha1(hasher) => hasher.update(data),
            Self::Sha512(hasher) => hasher.update(data),
            Self::Md5(hasher) => hasher.update(data),
            Self::Blake3(hasher) => {
                hasher.update(data);
            }
        }
    }

    /// The digest as lowercase hex.
    #[must_use]
    pub fn finalize_hex(self) -> String {
        use sha2::Digest;
        match self {
            Self::Sha256(hasher) => hex(hasher.finalize().as_slice()),
            Self::Sha1(hasher) => hex(hasher.finalize().as_slice()),
            Self::Sha512(hasher) => hex(hasher.finalize().as_slice()),
            Self::Md5(hasher) => hex(hasher.finalize().as_slice()),
            Self::Blake3(hasher) => hex(hasher.finalize().as_bytes()),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// The hex digest of `data`.
#[must_use]
pub fn hash_bytes(algorithm: Algorithm, data: &[u8]) -> String {
    let mut hasher = Hasher::new(algorithm);
    hasher.update(data);
    hasher.finalize_hex()
}

/// Streams `reader` through `algorithm`. `progress` gets the number of bytes read
/// by each chunk; cancellation is checked between chunks.
pub fn hash_reader(
    reader: &mut dyn Read,
    algorithm: Algorithm,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(u64),
) -> Result<String, VfsError> {
    let mut hasher = Hasher::new(algorithm);
    let mut buffer = vec![0_u8; BUFFER];
    loop {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let count = match reader.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(VfsError::from_io(&"(stream)", error)),
        };
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        progress(count as u64);
    }
    Ok(hasher.finalize_hex())
}

/// Hashes the file at `location` read through `vfs` (archive members and remote
/// files included).
pub fn hash_location(
    vfs: &dyn Vfs,
    location: &Location,
    algorithm: Algorithm,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(u64),
) -> Result<String, VfsError> {
    let mut input = vfs.open_read_with_cancel(location, cancel)?;
    hash_reader(&mut input, algorithm, cancel, progress).map_err(|error| match error {
        VfsError::Io { source, .. } => VfsError::from_io(&location.to_string(), source),
        VfsError::NotFound(_) => VfsError::NotFound(location.to_string()),
        VfsError::PermissionDenied(_) => VfsError::PermissionDenied(location.to_string()),
        other => other,
    })
}

// ----------------------------------------------------------------------------
// File names

const SUMS_NAMES: [&str; 6] = [
    "SHA256SUMS",
    "SHA512SUMS",
    "SHA1SUMS",
    "MD5SUMS",
    "B3SUMS",
    "BLAKE3SUMS",
];

/// The algorithm a checksum file name suggests: `*.sha256`, `*.sha256sum`,
/// `SHA256SUMS`, `SHA256SUMS.txt` and the same for SHA-1, SHA-512, MD5 and BLAKE3
/// (case-insensitive). `None`: not a checksum file name.
#[must_use]
pub fn algorithm_for_file_name(name: &str) -> Option<Algorithm> {
    let upper = name.to_ascii_uppercase();
    for sums in SUMS_NAMES {
        let Some(rest) = upper.strip_prefix(sums) else {
            continue;
        };
        // `SHA256SUMS`, `SHA256SUMS.txt`; not its detached signature.
        let signature = rest.eq_ignore_ascii_case(".asc") || rest.eq_ignore_ascii_case(".sig");
        if rest.is_empty() || (rest.starts_with('.') && rest.len() > 1 && !signature) {
            return Algorithm::from_tag(sums.trim_end_matches("SUMS"));
        }
    }
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Algorithm::from_extension(extension)
}

/// Whether `name` looks like a checksum file ([`algorithm_for_file_name`]).
#[must_use]
pub fn is_checksum_file_name(name: &str) -> bool {
    algorithm_for_file_name(name).is_some()
}

/// The default name of the checksum file for a folder: `<folder name>.<ext>`.
#[must_use]
pub fn default_file_name(folder_name: &str, algorithm: Algorithm) -> String {
    let stem = if folder_name.is_empty() || folder_name == "/" {
        "checksums"
    } else {
        folder_name
    };
    format!("{stem}.{}", algorithm.extension())
}

// ----------------------------------------------------------------------------
// Parsing and formatting

/// One listed file of a checksum file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChecksumEntry {
    /// 1-based line number in the checksum file.
    pub line: usize,
    pub algorithm: Algorithm,
    /// Lowercase hex digest.
    pub digest: String,
    /// The name as written (unescaped), e.g. `docs/read me.txt`.
    pub name: String,
    /// The path components of `name` below the checksum file's folder.
    pub components: Vec<String>,
    /// The line used the `*` binary marker (informational: every file is
    /// hashed byte for byte).
    pub binary: bool,
}

/// Why a line cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidReason {
    /// Neither the GNU nor the BSD format.
    Malformed,
    /// The digest is not hex or has a length no supported algorithm has.
    BadDigest,
    /// The name is absolute, has a `..` component or is otherwise not a path
    /// inside the checksum file's folder.
    UnsafePath,
    /// A backslash escape other than `\\`, `\n` and `\r`.
    BadEscape,
}

impl InvalidReason {
    /// A sentence fragment for the user, e.g. "not inside this folder".
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Malformed => gettext("not a checksum line"),
            Self::BadDigest => gettext("invalid digest"),
            Self::UnsafePath => gettext("name is not a path inside this folder"),
            Self::BadEscape => gettext("invalid escape in name"),
        }
    }
}

/// A line that is not a usable entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidLine {
    pub line: usize,
    pub reason: InvalidReason,
    /// The line, shortened for display.
    pub text: String,
}

/// The content of a checksum file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChecksumList {
    pub entries: Vec<ChecksumEntry>,
    pub invalid: Vec<InvalidLine>,
}

/// Splits `name` into the components of a relative path inside the folder:
/// `.` components are dropped, a name that is empty, absolute, has a `..`
/// component, a Windows drive prefix or a NUL is refused. (On Windows a
/// backslash separates components, so `\\x` is absolute there; on Unix it is
/// an ordinary name character.)
#[must_use]
pub fn safe_components(name: &str) -> Option<Vec<String>> {
    if name.is_empty() || name.contains('\0') || name.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() { None } else { Some(parts) }
}

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn shorten(text: &str) -> String {
    const LIMIT: usize = 120;
    if text.chars().count() <= LIMIT {
        text.to_owned()
    } else {
        let head: String = text.chars().take(LIMIT).collect();
        format!("{head}…")
    }
}

fn unescape(name: &str) -> Option<String> {
    let mut result = String::with_capacity(name.len());
    let mut characters = name.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match characters.next()? {
            '\\' => result.push('\\'),
            'n' => result.push('\n'),
            'r' => result.push('\r'),
            _ => return None,
        }
    }
    Some(result)
}

fn escape(name: &str) -> Option<String> {
    if !name.contains(['\\', '\n', '\r']) {
        return None;
    }
    let mut result = String::with_capacity(name.len() + 2);
    for character in name.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            other => result.push(other),
        }
    }
    Some(result)
}

/// `(algorithm, digest, name, binary)` of a GNU or BSD line, or why not.
type ParsedLine = (Algorithm, String, String, bool);

fn parse_bsd(line: &str) -> Option<Result<ParsedLine, InvalidReason>> {
    let open = line.find('(')?;
    let algorithm = Algorithm::from_tag(line[..open].trim())?;
    let rest = &line[open + 1..];
    let equals = rest.rfind('=')?;
    let digest = rest[equals + 1..].trim();
    let name = rest[..equals].trim_end().strip_suffix(')')?;
    if !is_hex(digest) || digest.len() != algorithm.hex_len() {
        return Some(Err(InvalidReason::BadDigest));
    }
    Some(Ok((
        algorithm,
        digest.to_ascii_lowercase(),
        name.to_owned(),
        false,
    )))
}

fn parse_gnu(line: &str, hint: Option<Algorithm>) -> Result<ParsedLine, InvalidReason> {
    let (escaped, line) = line
        .strip_prefix('\\')
        .map_or((false, line), |rest| (true, rest));
    let digest_end = line
        .bytes()
        .position(|byte| !byte.is_ascii_hexdigit())
        .unwrap_or(line.len());
    let (digest, rest) = line.split_at(digest_end);
    if digest.is_empty() {
        return Err(InvalidReason::Malformed);
    }
    let mut rest = rest.chars();
    if rest.next() != Some(' ') {
        return Err(InvalidReason::Malformed);
    }
    let binary = match rest.next() {
        Some(' ') => false,
        Some('*') => true,
        _ => return Err(InvalidReason::Malformed),
    };
    let name = rest.as_str();
    let algorithm = Algorithm::from_hex_len(digest.len(), hint).ok_or(InvalidReason::BadDigest)?;
    let name = if escaped {
        unescape(name).ok_or(InvalidReason::BadEscape)?
    } else {
        name.to_owned()
    };
    Ok((algorithm, digest.to_ascii_lowercase(), name, binary))
}

/// Parses the text of a checksum file. `hint` is the algorithm the file name
/// suggests ([`algorithm_for_file_name`]); it decides between SHA-256 and BLAKE3,
/// whose digests look alike.
#[must_use]
pub fn parse(text: &str, hint: Option<Algorithm>) -> ChecksumList {
    let mut list = ChecksumList::default();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (index, raw) in text.split('\n').enumerate() {
        let line_number = index + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let content = line.trim_start_matches([' ', '\t']);
        if content.trim().is_empty() || content.starts_with('#') {
            continue;
        }
        let parsed = parse_bsd(content).unwrap_or_else(|| parse_gnu(content, hint));
        let invalid = |reason| InvalidLine {
            line: line_number,
            reason,
            text: shorten(line),
        };
        match parsed {
            Ok((algorithm, digest, name, binary)) => match safe_components(&name) {
                Some(components) => list.entries.push(ChecksumEntry {
                    line: line_number,
                    algorithm,
                    digest,
                    name,
                    components,
                    binary,
                }),
                None => list.invalid.push(invalid(InvalidReason::UnsafePath)),
            },
            Err(reason) => list.invalid.push(invalid(reason)),
        }
    }
    list
}

/// One line of a GNU-style checksum file, with the line end: `<hex>  <name>`.
/// A name with a backslash or a line break is escaped as `sha256sum` does.
#[must_use]
pub fn format_line(digest: &str, name: &str) -> String {
    match escape(name) {
        Some(escaped) => format!("\\{digest}  {escaped}\n"),
        None => format!("{digest}  {name}\n"),
    }
}

// ----------------------------------------------------------------------------
// Locations

/// The location of `name` inside the folder `parent`.
pub(crate) fn child_location(parent: &Location, name: &OsStr) -> Option<Location> {
    match parent {
        Location::Local(path) => Some(Location::Local(path.join(name))),
        Location::Archive { container, inner } => Some(Location::Archive {
            container: container.clone(),
            inner: crate::location::ArchivePath(inner.0.join(name)),
        }),
        Location::Remote { .. } => crate::sync::remote_child_location(parent, name).ok(),
        Location::Virtual { .. } => None,
    }
}

fn join_components(base: &Location, components: &[String]) -> Option<Location> {
    let mut location = base.clone();
    for component in components {
        location = child_location(&location, OsStr::new(component))?;
    }
    Some(location)
}

pub(crate) fn file_name(location: &Location) -> String {
    let name: Option<OsString> = match location {
        Location::Local(path) => path.file_name().map(OsStr::to_os_string),
        Location::Archive { container, inner } => inner
            .0
            .file_name()
            .map(OsStr::to_os_string)
            .or_else(|| match &**container {
                Location::Local(path) => path.file_name().map(OsStr::to_os_string),
                _ => None,
            }),
        Location::Remote { uri } => uri
            .split(['?', '#'])
            .next()
            .and_then(|path| path.trim_end_matches('/').rsplit('/').next())
            .map(|segment| OsString::from(crate::vfs::branch::percent_decode(segment))),
        Location::Virtual { id } => Some(OsString::from(id)),
    };
    name.map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The display name of the last component of `location`.
#[must_use]
pub fn location_name(location: &Location) -> String {
    file_name(location)
}

// ----------------------------------------------------------------------------
// Creating

/// How [`CreateChecksums`] lays the checksums out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChecksumLayout {
    /// One checksum file `name` in the output folder listing every file.
    Single { name: String },
    /// A checksum file `<file>.<ext>` per file.
    PerFile,
}

/// A file to hash: where it is, its path below the base folder, its size.
#[derive(Clone, Debug)]
struct SourceFile {
    location: Location,
    components: Vec<String>,
    size: u64,
    /// Its permission bits ([`crate::split::source_mode`]).
    mode: Option<u32>,
}

/// Hashes files and writes checksum files (a job).
///
/// `sources` (files, or folders that are searched recursively) are named in the
/// checksum file relative to `base`, normally the folder that holds them. With
/// `output` equal to `base` the checksum files can be verified where they are.
/// In another folder they list the names relative to `base`; moving the checksum
/// file next to the files makes it verifiable.
///
/// A checksum file tells names and sums, so it is as private as the files it
/// lists: a local one gets no permission bits that one of them lacks.
pub struct CreateChecksums {
    pub sources: Vec<Location>,
    pub base: Location,
    pub output: Location,
    pub algorithm: Algorithm,
    pub layout: ChecksumLayout,
    files: Vec<SourceFile>,
}

impl CreateChecksums {
    #[must_use]
    pub fn new(
        sources: Vec<Location>,
        base: Location,
        output: Location,
        algorithm: Algorithm,
        layout: ChecksumLayout,
    ) -> Self {
        Self {
            sources,
            base,
            output,
            algorithm,
            layout,
            files: Vec::new(),
        }
    }

    fn collect(
        &mut self,
        ctx: &JobCtx,
        location: &Location,
        components: Vec<String>,
    ) -> Result<(), VfsError> {
        if ctx.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let vfs = ctx.registry.resolve(location);
        let entry = vfs.stat_with_cancel(location, &ctx.cancel)?;
        if entry.is_dir() {
            let mut children = Vec::new();
            vfs.read_dir(location, &ctx.cancel, &mut |entries| {
                children.extend(entries);
            })?;
            children.sort_by(|left, right| left.name.cmp(&right.name));
            for child in children {
                let mut inner = components.clone();
                inner.push(child.name.to_string_lossy().into_owned());
                self.collect(ctx, &child.location, inner)?;
            }
        } else {
            self.files.push(SourceFile {
                location: location.clone(),
                components,
                size: entry.size.unwrap_or(0),
                mode: crate::split::source_mode(location, &entry),
            });
        }
        Ok(())
    }

    /// Where the checksum file for `file` is written, and the name it lists.
    fn target_for(&self, file: &SourceFile) -> Option<(Location, String)> {
        match &self.layout {
            ChecksumLayout::Single { name } => Some((
                child_location(&self.output, OsStr::new(name))?,
                String::new(),
            )),
            ChecksumLayout::PerFile => {
                let name = file.components.last()?;
                let output = child_location(
                    &self.output,
                    OsStr::new(&format!("{name}.{}", self.algorithm.extension())),
                )?;
                Some((output, name.clone()))
            }
        }
    }
}

fn job_error(location: &Location, error: &VfsError) -> JobError {
    JobError {
        location: location.clone(),
        message: FailureText::of(error),
    }
}

impl Operation for CreateChecksums {
    fn kind(&self) -> JobKind {
        JobKind::Checksum
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.sources, Some(self.output.clone()))
    }

    fn locations(&self) -> Option<Vec<Location>> {
        let mut locations = self.sources.clone();
        locations.push(self.output.clone());
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::View, &self.sources, None)
            .map_err(VfsError::Denied)?;
        ctx.registry
            .check(FsOperation::CreateFile, &[], Some(&self.output))
            .map_err(VfsError::Denied)?;
        if let ChecksumLayout::Single { name } = &self.layout
            && safe_components(name).is_none_or(|parts| parts.len() != 1)
        {
            return Err(VfsError::Io {
                location: name.clone(),
                source: std::io::Error::other(gettext("invalid file name")),
            });
        }
        self.files.clear();
        for source in self.sources.clone() {
            let name = file_name(&source);
            self.collect(ctx, &source, vec![name])?;
        }
        // The checksum file never lists itself.
        if let ChecksumLayout::Single { name } = &self.layout
            && let Some(output) = child_location(&self.output, OsStr::new(name))
        {
            self.files.retain(|file| file.location != output);
        }
        Ok(Plan {
            files: self.files.len() as u64,
            bytes: self.files.iter().map(|file| file.size).sum(),
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let files_total = self.files.len() as u64;
        let total: u64 = self.files.iter().map(|file| file.size).sum();
        let mut done_bytes = 0_u64;
        let mut errors = Vec::new();
        let mut content = String::new();
        let mut written = std::collections::HashSet::new();
        let mut hashed = 0_u64;
        // What every listed file allows.
        let mut mode = None;
        for (index, file) in self.files.clone().iter().enumerate() {
            if ctx.is_cancelled() {
                return Outcome::Cancelled;
            }
            ctx.wait_if_paused();
            ctx.set_progress(JobProgress {
                current: Some(file.location.clone()),
                current_bytes_total: file.size,
                current_bytes_done: 0,
                files_done: index as u64,
                files_total,
                bytes_done: done_bytes,
                bytes_total: total,
                ..JobProgress::default()
            });
            let vfs = ctx.registry.resolve(&file.location);
            let mut current = 0_u64;
            let result = hash_location(
                &*vfs,
                &file.location,
                self.algorithm,
                &ctx.cancel,
                &mut |count| {
                    current += count;
                    let mut progress = ctx.progress();
                    progress.bytes_done = done_bytes + current;
                    progress.current_bytes_done = current;
                    ctx.set_progress(progress);
                    ctx.wait_if_paused();
                },
            );
            done_bytes += file.size.max(current);
            let digest = match result {
                Ok(digest) => digest,
                Err(VfsError::Cancelled) => return Outcome::Cancelled,
                Err(error) => {
                    errors.push(job_error(&file.location, &error));
                    continue;
                }
            };
            hashed += 1;
            mode = crate::split::narrower(mode, file.mode);
            let Some((target, listed)) = self.target_for(file) else {
                errors.push(job_error(&file.location, &VfsError::Unsupported));
                continue;
            };
            match self.layout {
                ChecksumLayout::Single { .. } => {
                    content.push_str(&format_line(&digest, &file.components.join("/")));
                }
                ChecksumLayout::PerFile => {
                    if !written.insert(target.clone()) {
                        errors.push(JobError {
                            location: target,
                            message: gettext("two files would get the same checksum file").into(),
                        });
                        continue;
                    }
                    let text = format_line(&digest, &listed);
                    if let Err(error) =
                        crate::split::write_text(ctx, &target, &text, true, file.mode)
                    {
                        errors.push(job_error(&target, &error));
                    }
                }
            }
        }
        if let ChecksumLayout::Single { name } = &self.layout {
            if hashed == 0 {
                return if errors.is_empty() {
                    Outcome::NoMatches
                } else {
                    Outcome::from_results(errors, Vec::new())
                };
            }
            let Some(target) = child_location(&self.output, OsStr::new(name)) else {
                return Outcome::Failed(VfsError::Unsupported.to_string().into());
            };
            if ctx.is_cancelled() {
                return Outcome::Cancelled;
            }
            if let Err(error) = crate::split::write_text(ctx, &target, &content, true, mode) {
                return Outcome::Failed(FailureText::of(&error));
            }
        }
        ctx.set_progress(JobProgress {
            files_done: files_total,
            files_total,
            bytes_done: total,
            bytes_total: total,
            ..JobProgress::default()
        });
        Outcome::from_results(errors, Vec::new())
    }
}

// ----------------------------------------------------------------------------
// Verifying

/// What verification found for one listed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyStatus {
    Ok,
    /// The content differs from the listed digest.
    Failed {
        expected: String,
        actual: String,
    },
    /// The listed file does not exist.
    Missing,
    /// The listed file is not a regular file (a folder).
    NotAFile,
    /// The file or the checksum file could not be read.
    Unreadable(String),
    /// The line is not usable ([`InvalidReason`]); nothing was read.
    Invalid(InvalidReason),
}

impl VerifyStatus {
    #[must_use]
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// The result for one line of a checksum file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyItem {
    /// The checksum file this line is from.
    pub checksum_file: Location,
    /// 1-based line number (0 for a problem with the whole checksum file).
    pub line: usize,
    /// The name as listed (or the shortened line for an invalid one).
    pub name: String,
    /// The file that was checked, if the name was usable.
    pub location: Option<Location>,
    pub algorithm: Option<Algorithm>,
    pub status: VerifyStatus,
}

/// Counts of a [`VerifyReport`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerifyCounts {
    pub ok: usize,
    pub failed: usize,
    pub missing: usize,
    /// Unreadable, not a file, or an invalid line.
    pub problems: usize,
}

impl VerifyCounts {
    #[must_use]
    pub fn total(&self) -> usize {
        self.ok + self.failed + self.missing + self.problems
    }
}

/// The per-file results of a verification, filled while the job runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifyReport {
    pub items: Vec<VerifyItem>,
}

impl VerifyReport {
    #[must_use]
    pub fn counts(&self) -> VerifyCounts {
        let mut counts = VerifyCounts::default();
        for item in &self.items {
            match item.status {
                VerifyStatus::Ok => counts.ok += 1,
                VerifyStatus::Failed { .. } => counts.failed += 1,
                VerifyStatus::Missing => counts.missing += 1,
                VerifyStatus::NotAFile | VerifyStatus::Unreadable(_) | VerifyStatus::Invalid(_) => {
                    counts.problems += 1;
                }
            }
        }
        counts
    }

    /// Whether every line verified.
    #[must_use]
    pub fn all_ok(&self) -> bool {
        !self.items.is_empty() && self.items.iter().all(|item| item.status.is_ok())
    }

    /// The files whose content is wrong (failed), for marking.
    #[must_use]
    pub fn failed_locations(&self) -> Vec<Location> {
        self.items
            .iter()
            .filter(|item| matches!(item.status, VerifyStatus::Failed { .. }))
            .filter_map(|item| item.location.clone())
            .collect()
    }
}

/// A report the job fills and the UI reads when the job has finished.
pub type SharedReport = Arc<Mutex<VerifyReport>>;

struct Prepared {
    checksum_file: Location,
    folder: Location,
    list: Result<ChecksumList, String>,
}

/// Verifies the files listed in checksum files (a job).
pub struct VerifyChecksums {
    pub checksum_files: Vec<Location>,
    report: SharedReport,
    prepared: Vec<Prepared>,
}

impl VerifyChecksums {
    /// Returns the operation and the report it fills.
    #[must_use]
    pub fn new(checksum_files: Vec<Location>) -> (Self, SharedReport) {
        let report = SharedReport::default();
        (
            Self {
                checksum_files,
                report: report.clone(),
                prepared: Vec::new(),
            },
            report,
        )
    }

    fn push(&self, item: VerifyItem) {
        self.report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .push(item);
    }
}

fn read_checksum_file(
    vfs: &dyn Vfs,
    location: &Location,
    cancel: &CancelToken,
) -> Result<String, VfsError> {
    let mut input = vfs.open_read_with_cancel(location, cancel)?;
    let mut bytes = Vec::new();
    input
        .by_ref()
        .take(MAX_CHECKSUM_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
    if bytes.len() as u64 > MAX_CHECKSUM_FILE_BYTES {
        return Err(VfsError::Io {
            location: location.to_string(),
            source: std::io::Error::other(gettext("checksum file is too large")),
        });
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl Operation for VerifyChecksums {
    fn kind(&self) -> JobKind {
        JobKind::Checksum
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.checksum_files, None)
    }

    fn locations(&self) -> Option<Vec<Location>> {
        // Read only, but the listed files are below the checksum files' folders.
        let mut locations = Vec::new();
        for file in &self.checksum_files {
            locations.push(crate::parent_location(file).unwrap_or_else(|| file.clone()));
        }
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::View, &self.checksum_files, None)
            .map_err(VfsError::Denied)?;
        self.prepared.clear();
        let mut files = 0_u64;
        let mut bytes = 0_u64;
        for location in &self.checksum_files {
            if ctx.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let vfs = ctx.registry.resolve(location);
            let hint = algorithm_for_file_name(&file_name(location));
            let folder = crate::parent_location(location).unwrap_or_else(|| location.clone());
            let list = match read_checksum_file(&*vfs, location, &ctx.cancel) {
                Ok(text) => Ok(parse(&text, hint)),
                Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
                Err(error) => Err(error.to_string()),
            };
            if let Ok(list) = &list {
                files += list.entries.len() as u64;
                for entry in &list.entries {
                    if let Some(target) = join_components(&folder, &entry.components)
                        && let Ok(found) = ctx
                            .registry
                            .resolve(&target)
                            .stat_with_cancel(&target, &ctx.cancel)
                    {
                        bytes += found.size.unwrap_or(0);
                    }
                }
            }
            self.prepared.push(Prepared {
                checksum_file: location.clone(),
                folder,
                list,
            });
        }
        Ok(Plan { files, bytes })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let prepared = std::mem::take(&mut self.prepared);
        let files_total: u64 = prepared
            .iter()
            .filter_map(|item| item.list.as_ref().ok())
            .map(|list| list.entries.len() as u64)
            .sum();
        let mut files_done = 0_u64;
        let mut done_bytes = 0_u64;
        let total = ctx.progress().bytes_total;
        for item in prepared {
            let list = match item.list {
                Ok(list) => list,
                Err(message) => {
                    self.push(VerifyItem {
                        checksum_file: item.checksum_file.clone(),
                        line: 0,
                        name: file_name(&item.checksum_file),
                        location: Some(item.checksum_file),
                        algorithm: None,
                        status: VerifyStatus::Unreadable(message),
                    });
                    continue;
                }
            };
            if list.entries.is_empty() && list.invalid.is_empty() {
                self.push(VerifyItem {
                    checksum_file: item.checksum_file.clone(),
                    line: 0,
                    name: file_name(&item.checksum_file),
                    location: Some(item.checksum_file),
                    algorithm: None,
                    status: VerifyStatus::Invalid(InvalidReason::Malformed),
                });
                continue;
            }
            // Report in file order: invalid lines and entries by line number.
            let mut lines: BTreeMap<usize, Result<&ChecksumEntry, &InvalidLine>> = BTreeMap::new();
            for entry in &list.entries {
                lines.insert(entry.line, Ok(entry));
            }
            for invalid in &list.invalid {
                lines.insert(invalid.line, Err(invalid));
            }
            for (_, line) in lines {
                if ctx.is_cancelled() {
                    return Outcome::Cancelled;
                }
                ctx.wait_if_paused();
                let entry = match line {
                    Ok(entry) => entry,
                    Err(invalid) => {
                        self.push(VerifyItem {
                            checksum_file: item.checksum_file.clone(),
                            line: invalid.line,
                            name: invalid.text.clone(),
                            location: None,
                            algorithm: None,
                            status: VerifyStatus::Invalid(invalid.reason),
                        });
                        continue;
                    }
                };
                let target = join_components(&item.folder, &entry.components);
                let status = match &target {
                    None => VerifyStatus::Invalid(InvalidReason::UnsafePath),
                    Some(target) => {
                        ctx.set_progress(JobProgress {
                            current: Some(target.clone()),
                            files_done,
                            files_total,
                            bytes_done: done_bytes,
                            bytes_total: total,
                            ..JobProgress::default()
                        });
                        match verify_entry(ctx, target, entry, &mut done_bytes, total) {
                            Ok(status) => status,
                            Err(VfsError::Cancelled) => return Outcome::Cancelled,
                            Err(error) => VerifyStatus::Unreadable(error.to_string()),
                        }
                    }
                };
                files_done += 1;
                self.push(VerifyItem {
                    checksum_file: item.checksum_file.clone(),
                    line: entry.line,
                    name: entry.name.clone(),
                    location: target,
                    algorithm: Some(entry.algorithm),
                    status,
                });
            }
        }
        let report = self
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if report.all_ok() {
            return Outcome::Ok;
        }
        let errors = report
            .items
            .iter()
            .filter(|item| !item.status.is_ok())
            .map(|item| JobError {
                location: item
                    .location
                    .clone()
                    .unwrap_or_else(|| item.checksum_file.clone()),
                message: describe_status(item).into(),
            })
            .collect();
        Outcome::from_results(errors, Vec::new())
    }
}

fn verify_entry(
    ctx: &JobCtx,
    target: &Location,
    entry: &ChecksumEntry,
    done_bytes: &mut u64,
    total: u64,
) -> Result<VerifyStatus, VfsError> {
    let vfs = ctx.registry.resolve(target);
    let found = match vfs.stat_with_cancel(target, &ctx.cancel) {
        Ok(found) => found,
        Err(missing) if missing.is_not_found() => return Ok(VerifyStatus::Missing),
        Err(error) => return Err(error),
    };
    if found.is_dir() {
        return Ok(VerifyStatus::NotAFile);
    }
    let mut current = 0_u64;
    let result = hash_location(&*vfs, target, entry.algorithm, &ctx.cancel, &mut |count| {
        current += count;
        let mut progress = ctx.progress();
        progress.bytes_done = *done_bytes + current;
        progress.bytes_total = total;
        progress.current_bytes_done = current;
        progress.current_bytes_total = found.size.unwrap_or(0);
        ctx.set_progress(progress);
        ctx.wait_if_paused();
    });
    *done_bytes += found.size.unwrap_or(0).max(current);
    match result {
        Ok(actual) if actual == entry.digest => Ok(VerifyStatus::Ok),
        Ok(actual) => Ok(VerifyStatus::Failed {
            expected: entry.digest.clone(),
            actual,
        }),
        Err(missing) if missing.is_not_found() => Ok(VerifyStatus::Missing),
        Err(error) => Err(error),
    }
}

/// A one-line description of a result for lists and toasts ("report.txt: FAILED").
#[must_use]
pub fn describe_status(item: &VerifyItem) -> String {
    let name = &item.name;
    match &item.status {
        VerifyStatus::Ok => gettext("{name}: OK").fill(&[("name", name)]),
        VerifyStatus::Failed { .. } => {
            gettext("{name}: checksum does not match").fill(&[("name", name)])
        }
        VerifyStatus::Missing => gettext("{name}: file is missing").fill(&[("name", name)]),
        VerifyStatus::NotAFile => gettext("{name}: is a folder").fill(&[("name", name)]),
        VerifyStatus::Unreadable(error) => {
            gettext("{name}: cannot be read ({error})").fill(&[("name", name), ("error", error)])
        }
        VerifyStatus::Invalid(reason) => gettext("line {line}: {reason}")
            .fill(&[("line", &item.line), ("reason", &reason.describe())]),
    }
}

#[cfg(test)]
mod tests;
