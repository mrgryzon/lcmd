//! Viewers ("Viewers" in `docs/PLUGIN_PROTOCOL.md`): implement [`Viewer`] and
//! pass the requests on with [`call`].
//!
//! ```no_run
//! use std::io::Read as _;
//!
//! use lcmd_plugin::viewer::{self, Shown, Subject, Viewer};
//! use lcmd_plugin::{ErrorReply, Info, Plugin, Request, Value};
//!
//! /// The length of a file as a row.
//! struct Length;
//!
//! impl Viewer for Length {
//!     fn show(&self, file: &Subject<'_>) -> Result<Shown, ErrorReply> {
//!         let mut bytes = Vec::new();
//!         file.open()?.take(1 << 20).read_to_end(&mut bytes)?;
//!         Ok(Shown::rows(vec![["Bytes".into(), bytes.len().to_string()]]))
//!     }
//! }
//!
//! impl Plugin for Length {
//!     fn info(&self) -> Info {
//!         Info::new("org.example.length", "1.0", &["viewer"])
//!     }
//!
//!     fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
//!         viewer::call(self, request, method, params)
//!     }
//! }
//! ```

use std::io::{self, BufReader};

use serde_json::json;

pub use lcmd_plugin_protocol::viewer::{
    PICTURE, PictureInfo, PictureParams, PixelFormat, SHOW, ShowParams, ShowPart, ShowReply,
    TextSpan,
};

use crate::archive::SourceFile;
pub use crate::metadata::ReadSeek;
use crate::{ErrorCode, ErrorReply, Request, Source, Value, parse};

/// Rows and spans are sent when they are about this long.
const BATCH: usize = 64 * 1024;

/// The viewers of a plugin. A provider that gives pictures needs
/// [`Viewer::picture`], any other [`Viewer::show`].
pub trait Viewer {
    /// `viewer.picture`: the picture of a file. `max_edge`: the longest edge
    /// that is needed; a smaller picture saves work, a larger one is scaled.
    fn picture(&self, file: &Subject<'_>, max_edge: Option<u32>) -> Result<Picture, ErrorReply> {
        let _ = (file, max_edge);
        Err(unknown())
    }

    /// `viewer.show`: any other content of a file.
    fn show(&self, file: &Subject<'_>) -> Result<Shown, ErrorReply> {
        let _ = file;
        Err(unknown())
    }
}

/// A decoded picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub info: PictureInfo,
    /// The bytes [`Picture::info`] describes.
    pub data: Vec<u8>,
}

impl Picture {
    /// Pixels of 8 bits for red, green, blue and alpha, row after row.
    pub fn rgba(width: u32, height: u32, alpha: bool, data: Vec<u8>) -> Self {
        Self::new(width, height, alpha, PixelFormat::Rgba, data)
    }

    /// A PNG file of this size.
    pub fn png(width: u32, height: u32, data: Vec<u8>) -> Self {
        Self::new(width, height, true, PixelFormat::Png, data)
    }

    fn new(width: u32, height: u32, alpha: bool, format: PixelFormat, data: Vec<u8>) -> Self {
        Self {
            info: PictureInfo {
                width: width.into(),
                height: height.into(),
                oriented: true,
                orientation: None,
                alpha,
                format,
                stride: None,
            },
            data,
        }
    }
}

/// What a viewer shows of a file that is no picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    /// Plain text in UTF-8, with the parts to colour.
    Text {
        text: String,
        spans: Vec<TextSpan>,
        /// Something of the file was left out.
        more: bool,
    },
    /// Markdown.
    Markdown { text: String, more: bool },
    /// Keys and values (`rows`: no `columns`), or a table.
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
        more: bool,
    },
}

