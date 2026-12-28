//! `archive.write`: what [`crate::archive::Archives::write`] gets.

use std::path::{Path, PathBuf};

pub use lcmd_plugin_protocol::archive_write::{
    Addition, Change, Renaming, Target, WRITE, WriteParams,
};

use crate::archive::Archive;
use crate::{ErrorCode, ErrorReply, Progress, Request};

/// An archive to write to [`Write::output`], as `archive` (or nothing) with the
/// [changes](Write::next_change).
pub struct Write<'a> {
    pub request: &'a Request,
    pub params: WriteParams,
    /// The archive to change; `None`: a new one.
    pub archive: Option<Archive<'a>>,
    buffer: Vec<u8>,
    /// How much of `buffer` was handed out.
    used: usize,
    is_complete: bool,
}

impl<'a> Write<'a> {
    pub(crate) fn new(request: &'a Request, params: WriteParams) -> Self {
        let archive = params.source.clone().map(|source| Archive {
            request,
            kind: params.kind.clone(),
            source,
        });
        Self {
            request,
            params,
            archive,
            buffer: Vec::new(),
            used: 0,
            is_complete: false,
        }
    }

    /// The file to write. It does not exist yet.
    pub fn output(&self) -> &Path {
        Path::new(&self.params.output)
    }

    /// The path of the archive to change.
    pub fn original(&self) -> Option<PathBuf> {
        self.archive
            .as_ref()?
            .source
            .path
            .as_ref()
            .map(PathBuf::from)
    }

    /// The next change; `None` after the last one.
    pub fn next_change(&mut self) -> Result<Option<Change>, ErrorReply> {
        loop {
            let rest = &self.buffer[self.used..];
            if let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
                let change = serde_json::from_slice(&rest[..end]).map_err(|error| {
                    ErrorReply::new(ErrorCode::InvalidParams, error.to_string())
                })?;
                self.used += end + 1;
                return Ok(Some(change));
            }
            if self.is_complete {
                return if rest.is_empty() {
                    Ok(None)
                } else {
                    Err(ErrorReply::new(ErrorCode::InvalidParams, "half a change"))
                };
            }
            self.buffer.drain(..self.used);
            self.used = 0;
            let mut chunk = vec![0; 64 * 1024];
            let count = self.request.receive(&mut chunk)?;
            self.is_complete = count == 0;
            self.buffer.extend_from_slice(&chunk[..count]);
        }
    }

    /// All changes that are left, for when their order does not suit the plugin.
    pub fn changes(&mut self) -> Result<Vec<Change>, ErrorReply> {
        let mut changes = Vec::new();
        while let Some(change) = self.next_change()? {
            changes.push(change);
        }
        Ok(changes)
    }

    /// Says how many bytes of the files to add are stored.
    pub fn progress(&self, done: u64) -> Result<(), ErrorReply> {
        #[allow(clippy::cast_precision_loss)] // a bar
        self.request.progress(Progress {
            done: Some(done as f64),
            total: Some(self.params.size as f64),
            message: None,
        })
    }

    /// The password for what is added when [`WriteParams::encrypt`] is set, and of
    /// the archive to change. Pass an error on.
    pub fn password(&self) -> Result<String, ErrorReply> {
        self.request.password(None, false)
    }
}
