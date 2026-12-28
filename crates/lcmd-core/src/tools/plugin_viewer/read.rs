//! One request to a viewer provider. Called on a worker thread; it blocks
//! until the plugin has answered, the request is cancelled or the plugin is
//! given up.
//!
//! Every number and text of the plugin is checked here: the answer must be of
//! a kind the manifest lists, the data of a picture exactly as long as stated,
//! and everything else is cut at the limits of the protocol.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcmd_formats::image::{self, RgbaPicture};
use serde_json::Value;

use super::{PluginViewers, Provider};
use crate::CancelToken;
use crate::i18n::{Fill as _, gettext};
use crate::plugins::protocol::message::Source;
use crate::plugins::protocol::viewer::{
    self, Give, MAX_CELL, MAX_CELLS, MAX_COLUMNS, MAX_MARKDOWN_BYTES, MAX_ROWS, MAX_SPANS,
    MAX_TEXT_BYTES, PictureInfo, PictureLayout, PictureParams, PictureRefusal, PixelFormat,
    ShowParams, ShowPart, ShowReply,
};
use crate::plugins::{Call, Callbacks, Event};
use crate::viewer::markdown::{self, Document};
use crate::viewer::syntax::{Span, TokenKind};

/// The id of the file in every request: there is only one source.
const SOURCE: u32 = 1;
/// How much of a file is read to find the orientation the plugin left to lcmd.
const EXIF_BYTES: u64 = 1024 * 1024;

/// The file a plugin is asked about.
#[derive(Clone, Debug)]
pub struct Subject {
    /// The name the plugin is told.
    pub name: String,
    pub input: Input,
}

#[derive(Clone, Debug)]
pub enum Input {
    /// A file: the file itself, whose path the plugin gets (`tell_path`), or
    /// a temporary copy that it reads through lcmd.
    File { path: PathBuf, tell_path: bool },
    /// The content in memory.
    Bytes(Arc<[u8]>),
}

/// Why there is nothing to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Cancelled,
    /// A sentence that names the plugin.
    Message(String),
}

/// The pixels of a picture.
pub enum Pixels {
    Rgba(RgbaPicture),
    /// A PNG file whose size is the stated one.
    Png(Vec<u8>),
}

/// A checked answer of `viewer.picture`.
pub struct PluginPicture {
    pub pixels: Pixels,
    pub width: u32,
    pub height: u32,
    /// The Exif orientation still to be applied; 1: none.
    pub orientation: u8,
}

/// The highlighting of the lines of a text, by line number.
pub type SpanMap = HashMap<u64, Vec<Span>>;

/// A checked answer of `viewer.show`.
pub enum Shown {
    /// UTF-8 text in a temporary file.
    Text {
        file: tempfile::TempPath,
        spans: Arc<SpanMap>,
        cut: bool,
    },
    Markdown(Document),
    /// A table, or (with `columns` empty) pairs of a key and a value.
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
        cut: bool,
    },
}

/// Asks `provider` for the picture of `subject`, at most `max_edge` pixels on
/// a side where the plugin can; the result is not scaled by lcmd. `limit` is
/// the longest the whole request may take.
pub fn picture(
    viewers: &PluginViewers,
    provider: &Provider,
    subject: &Subject,
    max_edge: Option<u32>,
    limit: Option<Duration>,
    cancel: &CancelToken,
) -> Result<PluginPicture, Failure> {
    let ask = Ask::new(viewers, provider, subject, limit)?;
    let params = PictureParams {
        id: provider.table.id.clone(),
        source: ask.source.clone(),
        max_edge,
    };
    let mut call = ask.open(viewer::PICTURE, &params, cancel)?;
    let mut incoming: Option<Incoming> = None;
    while let Some(event) = ask.next(&mut call)? {
        match event {
            Event::Partial(value) => {
                if incoming.is_some() {
                    return Err(ask.invalid());
                }
                let info: PictureInfo = serde_json::from_value(value).map_err(|_| ask.invalid())?;
                let layout = info.layout().map_err(|refusal| match refusal {
                    PictureRefusal::TooLarge => ask.too_large(),
                    PictureRefusal::Wrong => ask.wrong_size(),
                })?;
                incoming = Some(Incoming::new(info, layout).ok_or_else(|| ask.too_large())?);
            }
            Event::Data(bytes) => {
                let incoming = incoming.as_mut().ok_or_else(|| ask.invalid())?;
                if !incoming.take(&bytes) {
                    return Err(ask.wrong_size());
                }
            }
            Event::Done(_) => {
                let incoming = incoming.take().ok_or_else(|| ask.invalid())?;
                let info = incoming.info;
                let layout = incoming.layout;
                let pixels = incoming.finish().ok_or_else(|| ask.wrong_size())?;
                let orientation = match (info.oriented, info.orientation) {
                    (true, _) => 1,
                    (false, Some(given)) => given,
                    (false, None) => ask.exif_orientation(),
                };
                return Ok(PluginPicture {
                    pixels,
                    width: layout.width,
                    height: layout.height,
                    orientation: if (1..=8).contains(&orientation) {
                        orientation
                    } else {
                        1
                    },
                });
            }
            Event::Progress(_) | Event::DataEnd => {}
        }
    }
    Err(ask.invalid())
}

