//! Streaming reads (ranged GETs) and writes (single or multipart uploads) of
//! one object. Neither ever holds a whole object in memory.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

use bytes::Bytes;
use lcmd_core::CancelToken;
use lcmd_core::network::CloudUri;
use object_store::path::Path;
use object_store::{MultipartUpload, ObjectStore, ObjectStoreExt, PutPayload};

use crate::error::{self, Subject};
use crate::vfs::Inner;

/// Reads an object in ranges: a small one after opening or seeking (the
/// viewer jumps around a large file), doubling while the reads are sequential
/// (a copy streams the whole object).
pub(crate) struct CloudReader {
    inner: Arc<Inner>,
    client: Arc<dyn ObjectStore>,
    uri: CloudUri,
    path: Path,
    size: u64,
    position: u64,
    buffer: Bytes,
    buffer_start: u64,
    next_chunk: usize,
    cancel: CancelToken,
}

impl CloudReader {
    pub(crate) fn new(
        inner: Arc<Inner>,
        client: Arc<dyn ObjectStore>,
        uri: CloudUri,
        path: Path,
        size: u64,
        cancel: CancelToken,
    ) -> Self {
        let next_chunk = inner.tuning.min_read_chunk.max(1);
        Self {
            inner,
            client,
            uri,
            path,
            size,
            position: 0,
            buffer: Bytes::new(),
            buffer_start: 0,
            next_chunk,
            cancel,
        }
    }

    fn buffer_end(&self) -> u64 {
        self.buffer_start + self.buffer.len() as u64
    }

    fn fill(&mut self) -> io::Result<()> {
        let sequential = !self.buffer.is_empty() && self.position == self.buffer_end();
        let tuning = self.inner.tuning;
        self.next_chunk = if sequential {
            self.next_chunk
                .saturating_mul(2)
                .min(tuning.max_read_chunk.max(1))
        } else {
            tuning.min_read_chunk.max(1)
        };
        let end = self
            .position
            .saturating_add(self.next_chunk as u64)
            .min(self.size);
        let start = self.position;
        let client = self.client.clone();
        let path = self.path.clone();
        let bytes = self
            .inner
            .run(Some(&self.cancel), async move {
                client.get_range(&path, start..end).await
            })
            .map_err(error::into_io)?
            .map_err(|error| error::into_io(error::map(&self.uri, Subject::Entry, error)))?;
        if bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                lcmd_core::i18n::gettext("the object is shorter than its listed size"),
            ));
        }
        self.buffer = bytes;
        self.buffer_start = start;
        Ok(())
    }
}

impl Read for CloudReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.position >= self.size {
            return Ok(0);
        }
        if self.position < self.buffer_start || self.position >= self.buffer_end() {
            self.fill()?;
        }
        let offset = usize::try_from(self.position - self.buffer_start)
            .map_err(|_| io::Error::other("read offset out of range"))?;
        let available = &self.buffer[offset..];
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for CloudReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        let target = target.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            )
        })?;
        self.position = target;
        Ok(target)
    }
}

/// Writes an object. Up to one part, the data is kept and sent with one PUT
/// when the writer is flushed; beyond, a multipart upload sends each full
/// part as it fills and the flush completes it. The object appears only with
/// the flush (the commit); a writer dropped before aborts its multipart
/// upload and leaves an existing object unchanged.
pub(crate) struct CloudWriter {
    inner: Arc<Inner>,
    client: Arc<dyn ObjectStore>,
    uri: CloudUri,
    path: Path,
    buffer: Vec<u8>,
    upload: Option<Box<dyn MultipartUpload>>,
    committed: bool,
}

impl CloudWriter {
    pub(crate) fn new(
        inner: Arc<Inner>,
        client: Arc<dyn ObjectStore>,
        uri: CloudUri,
        path: Path,
    ) -> Self {
        Self {
            inner,
            client,
            uri,
            path,
            buffer: Vec::new(),
            upload: None,
            committed: false,
        }
    }

    fn part_size(&self) -> usize {
        self.inner.tuning.part_size.max(1)
    }

    fn map(&self, error: object_store::Error) -> io::Error {
        error::into_io(error::map(&self.uri, Subject::Entry, error))
    }

    /// Sends the first `count` buffered bytes as the next part.
    fn send_part(&mut self, count: usize) -> io::Result<()> {
        if self.upload.is_none() {
            let client = self.client.clone();
            let path = self.path.clone();
            let upload = self
                .inner
                .run(None, async move { client.put_multipart(&path).await })
                .map_err(error::into_io)?
                .map_err(|error| self.map(error))?;
            self.upload = Some(upload);
        }
        let rest = self.buffer.split_off(count);
        let part = std::mem::replace(&mut self.buffer, rest);
        let Some(upload) = self.upload.as_mut() else {
            return Err(io::Error::other("no multipart upload"));
        };
        let request = upload.put_part(PutPayload::from(part));
        self.inner
            .run(None, request)
            .map_err(error::into_io)?
            .map_err(|error| self.map(error))
    }

    fn commit(&mut self) -> io::Result<()> {
        let part_size = self.part_size();
        while self.buffer.len() >= part_size && self.upload.is_some() {
            self.send_part(part_size)?;
        }
        if self.upload.is_none() {
            let client = self.client.clone();
            let path = self.path.clone();
            let payload = PutPayload::from(std::mem::take(&mut self.buffer));
            return self
                .inner
                .run(None, async move { client.put(&path, payload).await })
                .map_err(error::into_io)?
                .map(|_| ())
                .map_err(|error| self.map(error));
        }
        if !self.buffer.is_empty() {
            let count = self.buffer.len();
            self.send_part(count)?;
        }
        let Some(mut upload) = self.upload.take() else {
            return Ok(());
        };
        self.inner
            .run(None, async move { upload.complete().await })
            .map_err(error::into_io)?
            .map(|_| ())
            .map_err(|error| self.map(error))
    }
}

impl Write for CloudWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.committed {
            return Err(io::Error::other(lcmd_core::i18n::gettext(
                "the object was already uploaded; it cannot be written to again",
            )));
        }
        self.buffer.extend_from_slice(data);
        let part_size = self.part_size();
        // A full part beyond the first decides: this becomes a multipart upload.
        while self.buffer.len() > part_size {
            if let Err(error) = self.send_part(part_size) {
                self.abort();
                self.committed = true;
                return Err(error);
            }
        }
        Ok(data.len())
    }

    /// Uploads what is left and makes the object appear (once; later flushes do
    /// nothing).
    fn flush(&mut self) -> io::Result<()> {
        if self.committed {
            return Ok(());
        }
        self.committed = true;
        let result = self.commit();
        if result.is_err() {
            self.abort();
        }
        result
    }
}

impl CloudWriter {
    fn abort(&mut self) {
        self.buffer = Vec::new();
        if let Some(mut upload) = self.upload.take() {
            let _ = self.inner.run(None, async move { upload.abort().await });
        }
    }
}

impl Drop for CloudWriter {
    fn drop(&mut self) {
        if !self.committed {
            self.abort();
        }
    }
}
