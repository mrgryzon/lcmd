//! "Encode file…" and "Decode file…": the jobs around the text encodings of
//! `lcmd_formats::coding` (Base64, UUE, XXE, yEnc, MIME).
//!
//! Both stream through the [`Vfs`], so local files, remote locations and
//! archive members work alike, and both write into a folder (the other
//! panel's) through the ordinary write path, asking about names that exist.
//!
//! * [`EncodeFiles`] writes `name.b64`, `name.uue`, `name.xxe`, `name.yenc`
//!   for each file, or one `name.eml` message for all of them; split into
//!   parts it writes `name.b64.001`, `name.b64.002`, … (yEnc parts are
//!   complete yEnc blocks each).
//! * [`DecodeFiles`] reads its inputs one after another (the parts of a set,
//!   in name order, are joined so), recognises the format and writes every
//!   file it finds. The names come from untrusted headers: each must be a
//!   plain file name, checked like the member names of archives
//!   ([`checked_file_name`], which uses `safe_member` of the extraction
//!   checks); a name that is not is reported and its file skipped, so nothing
//!   is ever written outside the target folder. Damage (bad characters, a
//!   CRC mismatch, a missing end) is a job error; the decoded data is kept.

use std::ffi::OsStr;
use std::io::{self, BufReader, Read, Write};

use serde::{Deserialize, Serialize};

use crate::checksum::{child_location, file_name};
use crate::fileops::fault::{self, Point};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, JobProgress, Operation, Outcome, Plan};
use crate::policy::FsOperation;
use crate::split::{
    Conflicts, Resolution, Staged, exists, fill, make_missing_folder, narrower, part_name, path_of,
    source_mode, split_part_name,
};
use crate::{Location, VfsError};

use lcmd_formats::coding::{
    Base64Encoder, MimeEncoder, UuAlphabet, UuEncoder, YencEncoder, YencPartSpec, decode,
};
pub use lcmd_formats::coding::{
    Damage, DecodeError, DecodeSink, FileStart, Format, LineOut, MAX_FILES, MAX_LINE,
    MAX_MIME_DEPTH, Problem,
};

const BUFFER: usize = 256 * 1024;

/// The longest file name accepted from a header (bytes).
pub const MAX_NAME_BYTES: usize = 255;

/// The most parts one encoded file is split into.
pub const MAX_PARTS: u64 = crate::split::MAX_PARTS;

// ----------------------------------------------------------------------------
// Options

/// What the part size counts. Unknown values in the file fall back to KiB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitUnit {
    /// Lines of the encoded text (yEnc: lines of data).
    Lines,
    MiB,
    // Last: `serde(other)` must be.
    #[default]
    #[serde(other)]
    KiB,
}

impl SplitUnit {
    pub const ALL: [Self; 3] = [Self::Lines, Self::KiB, Self::MiB];
}

/// How the encoded output is cut into parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SplitBy {
    #[default]
    None,
    /// At most this many bytes per part, cut after a whole line (a single
    /// line longer than that is cut where the limit falls).
    Bytes(u64),
    /// This many lines per part.
    Lines(u64),
}

impl SplitBy {
    /// From the dialog's amount and unit; `None` for a zero amount.
    #[must_use]
    pub fn from_amount(amount: u64, unit: SplitUnit) -> Option<Self> {
        if amount == 0 {
            return None;
        }
        Some(match unit {
            SplitUnit::Lines => Self::Lines(amount),
            SplitUnit::KiB => Self::Bytes(amount.checked_mul(1024)?),
            SplitUnit::MiB => Self::Bytes(amount.checked_mul(1024 * 1024)?),
        })
    }
}

/// The choices of the encode dialog, remembered in `state.toml` (`[encode]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EncodeConfig {
    pub format: Format,
    /// Characters per line (Base64, yEnc, MIME).
    pub line_length: u32,
    /// Base64 only: break lines (off: one line).
    pub wrap: bool,
    pub split: bool,
    pub split_amount: u64,
    pub split_unit: SplitUnit,
}

impl Default for EncodeConfig {
    fn default() -> Self {
        Self {
            format: Format::Base64,
            line_length: 76,
            wrap: true,
            split: false,
            split_amount: 1024,
            split_unit: SplitUnit::KiB,
        }
    }
}

