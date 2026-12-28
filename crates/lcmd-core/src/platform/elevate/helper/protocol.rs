//! The messages between lcmd and the elevation helper, and how they are framed.
//!
//! A frame is two little-endian `u32` lengths, a JSON header of that many bytes
//! and a binary payload of that many bytes:
//!
//! ```text
//! [header length][payload length][header (JSON)][payload]
//! ```
//!
//! Both lengths are checked against [`MAX_HEADER`] and [`MAX_PAYLOAD`] before
//! anything is allocated, so a garbage or hostile length cannot make either side
//! reserve gigabytes. Only file data travels in the payload (a
//! [`Request::Write`] and a [`Response::Data`]); every other message has an
//! empty one, and a payload where none belongs is refused.
//!
//! The header of a request is a [`RequestFrame`] (an id chosen by the client and a
//! [`Request`]), of a response a [`ResponseFrame`] (the id of the request it
//! answers and a [`Response`]). A request gets exactly one final response;
//! [`Response::Entries`], [`Response::Progress`] and [`Response::Copied`] come
//! before it for listings, attribute changes and copies. Names and paths travel as [`WireName`] so names that are
//! not UTF-8 survive.
//!
//! The protocol is versioned ([`PROTOCOL_VERSION`], checked by the
//! [`Request::Hello`] handshake): lcmd and the helper come from the same build,
//! and any difference is refused rather than interpreted.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::entry::{Attrs, Entry, EntryKind};
use crate::perms::{AttributeStep, BitChange, PermissionChange, Recursion};
use crate::property::{Properties, PropertyKey, PropertyValue};
use crate::vfs::{
    CaseSensitivity, DirectoryModel, FsInfo, FsKind, FsTraits, HiddenModel, NameLength, NameRules,
    PathStyle, PermissionModel, ReadOnlyReason, VfsCaps, WINDOWS_RESERVED_NAMES,
};
use crate::{Location, VfsError};

/// The protocol version both sides must speak; bumped on every change of the
/// messages.
pub const PROTOCOL_VERSION: u32 = 9;

/// The largest JSON header of a frame (a listing batch of long names fits easily).
pub const MAX_HEADER: usize = 4 * 1024 * 1024;
/// The largest payload of a frame.
pub const MAX_PAYLOAD: usize = 4 * 1024 * 1024;
/// The most bytes one [`Request::Read`] may ask for (and one
/// [`Request::Write`] carry).
pub const MAX_CHUNK: usize = 1024 * 1024;
/// The longest path the helper accepts, in bytes.
pub const MAX_PATH_BYTES: usize = 64 * 1024;
/// The most paths one attribute change may name.
pub const MAX_PATHS: usize = 100_000;
/// Entries per [`Response::Entries`] message.
pub const ENTRIES_PER_MESSAGE: usize = 100;
/// The least time between two [`Response::Copied`] reports of one copy.
pub const COPY_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Why a frame could not be read.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The stream failed or ended inside a frame.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// A length is larger than allowed: the stream cannot be trusted any more.
    #[error("frame too large: {header} + {payload} bytes")]
    TooLarge { header: usize, payload: usize },
}

