//! An in-memory object store that counts requests and can fail or stall them,
//! for tests of the cloud backend (never a real service).

#![allow(dead_code)]

use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetRange, GetResult, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};

/// What [`CountingStore`] does to listings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListMode {
    #[default]
    Normal,
    /// Fails as if the credentials were rejected.
    Unauthenticated,
    /// Never answers (until the request is dropped).
    Stall,
}

#[derive(Debug, Default)]
pub struct Counts {
    pub puts: AtomicUsize,
    pub multipart_uploads: AtomicUsize,
    pub copies: AtomicUsize,
    pub lists: AtomicUsize,
    pub ranges: Mutex<Vec<Range<u64>>>,
    pub whole_gets: AtomicUsize,
}

#[derive(Debug)]
pub struct CountingStore {
    pub inner: InMemory,
    pub counts: Arc<Counts>,
    pub mode: Mutex<ListMode>,
    pub stalled: Arc<AtomicBool>,
}

impl Default for CountingStore {
    fn default() -> Self {
        Self {
            inner: InMemory::new(),
            counts: Arc::default(),
            mode: Mutex::default(),
            stalled: Arc::default(),
        }
    }
}

impl CountingStore {
    pub fn set_mode(&self, mode: ListMode) {
        *self.mode.lock().unwrap() = mode;
    }
}

impl fmt::Display for CountingStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "CountingStore({})", self.inner)
    }
}

#[async_trait]
impl ObjectStore for CountingStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> Result<PutResult> {
        self.counts.puts.fetch_add(1, Ordering::SeqCst);
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.counts.multipart_uploads.fetch_add(1, Ordering::SeqCst);
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        match &options.range {
            Some(GetRange::Bounded(range)) => {
                self.counts.ranges.lock().unwrap().push(range.clone());
            }
            None if !options.head => {
                self.counts.whole_gets.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.counts.lists.fetch_add(1, Ordering::SeqCst);
        let mode = *self.mode.lock().unwrap();
        match mode {
            ListMode::Normal => self.inner.list_with_delimiter(prefix).await,
            ListMode::Unauthenticated => Err(object_store::Error::Unauthenticated {
                path: prefix.map(ToString::to_string).unwrap_or_default(),
                source: "401 Unauthorized".into(),
            }),
            ListMode::Stall => {
                self.stalled.store(true, Ordering::SeqCst);
                loop {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                }
            }
        }
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.counts.copies.fetch_add(1, Ordering::SeqCst);
        self.inner.copy_opts(from, to, options).await
    }
}
