//! Recently shown listings of local folders, kept so that returning to one
//! shows its entries at once while a fresh read runs in the background.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::{EntryKey, Listing, Location, SortSpec};

/// Most folders the cache keeps.
pub const LISTING_CACHE_FOLDERS: usize = 32;
/// Most entries the cached folders hold together.
pub const LISTING_CACHE_ENTRIES: usize = 200_000;

/// A listing as it was when its tab left the folder (or finished reading it).
#[derive(Clone, Debug)]
pub struct CachedListing {
    pub listing: Arc<Listing>,
    /// The sort the entries are in; the cache user re-sorts when the tab's differs.
    pub sort: SortSpec,
    /// Where the cursor was; used only for a copy of the tab showing the same
    /// folder. A tab entering another folder takes its cursor from its
    /// [`crate::ViewMemory`] or history entry, not from the cache.
    pub cursor: Option<EntryKey>,
}

/// A bounded least-recently-used cache of completed listings of
/// [`Location::Local`] folders. Entries are shared (`Arc`), so storing a
/// listing copies nothing.
#[derive(Clone, Debug)]
pub struct ListingCache {
    /// Oldest first.
    items: VecDeque<CachedListing>,
    total_entries: usize,
    max_folders: usize,
    max_entries: usize,
}

impl Default for ListingCache {
    fn default() -> Self {
        Self::with_limits(LISTING_CACHE_FOLDERS, LISTING_CACHE_ENTRIES)
    }
}

impl ListingCache {
    pub fn with_limits(max_folders: usize, max_entries: usize) -> Self {
        Self {
            items: VecDeque::new(),
            total_entries: 0,
            max_folders,
            max_entries,
        }
    }

    /// Whether listings of `location` are cached at all: plain local folders
    /// only (not archives, remote or cloud locations, nor the virtual views).
    pub fn accepts(location: &Location) -> bool {
        matches!(location, Location::Local(_))
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The number of entries of all cached folders together.
    pub fn total_entries(&self) -> usize {
        self.total_entries
    }

    pub fn contains(&self, location: &Location) -> bool {
        self.items
            .iter()
            .any(|item| item.listing.location == *location)
    }

    /// The cached listing of `location`, which becomes the most recently used.
    pub fn get(&mut self, location: &Location) -> Option<CachedListing> {
        let index = self
            .items
            .iter()
            .position(|item| item.listing.location == *location)?;
        let item = self.items.remove(index)?;
        self.items.push_back(item.clone());
        Some(item)
    }

    /// Stores a completed listing (an incomplete one, a location that is not
    /// cached and a listing larger than the whole cache are ignored), evicting
    /// the least recently used folders to stay within the limits.
    pub fn insert(&mut self, listing: Arc<Listing>, sort: SortSpec, cursor: Option<EntryKey>) {
        if !listing.complete
            || !Self::accepts(&listing.location)
            || listing.entries.len() > self.max_entries
        {
            return;
        }
        self.remove(&listing.location);
        self.total_entries += listing.entries.len();
        self.items.push_back(CachedListing {
            listing,
            sort,
            cursor,
        });
        while self.items.len() > self.max_folders || self.total_entries > self.max_entries {
            let Some(oldest) = self.items.pop_front() else {
                break;
            };
            self.total_entries -= oldest.listing.entries.len();
        }
    }

    /// The folder `listing` shows lost entries while it is on show. The cache has
    /// the folder as it was read; once more than half of that is gone (a big
    /// delete), it takes `listing` instead of keeping the entries of the gone
    /// files. Not at every change: sharing the listing makes the next change
    /// copy its list.
    pub fn follow_shrunk(&mut self, listing: &Arc<Listing>, sort: &SortSpec) {
        let Some(item) = self
            .items
            .iter_mut()
            .find(|item| item.listing.location == listing.location)
        else {
            return;
        };
        if item.listing.entries.len() / 2 > listing.entries.len() {
            self.total_entries -= item.listing.entries.len() - listing.entries.len();
            item.listing = Arc::clone(listing);
            item.sort = sort.clone();
        }
    }

    pub fn remove(&mut self, location: &Location) {
        if let Some(index) = self
            .items
            .iter()
            .position(|item| item.listing.location == *location)
            && let Some(item) = self.items.remove(index)
        {
            self.total_entries -= item.listing.entries.len();
        }
    }
}
