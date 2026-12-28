//! Open files: a download or an upload that holds one connection.

use std::future::Future;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

use lcmd_core::i18n::{Fill as _, gettext};
use lcmd_core::units::format_size;
use lcmd_core::{CancelToken, VfsError};

use crate::connection::Data;
use crate::error::{Failure, Meaning, meaning, to_io};
use crate::ops;
use crate::pool::{Lease, Server, StreamUse, Suspend, lock};
use crate::uri::FtpUri;
use crate::vfs::{CANCEL_POLL, Inner};

/// Bytes asked for or sent at once.
const PIECE: usize = 64 * 1024;
/// A seek forward by this much reads on instead of starting a new transfer.
const SKIP: u64 = 128 * 1024;
/// When this much is left of a file that is closed, it is read to the end to
/// keep the connection.
const REST: u64 = 64 * 1024;
/// How long breaking off an upload may take after its transfer was cancelled.
const GIVE_UP_GRACE: Duration = Duration::from_secs(2);

/// A running transfer.
struct Transfer {
    lease: Lease,
    data: Data,
    held: Arc<StreamUse>,
    /// Where in the file it is.
    position: u64,
}

impl Transfer {
    fn new(server: &Server, lease: Lease, data: Data, position: u64) -> Self {
        let held = StreamUse::new();
        server.register(&held);
        Self {
            lease,
            data,
            held,
            position,
        }
    }

    /// Ends it before its time: it does not count as open from now on, and
    /// the connection is not used again.
    fn give_up(self) -> impl Future<Output = ()> + Send + 'static {
        let Self { lease, data, .. } = self;
        break_off(lease, data)
    }
}

async fn break_off(mut lease: Lease, data: Data) {
    if let Ok(conn) = lease.conn() {
        conn.give_up(data).await;
    }
}

/// Reads the short rest of a file; whether that was the end.
async fn drain(lease: &mut Lease, data: &mut Data) -> bool {
    let mut waste = vec![0; PIECE];
    let mut read = 0;
    while let Ok(conn) = lease.conn() {
        match conn.receive(data, &mut waste).await {
            Ok(0) => return true,
            Ok(count) if read <= 2 * REST => read += count as u64,
            _ => return false,
        }
    }
    false
}

/// The transfer of a reader, which another operation may end.
pub(crate) struct Download {
    /// Not here while it is read from.
    transfer: Mutex<Option<Transfer>>,
    thread: ThreadId,
}

impl Suspend for Download {
    fn suspend(&self, idle: Duration) -> bool {
        let Ok(mut transfer) = self.transfer.try_lock() else {
            return false;
        };
        let own = self.thread == std::thread::current().id();
        if transfer
            .as_ref()
            .is_some_and(|transfer| own || transfer.held.idle() >= idle)
        {
            *transfer = None;
            return true;
        }
        false
    }
}

pub(crate) struct FtpReader {
    inner: Arc<Inner>,
    server: Arc<Server>,
    uri: FtpUri,
    /// As the server said before.
    size: Option<u64>,
    download: Arc<Download>,
    position: u64,
    buffer: Vec<u8>,
    buffer_start: u64,
    eof_at: Option<u64>,
    /// Something was read: the file must be the same when it is opened again.
    started: bool,
    /// The connection was lost once.
    resumed: bool,
    cancel: CancelToken,
}

impl FtpReader {
    /// Opens `uri`, so that a refusal is known at once.
    pub(crate) fn open(
        inner: Arc<Inner>,
        server: Arc<Server>,
        uri: FtpUri,
        size: Option<u64>,
        cancel: CancelToken,
    ) -> Result<Self, VfsError> {
        let mut reader = Self {
            inner,
            server,
            uri,
            size,
            download: Arc::new(Download {
                transfer: Mutex::new(None),
                thread: std::thread::current().id(),
            }),
            position: 0,
            buffer: Vec::new(),
            buffer_start: 0,
            eof_at: None,
            started: false,
            resumed: false,
            cancel,
        };
        let download = Arc::downgrade(&reader.download);
        reader.server.register_reader(download);
        let inner = reader.inner.clone();
        let cancel = reader.cancel.clone();
        let transfer = inner
            .run(Some(&cancel), reader.start())?
            .map_err(|failure| failure.into_vfs(&reader.uri.to_uri()))?;
        *lock(&reader.download.transfer) = Some(transfer);
        reader.started = true;
        Ok(reader)
    }