/// Writes one frame (and flushes, so the other side sees it at once).
///
/// # Errors
///
/// The stream's errors; [`io::ErrorKind::InvalidInput`] when a part is larger than
/// allowed.
pub fn write_frame(writer: &mut dyn Write, header: &[u8], payload: &[u8]) -> io::Result<()> {
    if header.len() > MAX_HEADER || payload.len() > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame too large",
        ));
    }
    let mut prefix = [0u8; 8];
    // Both lengths fit: checked above against limits far below `u32::MAX`.
    prefix[..4].copy_from_slice(
        &u32::try_from(header.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    prefix[4..].copy_from_slice(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    writer.write_all(&prefix)?;
    writer.write_all(header)?;
    writer.write_all(payload)?;
    writer.flush()
}

/// A frame as read: the header and the payload.
pub type Frame = (Vec<u8>, Vec<u8>);

/// Reads one frame: the header and the payload. `Ok(None)` when the stream ends
/// cleanly between frames.
///
/// # Errors
///
/// [`FrameError::TooLarge`] for a length over the limits (nothing is read past the
/// lengths); [`FrameError::Io`] when the stream fails or ends inside a frame.
pub fn read_frame(reader: &mut dyn Read) -> Result<Option<Frame>, FrameError> {
    let mut prefix = [0u8; 8];
    let mut filled = 0;
    while filled < prefix.len() {
        match reader.read(&mut prefix[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    let length = |bytes: &[u8]| {
        let mut word = [0u8; 4];
        word.copy_from_slice(bytes);
        usize::try_from(u32::from_le_bytes(word)).unwrap_or(usize::MAX)
    };
    let header_len = length(&prefix[..4]);
    let payload_len = length(&prefix[4..]);
    if header_len > MAX_HEADER || payload_len > MAX_PAYLOAD {
        return Err(FrameError::TooLarge {
            header: header_len,
            payload: payload_len,
        });
    }
    let mut header = vec![0u8; header_len];
    reader.read_exact(&mut header)?;
    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload)?;
    Ok(Some((header, payload)))
}

/// A request as sent: the client's id for it and what it asks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub id: u64,
    pub request: Request,
}

/// A response as sent: the id of the request it answers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub id: u64,
    pub response: Response,
}

/// Only the id of a frame, to answer a request that cannot be decoded.
#[derive(Deserialize)]
pub(super) struct IdOnly {
    pub id: u64,
}

/// What lcmd asks the helper. Every request is one file-system operation on
/// absolute local paths (or on a handle the helper gave out); there is no request
/// that runs a program or reads anything but the named files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    /// The handshake; must be the first request. Answered by [`Response::Hello`].
    Hello { version: u32 },
    /// [`FsInfo`] of the file system at `path` ([`Response::Info`]).
    Info { path: WireName },
    /// Lists a folder: [`Response::Entries`] batches, then [`Response::Done`].
    ReadDir { path: WireName },
    /// Metadata of one entry, links not followed ([`Response::Entry`]).
    Stat { path: WireName },
    /// Opens a file for reading ([`Response::Handle`]).
    OpenRead { path: WireName },
    /// Reads at most `len` ([`MAX_CHUNK`]) bytes ([`Response::Data`]; empty at
    /// the end of the file).
    Read { handle: u64, len: u32 },
    /// Moves a read handle ([`Response::Position`]).
    Seek { handle: u64, to: WireSeek },
    /// Creates or truncates a file for writing ([`Response::Handle`]).
    OpenWrite { path: WireName },
    /// Creates a file for writing under a name that is free
    /// ([`Response::Handle`]). With `mode`, nobody whom these permission bits
    /// give no access can open it; the bits themselves are set when it is
    /// complete.
    OpenNew { path: WireName, mode: Option<u32> },
    /// Writes the payload to a write handle ([`Response::Done`]).
    Write { handle: u64 },
    /// Flushes a write handle ([`Response::Done`]).
    Flush { handle: u64 },
    /// Closes a handle, flushing a write handle first ([`Response::Done`]).
    Close { handle: u64 },
    /// Creates a folder and its missing parents.
    CreateDir { path: WireName },
    /// Creates a folder that is not there yet with no more permission bits
    /// than `mode` ([`crate::Vfs::create_new_dir`]).
    CreateNewDir { path: WireName, mode: Option<u32> },
    /// Creates an empty file; fails when the name is taken.
    CreateFile { path: WireName },
    /// Sets the modification time.
    SetModified { path: WireName, modified: WireTime },
    /// Removes a file or a (with `recursive`, non-empty) folder.
    Remove { path: WireName, recursive: bool },
    /// Removes a tree as a delete job does ([`crate::Vfs::remove_tree`]).
    RemoveTree { path: WireName, make_writable: bool },
    /// Renames or moves within one file system.
    Rename { from: WireName, to: WireName },
    /// [`Self::Rename`] that never replaces: "already exists" when anything is at
    /// `to` ([`crate::Vfs::rename_new`]).
    RenameNew { from: WireName, to: WireName },
    /// Creates a symbolic link at `path` storing `target` as given (it may be
    /// relative; not resolved or checked against anything but [`valid_target`]).
    CreateSymlink { path: WireName, target: WireName },
    /// Creates a hard link at `link` to the existing file `existing`.
    HardLink { existing: WireName, link: WireName },
    /// Sets the permission bits (`mode & 0o7777`).
    SetPermissions { path: WireName, mode: u32 },
    /// Sets the permission bits and the modification time (each when given) of
    /// the entry itself, never through a link
    /// ([`crate::Vfs::set_entry_attributes`]).
    SetEntryAttributes {
        path: WireName,
        mode: Option<u32>,
        modified: Option<WireTime>,
    },
    /// Copies a regular file, replacing `to`; `native` allows the kernel copy
    /// (reflink, then `copy_file_range`). [`Response::Copied`] reports progress
    /// (at most [`COPY_PROGRESS_INTERVAL`] apart) before the final
    /// [`Response::Done`]. With `mode`, nobody whom these permission bits give
    /// no access can open the copy; the bits themselves are set by
    /// [`Request::SetPermissions`]. With `free`, nothing is replaced: "already
    /// exists" when anything is at `to` once the data is copied.
    CopyFile {
        from: WireName,
        to: WireName,
        native: bool,
        mode: Option<u32>,
        free: bool,
    },
    /// Gives the entry `path`, which the helper made since it started, to
    /// `owner`, and sets the permission bits `mode`; anything else is refused
    /// as [`WireError::Invalid`]. The set-ID bits of a file are left out unless
    /// it is a copy that has them of a file of the same user or group. Answered
    /// by [`Response::Given`].
    Give {
        path: WireName,
        owner: Given,
        mode: Option<u32>,
    },
    /// Writes the file systems that hold the entries `paths` (each entry and the
    /// folder it is in) to their disks, each once ([`Response::Done`]).
    MakeDurable { paths: Vec<WireName> },
    /// Whether something is mounted at `path` or inside, which [`Request::Remove`]
    /// would then refuse: [`WireError::Mounted`], else [`Response::Done`].
    FindMount { path: WireName },
    /// How many entries [`Request::ChangeAttributes`] would visit
    /// ([`Response::Count`]).
    CountAttributes {
        paths: Vec<WireName>,
        recursion: Recursion,
    },
    /// Changes permissions, owner, group or times ([`crate::perms::apply_native`]):
    /// [`Response::Progress`] per entry, then [`Response::Failures`].
    ChangeAttributes {
        paths: Vec<WireName>,
        files: WireChange,
        folders: WireChange,
        recursion: Recursion,
    },
    /// Cancels the request with id `target` if it still runs; no response of its
    /// own (the target answers [`WireError::Cancelled`]).
    Cancel { target: u64 },
}

impl Request {
    /// A short name for logs.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::Info { .. } => "info",
            Self::ReadDir { .. } => "read_dir",
            Self::Stat { .. } => "stat",
            Self::OpenRead { .. } => "open_read",
            Self::Read { .. } => "read",
            Self::Seek { .. } => "seek",
            Self::OpenWrite { .. } => "open_write",
            Self::OpenNew { .. } => "open_new",
            Self::Write { .. } => "write",
            Self::Flush { .. } => "flush",
            Self::Close { .. } => "close",
            Self::CreateDir { .. } => "create_dir",
            Self::CreateNewDir { .. } => "create_new_dir",
            Self::CreateFile { .. } => "create_file",
            Self::SetModified { .. } => "set_modified",
            Self::Remove { .. } => "remove",
            Self::RemoveTree { .. } => "remove_tree",
            Self::Rename { .. } => "rename",
            Self::RenameNew { .. } => "rename_new",
            Self::CreateSymlink { .. } => "create_symlink",
            Self::HardLink { .. } => "hard_link",
            Self::SetPermissions { .. } => "set_permissions",
            Self::SetEntryAttributes { .. } => "set_entry_attributes",
            Self::CopyFile { .. } => "copy_file",
            Self::Give { .. } => "give",
            Self::MakeDurable { .. } => "make_durable",
            Self::FindMount { .. } => "find_mount",
            Self::CountAttributes { .. } => "count_attributes",
            Self::ChangeAttributes { .. } => "change_attributes",
            Self::Cancel { .. } => "cancel",
        }
    }
}