fn failed(error: &io::Error) -> Failure {
    Failure::Message(error.to_string())
}

/// The data of a picture as it arrives.
struct Incoming {
    info: PictureInfo,
    layout: PictureLayout,
    received: u64,
    bytes: Vec<u8>,
}

impl Incoming {
    /// `None` when there is no memory for it.
    fn new(info: PictureInfo, layout: PictureLayout) -> Option<Self> {
        let mut bytes = Vec::new();
        if info.format == PixelFormat::Rgba {
            let pixels = u64::from(layout.width) * u64::from(layout.height) * 4;
            bytes
                .try_reserve_exact(usize::try_from(pixels).ok()?)
                .ok()?;
        }
        Some(Self {
            info,
            layout,
            received: 0,
            bytes,
        })
    }

    /// Adds data; `false` when there is more than stated.
    fn take(&mut self, mut data: &[u8]) -> bool {
        let Some(total) = self.received.checked_add(data.len() as u64) else {
            return false;
        };
        if total > self.layout.bytes {
            return false;
        }
        match self.info.format {
            PixelFormat::Png => self.bytes.extend_from_slice(data),
            // Only the pixels of each row are kept, not its padding.
            PixelFormat::Rgba => {
                let stride = self.layout.stride;
                let row = self.layout.width as usize * 4;
                let mut at = usize::try_from(self.received % stride as u64).unwrap_or(0);
                while !data.is_empty() {
                    let (here, rest) = data.split_at(data.len().min(stride - at));
                    if at < row {
                        self.bytes
                            .extend_from_slice(&here[..here.len().min(row - at)]);
                    }
                    at = 0;
                    data = rest;
                }
            }
        }
        self.received = total;
        true
    }

    /// The picture; `None` when data is missing or the PNG is not what was
    /// stated.
    fn finish(mut self) -> Option<Pixels> {
        match self.info.format {
            PixelFormat::Png => (png_size(&self.bytes)
                == Some((self.layout.width, self.layout.height)))
            .then_some(Pixels::Png(self.bytes)),
            PixelFormat::Rgba => {
                if self.received != self.layout.bytes {
                    return None;
                }
                if !self.info.alpha {
                    for pixel in self.bytes.as_chunks_mut::<4>().0 {
                        pixel[3] = 255;
                    }
                }
                RgbaPicture::from_pixels(self.layout.width, self.layout.height, self.bytes)
                    .ok()
                    .map(Pixels::Rgba)
            }
        }
    }
}

/// The size a PNG file states in its header.
fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let header = bytes.get(..24)?;
    if header[..8] != *b"\x89PNG\r\n\x1a\n" || header[12..16] != *b"IHDR" {
        return None;
    }
    let number = |at: usize| Some(u32::from_be_bytes(header[at..at + 4].try_into().ok()?));
    Some((number(16)?, number(20)?))
}

/// Turns and scales the decoded pixels of a plugin's picture; `None` when
/// there is no memory for it.
#[must_use]
pub fn adjust(picture: RgbaPicture, orientation: u8, max_edge: Option<u32>) -> Option<RgbaPicture> {
    image::adjust(picture, orientation, max_edge).ok()
}

