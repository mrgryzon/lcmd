//! Photo, music and video details for Multi-rename: read for the listed files
//! only, when a mask, a step or the script uses them
//! ([`CompiledPipeline::uses_media`](super::CompiledPipeline::uses_media)),
//! and kept while the tool is open ([`MediaCache`]). Reading is blocking and
//! meant for a worker thread.
//!
//! Only local files are read: items elsewhere (in archives, on servers) cannot
//! be renamed by Multi-rename anyway, so nothing is downloaded for them.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use crate::i18n::gettext;
use crate::metadata::{MediaDetails, MetadataLimits, extract_media};
use crate::{CancelToken, Entry, EntryKind, Location};

/// The details of a file, or why there are none.
pub type MediaOutcome = Result<Arc<MediaDetails>, String>;

/// What the details were read from: a file with another size or modification
/// time is read again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MediaKey {
    location: Location,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

impl MediaKey {
    fn of(entry: &Entry) -> Self {
        Self {
            location: entry.location.clone(),
            size: entry.size,
            modified: entry.modified,
        }
    }
}

/// The details read so far; cheap to clone for a worker.
#[derive(Clone, Debug, Default)]
pub struct MediaCache(Arc<HashMap<MediaKey, MediaOutcome>>);

impl MediaCache {
    pub fn get(&self, entry: &Entry) -> Option<&MediaOutcome> {
        self.0.get(&MediaKey::of(entry))
    }

    /// The local items of `entries` that have not been read.
    pub fn missing(&self, entries: &[Entry]) -> Vec<Entry> {
        entries
            .iter()
            .filter(|entry| {
                matches!(entry.location, Location::Local(_)) && self.get(entry).is_none()
            })
            .cloned()
            .collect()
    }

    pub fn extend(&mut self, read: impl IntoIterator<Item = (MediaKey, MediaOutcome)>) {
        Arc::make_mut(&mut self.0).extend(read);
    }
}

/// The details of one local item.
pub fn read_media(entry: &Entry, cancel: &CancelToken) -> MediaOutcome {
    let Location::Local(path) = &entry.location else {
        return Err(gettext("only local files can be renamed"));
    };
    if entry.kind == EntryKind::Dir {
        return Err(gettext("Folders have no photo, music or video details"));
    }
    extract_media(path, &MetadataLimits::default(), cancel)
        .map(Arc::new)
        .map_err(|error| error.to_string())
}

/// Reads `entries` one after the other until `cancel`; `done` counts the files
/// read. A file being read when the cancel comes is left out.
pub fn read_media_batch(
    entries: &[Entry],
    cancel: &CancelToken,
    done: &AtomicUsize,
) -> Vec<(MediaKey, MediaOutcome)> {
    let mut read = Vec::with_capacity(entries.len());
    for entry in entries {
        if cancel.is_cancelled() {
            break;
        }
        let outcome = read_media(entry, cancel);
        if cancel.is_cancelled() {
            break;
        }
        read.push((MediaKey::of(entry), outcome));
        done.fetch_add(1, Ordering::Relaxed);
    }
    read
}