    /// Starts a transfer at the current position, on a new connection when
    /// the free one turns out to be lost.
    async fn start(&mut self) -> Result<Transfer, Failure> {
        match self.start_once().await {
            Err(Failure::Lost(_)) => {
                self.server.drop_idle();
                self.start_once().await
            }
            result => result,
        }
    }

    async fn start_once(&self) -> Result<Transfer, Failure> {
        let mut lease = self.server.checkout().await?;
        let result = self.request(&mut lease).await;
        match result {
            Ok((data, from)) => {
                let mut transfer = Transfer::new(&self.server, lease, data, from);
                if from < self.position {
                    self.skip(&mut transfer).await?;
                }
                Ok(transfer)
            }
            Err(failure) => {
                if !failure.ends_the_connection() {
                    lease.release();
                }
                Err(failure)
            }
        }
    }

    /// Asks for the file; where the transfer starts.
    async fn request(&self, lease: &mut Lease) -> Result<(Data, u64), Failure> {
        let conn = lease.conn()?;
        if self.started
            && let Some(size) = self.size
            && let Some(now) = ops::size(conn, &self.uri).await?
            && now != size
        {
            return Err(Failure::Other(
                ErrorKind::InvalidData,
                gettext("the file has changed on the server while it was read"),
            ));
        }
        let path = conn.server_path(&self.uri.path)?;
        let mut from = if conn.caps().rest { self.position } else { 0 };
        let mut opened = conn.open_data("RETR", Some(&path), from).await;
        if from > 0 && matches!(opened, Err(Failure::Unsupported)) {
            // Learned: no `REST`. The data connection that was made for it is
            // left unused, which not every server forgives.
            from = 0;
            opened = conn.open_data("RETR", Some(&path), 0).await;
        }
        match opened {
            Ok(data) => Ok((data, from)),
            Err(failure) => {
                Err(ops::explain_transfer(conn, &self.server, &self.uri, failure).await)
            }
        }
    }

    /// Reads on to the current position.
    async fn skip(&self, transfer: &mut Transfer) -> Result<(), Failure> {
        let mut waste = vec![0; PIECE];
        while transfer.position < self.position {
            let left = self.position - transfer.position;
            let most = usize::try_from(left).unwrap_or(PIECE).min(PIECE);
            let conn = transfer.lease.conn()?;
            let count = conn.receive(&mut transfer.data, &mut waste[..most]).await?;
            if count == 0 {
                break;
            }
            transfer.position += count as u64;
            transfer.held.touch();
        }
        Ok(())
    }

    /// The next bytes at the current position; empty at the end of the file.
    async fn next(&mut self) -> Result<Vec<u8>, Failure> {
        // Taken out, so that an error or a cancel ends the transfer, and
        // nobody else does.
        let open = lock(&self.download.transfer).take();
        let mut transfer = match open {
            Some(mut open)
                if open.position <= self.position && self.position - open.position <= SKIP =>
            {
                self.skip(&mut open).await?;
                open
            }
            old => {
                if let Some(old) = old {
                    self.server.runtime.spawn(old.give_up());
                }
                if self
                    .size
                    .is_some_and(|size| size > 0 && self.position >= size)
                {
                    return Ok(Vec::new());
                }
                self.start().await?
            }
        };
        if transfer.position < self.position {
            // The file ended before the position.
            self.finish(transfer).await?;
            return Ok(Vec::new());
        }
        let mut piece = std::mem::take(&mut self.buffer);
        piece.resize(PIECE, 0);
        let conn = transfer.lease.conn()?;
        let count = conn.receive(&mut transfer.data, &mut piece).await?;
        piece.truncate(count);
        if count == 0 {
            self.finish(transfer).await?;
            return Ok(piece);
        }
        transfer.position += count as u64;
        transfer.held.touch();
        *lock(&self.download.transfer) = Some(transfer);
        Ok(piece)
    }

    /// The end of the data: is it the end of the file?
    async fn finish(&self, transfer: Transfer) -> Result<(), Failure> {
        let Transfer {
            mut lease,
            data,
            position,
            ..
        } = transfer;
        let conn = lease.conn()?;
        let result = match conn.finish(data).await {
            // The transfer was broken off, not the file refused.
            Err(Failure::Refused(reply)) if matches!(reply.code, 425 | 426) => {
                Err(Failure::Lost(reply.text()))
            }
            other => other,
        };
        if !conn.broken {
            lease.release();
        }
        result?;
        match self.size {
            Some(size) if position < size => Err(Failure::Lost(
                // Translators: {received} and {size} are sizes such as "7.2 MiB".
                gettext("the file was cut off after {received} of {size}").fill(&[
                    ("received", &format_size(position)),
                    ("size", &format_size(size)),
                ]),
            )),
            _ => Ok(()),
        }
    }

