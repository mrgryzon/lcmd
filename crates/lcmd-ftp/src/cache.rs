//! What the last listings said, for servers that cannot be asked about one
//! file (no `MLST`): a copy job asks about every file it writes, and listing
//! the folder each time would take a time that grows with its square.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::listing::Listed;

/// How long a listing is believed.
const LIFETIME: Duration = Duration::from_secs(5);
/// How many folders are kept.
const MOST: usize = 16;

struct Folder {
    read: Instant,
    /// By the name in the address.
    entries: HashMap<Vec<u8>, Listed>,
}

/// What is known about a path.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Known {
    /// Its folder was not listed, or too long ago.
    Nothing,
    Missing,
    There(Listed),
}

/// Folders by the path in their address.
#[derive(Default)]
pub(crate) struct FolderCache {
    folders: HashMap<Vec<u8>, Folder>,
}

/// The folder and the name of `path`; `None` for the root.
fn split(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = path.iter().rposition(|byte| *byte == b'/')?;
    let name = &path[at + 1..];
    (!name.is_empty()).then_some((&path[..at.max(1)], name))
}

/// An entry of a folder; on a server that ignores case (`fold`) also under
/// another case.
pub(crate) fn find<'a>(
    entries: &'a HashMap<Vec<u8>, Listed>,
    name: &[u8],
    fold: bool,
) -> Option<&'a Listed> {
    entries.get(name).or_else(|| {
        let wanted = String::from_utf8_lossy(name).to_lowercase();
        entries
            .iter()
            .find(|(name, _)| fold && String::from_utf8_lossy(name).to_lowercase() == wanted)
            .map(|(_, listed)| listed)
    })
}

impl FolderCache {
    pub(crate) fn clear(&mut self) {
        self.folders.clear();
    }

    pub(crate) fn store(&mut self, folder: &[u8], entries: HashMap<Vec<u8>, Listed>) {
        self.folders
            .retain(|_, folder| folder.read.elapsed() < LIFETIME);
        if self.folders.len() >= MOST {
            self.folders.clear();
        }
        let read = Instant::now();
        self.folders
            .insert(folder.to_vec(), Folder { read, entries });
    }

    pub(crate) fn get(&self, path: &[u8], fold: bool) -> Known {
        let Some((folder, name)) = split(path) else {
            return Known::Nothing;
        };
        match self.folders.get(folder) {
            Some(folder) if folder.read.elapsed() < LIFETIME => find(&folder.entries, name, fold)
                .cloned()
                .map_or(Known::Missing, Known::There),
            _ => Known::Nothing,
        }
    }

    /// lcmd made or changed `path`.
    pub(crate) fn set(&mut self, path: &[u8], listed: Listed) {
        if let Some((folder, name)) = split(path)
            && let Some(folder) = self.folders.get_mut(folder)
        {
            folder.entries.insert(name.to_vec(), listed);
        }
    }

    /// lcmd removed `path`, or it is not known what became of it.
    pub(crate) fn remove(&mut self, path: &[u8]) -> Option<Listed> {
        self.folders.retain(|folder, _| {
            folder
                .strip_prefix(path)
                .is_none_or(|rest| !rest.is_empty() && !rest.starts_with(b"/"))
        });
        let (folder, name) = split(path)?;
        self.folders.get_mut(folder)?.entries.remove(name)
    }

    pub(crate) fn rename(&mut self, from: &[u8], to: &[u8]) {
        self.remove(to);
        match self.remove(from) {
            Some(listed) => self.set(to, listed),
            // From a folder that is not known: neither is the other one now.
            None => {
                if let Some((folder, _)) = split(to) {
                    self.folders.remove(folder);
                }
            }
        }
    }

    /// Something in the folder of `path` changed in an unknown way.
    pub(crate) fn forget_folder_of(&mut self, path: &[u8]) {
        if let Some((folder, _)) = split(path) {
            self.folders.remove(folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listing::Kind;

    fn listed(name: &str) -> (Vec<u8>, Listed) {
        (name.into(), Listed::new(name.as_bytes(), Kind::File))
    }

    #[test]
    fn own_changes_are_followed() {
        let mut cache = FolderCache::default();
        assert_eq!(cache.get(b"/dir/a", false), Known::Nothing);
        cache.store(b"/dir", HashMap::from([listed("a"), listed("B")]));
        cache.store(b"/", HashMap::from([listed("dir")]));
        assert!(matches!(cache.get(b"/dir/a", false), Known::There(_)));
        assert_eq!(cache.get(b"/dir/b", false), Known::Missing);
        assert!(matches!(cache.get(b"/dir/b", true), Known::There(_)));
        cache.rename(b"/dir/a", b"/dir/c");
        assert_eq!(cache.get(b"/dir/a", false), Known::Missing);
        assert!(matches!(cache.get(b"/dir/c", false), Known::There(_)));
        cache.remove(b"/dir");
        assert_eq!(cache.get(b"/dir/c", false), Known::Nothing);
        assert_eq!(cache.get(b"/dir", false), Known::Missing);
        cache.rename(b"/elsewhere/x", b"/x");
        assert_eq!(cache.get(b"/x", false), Known::Nothing);
    }

    #[test]
    fn folders_with_a_similar_name_stay() {
        let mut cache = FolderCache::default();
        cache.store(b"/dirty", HashMap::from([listed("a")]));
        cache.store(b"/dir/sub", HashMap::from([listed("a")]));
        cache.remove(b"/dir");
        assert!(matches!(cache.get(b"/dirty/a", false), Known::There(_)));
        assert_eq!(cache.get(b"/dir/sub/a", false), Known::Nothing);
    }
}