impl EncodeConfig {
    /// The options of a job.
    #[must_use]
    pub fn options(&self) -> EncodeOptions {
        let wanted = usize::try_from(self.line_length).unwrap_or(usize::MAX);
        let line_length = if self.format == Format::Base64 && !self.wrap {
            None
        } else {
            Some(wanted)
        };
        EncodeOptions {
            format: self.format,
            line_length: self.format.line_length(line_length),
            split: if self.split {
                SplitBy::from_amount(self.split_amount, self.split_unit).unwrap_or_default()
            } else {
                SplitBy::None
            },
        }
    }
}

/// The options of an [`EncodeFiles`] job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeOptions {
    pub format: Format,
    /// Characters per line; `None` for unwrapped Base64.
    pub line_length: Option<usize>,
    pub split: SplitBy,
}

// ----------------------------------------------------------------------------
// Names

/// Why a name from a header is not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRefusal {
    Empty,
    /// It holds a control character (NUL, a line break, …).
    Control,
    /// It is absolute, has a drive, climbs out with `..` or names folders.
    Path,
    /// Windows does not allow it (a device name such as `CON`, a reserved
    /// character, a trailing dot or space).
    Reserved,
    TooLong,
}

impl NameRefusal {
    /// The reason, for the user.
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Empty => gettext("the name is empty"),
            Self::Control => gettext("the name contains a control character"),
            Self::Path => gettext("the name is a path, not a plain file name"),
            Self::Reserved => gettext("the name is not allowed on Windows"),
            Self::TooLong => gettext("the name is longer than 255 bytes"),
        }
    }
}

/// `raw` (a name from a header) as the name of a file in the target folder,
/// checked like an archive member name: no control characters, not absolute,
/// no drive, no `..` (the `safe_member` check of the extraction code), no
/// folders, and on Windows (`windows`; tests pass both) no device name or
/// character Windows refuses.
///
/// # Errors
/// [`NameRefusal`] when the name cannot be used.
pub fn checked_file_name(raw: &str, windows: bool) -> Result<String, NameRefusal> {
    let name = raw.trim_matches(|ch: char| ch == ' ' || ch == '\t');
    if name.is_empty() {
        return Err(NameRefusal::Empty);
    }
    if name.chars().any(char::is_control) {
        return Err(NameRefusal::Control);
    }
    // A backslash separates folders in names written on Windows.
    let slashed = name.replace('\\', "/");
    let path = crate::ops::archive::safe_member_name(&slashed).map_err(|_| NameRefusal::Path)?;
    let mut components = path.components();
    let (Some(only), None) = (components.next(), components.next()) else {
        return Err(NameRefusal::Path);
    };
    let only = only.as_os_str().to_string_lossy().into_owned();
    // A drive (`C:`, `C:x`) on any system.
    let bytes = only.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(NameRefusal::Path);
    }
    if only != slashed.trim_start_matches("./") {
        // `safe_member` dropped something (`a/.`, `./a`): not a plain name.
        return Err(NameRefusal::Path);
    }
    if windows
        && matches!(
            lcmd_formats::archive::member_names::windows_component(&only),
            std::borrow::Cow::Owned(_)
        )
    {
        return Err(NameRefusal::Reserved);
    }
    if only.len() > MAX_NAME_BYTES {
        return Err(NameRefusal::TooLong);
    }
    Ok(only)
}

/// The name of a decoded file when the input has no header (plain Base64):
/// the input's name without the part number and the encoding's extension
/// (`photo.jpg.b64.001` → `photo.jpg`); `name.decoded` when there is no such
/// extension.
#[must_use]
pub fn fallback_name(input: &str) -> String {
    let base = split_part_name(input).map_or(input, |(base, _)| base);
    let stripped = base.rsplit_once('.').and_then(|(stem, extension)| {
        let known = [
            "b64", "base64", "txt", "asc", "uue", "uu", "xxe", "yenc", "ntx",
        ];
        (known
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
            && !stem.is_empty())
        .then_some(stem)
    });
    match stripped {
        Some(stem) => stem.to_owned(),
        None => format!("{base}.decoded"),
    }
}

/// A name as written into a header: control characters (which would end the
/// header line) become `_`.
#[must_use]
pub fn header_name(name: &str) -> String {
    name.chars()
        .map(|ch| if ch.is_control() { '_' } else { ch })
        .collect()
}

/// The name of the encoded file of `name`.
#[must_use]
pub fn encoded_name(name: &str, format: Format) -> String {
    format!("{name}.{}", format.extension())
}