/// A user and a group, by their numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
}

/// Whom [`Request::Give`] gives an entry to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Given {
    Owner(Owner),
    /// The owner that the copied file had when [`Request::CopyFile`] opened it.
    OfSource,
    /// Nobody: it stays with the helper's user, without set-ID bits.
    Helper,
}

/// What the helper answers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Response {
    /// The helper's protocol version and the capabilities of its local files.
    Hello {
        version: u32,
        caps: u32,
    },
    Info(WireFsInfo),
    /// Part of a listing (not final).
    Entries(Vec<WireEntry>),
    Entry(WireEntry),
    Handle(u64),
    /// File data, in the payload.
    Data,
    Position(u64),
    Count(u64),
    /// An attribute change finished one entry (not final).
    Progress(WireName),
    /// A copy has copied this many bytes of the file so far (not final).
    Copied(u64),
    /// The answer to [`Request::Give`]: why the file system refused the owner, if
    /// it did (the permission bits are set then too).
    Given(Option<WireIoError>),
    /// The attribute change ended; the entries it could not change.
    Failures(Vec<WireFailure>),
    /// The request succeeded and has nothing to report.
    Done,
    Error(WireError),
}

impl Response {
    /// Whether this is the last response to its request.
    #[must_use]
    pub fn is_final(&self) -> bool {
        !matches!(self, Self::Entries(_) | Self::Progress(_) | Self::Copied(_))
    }
}

/// Encodes a request frame.
///
/// # Errors
///
/// When the header cannot be serialized (never for these types).
pub fn encode<T: Serialize>(frame: &T) -> io::Result<Vec<u8>> {
    serde_json::to_vec(frame).map_err(io::Error::other)
}

/// Decodes a header.
///
/// # Errors
///
/// When `header` is not a valid message.
pub fn decode<'a, T: Deserialize<'a>>(header: &'a [u8]) -> Result<T, serde_json::Error> {
    serde_json::from_slice(header)
}

/// A name or a path that may not be valid Unicode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireName {
    /// Valid UTF-8 (nearly every name).
    #[serde(rename = "u")]
    Utf8(String),
    /// Other bytes of a Unix name, in base64.
    #[serde(rename = "b")]
    Bytes(String),
    /// A Windows name that is not valid UTF-16, as its code units.
    #[serde(rename = "w")]
    Wide(Vec<u16>),
}

impl WireName {
    #[must_use]
    pub fn new(name: &OsStr) -> Self {
        if let Some(text) = name.to_str() {
            return Self::Utf8(text.to_owned());
        }
        #[cfg(unix)]
        {
            use base64::Engine;
            use std::os::unix::ffi::OsStrExt;
            Self::Bytes(base64::engine::general_purpose::STANDARD.encode(name.as_bytes()))
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            Self::Wide(name.encode_wide().collect())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self::Utf8(name.to_string_lossy().into_owned())
        }
    }

    /// The name, `None` when it is not valid on this platform.
    #[must_use]
    pub fn to_os(&self) -> Option<OsString> {
        match self {
            Self::Utf8(text) => Some(OsString::from(text)),
            #[cfg(unix)]
            Self::Bytes(encoded) => {
                use base64::Engine;
                use std::os::unix::ffi::OsStringExt;
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .ok()
                    .map(OsString::from_vec)
            }
            #[cfg(windows)]
            Self::Wide(units) => {
                use std::os::windows::ffi::OsStringExt;
                Some(OsString::from_wide(units))
            }
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// The path, if it is one the helper accepts: absolute, without NUL bytes and
    /// at most [`MAX_PATH_BYTES`] long.
    #[must_use]
    pub fn to_path(&self) -> Option<PathBuf> {
        let os = self.to_os()?;
        let path = PathBuf::from(os);
        valid_path(&path).then_some(path)
    }
}

impl From<&Path> for WireName {
    fn from(path: &Path) -> Self {
        Self::new(path.as_os_str())
    }
}

/// Whether the helper accepts `target` as the text of a symbolic link: not
/// empty, no NUL byte, at most [`MAX_PATH_BYTES`] (it may be relative).
#[must_use]
pub fn valid_target(target: &Path) -> bool {
    let bytes = target.as_os_str().as_encoded_bytes();
    !bytes.is_empty() && bytes.len() <= MAX_PATH_BYTES && !bytes.contains(&0)
}

/// Whether the helper accepts `path`: absolute, no NUL byte, at most
/// [`MAX_PATH_BYTES`].
#[must_use]
pub fn valid_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    path.is_absolute() && bytes.len() <= MAX_PATH_BYTES && !bytes.contains(&0)
}

/// A point in time as seconds and nanoseconds since the Unix epoch (negative
/// seconds before it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTime {
    pub secs: i64,
    pub nanos: u32,
}

