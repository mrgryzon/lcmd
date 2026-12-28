//! Streaming reads and writes of one remote file. Reads fetch several
//! chunks at once while the access is sequential (a copy) and one after a
//! seek (the viewer); writes send several chunks at once. Neither holds the
//! whole file in memory.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

use lcmd_core::CancelToken;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, SftpString, StatusCode};

use crate::connection::Conn;
use crate::error;
use crate::uri::{ConnKey, SftpUri};
use crate::vfs::Inner;

/// The most chunks in flight at once.
const MAX_WINDOW: usize = 16;

/// An open remote file: closed when dropped, waiting for the server's
/// answer (bounded by the SFTP request timeout, and after a cancel by
/// [`Inner::wait_for_close`]). A Windows server keeps an
/// open file locked, so a removal or a rename right after a copy (a move)
/// would fail while the close was still on its way, and a file's time set
/// after a copy could be changed again by a late close.
pub(crate) struct OpenFile {
    pub(crate) inner: Arc<Inner>,
    pub(crate) conn: Arc<Conn>,
    pub(crate) handle: SftpHandle,
    /// The cancellation of the transfer the file was opened for.
    pub(crate) cancel: CancelToken,
    pub(crate) key: ConnKey,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        let handle = std::mem::take(&mut self.handle);
        if handle.as_bytes().is_empty() {
            return;
        }
        let sftp = self.conn.sftp.clone();
        let close = async move {
            let _ = sftp.close(handle).await;
        };
        // Dropped inside the runtime (a cancelled open whose result nobody
        // took): blocking there could stall it, so close in the background.
        if tokio::runtime::Handle::try_current().is_ok() {
            self.inner.spawn(close);
        } else {
            self.inner
                .wait_for_close(close, &self.cancel, &self.key, &self.conn);
        }
    }
}

pub(crate) struct SftpReader {
    file: OpenFile,
    uri: SftpUri,
    size: u64,
    position: u64,
    buffer: Vec<u8>,
    buffer_start: u64,
    /// Chunks fetched by the next fill.
    window: usize,
    /// The server said end of file at `buffer_end()`.
    eof_at: Option<u64>,
    cancel: CancelToken,
    reopened: bool,
}

impl SftpReader {
    pub(crate) fn new(file: OpenFile, uri: SftpUri, size: u64, cancel: CancelToken) -> Self {
        Self {
            file,
            uri,
            size,
            position: 0,
            buffer: Vec::new(),
            buffer_start: 0,
            window: 1,
            eof_at: None,
            cancel,
            reopened: false,
        }
    }

    fn buffer_end(&self) -> u64 {
        self.buffer_start + self.buffer.len() as u64
    }

    /// Reads `window` chunks from `start` (in order; stops at a short read
    /// or the end of the file). `Ok(None)`: the end of the file.
    fn fetch(&self, start: u64) -> Result<Option<Vec<u8>>, SftpError> {
        let sftp = self.file.conn.sftp.clone();
        let handle = self.file.handle.clone();
        let chunk = self.file.conn.read_len;
        let window = self.window;
        let fetched = self.file.inner.run(Some(&self.cancel), async move {
            let mut requests = Vec::with_capacity(window);
            for index in 0..window as u64 {
                let sftp = sftp.clone();
                let handle = handle.clone();
                let offset = start + index * u64::from(chunk);
                requests.push(tokio::spawn(async move {
                    sftp.read(handle, offset, chunk).await
                }));
            }
            let mut data = Vec::new();
            let mut ended = false;
            for request in requests {
                if ended {
                    request.abort();
                    continue;
                }
                match request.await {
                    Ok(Ok(part)) => ended = append_chunk(&mut data, &part.data, chunk),
                    Ok(Err(SftpError::Status(status))) if status.status_code == StatusCode::Eof => {
                        ended = true;
                    }
                    Ok(Err(error)) => return Err(error),
                    Err(_) => return Err(SftpError::UnexpectedBehavior("session closed".into())),
                }
            }
            Ok(data)
        });
        match fetched {
            Ok(Ok(data)) if data.is_empty() => Ok(None),
            Ok(Ok(data)) => Ok(Some(data)),
            Ok(Err(error)) => Err(error),
            Err(lcmd_core::VfsError::Cancelled) => Err(SftpError::UnexpectedBehavior(
                lcmd_core::i18n::gettext("operation cancelled"),
            )),
            Err(other) => Err(SftpError::IO(other.to_string())),
        }
    }

    fn fill(&mut self) -> io::Result<bool> {
        if self.cancel.is_cancelled() {
            return Err(error::to_io(lcmd_core::VfsError::Cancelled));
        }
        let sequential = !self.buffer.is_empty() && self.position == self.buffer_end();
        self.window = if sequential {
            (self.window * 2).min(MAX_WINDOW)
        } else {
            1
        };
        let start = self.position;
        let result = match self.fetch(start) {
            Err(error) if error::is_connection_lost(&error) && !self.reopened => {
                // Once per reader: open the file again on a new connection.
                self.reopened = true;
                let file = self
                    .file
                    .inner
                    .reopen(&self.uri, &self.cancel)
                    .map_err(error::to_io)?;
                self.file = file;
                self.fetch(start)
            }
            other => other,
        };
        let location = self.uri.to_uri();
        match result {
            Ok(Some(data)) => {
                self.buffer = data;
                self.buffer_start = start;
                Ok(true)
            }
            Ok(None) => {
                self.eof_at = Some(start);
                Ok(false)
            }
            Err(error) => {
                if self.cancel.is_cancelled() {
                    return Err(error::to_io(lcmd_core::VfsError::Cancelled));
                }
                Err(error::to_io(error::from_sftp(&location, error)))
            }
        }
    }
}