/// The name of the MIME message for `names` (the files in it).
#[must_use]
pub fn message_name(names: &[String]) -> String {
    match names {
        [one] => encoded_name(one, Format::Mime),
        _ => format!("{}.{}", gettext("attachments"), Format::Mime.extension()),
    }
}

/// Sorts the inputs of a decoding by file name, so the parts of a set
/// (`a.uue.001`, `a.uue.002`, …) are read in order.
pub fn decode_order(inputs: &mut [Location]) {
    inputs.sort_by_cached_key(file_name);
}

// ----------------------------------------------------------------------------
// Reading with progress and cancel

/// Reads the inputs one after another, counting bytes for the progress and
/// stopping when the job is cancelled (checked for every chunk).
struct Inputs<'a> {
    ctx: &'a JobCtx,
    locations: &'a [Location],
    index: usize,
    current: Option<Box<dyn Read + Send + 'a>>,
    done: u64,
    total: u64,
}

/// The error a cancelled read returns.
fn cancelled() -> io::Error {
    io::Error::other(VfsError::Cancelled)
}

impl Read for Inputs<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.ctx.is_cancelled() {
                return Err(cancelled());
            }
            self.ctx.wait_if_paused();
            if self.current.is_none() {
                let Some(location) = self.locations.get(self.index) else {
                    return Ok(0);
                };
                let vfs = self.ctx.registry.resolve(location);
                let reader = vfs
                    .open_read_with_cancel(location, &self.ctx.cancel)
                    .map_err(|error| io::Error::other(error.to_string()))?;
                self.current = Some(reader);
                let mut progress = self.ctx.progress();
                progress.current = Some(location.clone());
                progress.files_done = self.index as u64;
                self.ctx.set_progress(progress);
            }
            let Some(reader) = self.current.as_mut() else {
                continue;
            };
            let count = reader.read(buffer)?;
            if count == 0 {
                self.current = None;
                self.index += 1;
                continue;
            }
            self.done += count as u64;
            let mut progress = self.ctx.progress();
            progress.bytes_done = self.done;
            progress.bytes_total = self.total.max(self.done);
            self.ctx.set_progress(progress);
            return Ok(count);
        }
    }
}

// ----------------------------------------------------------------------------
// Decoding

/// Writes the decoded files into the target folder.
struct Writer<'a> {
    ctx: &'a JobCtx,
    target_dir: &'a Location,
    /// The first input: where problems are reported, and the source of the
    /// name of plain Base64.
    input: &'a Location,
    conflicts: Conflicts,
    current: Option<(Location, Staged, Box<dyn Write + Send>)>,
    /// The name of the current file, for messages.
    current_name: String,
    /// What the decoded files may be given ([`Staged::for_target`]).
    mode: Option<u32>,
    errors: Vec<JobError>,
    skipped: Vec<Location>,
    /// The user cancelled at a conflict question.
    aborted: bool,
}

impl Writer<'_> {
    fn error(&mut self, location: Location, message: impl Into<FailureText>) {
        self.errors.push(JobError {
            location,
            message: message.into(),
        });
    }
}