impl WireTime {
    #[must_use]
    pub fn new(time: SystemTime) -> Self {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Self {
                secs: i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
                nanos: after.subsec_nanos(),
            },
            Err(error) => {
                // Before the epoch: whole seconds down, nanoseconds up.
                let before = error.duration();
                let secs = i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
                match before.subsec_nanos() {
                    0 => Self {
                        secs: -secs,
                        nanos: 0,
                    },
                    nanos => Self {
                        secs: -secs - 1,
                        nanos: 1_000_000_000 - nanos,
                    },
                }
            }
        }
    }

    /// The time, `None` when out of range or not normalized.
    #[must_use]
    pub fn to_system(self) -> Option<SystemTime> {
        if self.nanos >= 1_000_000_000 {
            return None;
        }
        let base = if self.secs >= 0 {
            UNIX_EPOCH.checked_add(Duration::from_secs(self.secs.unsigned_abs()))?
        } else {
            UNIX_EPOCH.checked_sub(Duration::from_secs(self.secs.unsigned_abs()))?
        };
        base.checked_add(Duration::from_nanos(u64::from(self.nanos)))
    }
}

/// A seek target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireSeek {
    Start(u64),
    End(i64),
    Current(i64),
}

impl From<io::SeekFrom> for WireSeek {
    fn from(from: io::SeekFrom) -> Self {
        match from {
            io::SeekFrom::Start(offset) => Self::Start(offset),
            io::SeekFrom::End(offset) => Self::End(offset),
            io::SeekFrom::Current(offset) => Self::Current(offset),
        }
    }
}

impl From<WireSeek> for io::SeekFrom {
    fn from(to: WireSeek) -> Self {
        match to {
            WireSeek::Start(offset) => Self::Start(offset),
            WireSeek::End(offset) => Self::End(offset),
            WireSeek::Current(offset) => Self::Current(offset),
        }
    }
}

/// The kind of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireKind {
    File,
    Dir,
    Symlink {
        target: WireName,
        broken: bool,
        to_dir: bool,
    },
    Special,
}

/// A property value ([`PropertyValue`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireValue {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Size(u64),
    Time(WireTime),
    Text(String),
    Mode(u32),
    Attributes(u32),
}

impl WireValue {
    fn new(value: &PropertyValue) -> Self {
        match value {
            PropertyValue::Bool(value) => Self::Bool(*value),
            PropertyValue::Int(value) => Self::Int(*value),
            PropertyValue::UInt(value) => Self::UInt(*value),
            PropertyValue::Size(value) => Self::Size(*value),
            PropertyValue::Time(value) => Self::Time(WireTime::new(*value)),
            PropertyValue::Text(value) => Self::Text(value.to_string()),
            PropertyValue::Mode(value) => Self::Mode(*value),
            PropertyValue::Attributes(value) => Self::Attributes(*value),
        }
    }

    fn to_value(&self) -> Option<PropertyValue> {
        Some(match self {
            Self::Bool(value) => PropertyValue::Bool(*value),
            Self::Int(value) => PropertyValue::Int(*value),
            Self::UInt(value) => PropertyValue::UInt(*value),
            Self::Size(value) => PropertyValue::Size(*value),
            Self::Time(value) => PropertyValue::Time(value.to_system()?),
            Self::Text(value) => PropertyValue::text(value.as_str()),
            Self::Mode(value) => PropertyValue::Mode(*value),
            Self::Attributes(value) => PropertyValue::Attributes(*value),
        })
    }
}

/// An [`Entry`] without its location (the client knows it: the stat'ed path, or
/// the listed folder joined with the name).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEntry {
    pub name: WireName,
    pub kind: WireKind,
    pub size: Option<u64>,
    pub modified: Option<WireTime>,
    pub created: Option<WireTime>,
    pub unix_mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub readonly: bool,
    pub hidden: bool,
    pub windows_flags: u32,
    pub content_type: Option<String>,
    pub extra: Vec<(String, WireValue)>,
}

impl WireEntry {
    #[must_use]
    pub fn new(entry: &Entry) -> Self {
        Self {
            name: WireName::new(&entry.name),
            kind: match &entry.kind {
                EntryKind::File => WireKind::File,
                EntryKind::Dir => WireKind::Dir,
                EntryKind::Symlink {
                    target,
                    broken,
                    to_dir,
                } => WireKind::Symlink {
                    target: WireName::new(target),
                    broken: *broken,
                    to_dir: *to_dir,
                },
                EntryKind::Special => WireKind::Special,
            },
            size: entry.size,
            modified: entry.modified.map(WireTime::new),
            created: entry.created.map(WireTime::new),
            unix_mode: entry.attrs.unix_mode,
            uid: entry.attrs.uid,
            gid: entry.attrs.gid,
            readonly: entry.attrs.readonly,
            hidden: entry.attrs.hidden,
            windows_flags: entry.attrs.windows_flags,
            content_type: entry.content_type.clone(),
            extra: entry
                .extra
                .iter()
                .map(|(key, value)| (key.as_str().to_owned(), WireValue::new(value)))
                .collect(),
        }
    }