impl Shown {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            spans: Vec::new(),
            more: false,
        }
    }

    pub fn markdown(text: impl Into<String>) -> Self {
        Self::Markdown {
            text: text.into(),
            more: false,
        }
    }

    pub fn rows(rows: Vec<[String; 2]>) -> Self {
        Self::Table {
            columns: Vec::new(),
            rows: rows.into_iter().map(Vec::from).collect(),
            more: false,
        }
    }

    pub fn table(columns: Vec<String>, rows: Vec<Vec<String>>) -> Self {
        Self::Table {
            columns,
            rows,
            more: false,
        }
    }
}

/// The file a request is about.
pub struct Subject<'a> {
    pub request: &'a Request,
    /// The `id` of the table in the manifest.
    pub provider: String,
    pub source: Source,
}

impl<'a> Subject<'a> {
    /// The file to read: by its path when it has one, else through lcmd.
    pub fn open(&self) -> io::Result<Box<dyn ReadSeek + 'a>> {
        Ok(match &self.source.path {
            Some(path) => Box::new(std::fs::File::open(path)?),
            None => Box::new(BufReader::new(SourceFile::new(
                self.request,
                self.source.id,
                self.source.size.unwrap_or(0),
            ))),
        })
    }
}

fn unknown() -> ErrorReply {
    ErrorReply::new(ErrorCode::UnknownMethod, "unknown method")
}

/// Answers `viewer.picture` and `viewer.show` through `viewer`; other methods
/// are unknown.
pub fn call(
    viewer: &impl Viewer,
    request: &Request,
    method: &str,
    params: Value,
) -> Result<Value, ErrorReply> {
    match method {
        PICTURE => {
            let params: PictureParams = parse(params)?;
            let file = Subject {
                request,
                provider: params.id,
                source: params.source,
            };
            let picture = viewer.picture(&file, params.max_edge)?;
            request.partial(json!(picture.info))?;
            request.send(&picture.data)?;
            Ok(Value::Null)
        }
        SHOW => {
            let params: ShowParams = parse(params)?;
            let file = Subject {
                request,
                provider: params.id,
                source: params.source,
            };
            let more = send(request, viewer.show(&file)?)?;
            Ok(json!(ShowReply { more }))
        }
        _ => Err(unknown()),
    }
}

/// Sends what is shown; whether something was left out.
fn send(request: &Request, shown: Shown) -> Result<bool, ErrorReply> {
    let start = |show_as: &str, columns: Option<Vec<String>>| {
        request.partial(json!(ShowPart {
            show_as: Some(show_as.to_owned()),
            columns,
            ..ShowPart::default()
        }))
    };
    Ok(match shown {
        Shown::Text { text, spans, more } => {
            start("text", None)?;
            batches(spans, |spans| {
                request.partial(json!(ShowPart {
                    spans: Some(spans),
                    ..ShowPart::default()
                }))
            })?;
            request.send(text.as_bytes())?;
            more
        }
        Shown::Markdown { text, more } => {
            start("markdown", None)?;
            request.send(text.as_bytes())?;
            more
        }
        Shown::Table {
            columns,
            rows,
            more,
        } => {
            if columns.is_empty() {
                start("rows", None)?;
            } else {
                start("table", Some(columns))?;
            }
            batches(rows, |rows| {
                request.partial(json!(ShowPart {
                    rows: Some(rows),
                    ..ShowPart::default()
                }))
            })?;
            more
        }
    })
}

/// Passes `items` to `send` in pieces that fit a message.
fn batches<T: serde::Serialize>(
    items: Vec<T>,
    mut send: impl FnMut(Vec<T>) -> Result<(), ErrorReply>,
) -> Result<(), ErrorReply> {
    let (mut batch, mut length) = (Vec::new(), 0);
    for item in items {
        let size = serde_json::to_string(&item).map_or(0, |text| text.len() + 1);
        if !batch.is_empty() && length + size > BATCH {
            send(std::mem::take(&mut batch))?;
            length = 0;
        }
        batch.push(item);
        length += size;
    }
    if !batch.is_empty() {
        send(batch)?;
    }
    Ok(())
}