/// Appends the answer `part` to a read of `chunk` bytes to `data`; `true`
/// when it was short (the end of the file). A server that sends more than
/// was asked for is cut to `chunk`: the next chunk's offset is fixed, so
/// extra bytes would shift the data.
fn append_chunk(data: &mut Vec<u8>, part: &[u8], chunk: u32) -> bool {
    let chunk = usize::try_from(chunk).unwrap_or(usize::MAX);
    data.extend_from_slice(part.get(..chunk).unwrap_or(part));
    part.len() < chunk
}

impl Read for SftpReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.eof_at == Some(self.position) {
            return Ok(0);
        }
        if (self.position < self.buffer_start || self.position >= self.buffer_end())
            && !self.fill()?
        {
            return Ok(0);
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

impl Seek for SftpReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        let target = target
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        if self.eof_at.is_some_and(|eof| eof != target) {
            self.eof_at = None;
        }
        self.position = target;
        Ok(target)
    }
}

pub(crate) struct SftpWriter {
    file: OpenFile,
    location: String,
    path: SftpString,
    offset: u64,
    buffer: Vec<u8>,
    failed: bool,
    /// A flush closed the file: the next write opens it again.
    closed: bool,
}

impl SftpWriter {
    pub(crate) fn new(file: OpenFile, uri: &SftpUri, offset: u64) -> Self {
        Self {
            file,
            location: uri.to_uri(),
            path: SftpString::from(uri.path.clone()),
            offset,
            buffer: Vec::new(),
            failed: false,
            closed: false,
        }
    }

    /// Closes the file: only then some servers say that it could not be
    /// stored (a full disk or a quota behind a network share).
    fn close(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        let handle = std::mem::take(&mut self.file.handle);
        let sftp = self.file.conn.sftp.clone();
        let location = self.location.clone();
        let closed = self.file.inner.run(Some(&self.file.cancel), async move {
            sftp.close(handle)
                .await
                .map_err(|error| error::from_sftp(&location, error))
        });
        match closed.and_then(|closed| closed.map(|_| ())) {
            Ok(()) => {
                self.closed = true;
                Ok(())
            }
            Err(error) => {
                self.failed = true;
                Err(error::to_io(error))
            }
        }
    }

    fn batch(&self) -> usize {
        self.file.conn.write_len as usize * MAX_WINDOW
    }

    fn reopen(&mut self) -> io::Result<()> {
        let sftp = self.file.conn.sftp.clone();
        let path = self.path.clone();
        let location = self.location.clone();
        let opened = self.file.inner.run(Some(&self.file.cancel), async move {
            sftp.open(path, OpenFlags::WRITE, FileAttributes::empty())
                .await
                .map_err(|error| error::from_sftp(&location, error))
        });
        let opened = opened.and_then(|opened| opened).map_err(|error| {
            self.failed = true;
            error::to_io(error)
        })?;
        self.file.handle = opened.handle;
        self.closed = false;
        Ok(())
    }

    /// Sends the buffered bytes (`all`: also a last partial batch).
    fn send(&mut self, all: bool) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other(lcmd_core::i18n::gettext(
                "an earlier write to the server failed",
            )));
        }
        if self.closed && !self.buffer.is_empty() {
            self.reopen()?;
        }
        while self.buffer.len() >= self.batch() || (all && !self.buffer.is_empty()) {
            let take = self.buffer.len().min(self.batch());
            let data: Vec<u8> = self.buffer.drain(..take).collect();
            let chunk = self.file.conn.write_len as usize;
            let sftp = self.file.conn.sftp.clone();
            let handle = self.file.handle.clone();
            let start = self.offset;
            let sent = self.file.inner.run(Some(&self.file.cancel), async move {
                let mut requests = Vec::new();
                for (index, part) in data.chunks(chunk).enumerate() {
                    let sftp = sftp.clone();
                    let handle = handle.clone();
                    let offset = start + (index * chunk) as u64;
                    let part = part.to_vec();
                    requests.push(tokio::spawn(async move {
                        sftp.write(handle, offset, part).await
                    }));
                }
                for request in requests {
                    match request.await {
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => return Err(error),
                        Err(_) => {
                            return Err(SftpError::UnexpectedBehavior("session closed".into()));
                        }
                    }
                }
                Ok(())
            });
            match sent {
                Ok(Ok(())) => self.offset += take as u64,
                Ok(Err(error)) => {
                    self.failed = true;
                    return Err(error::to_io(error::from_sftp(&self.location, error)));
                }
                Err(error) => {
                    self.failed = true;
                    return Err(error::to_io(error));
                }
            }
        }
        Ok(())
    }
}

impl Write for SftpWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= self.batch() {
            self.send(false)?;
        }
        Ok(data.len())
    }

    /// Sends the rest and closes the file, which is the server's last word on
    /// it. Writing more goes on where it ended.
    fn flush(&mut self) -> io::Result<()> {
        self.send(true)?;
        self.close()
    }
}

impl Drop for SftpWriter {
    fn drop(&mut self) {
        if !self.failed && !self.buffer.is_empty() {
            let _ = self.send(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::append_chunk;

    #[test]
    fn a_read_answer_longer_than_asked_is_cut() {
        let mut data = Vec::new();
        assert!(!append_chunk(&mut data, b"abcdef", 4));
        assert_eq!(data, b"abcd");
        assert!(!append_chunk(&mut data, b"efgh", 4));
        assert!(append_chunk(&mut data, b"ij", 4));
        assert_eq!(data, b"abcdefghij");
        assert!(append_chunk(&mut data, b"", 4));
        assert_eq!(data, b"abcdefghij");
    }
}