impl DecodeSink for Writer<'_> {
    fn start(&mut self, file: &FileStart) -> io::Result<bool> {
        let raw = match &file.name {
            Some(name) => name.clone(),
            None => fallback_name(&file_name(self.input)),
        };
        let name = match checked_file_name(&raw, cfg!(windows)) {
            Ok(name) => name,
            Err(refusal) => {
                // Translators: {name} is a file name from an encoded file, {reason} why it is not used.
                let message = gettext("{name} was not decoded: {reason}").fill(&[
                    ("name", &raw.escape_debug().to_string()),
                    ("reason", &refusal.describe()),
                ]);
                self.error(self.input.clone(), message);
                return Ok(false);
            }
        };
        let Some(target) = child_location(self.target_dir, OsStr::new(&name)) else {
            self.error(self.input.clone(), VfsError::Unsupported.to_string());
            return Ok(false);
        };
        let vfs = self.ctx.registry.resolve(&target);
        let target = if exists(vfs.as_ref(), &target, &self.ctx.cancel) {
            match self.conflicts.resolve(self.ctx, self.input, &target, true) {
                Resolution::Write(target) => target,
                Resolution::Skip => {
                    self.skipped.push(target);
                    return Ok(false);
                }
                Resolution::Abort => {
                    self.aborted = true;
                    return Err(cancelled());
                }
            }
        } else {
            target
        };
        let opened = Staged::for_target(self.ctx, &target, true, self.mode).and_then(|staged| {
            let output = staged.open(self.ctx)?;
            Ok((staged, output))
        });
        match opened {
            Ok((staged, output)) => {
                self.current_name = name;
                self.current = Some((target, staged, output));
                Ok(true)
            }
            Err(VfsError::Cancelled) => Err(cancelled()),
            Err(error) => {
                self.error(target, FailureText::of(&error));
                Ok(false)
            }
        }
    }

    fn data(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.current {
            Some((_, staged, output)) => fault::hit(Point::Write, path_of(&staged.written))
                .and_then(|()| output.write_all(bytes)),
            None => Ok(()),
        }
    }

    fn finish(&mut self, damage: &[Damage]) -> io::Result<()> {
        let Some((target, staged, mut output)) = self.current.take() else {
            return Ok(());
        };
        let flushed = output.flush();
        drop(output);
        if self.ctx.is_cancelled() {
            // Cut off by the cancel: incomplete, so it goes.
            staged.discard(self.ctx);
            return Ok(());
        }
        let reasons: Vec<String> = damage.iter().map(Damage::describe).collect();
        let problems = reasons.join("; ");
        // A damaged result replaces nothing.
        if !damage.is_empty() && staged.replacing {
            staged.discard(self.ctx);
            // Translators: {name} is a decoded file, {problems} what is wrong with it. A file with
            // that name was there already and stays as it was.
            let message = gettext("{name} is damaged: {problems}. The existing file was kept.")
                .fill(&[("name", &self.current_name), ("problems", &problems)]);
            self.error(target, message);
            return Ok(());
        }
        staged.keep_mode(self.ctx, false);
        let finished = flushed.and_then(|()| {
            staged
                .commit(self.ctx)
                .map_err(|error| io::Error::other(error.to_string()))
        });
        if let Err(error) = finished {
            staged.discard(self.ctx);
            self.error(target, error.to_string());
            return Ok(());
        }
        if !damage.is_empty() {
            // Translators: {name} is a decoded file, {problems} what is wrong with it.
            let message = gettext("{name} is damaged: {problems}")
                .fill(&[("name", &self.current_name), ("problems", &problems)]);
            self.error(target, message);
        }
        Ok(())
    }

    fn problem(&mut self, problem: Problem) {
        self.error(self.input.clone(), problem.describe());
    }
}

/// Decodes files (a job). See the module documentation.
pub struct DecodeFiles {
    /// The inputs, in the order they are read (see [`decode_order`]).
    pub inputs: Vec<Location>,
    /// The folder the decoded files go to.
    pub target_dir: Location,
    make_folder: bool,
    total: u64,
    /// The permission bits every input has.
    mode: Option<u32>,
}

impl DecodeFiles {
    /// Creates the target folder, with its missing parents, when the job runs.
    #[must_use]
    pub fn making_folder(mut self, make: bool) -> Self {
        self.make_folder = make;
        self
    }

    #[must_use]
    pub fn new(inputs: Vec<Location>, target_dir: Location) -> Self {
        Self {
            inputs,
            target_dir,
            make_folder: false,
            total: 0,
            mode: None,
        }
    }
}

