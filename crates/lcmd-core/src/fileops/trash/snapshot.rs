//! The trash as one job sees it: listed once, not once for every item.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use super::{RecordStamp, TrashBackend, TrashItem};
use crate::vfs::{CancelToken, TrashArrivals};
use crate::{Entry, Location, Vfs, VfsError};

type Listed = HashMap<String, (TrashItem, Option<RecordStamp>)>;

pub(super) struct Snapshot {
    inner: Arc<dyn TrashBackend>,
    /// The items at the first lookup, without those that have left since.
    listed: Mutex<Option<Listed>>,
}

impl Snapshot {
    pub(super) fn new(inner: Arc<dyn TrashBackend>) -> Self {
        Self {
            inner,
            listed: Mutex::default(),
        }
    }

    fn forget(&self, id: &str) {
        let mut listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(listed) = listed.as_mut() {
            listed.remove(id);
        }
    }
}

impl TrashBackend for Snapshot {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        self.inner.list()
    }

    fn list_batches(
        &self,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<TrashItem>),
    ) -> Result<(), VfsError> {
        self.inner.list_batches(cancel, sink)
    }

    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        if !self.inner.lists_to_find() {
            return self.inner.find(id);
        }
        let found = {
            let mut listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
            if listed.is_none() {
                let items = self.inner.list()?.into_iter().map(|item| {
                    let stamp = self.inner.stamp(&item);
                    (item.id.clone(), (item, stamp))
                });
                *listed = Some(items.collect());
            }
            listed.as_ref().and_then(|listed| listed.get(id).cloned())
        };
        match found {
            None => Ok(None),
            Some((item, Some(stamp))) => {
                Ok((self.inner.stamp(&item) == Some(stamp)).then_some(item))
            }
            Some((_, None)) => self.inner.find(id),
        }
    }

    fn change_stamp(&self) -> Option<(u64, std::time::SystemTime)> {
        self.inner.change_stamp()
    }

    fn watch(&self, sources: &[PathBuf]) -> Option<TrashArrivals> {
        self.inner.watch(sources)
    }

    fn takes_record_ids(&self) -> bool {
        self.inner.takes_record_ids()
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        self.inner.content(item)
    }

    fn shows_content(&self) -> bool {
        self.inner.shows_content()
    }

    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        self.inner.own_entry(item)
    }

    fn data_path(&self, item: &TrashItem) -> Option<PathBuf> {
        self.inner.data_path(item)
    }

    fn content_vfs(&self) -> Arc<dyn Vfs> {
        self.inner.content_vfs()
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        self.inner.restore(item, destination)?;
        self.forget(&item.id);
        Ok(())
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        self.inner.purge(item)?;
        self.forget(&item.id);
        Ok(())
    }
}