    /// The entry at `location`; `None` when a name or time is not valid here.
    #[must_use]
    pub fn into_entry(self, location: Location) -> Option<Entry> {
        let kind = match self.kind {
            WireKind::File => EntryKind::File,
            WireKind::Dir => EntryKind::Dir,
            WireKind::Symlink {
                target,
                broken,
                to_dir,
            } => EntryKind::Symlink {
                target: target.to_os()?,
                broken,
                to_dir,
            },
            WireKind::Special => EntryKind::Special,
        };
        let time = |time: Option<WireTime>| match time {
            Some(time) => time.to_system().map(Some),
            None => Some(None),
        };
        let extra = self
            .extra
            .iter()
            .map(|(key, value)| Some((PropertyKey::new(key.clone()), value.to_value()?)))
            .collect::<Option<Vec<_>>>()?;
        Some(Entry {
            name: self.name.to_os()?,
            location,
            kind,
            size: self.size,
            modified: time(self.modified)?,
            created: time(self.created)?,
            attrs: Attrs {
                unix_mode: self.unix_mode,
                uid: self.uid,
                gid: self.gid,
                readonly: self.readonly,
                hidden: self.hidden,
                windows_flags: self.windows_flags,
            },
            content_type: self.content_type,
            extra: extra.into_iter().collect::<Properties>(),
        })
    }
}

/// Why a location cannot be modified ([`ReadOnlyReason`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireReadOnly {
    Format,
    Mount,
    Permission,
    Backend,
    Nested,
    NeedsCheck,
}

/// The [`FsInfo`] of a local path. The kind is always [`FsKind::LOCAL`] and the
/// declared properties are those of [`crate::LocalVfs`], so they do not travel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFsInfo {
    pub label: String,
    pub caps: u32,
    pub case: CaseSensitivity,
    pub path_style: PathStyle,
    pub max_name_length: Option<NameLength>,
    pub forbidden_chars: String,
    pub forbid_control_chars: bool,
    /// The Windows device names are reserved (the only list there is).
    pub windows_reserved_names: bool,
    pub forbid_trailing_dot_or_space: bool,
    pub directories: DirectoryModel,
    pub hidden: HiddenModel,
    pub permissions: PermissionModel,
    pub mtime_resolution_nanos: u64,
    pub max_file_size: Option<u64>,
    pub read_only: Option<WireReadOnly>,
}

impl WireFsInfo {
    #[must_use]
    pub fn new(info: &FsInfo) -> Self {
        let traits = &info.traits;
        Self {
            label: info.label.to_string(),
            caps: info.caps.bits(),
            case: traits.case,
            path_style: traits.path_style,
            max_name_length: traits.names.max_length,
            forbidden_chars: traits.names.forbidden_chars.to_string(),
            forbid_control_chars: traits.names.forbid_control_chars,
            windows_reserved_names: !traits.names.reserved_names.is_empty(),
            forbid_trailing_dot_or_space: traits.names.forbid_trailing_dot_or_space,
            directories: traits.directories,
            hidden: traits.hidden,
            permissions: traits.permissions,
            mtime_resolution_nanos: u64::try_from(traits.mtime_resolution.as_nanos())
                .unwrap_or(u64::MAX),
            max_file_size: traits.max_file_size,
            read_only: info.read_only.map(|reason| match reason {
                ReadOnlyReason::Format => WireReadOnly::Format,
                ReadOnlyReason::Mount => WireReadOnly::Mount,
                ReadOnlyReason::Permission => WireReadOnly::Permission,
                ReadOnlyReason::Nested => WireReadOnly::Nested,
                ReadOnlyReason::NeedsCheck => WireReadOnly::NeedsCheck,
                ReadOnlyReason::Backend | ReadOnlyReason::Image(_) => WireReadOnly::Backend,
            }),
        }
    }

    /// The info, with capabilities limited to `allowed`.
    #[must_use]
    pub fn into_info(self, allowed: VfsCaps) -> FsInfo {
        let label = if self.label.is_empty() {
            crate::n_!("Local file system").to_owned()
        } else {
            self.label
        };
        FsInfo {
            kind: FsKind::LOCAL,
            label: label.into(),
            caps: VfsCaps::from_bits_truncate(self.caps) & allowed,
            traits: FsTraits {
                case: self.case,
                path_style: self.path_style,
                names: NameRules {
                    max_length: self.max_name_length,
                    forbidden_chars: self.forbidden_chars.into(),
                    forbid_control_chars: self.forbid_control_chars,
                    reserved_names: if self.windows_reserved_names {
                        WINDOWS_RESERVED_NAMES.into()
                    } else {
                        (&[] as &[&str]).into()
                    },
                    forbid_trailing_dot_or_space: self.forbid_trailing_dot_or_space,
                },
                directories: self.directories,
                hidden: self.hidden,
                permissions: self.permissions,
                mtime_resolution: Duration::from_nanos(self.mtime_resolution_nanos),
                max_file_size: self.max_file_size,
            },
            properties: crate::vfs::local::local_properties(),
            read_only: self.read_only.map(|reason| match reason {
                WireReadOnly::Format => ReadOnlyReason::Format,
                WireReadOnly::Mount => ReadOnlyReason::Mount,
                WireReadOnly::Permission => ReadOnlyReason::Permission,
                WireReadOnly::Backend => ReadOnlyReason::Backend,
                WireReadOnly::Nested => ReadOnlyReason::Nested,
                WireReadOnly::NeedsCheck => ReadOnlyReason::NeedsCheck,
            }),
        }
    }
}