    fn fill(&mut self) -> io::Result<bool> {
        let inner = self.inner.clone();
        let cancel = self.cancel.clone();
        self.buffer_start = self.position;
        loop {
            match inner.run(Some(&cancel), self.next()).map_err(to_io)? {
                Ok(piece) => {
                    self.buffer = piece;
                    if self.buffer.is_empty() {
                        self.eof_at = Some(self.position);
                        return Ok(false);
                    }
                    return Ok(true);
                }
                // Once per reader: on from here on a new connection.
                Err(Failure::Lost(_)) if !self.resumed => self.resumed = true,
                Err(failure) => return Err(to_io(failure.into_vfs(&self.uri.to_uri()))),
            }
        }
    }
}

impl Read for FtpReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.eof_at == Some(self.position) {
            return Ok(0);
        }
        let end = self.buffer_start + self.buffer.len() as u64;
        if (self.position < self.buffer_start || self.position >= end) && !self.fill()? {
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

impl Seek for FtpReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self
                .size
                .ok_or_else(|| {
                    io::Error::new(
                        ErrorKind::Unsupported,
                        gettext("the server does not tell the size of the file"),
                    )
                })?
                .checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        let target = target
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "seek before the start"))?;
        if self.eof_at.is_some_and(|eof| eof != target) {
            self.eof_at = None;
        }
        self.position = target;
        Ok(target)
    }
}

impl Drop for FtpReader {
    fn drop(&mut self) {
        let transfer = self
            .download
            .transfer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        // Not counted as an open file from here on.
        let Some(Transfer {
            mut lease,
            mut data,
            position,
            ..
        }) = transfer
        else {
            return;
        };
        let short = self
            .size
            .is_some_and(|size| size.saturating_sub(position) <= REST);
        // In the background: a viewer may be closed by the main loop.
        self.server.runtime.spawn(async move {
            let limit = Duration::from_secs(5);
            if !short || tokio::time::timeout(limit, drain(&mut lease, &mut data)).await != Ok(true)
            {
                break_off(lease, data).await;
                return;
            }
            if let Ok(conn) = lease.conn()
                && conn.finish(data).await.is_ok()
            {
                lease.release();
            }
        });
    }
}

pub(crate) struct FtpWriter {
    inner: Arc<Inner>,
    server: Arc<Server>,
    uri: FtpUri,
    /// `None`: everything so far has arrived (after a flush).
    transfer: Option<Transfer>,
    buffer: Vec<u8>,
    failed: bool,
    /// The size of the file with everything sent.
    size: u64,
    cancel: CancelToken,
}

impl FtpWriter {
    /// Opens `uri` for writing after its first `offset` bytes.
    pub(crate) fn open(
        inner: Arc<Inner>,
        server: Arc<Server>,
        uri: FtpUri,
        offset: u64,
        cancel: CancelToken,
    ) -> Result<Self, VfsError> {
        let token = cancel.clone();
        let mut writer = Self {
            inner,
            server,
            uri,
            transfer: None,
            buffer: Vec::new(),
            failed: false,
            size: offset,
            cancel,
        };
        let inner = writer.inner.clone();
        let result = inner.run(Some(&token), async {
            match writer.start(offset > 0).await {
                // Nothing was sent.
                Err(Failure::Lost(_)) => {
                    writer.server.drop_idle();
                    writer.start(offset > 0).await
                }
                result => result,
            }
        })?;
        result.map_err(|failure| failure.into_vfs(&writer.uri.to_uri()))?;
        Ok(writer)
    }

    async fn start(&mut self, append: bool) -> Result<(), Failure> {
        let mut lease = self.server.checkout().await?;
        let result = self.request(&mut lease, append).await;
        match result {
            Ok(data) => {
                self.transfer = Some(Transfer::new(&self.server, lease, data, self.size));
                Ok(())
            }
            Err(failure) => {
                if !failure.ends_the_connection() {
                    lease.release();
                }
                Err(failure)
            }
        }
    }

