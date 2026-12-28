//! File metadata extraction: images (with EXIF), audio (properties and tags),
//! video containers (MP4/QuickTime, Matroska/WebM, AVI, MPEG-TS, Ogg Theora:
//! tracks, codecs, resolution, frame rate, channels …), text statistics and
//! the PDF version, executables (ELF, PE/COFF, Mach-O: type, architecture,
//! linked libraries, version resource …), disc and disk images (ISO 9660, UDF,
//! CUE/BIN, floppy and virtual disk images: format, volume, tracks,
//! partitions and the first root entries, from the readers of the archive
//! formats, see `disc`), certificates and keys (X.509 in PEM or DER, chains
//! and bundles, PKCS#7, PKCS#12, requests, revocation lists and private or
//! public keys, never their key material: see `certificate`).
//!
//! The input is untrusted. Every extractor runs behind a read budget
//! ([`MetadataLimits::max_read_bytes`]): reads past it see end of file, so a
//! header that declares a huge size can neither make us read nor allocate it,
//! and loops that walk a structure end when the budget runs out. Our own
//! parsers cap every allocation by the bytes actually available, and the
//! third-party parsers are called in a panic guard as defence in depth.
//!
//! # API
//!
//! - [`extract`] reads from any `Read + Seek`; [`extract_path`] opens a file.
//!   Both are synchronous and meant for a worker thread; for typical files
//!   they read a few kilobytes (text: up to
//!   [`MetadataLimits::max_text_scan_bytes`]).
//! - `Ok(None)` means "no metadata for this type" (unknown binary data, empty
//!   files, archives and other EBML documents; the UI uses the archive VFS
//!   for archives; disc and disk images are described). `Err` is returned only when reading
//!   the source itself fails; a malformed file of a recognised type yields
//!   whatever could be read, at least its format.
//! - Detection uses magic bytes first; the `name_hint` extension only breaks
//!   ties (MPEG audio without an ID3 tag, old `QuickTime` files without `ftyp`,
//!   transport streams too short for three packets, certificate files whose
//!   PEM block starts after a long preamble).
//!
//! # Values and display
//!
//! [`MetadataValue`] is typed so the UI can align, sort or reformat values.
//! [`MetadataValue::display`] renders a value in English; byte sizes are not
//! formatted in a fixed unit there: the caller passes its size formatter (the
//! app's "size units" setting, e.g. [`crate::units::format_size_si`]).
//! [`MetadataValue::display_with`] also takes the date formatter and "now"
//! (certificate dates and their validity status depend on it).
//!
//! Field keys (`"image.dimensions"`, `"camera.model"`, `"audio.duration"`,
//! `"tags.title"` …) are stable identifiers; labels are sentence case.

mod audio;
mod avi;
mod certificate;
mod details;
mod disc;
mod entry_rows;
mod executable;
mod h264;
mod image;
mod matroska;
mod media;
mod mpegts;
mod ogg;
mod pdf;
mod text;
mod video;

pub use details::{MediaDetails, MediaField, extract_media};
pub use entry_rows::{EntryRow, entry_rows};
pub use image::exif_orientation;

use std::borrow::Cow;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Duration;

use thiserror::Error;

use crate::i18n::{Fill, gettext, ngettext};
use crate::vfs::CancelToken;

/// What kind of file the metadata describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MetadataKind {
    Image,
    Audio,
    Video,
    Text,
    Document,
    /// Executables, libraries and object files.
    Executable,
    /// CD and DVD images (ISO 9660, UDF, CUE/BIN).
    DiscImage,
    /// Virtual hard disk and floppy images.
    DiskImage,
    /// X.509 certificates, requests, revocation lists and keys (PEM, DER,
    /// PKCS#7, PKCS#12).
    Certificate,
}

/// Extracted metadata: a kind and titled groups of fields, in display order.
#[derive(Clone, Debug, PartialEq)]
pub struct Metadata {
    pub kind: MetadataKind,
    pub groups: Vec<MetadataGroup>,
}

impl Metadata {
    /// The first field with this key, in any group.
    pub fn field(&self, key: &str) -> Option<&MetadataField> {
        self.groups
            .iter()
            .flat_map(|group| &group.fields)
            .find(|field| field.key == key)
    }

