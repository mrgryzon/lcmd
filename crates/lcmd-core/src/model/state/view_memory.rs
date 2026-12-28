//! Where a tab's folder was scrolled to and where the cursor was when the tab
//! left it, so that returning to the folder left last, or Back and Forward,
//! show the same view.

use crate::{EntryKey, Location, parent_location};

/// The view of one folder when it was left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewPos {
    /// The cursor entry.
    pub cursor: Option<EntryKey>,
    /// The first (topmost) visible entry.
    pub top_key: Option<EntryKey>,
    /// Its index among the visible entries, used when the entry is gone. `None`
    /// until the app has reported where the folder was scrolled to.
    pub top_index: Option<usize>,
}

impl ViewPos {
    /// The index of the first visible row for a listing whose visible entries
    /// are `keys`: the remembered entry's current index, else the remembered
    /// index, clamped to the listing. `None` when nothing was remembered or the
    /// listing is empty.
    pub fn top_in(&self, keys: &[EntryKey]) -> Option<usize> {
        let top_index = self.top_index?;
        if keys.is_empty() {
            return None;
        }
        let found = self
            .top_key
            .as_ref()
            .and_then(|key| keys.iter().position(|k| k == key));
        Some(found.unwrap_or_else(|| top_index.min(keys.len() - 1)))
    }
}

/// How many levels of the way back up a tab remembers.
const MAX_ANCESTORS: usize = 64;

/// Whether `ancestor` is a folder above `location` (a ZIP's root has the folder
/// holding the ZIP as its parent).
fn is_ancestor(ancestor: &Location, location: &Location) -> bool {
    let mut current = parent_location(location);
    // Bounded: a location has few levels, but never loop on a odd parent chain.
    for _ in 0..512 {
        match current {
            Some(parent) if parent == *ancestor => return true,
            Some(parent) => current = parent_location(&parent),
            None => return false,
        }
    }
    false
}

/// The views a tab remembers: the folder it left last, and the folders it
/// descended from on the way to the one on show.
///
/// Entering the folder left last (without naming a cursor) puts its cursor and
/// scroll position back; so does going up, level after level, to the folders
/// the tab descended through (A, B, C, then up to B and up to A). Any other
/// folder opens as a never visited one: arriving anywhere forgets every
/// remembered view that is neither the folder left last nor above the new
/// location. Back and Forward do not use this: each history entry carries its
/// own [`ViewPos`] ([`crate::NavHistory`]).
#[derive(Clone, Debug, Default)]
pub struct ViewMemory {
    /// The folder left last and its view.
    left: Option<(Location, ViewPos)>,
    /// The folders above the one on show that the tab left by descending into
    /// them, the topmost first, and their views.
    ancestors: Vec<(Location, ViewPos)>,
    /// A scroll position reported for the folder on show (the app normally
    /// reports it only once the folder is left, see [`Self::set_top`]).
    shown_top: Option<(Location, Option<EntryKey>, usize)>,
    /// The view to put back in the folder on show: what was remembered for it
    /// when the tab entered it.
    entered: Option<(Location, ViewPos)>,
    /// The view a history entry recorded for the folder about to be entered by
    /// Back or Forward; it wins over `left` for that one arrival.
    arrival: Option<(Location, ViewPos)>,
}

impl ViewMemory {
    /// The view to restore in `location`, the folder on show: set when it was
    /// the folder left last when the tab entered it, or a history entry
    /// recorded one.
    pub fn get(&self, location: &Location) -> Option<&ViewPos> {
        self.entered
            .as_ref()
            .filter(|(known, _)| known == location)
            .map(|(_, pos)| pos)
    }

    /// The view of `location` as it is now, with the cursor `cursor`.
    pub fn view_of(&self, location: &Location, cursor: Option<EntryKey>) -> ViewPos {
        let mut pos = ViewPos {
            cursor,
            ..ViewPos::default()
        };
        if let Some((known, key, index)) = &self.shown_top
            && known == location
        {
            pos.top_key.clone_from(key);
            pos.top_index = Some(*index);
        }
        pos
    }

    /// The tab is about to enter `location`: decides which view to restore
    /// there and returns its cursor. Call it before [`Self::leave`], which
    /// replaces the remembered folder.
    pub fn enter(&mut self, location: &Location) -> Option<EntryKey> {
        let arrival = self.arrival.take().filter(|(known, pos)| {
            known == location && (pos.cursor.is_some() || pos.top_index.is_some())
        });
        self.entered = arrival.or_else(|| {
            self.left
                .iter()
                .chain(&self.ancestors)
                .find(|(known, _)| known == location)
                .cloned()
        });
        self.get(location).and_then(|pos| pos.cursor.clone())
    }

    /// The tab leaves `location` with its cursor on `cursor`, for
    /// `destination`: `location` becomes the folder left last, and the views
    /// of folders that are not above `destination` are forgotten. Returns the
    /// view recorded (for the history entry).
    pub fn leave(
        &mut self,
        location: &Location,
        cursor: Option<EntryKey>,
        destination: &Location,
    ) -> ViewPos {
        let pos = self.view_of(location, cursor);
        self.shown_top = None;
        self.ancestors
            .retain(|(known, _)| known != location && is_ancestor(known, destination));
        if is_ancestor(location, destination) {
            self.ancestors.push((location.clone(), pos.clone()));
            if self.ancestors.len() > MAX_ANCESTORS {
                self.ancestors.remove(0);
            }
        }
        self.left = Some((location.clone(), pos.clone()));
        pos
    }

