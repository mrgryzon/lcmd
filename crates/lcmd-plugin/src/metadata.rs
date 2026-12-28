//! Fields of files ("Metadata" in `docs/PLUGIN_PROTOCOL.md`): implement
//! [`Metadata`] and pass the requests on with [`call`].
//!
//! ```no_run
//! use std::io::Read as _;
//!
//! use lcmd_plugin::metadata::{self, Metadata, Subject, Values};
//! use lcmd_plugin::{ErrorReply, Info, Plugin, Request, Value, json};
//!
//! /// The first line of a file.
//! struct FirstLine;
//!
//! impl Metadata for FirstLine {
//!     fn read(&self, file: &Subject<'_>, _fields: &[String]) -> Result<Values, ErrorReply> {
//!         let mut text = String::new();
//!         file.open()?.take(4096).read_to_string(&mut text)?;
//!         let mut values = Values::new();
//!         values.insert("line".into(), json!(text.lines().next().unwrap_or_default()));
//!         Ok(values)
//!     }
//! }
//!
//! impl Plugin for FirstLine {
//!     fn info(&self) -> Info {
//!         Info::new("org.example.first", "1.0", &["metadata"])
//!     }
//!
//!     fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
//!         metadata::call(self, request, method, params)
//!     }
//! }
//! ```

use std::io::{self, BufReader, Read, Seek};

use serde_json::json;

pub use lcmd_plugin_protocol::metadata::{READ, ReadParams, ReadReply};

use crate::archive::SourceFile;
use crate::{ErrorCode, ErrorReply, Request, Source, Value, parse};

/// The values of a file by the id of the field.
pub type Values = serde_json::Map<String, Value>;

/// The metadata providers of a plugin.
pub trait Metadata {
    /// `metadata.read`: the values of the wanted `fields`; leave out those the
    /// file has none of.
    fn read(&self, file: &Subject<'_>, fields: &[String]) -> Result<Values, ErrorReply>;
}

/// The file a request is about.
pub struct Subject<'a> {
    pub request: &'a Request,
    /// The `id` of the table in the manifest.
    pub provider: String,
    pub source: Source,
    /// Seconds since 1970, when known.
    pub modified: Option<f64>,
    pub folder: bool,
}

/// [`Read`] and [`Seek`].
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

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

/// Answers `metadata.read` through `metadata`; other methods are unknown.
pub fn call(
    metadata: &impl Metadata,
    request: &Request,
    method: &str,
    params: Value,
) -> Result<Value, ErrorReply> {
    if method != READ {
        return Err(ErrorReply::new(ErrorCode::UnknownMethod, "unknown method"));
    }
    let params: ReadParams = parse(params)?;
    let file = Subject {
        request,
        provider: params.id,
        source: params.source,
        modified: params.modified,
        folder: params.folder,
    };
    let values = metadata.read(&file, &params.fields)?;
    Ok(json!(ReadReply { values }))
}