    async fn request(&self, lease: &mut Lease, append: bool) -> Result<Data, Failure> {
        let conn = lease.conn()?;
        let path = conn.server_path(&self.uri.path)?;
        if append && ops::size(conn, &self.uri).await? != Some(self.size) {
            // Only what is at the end of the file can be continued.
            return Err(Failure::Unsupported);
        }
        let verb = if append { "APPE" } else { "STOR" };
        let failure = match conn.open_data(verb, Some(&path), 0).await {
            Ok(data) => {
                lock(&self.server.folders).forget_folder_of(&self.uri.path);
                return Ok(data);
            }
            Err(failure) => failure,
        };
        if append
            && matches!(&failure, Failure::Refused(reply) if meaning(reply) == Meaning::NotOffered)
        {
            conn.learn(|caps| caps.append = false);
            return Err(failure);
        }
        // "Could not create file" is about the folder.
        let folder = self.uri.parent().unwrap_or_else(|| self.uri.clone());
        Err(ops::explain_transfer(conn, &self.server, &folder, failure).await)
    }

    async fn send(&mut self) -> Result<(), Failure> {
        if self.transfer.is_none() {
            if self.buffer.is_empty() {
                return Ok(());
            }
            self.start(true).await?;
        }
        let Some(transfer) = &mut self.transfer else {
            return Ok(());
        };
        let conn = transfer.lease.conn()?;
        conn.transmit(&mut transfer.data, &self.buffer).await?;
        self.size += self.buffer.len() as u64;
        transfer.held.touch();
        self.buffer.clear();
        Ok(())
    }

    async fn finish(&mut self) -> Result<(), Failure> {
        self.send().await?;
        let Some(Transfer {
            mut lease, data, ..
        }) = self.transfer.take()
        else {
            return Ok(());
        };
        let conn = lease.conn()?;
        conn.finish_upload(data).await?;
        // The server said it has everything; what has it?
        let arrived = match ops::size(conn, &self.uri).await {
            Ok(size) => size,
            // A folder for uploads only.
            Err(Failure::Refused(_)) => None,
            Err(failure) => return Err(failure),
        };
        lease.release();
        if let Some(arrived) = arrived.filter(|arrived| *arrived != self.size) {
            return Err(Failure::Other(
                ErrorKind::WriteZero,
                // Translators: {size} and {sent} are sizes such as "7.2 MiB".
                gettext("the file on the server has {size} and not the {sent} that were sent")
                    .fill(&[
                        ("size", &format_size(arrived)),
                        ("sent", &format_size(self.size)),
                    ]),
            ));
        }
        lock(&self.server.folders).set(&self.uri.path, ops::uploaded(&self.uri, self.size));
        Ok(())
    }

    fn run(&mut self, all: bool) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other(gettext(
                "an earlier write to the server failed",
            )));
        }
        let inner = self.inner.clone();
        let cancel = self.cancel.clone();
        let result = inner.run(Some(&cancel), async {
            if all {
                self.finish().await
            } else {
                self.send().await
            }
        });
        let result = match result {
            Ok(result) => result.map_err(|failure| failure.into_vfs(&self.uri.to_uri())),
            Err(error) => Err(error),
        };
        result.map_err(|error| {
            self.failed = true;
            to_io(error)
        })
    }
}

impl Write for FtpWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= PIECE {
            self.run(false)?;
        }
        Ok(data.len())
    }

    /// Ends the upload: only then the server says whether the file has
    /// arrived. Writing more appends to the file.
    fn flush(&mut self) -> io::Result<()> {
        self.run(true)
    }
}

impl Drop for FtpWriter {
    /// Without a flush the upload is broken off; a part of the file stays.
    fn drop(&mut self) {
        let Some(transfer) = self.transfer.take() else {
            return;
        };
        // Waited for: a server that still has the file open would refuse to
        // delete the part.
        if tokio::runtime::Handle::try_current().is_ok() {
            self.server.runtime.spawn(transfer.give_up());
        } else {
            let unanswered = async {
                while !self.cancel.is_cancelled() {
                    tokio::time::sleep(CANCEL_POLL).await;
                }
                tokio::time::sleep(GIVE_UP_GRACE).await;
            };
            let _ = self.inner.run(None, async {
                tokio::select! {
                    () = transfer.give_up() => {}
                    // The server no longer answers: neither will the idle
                    // connections, which removing the part would use.
                    () = unanswered => self.server.drop_idle(),
                }
            });
        }
    }
}