/// A [`PermissionChange`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireChange {
    pub mode_set: u32,
    pub mode_clear: u32,
    pub attributes_set: u32,
    pub attributes_clear: u32,
    pub owner: Option<u32>,
    pub group: Option<u32>,
    pub modified: Option<WireTime>,
    pub accessed: Option<WireTime>,
}

impl WireChange {
    #[must_use]
    pub fn new(change: &PermissionChange) -> Self {
        Self {
            mode_set: change.mode.set,
            mode_clear: change.mode.clear,
            attributes_set: change.attributes.set,
            attributes_clear: change.attributes.clear,
            owner: change.owner,
            group: change.group,
            modified: change.modified.map(WireTime::new),
            accessed: change.accessed.map(WireTime::new),
        }
    }

    /// The change; `None` for a time out of range or an owner or group of
    /// `u32::MAX` (`-1`, which `chown` reads as "keep").
    #[must_use]
    pub fn to_change(self) -> Option<PermissionChange> {
        if self.owner == Some(u32::MAX) || self.group == Some(u32::MAX) {
            return None;
        }
        let time = |time: Option<WireTime>| match time {
            Some(time) => time.to_system().map(Some),
            None => Some(None),
        };
        Some(PermissionChange {
            mode: BitChange {
                set: self.mode_set,
                clear: self.mode_clear,
            },
            attributes: BitChange {
                set: self.attributes_set,
                clear: self.attributes_clear,
            },
            owner: self.owner,
            group: self.group,
            modified: time(self.modified)?,
            accessed: time(self.accessed)?,
        })
    }
}

/// One entry an attribute change failed on ([`crate::perms::AttributeFailure`]).
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Clone)]
pub struct WireFailure {
    pub path: WireName,
    pub step: AttributeStep,
    pub error: WireIoError,
}

/// An I/O error: the platform's error code when there is one (the client turns
/// it into its own message, in its language), else the kind and the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireIoError {
    pub kind: String,
    pub os: Option<i32>,
    pub message: String,
}

/// The [`io::ErrorKind`]s that travel by name; others arrive as `Other`.
const KINDS: &[io::ErrorKind] = &[
    io::ErrorKind::NotFound,
    io::ErrorKind::PermissionDenied,
    io::ErrorKind::AlreadyExists,
    io::ErrorKind::WouldBlock,
    io::ErrorKind::NotADirectory,
    io::ErrorKind::IsADirectory,
    io::ErrorKind::DirectoryNotEmpty,
    io::ErrorKind::ReadOnlyFilesystem,
    io::ErrorKind::StaleNetworkFileHandle,
    io::ErrorKind::InvalidInput,
    io::ErrorKind::InvalidData,
    io::ErrorKind::TimedOut,
    io::ErrorKind::WriteZero,
    io::ErrorKind::StorageFull,
    io::ErrorKind::NotSeekable,
    io::ErrorKind::QuotaExceeded,
    io::ErrorKind::FileTooLarge,
    io::ErrorKind::ResourceBusy,
    io::ErrorKind::ExecutableFileBusy,
    io::ErrorKind::Deadlock,
    io::ErrorKind::CrossesDevices,
    io::ErrorKind::TooManyLinks,
    io::ErrorKind::InvalidFilename,
    io::ErrorKind::ArgumentListTooLong,
    io::ErrorKind::Interrupted,
    io::ErrorKind::Unsupported,
    io::ErrorKind::UnexpectedEof,
    io::ErrorKind::OutOfMemory,
    io::ErrorKind::BrokenPipe,
];

impl WireIoError {
    #[must_use]
    pub fn new(error: &io::Error) -> Self {
        Self {
            kind: format!("{:?}", error.kind()),
            os: error.raw_os_error(),
            message: error.to_string(),
        }
    }

    /// The error. A platform code becomes the platform's error (its message in the
    /// client's language); otherwise the kind and the text, translated when it is
    /// one of lcmd's messages.
    #[must_use]
    pub fn to_io(&self) -> io::Error {
        if let Some(code) = self.os {
            return io::Error::from_raw_os_error(code);
        }
        let kind = KINDS
            .iter()
            .copied()
            .find(|kind| format!("{kind:?}") == self.kind)
            .unwrap_or(io::ErrorKind::Other);
        io::Error::new(kind, crate::i18n::gettext(&self.message))
    }
}

/// A failed request: the [`VfsError`] of the operation, or why the helper refused
/// the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireError {
    NotFound(String),
    PermissionDenied(String),
    Cancelled,
    Unsupported,
    ReadOnlyFolders {
        location: WireName,
        folder: WireName,
    },
    /// Something is mounted at this folder ([`VfsError::Mounted`]).
    Mounted(WireName),
    Io {
        location: String,
        error: WireIoError,
    },
    /// Another error of the operation, as text.
    Other(String),
    /// The request was not valid (a relative path, an unknown handle, no handshake);
    /// nothing was done.
    Invalid(String),
    /// The link at this path belongs to another user ([`super::HelperError::ForeignLink`]).
    ForeignLink(String),
    /// This may be another user's hard link to a file that is not theirs
    /// ([`super::HelperError::ForeignHardLink`]).
    ForeignHardLink(String),
    /// Too many requests or open files at once; nothing was done.
    Busy,
}