    /// Remembers the first visible entry of `location`: of a folder left, or
    /// else of the folder on show.
    pub fn set_top(&mut self, location: &Location, top_key: Option<EntryKey>, top_index: usize) {
        let mut found = false;
        for (known, pos) in self.left.iter_mut().chain(self.ancestors.iter_mut()) {
            if known == location {
                pos.top_key.clone_from(&top_key);
                pos.top_index = Some(top_index);
                found = true;
            }
        }
        if !found {
            self.shown_top = Some((location.clone(), top_key, top_index));
        }
    }

    /// The next arrival at `location` is a Back or Forward step to a history
    /// entry that recorded `pos`.
    pub fn set_arrival(&mut self, location: Location, pos: ViewPos) {
        self.arrival = Some((location, pos));
    }

    /// Forgets an arrival that did not happen.
    pub fn clear_arrival(&mut self) {
        self.arrival = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> EntryKey {
        EntryKey {
            location: Location::local(format!("/d/{name}")),
            name: name.into(),
        }
    }

    #[test]
    fn top_follows_the_entry_then_the_index_and_is_clamped() {
        let keys: Vec<_> = ["a", "b", "c", "d"].map(key).into();
        let mut pos = ViewPos::default();
        assert_eq!(pos.top_in(&keys), None);
        pos.top_key = Some(key("c"));
        pos.top_index = Some(1);
        assert_eq!(pos.top_in(&keys), Some(2));
        pos.top_key = Some(key("gone"));
        pos.top_index = Some(3);
        assert_eq!(pos.top_in(&keys[..2]), Some(1));
        assert_eq!(pos.top_in(&[]), None);
    }

    fn loc(path: &str) -> Location {
        Location::local(path)
    }

    #[test]
    fn memory_keeps_the_folder_left_last_and_the_way_back_up() {
        let mut memory = ViewMemory::default();
        let (a, b, c) = (loc("/a"), loc("/a/b"), loc("/a/b/c"));
        memory.set_top(&a, Some(key("x")), 5);
        // As the reducer does it: enter the destination, then leave the folder.
        assert_eq!(memory.enter(&b), None);
        let pos = memory.leave(&a, Some(key("y")), &b);
        assert_eq!(
            (pos.top_index, pos.cursor.clone()),
            (Some(5), Some(key("y")))
        );
        // A late report for the folder left updates it.
        memory.set_top(&a, Some(key("z")), 7);
        assert_eq!(memory.enter(&c), None);
        memory.leave(&b, Some(key("b-cursor")), &c);
        // Up from c: b, then a, each as it was left.
        assert_eq!(memory.enter(&b), Some(key("b-cursor")));
        memory.leave(&c, None, &b);
        assert_eq!(memory.enter(&a), Some(key("y")));
        assert_eq!(memory.get(&a).and_then(|p| p.top_index), Some(7));
        memory.leave(&b, Some(key("b-two")), &a);
    }

    #[test]
    fn siblings_and_jumps_forget_the_chain() {
        let mut memory = ViewMemory::default();
        let (a, b, c) = (loc("/a"), loc("/b"), loc("/c"));
        memory.enter(&b);
        memory.leave(&a, Some(key("a1")), &b);
        memory.enter(&c);
        memory.leave(&b, Some(key("b1")), &c);
        memory.enter(&a);
        memory.leave(&c, Some(key("c1")), &a);
        // Only the folder left last is remembered.
        assert_eq!(memory.enter(&a), None);
        assert_eq!(memory.enter(&b), None);
        assert_eq!(memory.enter(&c), Some(key("c1")));
        // Descending, then jumping elsewhere: the chain is gone.
        let mut memory = ViewMemory::default();
        let deep = loc("/a/b/c");
        memory.leave(&loc("/a"), Some(key("a1")), &loc("/a/b"));
        memory.leave(&loc("/a/b"), Some(key("b1")), &deep);
        memory.leave(&deep, None, &loc("/elsewhere"));
        assert_eq!(memory.enter(&loc("/a")), None);
        assert_eq!(memory.enter(&loc("/a/b")), None);
    }

    #[test]
    fn ancestors_follow_archives_and_remote_locations() {
        let folder = loc("/f");
        let zip = loc("/f/z.zip");
        let root = Location::Archive {
            container: Box::new(zip.clone()),
            inner: crate::location::ArchivePath(std::path::PathBuf::new()),
        };
        let sub = Location::Archive {
            container: Box::new(zip),
            inner: crate::location::ArchivePath("s".into()),
        };
        assert!(is_ancestor(&folder, &root));
        assert!(is_ancestor(&root, &sub));
        assert!(is_ancestor(&folder, &sub));
        assert!(!is_ancestor(&sub, &root));
        assert!(!is_ancestor(&folder, &folder));
        let remote = |uri: &str| Location::Remote { uri: uri.into() };
        assert!(is_ancestor(
            &remote("sftp://h/a"),
            &remote("sftp://h/a/b/c")
        ));
        assert!(!is_ancestor(&remote("sftp://h/x"), &remote("sftp://h/a/b")));
    }

    #[test]
    fn an_announced_arrival_wins_once() {
        let mut memory = ViewMemory::default();
        let a = Location::local("/a");
        memory.leave(&a, Some(key("old")), &Location::local("/z"));
        let recorded = ViewPos {
            cursor: Some(key("new")),
            ..ViewPos::default()
        };
        memory.set_arrival(a.clone(), recorded);
        assert_eq!(memory.enter(&a), Some(key("new")));
        assert_eq!(memory.enter(&a), Some(key("old")));
        memory.set_arrival(Location::local("/other"), ViewPos::default());
        assert_eq!(memory.enter(&a), Some(key("old")));
    }
}