impl Operation for DecodeFiles {
    fn kind(&self) -> JobKind {
        JobKind::Decode
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.inputs, Some(self.target_dir.clone()))
    }

    fn locations(&self) -> Option<Vec<Location>> {
        let mut locations = self.inputs.clone();
        locations.push(self.target_dir.clone());
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::View, &self.inputs, None)
            .map_err(VfsError::Denied)?;
        ctx.registry
            .check(FsOperation::CreateFile, &[], Some(&self.target_dir))
            .map_err(VfsError::Denied)?;
        let mut total = 0_u64;
        self.mode = None;
        for input in &self.inputs {
            let entry = ctx
                .registry
                .resolve(input)
                .stat_with_cancel(input, &ctx.cancel)?;
            if entry.is_dir() {
                return Err(VfsError::Io {
                    location: input.to_string(),
                    source: io::Error::other(gettext("a folder cannot be decoded")),
                });
            }
            total = total.saturating_add(entry.size.unwrap_or(0));
            self.mode = narrower(self.mode, source_mode(input, &entry));
        }
        self.total = total;
        Ok(Plan {
            files: self.inputs.len() as u64,
            bytes: total,
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let ctx: &JobCtx = ctx;
        let Some(first) = self.inputs.first() else {
            return Outcome::Ok;
        };
        if self.make_folder
            && let Err(error) = make_missing_folder(ctx, &self.target_dir)
        {
            return Outcome::Failed(FailureText::of(&error));
        }
        let inputs = Inputs {
            ctx,
            locations: &self.inputs,
            index: 0,
            current: None,
            done: 0,
            total: self.total,
        };
        let mut reader = BufReader::with_capacity(BUFFER, inputs);
        let mut writer = Writer {
            ctx,
            target_dir: &self.target_dir,
            input: first,
            conflicts: Conflicts::new(),
            current: None,
            current_name: String::new(),
            mode: self.mode,
            errors: Vec::new(),
            skipped: Vec::new(),
            aborted: false,
        };
        let result = decode(&mut reader, &mut writer);
        if ctx.is_cancelled() || writer.aborted {
            // The file being written is incomplete; finished ones stay.
            if let Some((_, staged, output)) = writer.current.take() {
                drop(output);
                staged.discard(ctx);
            }
            return Outcome::Cancelled;
        }
        match result {
            Ok(summary) => {
                if summary.files == 0 && writer.errors.is_empty() {
                    return Outcome::Failed(
                        gettext(
                            "No encoded data was found (Base64, UUE, XXE, yEnc or a MIME message).",
                        )
                        .into(),
                    );
                }
            }
            Err(error) => {
                // A failed write is about the file being written.
                let location = match writer.current.take() {
                    Some((target, staged, output)) => {
                        drop(output);
                        staged.discard(ctx);
                        target
                    }
                    None => first.clone(),
                };
                writer.errors.push(JobError {
                    location,
                    message: match &error {
                        DecodeError::Io(error) => FailureText::of_io(error),
                        DecodeError::LineTooLong => error.to_string().into(),
                    },
                });
            }
        }
        ctx.set_progress(JobProgress {
            files_done: self.inputs.len() as u64,
            files_total: self.inputs.len() as u64,
            bytes_done: self.total,
            bytes_total: self.total,
            ..JobProgress::default()
        });
        Outcome::from_results(writer.errors, writer.skipped)
    }
}

// ----------------------------------------------------------------------------
// Encoding

/// Why writing the encoded output stopped early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// The user skipped a name that exists.
    Skip,
    /// The user cancelled at a question, or the job was cancelled.
    Abort,
}

/// How parts begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parts {
    /// One file.
    Whole,
    /// At a byte or line limit.
    Split(SplitBy),
    /// When the encoder says so (yEnc parts).
    Explicit,
}

/// Writes the encoded lines into the output file or its parts.
struct Output<'a> {
    ctx: &'a JobCtx,
    source: &'a Location,
    target_dir: &'a Location,
    /// The name of the (first) output: `name.b64`.
    base: String,
    parts: Parts,
    conflicts: &'a mut Conflicts,
    current: Option<(Staged, Box<dyn Write + Send>)>,
    /// What the files may be given ([`Staged::for_target`]).
    mode: Option<u32>,
    number: u64,
    bytes: u64,
    lines: u64,
    written: Vec<Location>,
    stop: Option<Stop>,
}

impl Output<'_> {
    fn stopped(&mut self, stop: Stop) -> io::Error {
        self.stop = Some(stop);
        cancelled()
    }

    fn close(&mut self) -> io::Result<()> {
        if let Some((staged, mut output)) = self.current.take() {
            let finished = output.flush().and_then(|()| {
                drop(output);
                staged.keep_mode(self.ctx, false);
                staged
                    .commit(self.ctx)
                    .map_err(|error| io::Error::other(error.to_string()))
            });
            if let Err(error) = finished {
                staged.discard(self.ctx);
                return Err(error);
            }
            // A file that replaced another stays: the old one is gone.
            if !staged.replacing {
                self.written.push(staged.target.clone());
            }
        }
        Ok(())
    }

    /// Opens the next part (or the only file).
    fn open_next(&mut self) -> io::Result<()> {
        self.close()?;
        if self.ctx.is_cancelled() {
            return Err(self.stopped(Stop::Abort));
        }
        self.number += 1;
        if self.number > MAX_PARTS {
            return Err(io::Error::other(gettext("too many parts")));
        }
        let name = match self.parts {
            Parts::Whole => self.base.clone(),
            Parts::Split(_) | Parts::Explicit => part_name(&self.base, self.number),
        };
        let target = child_location(self.target_dir, OsStr::new(&name))
            .ok_or_else(|| io::Error::other(VfsError::Unsupported.to_string()))?;
        let vfs = self.ctx.registry.resolve(&target);
        let target = if exists(vfs.as_ref(), &target, &self.ctx.cancel) {
            // A part keeps its number: no renaming.
            let rename = self.parts == Parts::Whole;
            match self
                .conflicts
                .resolve(self.ctx, self.source, &target, rename)
            {
                Resolution::Write(target) => target,
                Resolution::Skip => return Err(self.stopped(Stop::Skip)),
                Resolution::Abort => return Err(self.stopped(Stop::Abort)),
            }
        } else {
            target
        };
        let staged = Staged::for_target(self.ctx, &target, true, self.mode)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let output = staged
            .open(self.ctx)
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.current = Some((staged, output));
        self.bytes = 0;
        self.lines = 0;
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.current.is_none() {
            self.open_next()?;
        }
        if let Some((staged, output)) = &mut self.current {
            fault::hit(Point::Write, path_of(&staged.written))?;
            output.write_all(bytes)?;
        }
        self.bytes += bytes.len() as u64;
        Ok(())
    }

    /// Ends the output: a file is written even for empty output.
    fn finish(&mut self) -> io::Result<()> {
        if self.number == 0 {
            self.open_next()?;
        }
        self.close()
    }
}