/// Asks `provider` what to show of `subject`.
pub fn show(
    viewers: &PluginViewers,
    provider: &Provider,
    subject: &Subject,
    cancel: &CancelToken,
) -> Result<Shown, Failure> {
    let ask = Ask::new(viewers, provider, subject, None)?;
    let params = ShowParams {
        id: provider.table.id.clone(),
        source: ask.source.clone(),
    };
    let mut call = ask.open(viewer::SHOW, &params, cancel)?;
    let mut content: Option<Content> = None;
    let mut spans = SpanMap::new();
    let mut spans_left = MAX_SPANS;
    while let Some(event) = ask.next(&mut call)? {
        match event {
            Event::Partial(value) => {
                let part: ShowPart = serde_json::from_value(value).map_err(|_| ask.invalid())?;
                if content.is_none() {
                    content = Some(ask.start(&part)?);
                } else if part.show_as.is_some() || part.columns.is_some() {
                    return Err(ask.invalid());
                }
                let Some(content) = content.as_mut() else {
                    return Err(ask.invalid());
                };
                if let Some(found) = part.spans {
                    if !matches!(content, Content::Text { .. }) {
                        return Err(ask.invalid());
                    }
                    add_spans(&mut spans, &mut spans_left, found);
                }
                if let Some(rows) = part.rows {
                    let Content::Table(table) = content else {
                        return Err(ask.invalid());
                    };
                    table.add(rows);
                    if table.cut {
                        break;
                    }
                }
            }
            Event::Data(bytes) => {
                let done = match content.as_mut() {
                    Some(Content::Text { writer, size, cut }) => {
                        let left = MAX_TEXT_BYTES - *size;
                        let take = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                        writer
                            .write_all(&bytes[..take])
                            .map_err(|error| failed(&error))?;
                        *size += take as u64;
                        *cut = take < bytes.len();
                        *cut
                    }
                    Some(Content::Markdown { text, cut }) => {
                        let left =
                            usize::try_from(MAX_MARKDOWN_BYTES).unwrap_or(usize::MAX) - text.len();
                        text.extend_from_slice(&bytes[..bytes.len().min(left)]);
                        *cut = bytes.len() > left;
                        *cut
                    }
                    _ => return Err(ask.invalid()),
                };
                // Enough: the rest is not asked for.
                if done {
                    break;
                }
            }
            Event::Done(value) => {
                let reply: ShowReply = serde_json::from_value(value).unwrap_or_default();
                if reply.more {
                    match content.as_mut() {
                        Some(Content::Text { cut, .. } | Content::Markdown { cut, .. }) => {
                            *cut = true;
                        }
                        Some(Content::Table(table)) => table.cut = true,
                        None => {}
                    }
                }
                break;
            }
            Event::Progress(_) | Event::DataEnd => {}
        }
    }
    drop(call);
    finish(content.ok_or_else(|| ask.invalid())?, spans, cancel)
}

fn finish(content: Content, spans: SpanMap, cancel: &CancelToken) -> Result<Shown, Failure> {
    Ok(match content {
        Content::Text {
            mut writer, cut, ..
        } => {
            writer.flush().map_err(|error| failed(&error))?;
            let file = writer
                .into_inner()
                .map_err(|error| failed(error.error()))?
                .into_temp_path();
            Shown::Text {
                file,
                spans: Arc::new(spans),
                cut,
            }
        }
        Content::Markdown { text, cut } => {
            let mut text = String::from_utf8_lossy(&text).into_owned();
            // Whole lines only.
            if cut && let Some(end) = text.rfind('\n') {
                text.truncate(end + 1);
            }
            Shown::Markdown(markdown::parse(&text, cut, cancel).ok_or(Failure::Cancelled)?)
        }
        Content::Table(table) => Shown::Table {
            columns: table.columns,
            rows: table.rows,
            cut: table.cut,
        },
    })
}

/// What `viewer.show` is sending.
enum Content {
    Text {
        writer: io::BufWriter<tempfile::NamedTempFile>,
        size: u64,
        cut: bool,
    },
    Markdown {
        text: Vec<u8>,
        cut: bool,
    },
    Table(Table),
}

struct Table {
    /// Empty for pairs of a key and a value.
    columns: Vec<String>,
    /// The number of cells of a row.
    width: usize,
    rows: Vec<Vec<String>>,
    cut: bool,
}