    /// The group with this title (the English title, or the one built at
    /// run time such as "Certificate 2 of 3").
    pub fn group(&self, title: &str) -> Option<&MetadataGroup> {
        self.groups.iter().find(|group| group.title == title)
    }

    fn push_group(&mut self, group: MetadataGroup) {
        if !group.fields.is_empty() {
            self.groups.push(group);
        }
    }
}

/// A titled group of fields: "Image", "Camera", "Audio", "Video", "Tags",
/// "Text", "Document", or for executables "General", "Linking" and
/// "Version".
#[derive(Clone, Debug, PartialEq)]
pub struct MetadataGroup {
    /// The English title (to be translated), or one built from a translated
    /// sentence ("Certificate 2 of 3"), like [`MetadataField::label`].
    pub title: Cow<'static, str>,
    /// A sentence shown under the title (English, to be translated), such
    /// as what was not checked.
    pub description: Option<&'static str>,
    pub fields: Vec<MetadataField>,
}

impl MetadataGroup {
    fn new(title: &'static str) -> Self {
        Self {
            title: Cow::Borrowed(title),
            description: None,
            fields: Vec::new(),
        }
    }

    /// A group whose title is built at run time (one per certificate).
    fn titled(title: String) -> Self {
        Self {
            title: Cow::Owned(title),
            description: None,
            fields: Vec::new(),
        }
    }

    fn push(&mut self, key: &'static str, label: &'static str, value: MetadataValue) {
        self.fields.push(MetadataField {
            key: Cow::Borrowed(key),
            label: Cow::Borrowed(label),
            value,
        });
    }

    /// Adds a field whose key and label are built at run time (one row per
    /// track or partition).
    fn push_row(&mut self, key: String, label: String, value: MetadataValue) {
        self.fields.push(MetadataField {
            key: Cow::Owned(key),
            label: Cow::Owned(label),
            value,
        });
    }

    /// Adds a text field unless the text is empty after trimming.
    fn push_text(&mut self, key: &'static str, label: &'static str, text: &str) {
        let text = clean_text(text);
        if !text.is_empty() {
            self.push(key, label, MetadataValue::Text(text));
        }
    }
}

/// One field: a stable key (`"image.dimensions"`), a sentence-case label and a
/// typed value.
#[derive(Clone, Debug, PartialEq)]
pub struct MetadataField {
    pub key: Cow<'static, str>,
    /// The English label (to be translated), or one built from a translated
    /// sentence ("Track 3"): translating that again is harmless.
    pub label: Cow<'static, str>,
    pub value: MetadataValue,
}

/// A date and time as the file stores it: no time zone conversion; `offset`
/// is the UTC offset in minutes when the file records one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub offset: Option<i16>,
}

/// A typed field value.
#[derive(Clone, Debug, PartialEq)]
pub enum MetadataValue {
    Text(String),
    Integer(i64),
    /// A track or disc number, with the total when the file records one.
    NumberOf {
        number: u32,
        total: Option<u32>,
    },
    /// A byte count; formatted by the caller's size formatter.
    Size(u64),
    Duration(Duration),
    Dimensions {
        width: u64,
        height: u64,
    },
    DateTime(MetadataDateTime),
    /// A plain number, shown with up to two decimals.
    Float(f64),
    /// Bits per second.
    Bitrate(u64),
    /// Samples per second.
    SampleRate(u32),
    /// Frames per second.
    FrameRate(f64),
    /// Audio channels: "Mono", "Stereo", "5.1", "7.1" or "N channels".
    Channels(u32),
    /// An exposure time in seconds, as a fraction.
    ExposureTime {
        num: u32,
        den: u32,
    },
    /// The aperture as an f-number.
    FNumber(f64),
    /// A focal length in millimetres.
    FocalLength(f64),
    /// Text followed by a size (a file with its size, a partition with its
    /// file system), and the part of the size in use when known.
    SizedText {
        text: String,
        size: u64,
        used: Option<u64>,
    },
    /// An instant in UTC, in seconds since the Unix epoch (certificate
    /// dates); formatted by the caller's date formatter.
    Timestamp(i64),
    /// The validity window of a certificate (seconds since the Unix epoch),
    /// shown as its status at "now": "Valid", "Expired on …", "Not valid yet
    /// …". Only the dates are checked, not the chain or the signature.
    Validity {
        not_before: i64,
        not_after: i64,
    },
    /// Bytes as colon-separated hexadecimal (fingerprints, serial numbers);
    /// shown in a monospace font.
    Hex(String),
}