impl LineOut for Output<'_> {
    fn line(&mut self, line: &[u8]) -> io::Result<()> {
        if self.current.is_some() {
            let full = match self.parts {
                Parts::Split(SplitBy::Bytes(limit)) => {
                    self.bytes > 0 && self.bytes + line.len() as u64 > limit
                }
                Parts::Split(SplitBy::Lines(limit)) => self.lines >= limit,
                _ => false,
            };
            if full {
                self.open_next()?;
            }
        }
        self.write(line)?;
        self.lines += 1;
        Ok(())
    }

    fn text(&mut self, mut text: &[u8]) -> io::Result<()> {
        let Parts::Split(SplitBy::Bytes(limit)) = self.parts else {
            return self.write(text);
        };
        while !text.is_empty() {
            if self.current.is_some() && self.bytes >= limit {
                self.open_next()?;
            }
            let room = usize::try_from(limit.saturating_sub(self.bytes))
                .unwrap_or(usize::MAX)
                .clamp(1, text.len());
            let (now, rest) = text.split_at(room);
            self.write(now)?;
            text = rest;
        }
        Ok(())
    }

    fn new_part(&mut self) -> io::Result<()> {
        if self.parts == Parts::Explicit {
            self.open_next()?;
        }
        Ok(())
    }
}

/// The encoder of one file (or of the MIME message).
enum Encoder {
    Base64(Base64Encoder),
    Uu(UuEncoder),
    Yenc(YencEncoder),
    Mime(MimeEncoder),
}

impl Encoder {
    fn data(&mut self, data: &[u8], out: &mut dyn LineOut) -> io::Result<()> {
        match self {
            Self::Base64(encoder) => encoder.data(data, out),
            Self::Uu(encoder) => encoder.data(data, out),
            Self::Yenc(encoder) => encoder.data(data, out),
            Self::Mime(encoder) => encoder.data(data, out),
        }
    }
}

/// Encodes files (a job). See the module documentation.
pub struct EncodeFiles {
    pub sources: Vec<Location>,
    /// The folder the encoded files go to.
    pub target_dir: Location,
    pub options: EncodeOptions,
    make_folder: bool,
    sizes: Vec<u64>,
    /// The permission bits of each source.
    modes: Vec<Option<u32>>,
    total: u64,
}

impl EncodeFiles {
    /// Creates the target folder, with its missing parents, when the job runs.
    #[must_use]
    pub fn making_folder(mut self, make: bool) -> Self {
        self.make_folder = make;
        self
    }

    #[must_use]
    pub fn new(sources: Vec<Location>, target_dir: Location, options: EncodeOptions) -> Self {
        Self {
            sources,
            target_dir,
            options,
            make_folder: false,
            sizes: Vec::new(),
            modes: Vec::new(),
            total: 0,
        }
    }

    /// The names of the files written for these sources (before conflicts):
    /// the first part when split.
    #[must_use]
    pub fn output_names(names: &[String], options: &EncodeOptions) -> Vec<String> {
        let split = options.split != SplitBy::None;
        let base: Vec<String> = if options.format == Format::Mime {
            vec![message_name(names)]
        } else {
            names
                .iter()
                .map(|name| encoded_name(name, options.format))
                .collect()
        };
        if split {
            base.iter().map(|name| part_name(name, 1)).collect()
        } else {
            base
        }
    }