impl Table {
    /// Keeps the rows up to the limits; a row is made as wide as the table.
    fn add(&mut self, rows: Vec<Vec<String>>) {
        for row in rows {
            if self.rows.len() >= MAX_ROWS || (self.rows.len() + 1) * self.width > MAX_CELLS {
                self.cut = true;
                return;
            }
            let mut cells: Vec<String> = row.iter().take(self.width).map(|c| cell(c)).collect();
            cells.resize(self.width, String::new());
            self.rows.push(cells);
        }
    }
}

/// A text of a cell, without control characters and not too long.
fn cell(text: &str) -> String {
    crate::plugin_fields::clean_text_to(text, MAX_CELL)
        .map(|text| text.to_string())
        .unwrap_or_default()
}

fn add_spans(spans: &mut SpanMap, left: &mut usize, found: Vec<(u64, u32, u32, String)>) {
    for (line, start, end, kind) in found {
        let Some(kind) = TokenKind::ALL.into_iter().find(|k| k.name() == kind) else {
            continue;
        };
        if start >= end || *left == 0 {
            continue;
        }
        *left -= 1;
        spans
            .entry(line)
            .or_default()
            .push(Span { start, end, kind });
    }
}

/// The spans of a line of `text`, sorted, without overlaps, inside the text and
/// on its characters.
#[must_use]
pub fn spans_of_line(spans: &SpanMap, line: u64, text: &str) -> Vec<Span> {
    let Some(found) = spans.get(&line) else {
        return Vec::new();
    };
    let mut found = found.clone();
    found.sort_by_key(|span| span.start);
    let mut kept = Vec::with_capacity(found.len());
    let mut after = 0;
    for mut span in found {
        span.end = span.end.min(u32::try_from(text.len()).unwrap_or(u32::MAX));
        let inside = span.start >= after
            && span.start < span.end
            && text.is_char_boundary(span.start as usize)
            && text.is_char_boundary(span.end as usize);
        if inside {
            after = span.end;
            kept.push(span);
        }
    }
    kept
}

/// What both methods share: the source, the deadline and the errors.
struct Ask<'a> {
    provider: &'a Provider,
    host: Arc<crate::plugins::PluginHost>,
    source: Source,
    contents: Arc<Contents>,
    deadline: Option<Instant>,
}

impl<'a> Ask<'a> {
    fn new(
        viewers: &PluginViewers,
        provider: &'a Provider,
        subject: &Subject,
        limit: Option<Duration>,
    ) -> Result<Self, Failure> {
        let name = provider.plugin_name.as_str();
        let host = viewers.host_of(provider).ok_or_else(|| {
            // Translators: {plugin} is the name of a plugin.
            Failure::Message(
                gettext("The plugin “{plugin}” is turned off").fill(&[("plugin", &name)]),
            )
        })?;
        let (size, path) = match &subject.input {
            Input::Bytes(bytes) => (bytes.len() as u64, None),
            Input::File { path, tell_path } => {
                let size = path
                    .metadata()
                    .map_err(|error| Failure::Message(error.to_string()))?
                    .len();
                (size, tell_path.then(|| path.to_str()).flatten())
            }
        };
        Ok(Self {
            provider,
            host,
            source: Source {
                id: SOURCE,
                name: subject.name.clone(),
                size: Some(size),
                path: path.map(str::to_owned),
            },
            contents: Arc::new(Contents {
                input: subject.input.clone(),
                file: Mutex::default(),
            }),
            deadline: limit.map(|limit| Instant::now() + limit),
        })
    }

    fn open(
        &self,
        method: &str,
        params: &impl serde::Serialize,
        cancel: &CancelToken,
    ) -> Result<Call, Failure> {
        let params: Value = serde_json::to_value(params).map_err(|_| self.invalid())?;
        self.host
            .open(
                &self.provider.plugin,
                method,
                params,
                Arc::clone(&self.contents) as Arc<dyn Callbacks>,
                cancel,
            )
            .map_err(|error| failure(&error, cancel))
    }