/// What [`MetadataValue::display_with`] needs besides the value.
pub struct DisplayContext<'a> {
    /// Formats [`MetadataValue::Size`] values (the user's size units).
    pub format_size: &'a dyn Fn(u64) -> String,
    /// Formats an instant in UTC given in seconds since the Unix epoch (the
    /// user's date format, saying that it is UTC).
    pub format_utc: &'a dyn Fn(i64) -> String,
    /// "Now", in seconds since the Unix epoch: what a certificate's validity
    /// is checked against.
    pub now: i64,
}

/// How a value should look: the status of a certificate is coloured (the
/// text says the same, so colour is never the only cue).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueTone {
    Normal,
    /// Valid.
    Good,
    /// Valid for less than 30 more days, or
    /// not valid yet.
    Warning,
    /// Expired.
    Error,
}

/// Seconds since the Unix epoch of `time` (negative before 1970).
pub fn unix_seconds(time: std::time::SystemTime) -> i64 {
    lcmd_vfs::time::unix_parts(time).0
}

/// `seconds` since the epoch as "2026-12-22 10:30:00 UTC" (the default when
/// the caller has no date formatter).
pub fn format_utc_iso(seconds: i64) -> String {
    let civil = lcmd_vfs::time::CivilTime::utc(lcmd_vfs::time::from_unix(seconds));
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        civil.year, civil.month, civil.day, civil.hour, civil.minute, civil.second
    )
}

impl MetadataValue {
    /// Renders the value (translated through [`crate::i18n`]). `format_size` formats [`Self::Size`]
    /// values (pass the formatter for the user's size-units setting). Dates
    /// are shown as [`format_utc_iso`] and a certificate's status is taken at
    /// the current time; see [`Self::display_with`].
    pub fn display(&self, format_size: impl Fn(u64) -> String) -> String {
        self.display_with(&DisplayContext {
            format_size: &format_size,
            format_utc: &format_utc_iso,
            now: unix_seconds(std::time::SystemTime::now()),
        })
    }

    /// How the value should look at `now` (seconds since the epoch).
    pub fn tone(&self, now: i64) -> ValueTone {
        match self {
            Self::Validity {
                not_before,
                not_after,
            } => certificate::validity_status(*not_before, *not_after, now).tone(),
            _ => ValueTone::Normal,
        }
    }

    /// Whether the value reads better in a monospace font (hexadecimal).
    pub fn is_monospace(&self) -> bool {
        matches!(self, Self::Hex(_))
    }

    /// Renders the value with the caller's formatters and "now".
    pub fn display_with(&self, context: &DisplayContext<'_>) -> String {
        let format_size = context.format_size;
        match self {
            Self::Text(text) | Self::Hex(text) => text.clone(),
            Self::Integer(value) => value.to_string(),
            Self::NumberOf {
                number,
                total: Some(total),
            } => {
                // Translators: a track or disc number out of the total, e.g. "3 of 12".
                gettext("{number} of {total}").fill(&[("number", number), ("total", total)])
            }
            Self::NumberOf {
                number,
                total: None,
            } => number.to_string(),
            Self::Size(bytes) => format_size(*bytes),
            Self::Duration(duration) => format_duration(*duration),
            Self::Dimensions { width, height } => format!("{width} × {height}"),
            Self::DateTime(dt) => format_datetime(dt),
            Self::Float(value) => trim_float(*value, 2),
            Self::Bitrate(bits) => format!("{} kbit/s", bits.saturating_add(500) / 1000),
            Self::SampleRate(hz) => {
                if hz % 1000 == 0 {
                    format!("{} kHz", hz / 1000)
                } else {
                    format!("{} kHz", trim_float(f64::from(*hz) / 1000.0, 3))
                }
            }
            Self::FrameRate(fps) => format!("{} fps", trim_float(*fps, 3)),
            Self::Channels(channels) => match channels {
                1 => gettext("Mono"),
                2 => gettext("Stereo"),
                6 => "5.1".to_owned(),
                8 => "7.1".to_owned(),
                n => ngettext("{n} channel", "{n} channels", u64::from(*n)),
            },
            Self::ExposureTime { num, den } => format_exposure(*num, *den),
            Self::FNumber(value) => format!("f/{}", trim_float(*value, 1)),
            Self::FocalLength(mm) => format!("{} mm", trim_float(*mm, 1)),
            Self::SizedText { text, size, used } => {
                let size = match used {
                    // Translators: {size} is the size of a volume such as
                    // "1.5 GiB", {used} the part of it in use.
                    Some(used) => gettext("{size} ({used} used)")
                        .fill(&[("size", &format_size(*size)), ("used", &format_size(*used))]),
                    None => format_size(*size),
                };
                if text.is_empty() {
                    size
                } else {
                    format!("{text} – {size}")
                }
            }
            Self::Timestamp(seconds) => (context.format_utc)(*seconds),
            Self::Validity {
                not_before,
                not_after,
            } => certificate::validity_status(*not_before, *not_after, context.now)
                .text(context.format_utc),
        }
    }
}