    fn parts(&self) -> Parts {
        match (self.options.format, self.options.split) {
            (_, SplitBy::None) => Parts::Whole,
            (Format::Yenc, _) => Parts::Explicit,
            (_, split) => Parts::Split(split),
        }
    }

    fn yenc_spec(&self, size: u64) -> Option<YencPartSpec> {
        let line = self.options.line_length.unwrap_or(128) as u64;
        let part_size = match self.options.split {
            SplitBy::None => return None,
            SplitBy::Bytes(bytes) => bytes,
            SplitBy::Lines(lines) => lines.saturating_mul(line),
        };
        // Never more parts than a split allows.
        let part_size = part_size.max(size.div_ceil(MAX_PARTS)).max(1);
        Some(YencPartSpec {
            part_size,
            file_size: size,
        })
    }

    /// Streams `source` into `encoder`.
    fn pump(
        ctx: &JobCtx,
        source: &Location,
        encoder: &mut Encoder,
        out: &mut Output<'_>,
        done: &mut u64,
        total: u64,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        let mut input = ctx
            .registry
            .resolve(source)
            .open_read_with_cancel(source, &ctx.cancel)
            .map_err(|error| io::Error::other(error.to_string()))?;
        loop {
            if ctx.is_cancelled() {
                return Err(out.stopped(Stop::Abort));
            }
            ctx.wait_if_paused();
            let count = fill(&mut input, buffer)?;
            if count == 0 {
                return Ok(());
            }
            encoder.data(&buffer[..count], out)?;
            *done += count as u64;
            let mut progress = ctx.progress();
            progress.bytes_done = *done;
            progress.bytes_total = total.max(*done);
            progress.current = Some(source.clone());
            ctx.set_progress(progress);
        }
    }

    /// Encodes one source into its own output (not MIME).
    fn encode_one<'a>(
        &'a self,
        ctx: &'a JobCtx,
        index: usize,
        conflicts: &'a mut Conflicts,
        done: &mut u64,
        buffer: &mut [u8],
    ) -> (Result<(), io::Error>, Output<'a>) {
        let source = &self.sources[index];
        let name = file_name(source);
        let header = header_name(&name);
        let size = self.sizes.get(index).copied().unwrap_or(0);
        let mut out = Output {
            ctx,
            source,
            target_dir: &self.target_dir,
            base: encoded_name(&name, self.options.format),
            parts: self.parts(),
            conflicts,
            current: None,
            mode: self.modes.get(index).copied().flatten(),
            number: 0,
            bytes: 0,
            lines: 0,
            written: Vec::new(),
            stop: None,
        };
        let mut encoder = match self.options.format {
            Format::Base64 => Encoder::Base64(Base64Encoder::new(self.options.line_length, b"\n")),
            Format::Uue => Encoder::Uu(UuEncoder::new(UuAlphabet::Uu)),
            Format::Xxe => Encoder::Uu(UuEncoder::new(UuAlphabet::Xx)),
            Format::Yenc => Encoder::Yenc(YencEncoder::new(
                &header,
                size,
                self.options.line_length.unwrap_or(128),
                self.yenc_spec(size),
            )),
            Format::Mime => unreachable!("MIME is encoded as one message"),
        };
        let result = (|| {
            if let Encoder::Uu(encoder) = &encoder {
                encoder.begin(&header, &mut out)?;
            }
            Self::pump(
                ctx,
                source,
                &mut encoder,
                &mut out,
                done,
                self.total,
                buffer,
            )?;
            match &mut encoder {
                Encoder::Base64(encoder) => encoder.finish(&mut out)?,
                Encoder::Uu(encoder) => encoder.finish(&mut out)?,
                Encoder::Yenc(encoder) => encoder.finish(&mut out)?,
                Encoder::Mime(_) => {}
            }
            out.finish()
        })();
        (result, out)
    }

    /// Encodes all sources into one MIME message.
    fn encode_message<'a>(
        &'a self,
        ctx: &'a JobCtx,
        conflicts: &'a mut Conflicts,
        done: &mut u64,
        buffer: &mut [u8],
    ) -> (Result<(), io::Error>, Output<'a>) {
        let names: Vec<String> = self.sources.iter().map(file_name).collect();
        let first = &self.sources[0];
        let mut out = Output {
            ctx,
            source: first,
            target_dir: &self.target_dir,
            base: message_name(&names),
            parts: self.parts(),
            conflicts,
            current: None,
            mode: self.modes.iter().copied().fold(None, narrower),
            number: 0,
            bytes: 0,
            lines: 0,
            written: Vec::new(),
            stop: None,
        };
        let line = self.options.line_length.unwrap_or(76);
        let result = (|| {
            let mut message = MimeEncoder::new(line);
            message.begin(&mut out)?;
            for (source, name) in self.sources.iter().zip(&names) {
                message.begin_file(&header_name(name), &mut out)?;
                let mut encoder = Encoder::Mime(message);
                Self::pump(
                    ctx,
                    source,
                    &mut encoder,
                    &mut out,
                    done,
                    self.total,
                    buffer,
                )?;
                let Encoder::Mime(back) = encoder else {
                    unreachable!("the encoder is the message");
                };
                message = back;
                message.end_file(&mut out)?;
            }
            message.finish(&mut out)?;
            out.finish()
        })();
        (result, out)
    }

    fn clean_up(ctx: &JobCtx, written: &[Location]) {
        for location in written {
            let _ = ctx.registry.resolve(location).remove(location, false);
        }
    }
}