    fn next(&self, call: &mut Call) -> Result<Option<Event>, Failure> {
        let event = call
            .next_event()
            .map_err(|error| failure(&error, &CancelToken::default()))?;
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() > deadline)
        {
            return Err(self.about(
                // Translators: {plugin} is the name of a plugin.
                gettext("The plugin “{plugin}” took too long"),
            ));
        }
        Ok(event)
    }

    /// The content that the first partial result announces.
    fn start(&self, part: &ShowPart) -> Result<Content, Failure> {
        let give = part
            .show_as
            .as_deref()
            .and_then(Give::parse)
            .filter(|give| self.provider.table.gives.contains(give))
            .ok_or_else(|| self.invalid())?;
        if (give == Give::Table) != part.columns.is_some() {
            return Err(self.invalid());
        }
        Ok(match give {
            Give::Picture => return Err(self.invalid()),
            Give::Text => {
                let file = lcmd_vfs::temp::file("lcmd-plugin-text-", "")
                    .map_err(|error| failed(&error))?;
                Content::Text {
                    writer: io::BufWriter::new(file),
                    size: 0,
                    cut: false,
                }
            }
            Give::Markdown => Content::Markdown {
                text: Vec::new(),
                cut: false,
            },
            Give::Rows => Content::Table(Table {
                columns: Vec::new(),
                width: 2,
                rows: Vec::new(),
                cut: false,
            }),
            Give::Table => {
                let columns = part.columns.as_deref().unwrap_or_default();
                if columns.is_empty() || columns.len() > MAX_COLUMNS {
                    return Err(self.invalid());
                }
                Content::Table(Table {
                    columns: columns.iter().map(|c| cell(c)).collect(),
                    width: columns.len(),
                    rows: Vec::new(),
                    cut: false,
                })
            }
        })
    }

    fn about(&self, sentence: String) -> Failure {
        Failure::Message(sentence.fill(&[("plugin", &self.provider.plugin_name)]))
    }

    fn invalid(&self) -> Failure {
        // Translators: {plugin} is the name of a plugin.
        self.about(gettext(
            "The plugin “{plugin}” sent an answer that cannot be used",
        ))
    }

    fn too_large(&self) -> Failure {
        // Translators: {plugin} is the name of a plugin.
        self.about(gettext(
            "The plugin “{plugin}” sent a picture that is too large",
        ))
    }

    fn wrong_size(&self) -> Failure {
        // Translators: {plugin} is the name of a plugin.
        self.about(gettext(
            "The plugin “{plugin}” sent a picture that does not have the size it states",
        ))
    }

    /// The orientation stored in the file.
    fn exif_orientation(&self) -> u8 {
        let mut start = Vec::new();
        let mut chunk = vec![0; 64 * 1024];
        while (start.len() as u64) < EXIF_BYTES {
            match self.contents.read(
                SOURCE,
                start.len() as u64,
                &mut chunk,
                &CancelToken::default(),
            ) {
                Ok(0) | Err(_) => break,
                Ok(count) => start.extend_from_slice(&chunk[..count]),
            }
        }
        crate::metadata::exif_orientation(&start)
    }
}

fn failure(error: &crate::plugins::PluginError, cancel: &CancelToken) -> Failure {
    if cancel.is_cancelled() || error.problem == crate::plugins::Problem::Cancelled {
        Failure::Cancelled
    } else {
        Failure::Message(error.to_string())
    }
}

/// The file as the plugin reads it with `read`; opened on first use.
struct Contents {
    input: Input,
    file: Mutex<Option<File>>,
}

impl Callbacks for Contents {
    fn read(
        &self,
        source: u32,
        offset: u64,
        buffer: &mut [u8],
        _: &CancelToken,
    ) -> io::Result<usize> {
        if source != SOURCE {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such source"));
        }
        match &self.input {
            Input::Bytes(bytes) => {
                let rest = usize::try_from(offset)
                    .ok()
                    .and_then(|offset| bytes.get(offset..))
                    .unwrap_or_default();
                let count = rest.len().min(buffer.len());
                buffer[..count].copy_from_slice(&rest[..count]);
                Ok(count)
            }
            Input::File { path, .. } => {
                let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
                if file.is_none() {
                    *file = Some(crate::plugin_fields::open_regular(path)?);
                }
                let Some(file) = file.as_mut() else {
                    return Err(io::ErrorKind::NotFound.into());
                };
                file.seek(SeekFrom::Start(offset))?;
                file.read(buffer)
            }
        }
    }
}