pub(crate) fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs();
    if total == 0 {
        let millis = duration.as_millis();
        return format!("{} s", trim_float(millis as f64 / 1000.0, 2));
    }
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn format_datetime(dt: &MetadataDateTime) -> String {
    let mut text = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    );
    if let Some(offset) = dt.offset {
        let sign = if offset < 0 { '-' } else { '+' };
        let abs = offset.unsigned_abs();
        let _ = write!(text, " {sign}{:02}:{:02}", abs / 60, abs % 60);
    }
    text
}

fn format_exposure(num: u32, den: u32) -> String {
    if den == 0 {
        return "?".to_owned();
    }
    if num == 0 {
        return "0 s".to_owned();
    }
    let seconds = f64::from(num) / f64::from(den);
    if seconds >= 0.3 {
        format!("{} s", trim_float(seconds, 1))
    } else {
        // Show 1/n, as cameras do (10/2500 → 1/250).
        format!("1/{} s", trim_float(f64::from(den) / f64::from(num), 0))
    }
}

/// `value` with at most `decimals` decimals, without trailing zeros.
fn trim_float(value: f64, decimals: usize) -> String {
    if !value.is_finite() {
        return "?".to_owned();
    }
    let text = format!("{value:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    };
    lcmd_vfs::units::localize_decimal(text)
}

/// Trims, drops control characters and caps the length of a text value from
/// a file.
fn clean_text(text: &str) -> String {
    const MAX_CHARS: usize = 1024;
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    let mut out = String::new();
    for (count, c) in trimmed.chars().enumerate() {
        if count == MAX_CHARS {
            out.push('…');
            break;
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

/// Bounds for one extraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataLimits {
    /// Total bytes read from the source; reads past it see end of file.
    pub max_read_bytes: u64,
    /// Bytes of a text file that are scanned for the encoding and line
    /// statistics.
    pub max_text_scan_bytes: usize,
    /// Boxes (atoms) visited in an MP4/QuickTime file, elements in a
    /// Matroska file, chunks in an AVI file.
    pub max_boxes: usize,
}

impl Default for MetadataLimits {
    fn default() -> Self {
        Self {
            max_read_bytes: 16 * 1024 * 1024,
            max_text_scan_bytes: 1024 * 1024,
            max_boxes: 4096,
        }
    }
}

#[derive(Debug, Error)]
pub enum MetadataError {
    /// Reading the source failed (not a malformed file: that is reported as
    /// partial metadata).
    #[error("{}", crate::i18n::gettext("could not read the file: {error}").fill(&[("error", .0)]))]
    Io(#[from] io::Error),
}

/// Opens `path` and runs [`extract`] with its file name as the hint.
/// Folders and special files (FIFOs, devices, sockets) give `Ok(None)`;
/// symbolic links are followed. The type is checked before opening and
/// again on the opened handle. On Linux the file is opened with
/// `O_NONBLOCK`, so a FIFO swapped in between cannot block the open (regular
/// files ignore the flag). Elsewhere such a swap could still block the open
/// of a FIFO without a writer; nothing is read from it either way.
pub fn extract_path(
    path: &Path,
    limits: &MetadataLimits,
) -> Result<Option<Metadata>, MetadataError> {
    extract_path_cancellable(path, limits, &CancelToken::default())
}

/// [`extract_path`] that stops reading once `cancel` is cancelled (then the
/// result is an error: the caller no longer wants it).
pub fn extract_path_cancellable(
    path: &Path,
    limits: &MetadataLimits,
    cancel: &CancelToken,
) -> Result<Option<Metadata>, MetadataError> {
    if !std::fs::metadata(path)?.is_file() {
        return Ok(None);
    }
    let file = open_nonblocking(path)?;
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    extract_with(
        file,
        &name,
        limits,
        &Extras {
            path: Some(path),
            cancel,
        },
    )
}

/// What an extraction knows besides the bytes: the local path (for the
/// files next to an image) and the cancel token.
struct Extras<'a> {
    path: Option<&'a Path>,
    cancel: &'a CancelToken,
}

#[cfg(target_os = "linux")]
fn open_nonblocking(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let flags = i32::try_from(rustix::fs::OFlags::NONBLOCK.bits())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
}

#[cfg(not(target_os = "linux"))]
fn open_nonblocking(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Extracts metadata from `reader` (positioned anywhere; it is rewound).
/// `name_hint` is the file name, used only for its extension.
pub fn extract(
    reader: impl Read + Seek,
    name_hint: &str,
    limits: &MetadataLimits,
) -> Result<Option<Metadata>, MetadataError> {
    extract_with(
        reader,
        name_hint,
        limits,
        &Extras {
            path: None,
            cancel: &CancelToken::default(),
        },
    )
}

/// [`extract`] that stops reading once `cancel` is cancelled (then the result
/// is an error: the caller no longer wants it). For files read through a
/// [`Vfs`](crate::Vfs) (archive members, disk image files, remote files): the
/// reads stay within `limits.max_read_bytes`, so a member is never read as a
/// whole.
pub fn extract_cancellable(
    reader: impl Read + Seek,
    name_hint: &str,
    limits: &MetadataLimits,
    cancel: &CancelToken,
) -> Result<Option<Metadata>, MetadataError> {
    extract_with(reader, name_hint, limits, &Extras { path: None, cancel })
}

fn extract_with(
    reader: impl Read + Seek,
    name_hint: &str,
    limits: &MetadataLimits,
    extras: &Extras<'_>,
) -> Result<Option<Metadata>, MetadataError> {
    let mut reader = reader;
    let mut source = Budget::new(&mut reader as &mut dyn ReadSeek, limits.max_read_bytes);
    source.cancel = Some(extras.cancel.clone());
    let result = extract_inner(&mut source, name_hint, limits, extras);
    if let Some(error) = source.error.take() {
        return Err(MetadataError::Io(error));
    }
    result
}

fn extract_inner(
    source: &mut Budget<'_>,
    name_hint: &str,
    limits: &MetadataLimits,
    extras: &Extras<'_>,
) -> Result<Option<Metadata>, MetadataError> {
    source.seek(SeekFrom::Start(0))?;
    // Enough for three transport stream packets with a 4-byte prefix.
    let mut header = [0_u8; 512];
    let header_len = read_up_to(source, &mut header)?;
    let header = &header[..header_len];
    if header.is_empty() {
        return Ok(None);
    }
    let extension = extension(name_hint);
    let format = detect(header, &extension);
    // Disc and disk images: by name first (boot code and partition tables
    // look like other things), else when nothing else matches.
    if format.is_none() || disc::named_like_image(&extension) {
        let image = disc_image(source, name_hint, extras)?;
        if image.is_some() {
            return Ok(image);
        }
        source.seek(SeekFrom::Start(0))?;
    }
    let Some(format) = format else {
        return Ok(guarded(|| text::extract(source, limits)));
    };
    source.seek(SeekFrom::Start(0))?;
    let metadata = match format {
        Detected::Image => guarded(|| image::extract(source, header)),
        Detected::Audio => guarded(|| audio::extract(source, header, &extension)),
        Detected::IsoMedia => guarded(|| video::extract(source, header, &extension, limits)),
        Detected::Matroska => guarded(|| matroska::extract(source, limits)),
        Detected::Avi => guarded(|| avi::extract(source, limits)),
        Detected::MpegTs => match guarded(|| mpegts::extract(source, header, &extension)) {
            // Three 'G's 188 bytes apart can be text (or TypeScript in .ts).
            None => {
                source.seek(SeekFrom::Start(0))?;
                guarded(|| text::extract(source, limits))
            }
            found => found,
        },
        Detected::OggTheora => guarded(|| ogg::extract(source)),
        Detected::Pdf => Some(pdf::extract(header)),
        Detected::Executable => guarded(|| executable::extract(source, header, &extension)),
        Detected::Certificate => match guarded(|| certificate::extract(source, limits)) {
            // Named like a certificate but holding none: text (or nothing).
            None => {
                source.seek(SeekFrom::Start(0))?;
                guarded(|| text::extract(source, limits))
            }
            found => found,
        },
        Detected::Unsupported => return Ok(None),
    };
    Ok(metadata)
}

/// Describes a disc or disk image; a panic of the readers (never expected:
/// they check their input) or damage that makes them fail leaves no metadata.
fn disc_image(
    source: &mut Budget<'_>,
    name_hint: &str,
    extras: &Extras<'_>,
) -> Result<Option<Metadata>, MetadataError> {
    if cfg!(test) {
        return Ok(disc::extract(source, name_hint, extras)?);
    }
    let found = catch_unwind(AssertUnwindSafe(|| {
        disc::extract(source, name_hint, extras)
    }));
    match found {
        Ok(result) => Ok(result?),
        Err(_) => Ok(None),
    }
}

/// Runs a parser and turns a panic into "nothing found". Unit tests let the
/// panic through so the robustness tests see it.
fn guarded<T>(parse: impl FnOnce() -> Option<T>) -> Option<T> {
    if cfg!(test) {
        return parse();
    }
    catch_unwind(AssertUnwindSafe(parse)).ok().flatten()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Detected {
    Image,
    Audio,
    /// ISO base media (`ftyp`): HEIF images are caught before this, the rest
    /// is MP4/QuickTime video or MPEG-4 audio.
    IsoMedia,
    /// Matroska or `WebM` (audio-only files are reported as audio).
    Matroska,
    Avi,
    /// MPEG transport stream (`.ts`, `.m2ts`).
    MpegTs,
    /// Ogg with a Theora video stream (other Ogg files are audio).
    OggTheora,
    Pdf,
    /// ELF, PE/COFF or Mach-O.
    Executable,
    /// X.509 certificates and keys: PEM text, DER, PKCS#7, PKCS#12.
    Certificate,
    /// A known binary format we do not describe (archives, …).
    Unsupported,
}

fn extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn detect(header: &[u8], extension: &str) -> Option<Detected> {
    let starts = |magic: &[u8]| header.starts_with(magic);
    let at = |offset: usize, magic: &[u8]| header.get(offset..offset + magic.len()) == Some(magic);
    if starts(b"\x89PNG\r\n\x1a\n")
        || starts(&[0xFF, 0xD8, 0xFF])
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || starts(b"II*\0")
        || starts(b"MM\0*")
        || (starts(b"RIFF") && at(8, b"WEBP"))
        || (starts(b"BM") && header.len() >= 26 && at(6, &[0, 0, 0, 0]))
        || crate::image::is_jpeg_xl(header)
        || ((starts(&[0, 0, 1, 0]) || starts(&[0, 0, 2, 0])) && matches!(extension, "ico" | "cur"))
    {
        return Some(Detected::Image);
    }
    if at(4, b"ftyp") {
        return Some(if crate::image::heif::is_brand(header) {
            Detected::Image
        } else {
            Detected::IsoMedia
        });
    }
    // Video containers, one line per format.
    if matroska::detect(header) {
        return Some(Detected::Matroska);
    }
    if avi::detect(header) {
        return Some(Detected::Avi);
    }
    if ogg::detect(header) {
        return Some(Detected::OggTheora);
    }
    if mpegts::detect(header, extension) {
        return Some(Detected::MpegTs);
    }
    if matches!(extension, "mov" | "qt")
        && [&b"moov"[..], b"mdat", b"wide", b"free", b"skip"]
            .iter()
            .any(|kind| at(4, kind))
    {
        return Some(Detected::IsoMedia);
    }
    if starts(b"ID3")
        || starts(b"fLaC")
        || starts(b"OggS")
        || (starts(b"RIFF") && at(8, b"WAVE"))
        || (starts(b"FORM") && (at(8, b"AIFF") || at(8, b"AIFC")))
        || starts(b"MAC ")
        || starts(b"wvpk")
        || starts(b"MPCK")
        || starts(b"DSD ")
    {
        return Some(Detected::Audio);
    }
    // MPEG audio frame sync or AAC ADTS without a tag: weak, so only with a
    // matching extension.
    if header.len() >= 2
        && header[0] == 0xFF
        && header[1] & 0xE0 == 0xE0
        && matches!(extension, "mp3" | "mp2" | "mp1" | "mpga" | "aac")
    {
        return Some(Detected::Audio);
    }
    if starts(b"%PDF-") {
        return Some(Detected::Pdf);
    }
    if executable::detect(header) {
        return Some(Detected::Executable);
    }
    if certificate::detect(header, extension) {
        return Some(Detected::Certificate);
    }
    let unsupported: [&[u8]; 8] = [
        b"PK\x03\x04",
        b"7z\xBC\xAF\x27\x1C",
        b"Rar!\x1a\x07",
        &[0x1F, 0x8B],
        b"BZh",
        &[0xFD, b'7', b'z', b'X', b'Z', 0],
        &[0x28, 0xB5, 0x2F, 0xFD],
        &[0x1A, 0x45, 0xDF, 0xA3],
    ];
    if unsupported.iter().any(|magic| starts(magic)) {
        return Some(Detected::Unsupported);
    }
    None
}

/// Whether `sample` (the start of a file named `name_hint`) is a PEM
/// certificate or key file, which a preview describes rather than shows as
/// text.
pub fn is_certificate_text(sample: &[u8], name_hint: &str) -> bool {
    certificate::is_pem_text(sample, &extension(name_hint))
}

/// Reads until `buf` is full or end of file; returns the bytes read.
fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Reads at most `max` bytes into a new vector (allocating only what is read).
fn read_capped(reader: &mut impl Read, max: u64) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take(max).read_to_end(&mut buf)?;
    Ok(buf)
}

fn bytes_at<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

fn be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    bytes_at(bytes, offset).map(u16::from_be_bytes)
}

fn be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes_at(bytes, offset).map(u32::from_be_bytes)
}

fn be_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    bytes_at(bytes, offset).map(u64::from_be_bytes)
}

fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    bytes_at(bytes, offset).map(u16::from_le_bytes)
}

fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes_at(bytes, offset).map(u32::from_le_bytes)
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek + ?Sized> ReadSeek for T {}

/// The read budget around the source: reads past `remaining` see end of
/// file. The first real I/O error is kept so [`extract`] can report it even
/// when a third-party parser swallowed it.
struct Budget<'a> {
    inner: &'a mut dyn ReadSeek,
    remaining: u64,
    error: Option<io::Error>,
    /// Reads fail once this is cancelled.
    cancel: Option<CancelToken>,
}

impl<'a> Budget<'a> {
    fn new(inner: &'a mut dyn ReadSeek, max: u64) -> Self {
        Self {
            inner,
            remaining: max,
            error: None,
            cancel: None,
        }
    }

    /// Allows at least `bytes` more reads (disc and disk images read their
    /// tables).
    fn allow(&mut self, bytes: u64) {
        self.remaining = self.remaining.max(bytes);
    }

    fn check_cancelled(&mut self) -> io::Result<()> {
        if self.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            let result = Err(io::Error::other(crate::i18n::gettext("reading cancelled")));
            return self.keep(result);
        }
        Ok(())
    }

    fn keep<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if let Err(error) = &result
            && self.error.is_none()
            && !matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::InvalidInput
            )
        {
            self.error = Some(io::Error::new(error.kind(), error.to_string()));
        }
        result
    }
}

impl Read for Budget<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.check_cancelled()?;
        let allowed = usize::try_from(self.remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        if allowed == 0 {
            return Ok(0);
        }
        let result = self.inner.read(&mut buf[..allowed]);
        let read = self.keep(result)?;
        self.remaining = self.remaining.saturating_sub(read as u64);
        Ok(read)
    }
}

impl Seek for Budget<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // Seeking before the start is the parser's mistake (InvalidInput),
        // not an I/O failure of the source.
        let result = self.inner.seek(pos);
        self.keep(result)
    }
}

#[cfg(test)]
mod disc_tests;
#[cfg(test)]
mod executable_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod video_tests;