impl Operation for EncodeFiles {
    fn kind(&self) -> JobKind {
        JobKind::Encode
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.sources, Some(self.target_dir.clone()))
    }

    fn locations(&self) -> Option<Vec<Location>> {
        let mut locations = self.sources.clone();
        locations.push(self.target_dir.clone());
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::View, &self.sources, None)
            .map_err(VfsError::Denied)?;
        ctx.registry
            .check(FsOperation::CreateFile, &[], Some(&self.target_dir))
            .map_err(VfsError::Denied)?;
        self.sizes.clear();
        self.modes.clear();
        for source in &self.sources {
            let entry = ctx
                .registry
                .resolve(source)
                .stat_with_cancel(source, &ctx.cancel)?;
            if entry.is_dir() {
                return Err(VfsError::Io {
                    location: source.to_string(),
                    source: io::Error::other(gettext("a folder cannot be encoded")),
                });
            }
            self.sizes.push(entry.size.unwrap_or(0));
            self.modes.push(source_mode(source, &entry));
        }
        self.total = self.sizes.iter().sum();
        Ok(Plan {
            files: self.sources.len() as u64,
            bytes: self.total,
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let ctx: &JobCtx = ctx;
        if self.sources.is_empty() {
            return Outcome::Ok;
        }
        if self.make_folder
            && let Err(error) = make_missing_folder(ctx, &self.target_dir)
        {
            return Outcome::Failed(FailureText::of(&error));
        }
        let mut conflicts = Conflicts::new();
        let mut buffer = vec![0_u8; BUFFER];
        let mut done = 0_u64;
        let mut errors = Vec::new();
        let mut skipped = Vec::new();
        let jobs: Vec<Option<usize>> = if self.options.format == Format::Mime {
            vec![None]
        } else {
            (0..self.sources.len()).map(Some).collect()
        };
        for job in jobs {
            let (result, out) = match job {
                Some(index) => self.encode_one(ctx, index, &mut conflicts, &mut done, &mut buffer),
                None => self.encode_message(ctx, &mut conflicts, &mut done, &mut buffer),
            };
            let Output {
                written,
                stop,
                source,
                current,
                ..
            } = out;
            // Still open after a failure: the part in work goes.
            if let Some((staged, output)) = current {
                drop(output);
                staged.discard(ctx);
            }
            match (result, stop) {
                (Ok(()), _) => {}
                (Err(_), Some(Stop::Abort)) => {
                    Self::clean_up(ctx, &written);
                    return Outcome::Cancelled;
                }
                (Err(_), Some(Stop::Skip)) => {
                    // The parts written before the skipped one are of no use.
                    Self::clean_up(ctx, &written);
                    skipped.push(source.clone());
                }
                (Err(error), None) => {
                    Self::clean_up(ctx, &written);
                    errors.push(JobError {
                        location: source.clone(),
                        message: FailureText::of_io(&error),
                    });
                }
            }
            let mut progress = ctx.progress();
            progress.files_done += 1;
            ctx.set_progress(progress);
        }
        ctx.set_progress(JobProgress {
            files_done: self.sources.len() as u64,
            files_total: self.sources.len() as u64,
            bytes_done: self.total,
            bytes_total: self.total,
            ..JobProgress::default()
        });
        Outcome::from_results(errors, skipped)
    }
}

#[cfg(test)]
mod tests;