impl WireError {
    #[must_use]
    pub fn new(error: &VfsError) -> Self {
        match error {
            VfsError::NotFound(location) => Self::NotFound(location.clone()),
            VfsError::PermissionDenied(location) => Self::PermissionDenied(location.clone()),
            VfsError::Cancelled => Self::Cancelled,
            VfsError::Unsupported => Self::Unsupported,
            VfsError::ReadOnlyFolders(error) => match &error.location {
                Location::Local(path) => Self::ReadOnlyFolders {
                    location: WireName::from(path.as_path()),
                    folder: WireName::from(error.folder.as_path()),
                },
                _ => Self::Other(error.to_string()),
            },
            VfsError::Mounted(folder) => Self::Mounted(WireName::from(folder.as_path())),
            VfsError::Io { location, source } => Self::Io {
                location: location.clone(),
                error: WireIoError::new(source),
            },
            other => Self::Other(other.to_string()),
        }
    }

    /// The error as lcmd reports it.
    #[must_use]
    pub fn into_vfs(self) -> VfsError {
        use super::HelperError;
        match self {
            Self::NotFound(location) => VfsError::NotFound(location),
            Self::PermissionDenied(location) => VfsError::PermissionDenied(location),
            Self::Cancelled => VfsError::Cancelled,
            Self::Unsupported => VfsError::Unsupported,
            Self::ReadOnlyFolders { location, folder } => {
                match (location.to_path(), folder.to_path()) {
                    (Some(location), Some(folder)) => {
                        VfsError::ReadOnlyFolders(crate::ReadOnlyFoldersError {
                            location: Location::Local(location),
                            folder,
                        })
                    }
                    _ => VfsError::Helper(HelperError::Protocol(
                        "invalid path in an error".to_owned(),
                    )),
                }
            }
            Self::Mounted(folder) => folder.to_path().map_or_else(
                || VfsError::Helper(HelperError::Protocol("invalid path in an error".to_owned())),
                VfsError::Mounted,
            ),
            Self::Io { location, error } => VfsError::Io {
                location,
                source: error.to_io(),
            },
            Self::Other(message) => VfsError::Io {
                location: String::new(),
                source: io::Error::other(message),
            },
            Self::Invalid(reason) => VfsError::Helper(HelperError::Refused(reason)),
            Self::ForeignLink(link) => VfsError::Helper(HelperError::ForeignLink(link)),
            Self::ForeignHardLink(file) => VfsError::Helper(HelperError::ForeignHardLink(file)),
            Self::Busy => VfsError::Helper(HelperError::Busy),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vfs;
    use proptest::prelude::*;

    fn round_trip(request: &Request) {
        let frame = RequestFrame {
            id: 7,
            request: request.clone(),
        };
        let header = encode(&frame).unwrap();
        let mut stream = Vec::new();
        write_frame(&mut stream, &header, b"data").unwrap();
        let (read_header, payload) = read_frame(&mut stream.as_slice()).unwrap().unwrap();
        assert_eq!(payload, b"data");
        let decoded: RequestFrame = decode(&read_header).unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn requests_round_trip() {
        let path = WireName::Utf8("/srv/a b".into());
        let time = WireTime::new(UNIX_EPOCH + Duration::new(1_700_000_000, 5));
        for request in [
            Request::Hello { version: 1 },
            Request::Stat { path: path.clone() },
            Request::Read { handle: 3, len: 99 },
            Request::Seek {
                handle: 3,
                to: WireSeek::End(-4),
            },
            Request::SetModified {
                path: path.clone(),
                modified: time,
            },
            Request::CopyFile {
                from: path.clone(),
                to: WireName::Bytes("/w==".into()),
                native: true,
                mode: Some(0o640),
                free: true,
            },
            Request::ChangeAttributes {
                paths: vec![path.clone()],
                files: WireChange::new(&PermissionChange {
                    mode: BitChange::set(0o644),
                    owner: Some(0),
                    modified: Some(UNIX_EPOCH),
                    ..PermissionChange::default()
                }),
                folders: WireChange::default(),
                recursion: Recursion::FilesOnly,
            },
            Request::CreateSymlink {
                path: path.clone(),
                target: WireName::Utf8("../b".into()),
            },
            Request::HardLink {
                existing: path.clone(),
                link: WireName::Utf8("/srv/c".into()),
            },
            Request::SetPermissions {
                path: path.clone(),
                mode: 0o4755,
            },
            Request::Cancel { target: 9 },
        ] {
            round_trip(&request);
        }
    }

    #[test]
    fn responses_round_trip() {
        let info = crate::LocalVfs.info(&Location::local(std::env::temp_dir()));
        let wire = WireFsInfo::new(&info);
        let frame = ResponseFrame {
            id: 1,
            response: Response::Info(wire.clone()),
        };
        let decoded: ResponseFrame = decode(&encode(&frame).unwrap()).unwrap();
        assert_eq!(decoded, frame);
        let back = wire.into_info(VfsCaps::all());
        assert_eq!(back.caps, info.caps);
        assert_eq!(back.traits, info.traits);
        assert_eq!(back.read_only, info.read_only);
        assert_eq!(back.properties, info.properties);
    }

    #[test]
    fn entries_keep_their_fields() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("file.txt");
        std::fs::write(&file, b"12345").unwrap();
        let location = Location::local(&file);
        let entry = crate::LocalVfs.stat(&location).unwrap();
        let wire = WireEntry::new(&entry);
        let decoded: WireEntry = decode(&encode(&wire).unwrap()).unwrap();
        assert_eq!(decoded.into_entry(location).unwrap(), entry);
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_unicode_survive() {
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"/caf\xe9/\x01x");
        let wire = WireName::new(name);
        assert!(matches!(wire, WireName::Bytes(_)));
        let decoded: WireName = decode(&encode(&wire).unwrap()).unwrap();
        assert_eq!(decoded.to_os().unwrap(), name);
        assert_eq!(decoded.to_path().unwrap(), Path::new(name));
    }

    #[test]
    fn paths_must_be_absolute_and_free_of_nul() {
        let absolute = std::env::temp_dir();
        assert!(WireName::from(absolute.as_path()).to_path().is_some());
        assert!(WireName::Utf8("relative/path".into()).to_path().is_none());
        assert!(WireName::Utf8(String::new()).to_path().is_none());
        let with_nul = absolute.join("a\0b");
        assert!(WireName::from(with_nul.as_path()).to_path().is_none());
        let long = absolute.join("x".repeat(MAX_PATH_BYTES));
        assert!(WireName::from(long.as_path()).to_path().is_none());
        assert!(WireName::Bytes("not base64!".into()).to_os().is_none());
    }

    #[test]
    fn times_before_the_epoch_round_trip() {
        for time in [
            UNIX_EPOCH,
            UNIX_EPOCH + Duration::new(5, 1),
            UNIX_EPOCH - Duration::new(5, 1),
            UNIX_EPOCH - Duration::from_secs(1_234_567),
        ] {
            assert_eq!(WireTime::new(time).to_system(), Some(time));
        }
        assert_eq!(
            WireTime {
                secs: 0,
                nanos: 1_000_000_000
            }
            .to_system(),
            None
        );
    }

    #[test]
    fn errors_map_back_to_the_same_variants() {
        let cases = [
            VfsError::NotFound("/x".into()),
            VfsError::PermissionDenied("/x".into()),
            VfsError::Cancelled,
            VfsError::Unsupported,
            VfsError::already_exists(&"/x"),
            VfsError::Io {
                location: "/x".into(),
                source: io::Error::from_raw_os_error(39),
            },
            // A path of this system: `/x` is not absolute on Windows.
            VfsError::Mounted(std::env::temp_dir().join("disk")),
        ];
        for error in cases {
            let back = WireError::new(&error).into_vfs();
            assert_eq!(
                std::mem::discriminant(&back),
                std::mem::discriminant(&error)
            );
            assert_eq!(back.to_string(), error.to_string());
        }
        let exists = WireError::new(&VfsError::already_exists(&"/x")).into_vfs();
        assert!(exists.is_already_exists());
        let read_only = VfsError::ReadOnlyFolders(crate::ReadOnlyFoldersError {
            location: Location::local(std::env::temp_dir()),
            folder: std::env::temp_dir().join("ro"),
        });
        let back = WireError::new(&read_only).into_vfs();
        assert!(matches!(&back, VfsError::ReadOnlyFolders(inner) if inner.folder.ends_with("ro")));
    }

    #[test]
    fn oversized_and_truncated_frames_are_refused() {
        let mut huge = Vec::new();
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        huge.extend_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            read_frame(&mut huge.as_slice()),
            Err(FrameError::TooLarge { .. })
        ));
        let mut payload = Vec::new();
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&u32::try_from(MAX_PAYLOAD + 1).unwrap().to_le_bytes());
        assert!(matches!(
            read_frame(&mut payload.as_slice()),
            Err(FrameError::TooLarge { .. })
        ));
        // Ends inside the lengths, and inside the header.
        assert!(matches!(
            read_frame(&mut [1u8, 0, 0].as_slice()),
            Err(FrameError::Io(_))
        ));
        assert!(matches!(
            read_frame(&mut [4u8, 0, 0, 0, 0, 0, 0, 0, b'{'].as_slice()),
            Err(FrameError::Io(_))
        ));
        assert!(read_frame(&mut [].as_slice()).unwrap().is_none());
        assert!(write_frame(&mut Vec::new(), &vec![0; MAX_HEADER + 1], &[]).is_err());
    }

    #[test]
    fn garbage_headers_do_not_decode() {
        for header in [
            &b"{"[..],
            b"null",
            b"{\"id\":1,\"request\":{\"Exec\":{\"program\":\"/bin/sh\"}}}",
            b"{\"id\":-1,\"request\":\"Hello\"}",
            b"{\"id\":1,\"request\":{\"Read\":{\"handle\":1,\"len\":-5}}}",
        ] {
            assert!(decode::<RequestFrame>(header).is_err(), "{header:?}");
        }
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let mut stream = bytes.as_slice();
            while let Ok(Some((header, _payload))) = read_frame(&mut stream) {
                let _ = decode::<RequestFrame>(&header);
                let _ = decode::<ResponseFrame>(&header);
            }
            let _ = decode::<RequestFrame>(&bytes);
            let _ = decode::<ResponseFrame>(&bytes);
        }

        #[test]
        fn arbitrary_names_round_trip(name in "\\PC{0,40}") {
            let wire = WireName::new(OsStr::new(&name));
            let decoded: WireName = decode(&encode(&wire).unwrap()).unwrap();
            prop_assert_eq!(decoded.to_os(), Some(OsString::from(&name)));
        }
    }
}
