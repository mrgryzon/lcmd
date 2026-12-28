use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write;

use crate::VfsError;
use crate::entry::{Attrs, Entry, EntryKind};
use crate::location::Location;
use crate::model::store::parent_location;
use crate::n_;
use crate::vfs::{
    CancelToken, FsInfo, FsKind, FsTraits, NameRules, PermissionModel, ReadOnlyReason, ReadSeek,
    Vfs, VfsCaps, WriteOpts,
};

/// A read-only virtual listing whose entries retain their original locations.
///
/// The caller associates an instance with a virtual location through the registry;
/// any virtual location passed directly to it is treated as the listing root.
#[derive(Clone, Debug)]
pub struct MemoryVfs {
    entries: Vec<Entry>,
}

impl MemoryVfs {
    pub fn new(entries: Vec<Entry>) -> Self {
        Self { entries }
    }

    fn virtual_root(location: &Location) -> Result<&str, VfsError> {
        match location {
            Location::Virtual { id } => Ok(id),
            _ => Err(VfsError::Unsupported),
        }
    }
}

/// The rows a results list (search results, duplicates) dropped because their
/// items left, kept so that undo can put them back.
#[derive(Clone, Debug, Default)]
pub struct DroppedRows(HashMap<Location, Entry>);

impl DroppedRows {
    pub fn keep(&mut self, rows: impl IntoIterator<Item = Entry>) {
        for row in rows {
            self.0.insert(row.location.clone(), row);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Puts back into `rows` what was dropped and is at one of the `returned`
    /// locations again (or in a returned folder), with the other rows of its
    /// duplicate group: they left only because it did. `stat` reads the item of
    /// a dropped row as it is now; one that is not there, or is something else,
    /// stays out.
    /// Returns whether a row came back.
    pub fn bring_back(
        &mut self,
        rows: &mut Vec<Entry>,
        returned: &[Location],
        stat: impl Fn(&Entry) -> Option<Entry>,
    ) -> bool {
        let returned: HashSet<&Location> = returned.iter().collect();
        let below_returned = |location: &Location| {
            std::iter::successors(Some(location.clone()), parent_location)
                .any(|location| returned.contains(&location))
        };
        let mut back: HashSet<Location> = self
            .0
            .keys()
            .filter(|location| below_returned(location))
            .cloned()
            .collect();
        let groups: HashSet<u64> = back
            .iter()
            .filter_map(|location| self.0.get(location).and_then(crate::duplicates::group_of))
            .collect();
        back.extend(
            self.0
                .values()
                .filter(|row| {
                    crate::duplicates::group_of(row).is_some_and(|group| groups.contains(&group))
                })
                .map(|row| row.location.clone()),
        );
        let listed: HashSet<Location> = rows.iter().map(|row| row.location.clone()).collect();
        let before = rows.len();
        for location in back {
            if listed.contains(&location) {
                self.0.remove(&location);
                continue;
            }
            let Some(now) = self.0.get(&location).and_then(|row| {
                stat(row)
                    .filter(|now| row.kind == now.kind && (row.is_dir() || row.size == now.size))
            }) else {
                continue;
            };
            if let Some(row) = self.0.remove(&location) {
                rows.push(Entry {
                    name: row.name,
                    location: row.location,
                    extra: row.extra,
                    ..now
                });
            }
        }
        rows.len() != before
    }
}

/// Makes the entries of a snapshot (search results) follow renames in place,
/// given as `(from, to)` pairs that all happened at once: a renamed entry, or
/// one in a renamed folder, gets its new name and location. `stat` reads an
/// entry at its new location; `extra` of the snapshot is kept. Moves to another
/// folder are left alone. Returns whether any entry changed.
pub fn follow_renames(
    entries: &mut [Entry],
    renames: &[(Location, Location)],
    stat: impl Fn(&Location) -> Option<Entry>,
) -> bool {
    let renames: HashMap<&Location, &Location> = renames
        .iter()
        .filter(|(from, to)| from != to && parent_location(from) == parent_location(to))
        .map(|(from, to)| (from, to))
        .collect();
    if renames.is_empty() {
        return false;
    }
    let mut changed = false;
    for entry in entries {
        let direct = renames.get(&entry.location);
        let target = match direct {
            Some(to) => Some((*to).clone()),
            None => in_renamed_folder(&entry.location, &renames),
        };
        let Some(target) = target else {
            continue;
        };
        changed = true;
        if direct.is_some() {
            if let Some(mut read) = stat(&target) {
                read.extra = std::mem::take(&mut entry.extra);
                *entry = read;
                continue;
            }
            if let Some(name) = crate::location::location_name(&target) {
                entry.name = name;
            }
        }
        entry.location = target;
    }
    changed
}

/// Where a local `location` below a renamed folder is now.
fn in_renamed_folder(
    location: &Location,
    renames: &HashMap<&Location, &Location>,
) -> Option<Location> {
    let Location::Local(path) = location else {
        return None;
    };
    path.ancestors().skip(1).find_map(|folder| {
        let Location::Local(to) = renames.get(&Location::local(folder))? else {
            return None;
        };
        Some(Location::local(to.join(path.strip_prefix(folder).ok()?)))
    })
}

impl Vfs for MemoryVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }

    /// A read-only virtual folder. Its entries keep the locations, attributes and
    /// extra properties of their sources, so operations on them go to the source's
    /// backend; the traits only describe the listing itself.
    fn info(&self, _location: &Location) -> FsInfo {
        FsInfo {
            kind: FsKind::MEMORY,
            label: Cow::Borrowed(n_!("Virtual folder")),
            caps: self.capabilities(),
            traits: FsTraits {
                names: NameRules::permissive(),
                permissions: PermissionModel::None,
                ..FsTraits::posix()
            },
            properties: crate::property::no_descriptors(),
            read_only: Some(ReadOnlyReason::Backend),
        }
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        Self::virtual_root(location)?;

        for chunk in self.entries.chunks(500) {
            let mut batch = Vec::with_capacity(chunk.len());
            for entry in chunk {
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                batch.push(entry.clone());
            }
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            sink(batch);
        }
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let id = Self::virtual_root(location)?;
        Ok(Entry {
            name: id.into(),
            location: location.clone(),
            kind: EntryKind::Dir,
            size: None,
            modified: None,
            created: None,
            attrs: Attrs {
                readonly: true,
                ..Attrs::default()
            },
            content_type: None,
            extra: crate::Properties::default(),
        })
    }

    fn open_read(&self, _location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VfsRegistry;
    use std::sync::Arc;

    fn root() -> Location {
        Location::Virtual {
            id: "search".into(),
        }
    }

    fn entry(name: &str, location: Location) -> Entry {
        Entry {
            name: name.into(),
            location,
            kind: EntryKind::File,
            size: Some(42),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: Some("text/plain".into()),
            extra: crate::Properties::default(),
        }
    }

    #[test]
    fn memory_vfs_lists_original_entries_and_root_stat() {
        let entries = vec![
            entry("same", Location::local("/first/same")),
            entry("same", Location::local("/second/same")),
            entry(
                "remote",
                Location::Remote {
                    uri: "sftp://host/file".into(),
                },
            ),
        ];
        let vfs = MemoryVfs::new(entries.clone());
        let mut actual = Vec::new();
        vfs.read_dir(&root(), &CancelToken::default(), &mut |batch| {
            actual.extend(batch);
        })
        .unwrap();
        assert_eq!(actual, entries);
        let stat = vfs.stat(&root()).unwrap();
        assert_eq!(stat.location, root());
        assert_eq!(stat.name, "search");
        assert!(stat.is_dir());
        assert!(stat.attrs.readonly);
        assert_eq!(vfs.capabilities(), VfsCaps::READ);
        let info = vfs.info(&root());
        assert_eq!(info.kind, FsKind::MEMORY);
        assert_eq!(info.caps, VfsCaps::READ);
        assert_eq!(info.read_only, Some(ReadOnlyReason::Backend));
        assert_eq!(info.traits.names, NameRules::permissive());
    }

    #[test]
    fn follow_renames_keeps_renamed_rows_and_leaves_moves_alone() {
        let local = |path: &str| Location::local(path);
        let mut entries = vec![
            entry("a", local("/d/a")),
            entry("b", local("/d/b")),
            entry("inner", local("/d/folder/inner")),
            entry("moved", local("/d/moved")),
        ];
        // A swap happens at once; a move to another folder is not a rename.
        let renames = [
            (local("/d/a"), local("/d/b")),
            (local("/d/b"), local("/d/a")),
            (local("/d/folder"), local("/d/other")),
            (local("/d/moved"), local("/e/moved")),
        ];
        assert!(follow_renames(&mut entries, &renames, |_| None));
        let found: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name.to_string_lossy().into_owned(), &entry.location))
            .collect();
        assert_eq!(
            found,
            [
                ("b".to_owned(), &local("/d/b")),
                ("a".to_owned(), &local("/d/a")),
                ("inner".to_owned(), &local("/d/other/inner")),
                ("moved".to_owned(), &local("/d/moved")),
            ]
        );
        assert!(!follow_renames(
            &mut entries,
            &[(local("/x/y"), local("/x/z"))],
            |_| None
        ));
    }

    #[test]
    fn dropped_rows_come_back_only_when_their_items_do() {
        let local = |path: &str| Location::local(path);
        let row = |name: &str, path: &str| entry(name, local(path));
        let mut dropped = DroppedRows::default();
        dropped.keep([row("a", "/d/a"), row("b", "/d/folder/b"), row("c", "/d/c")]);
        let mut rows = vec![row("kept", "/d/kept")];
        // Nothing returned: nothing comes back.
        assert!(!dropped.bring_back(&mut rows, &[local("/e")], |_| None));
        // A returned item that is not there stays out; a returned folder brings
        // what is in it.
        let returned = [local("/d/a"), local("/d/folder")];
        assert!(dropped.bring_back(&mut rows, &returned, |old| {
            (old.location != local("/d/a")).then(|| old.clone())
        }));
        let names: Vec<_> = rows.iter().map(|row| row.name.clone()).collect();
        assert_eq!(names, ["kept", "b"]);
        // Something else under the name is not the row that left.
        assert!(!dropped.bring_back(&mut rows, &[local("/d/c")], |old| {
            let mut other = old.clone();
            other.size = Some(999);
            Some(other)
        }));
        assert!(!dropped.is_empty());
    }

    #[test]
    fn memory_vfs_empty_and_invalid_location() {
        let vfs = MemoryVfs::new(Vec::new());
        let cancel = CancelToken::default();
        let mut called = false;
        vfs.read_dir(&root(), &cancel, &mut |_| called = true)
            .unwrap();
        assert!(!called);
        assert!(matches!(
            vfs.read_dir(&Location::local("/"), &cancel, &mut |_| {}),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.stat(&Location::local("/")),
            Err(VfsError::Unsupported)
        ));
    }

    #[test]
    fn memory_vfs_registry_keeps_source_locations_resolvable() {
        let source = Location::local("/source/file");
        let vfs = MemoryVfs::new(vec![entry("file", source.clone())]);
        let registry = VfsRegistry::default();
        registry.register(root(), Arc::new(vfs));
        let mut entries = Vec::new();
        registry
            .resolve(&root())
            .read_dir(&root(), &CancelToken::default(), &mut |batch| {
                entries.extend(batch);
            })
            .unwrap();
        assert_eq!(entries[0].location, source);
        assert!(
            registry
                .resolve(&entries[0].location)
                .capabilities()
                .contains(VfsCaps::WRITE)
        );
    }

    #[test]
    fn memory_vfs_honors_cancellation_before_and_between_batches() {
        let entries = vec![entry("file", Location::local("/file")); 501];
        let vfs = MemoryVfs::new(entries);
        let cancelled = CancelToken::default();
        cancelled.cancel();
        let mut count = 0;
        assert!(matches!(
            vfs.read_dir(&root(), &cancelled, &mut |_| count += 1),
            Err(VfsError::Cancelled)
        ));
        assert_eq!(count, 0);

        let cancel = CancelToken::default();
        assert!(matches!(
            vfs.read_dir(&root(), &cancel, &mut |batch| {
                count += batch.len();
                cancel.cancel();
            }),
            Err(VfsError::Cancelled)
        ));
        assert_eq!(count, 500);
        let empty = MemoryVfs::new(Vec::new());
        assert!(matches!(
            empty.read_dir(&root(), &cancelled, &mut |_| {}),
            Err(VfsError::Cancelled)
        ));
    }

    #[test]
    fn memory_vfs_rejects_file_io_and_mutations() {
        let vfs = MemoryVfs::new(Vec::new());
        let location = root();
        assert!(matches!(
            vfs.open_read(&location),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.open_write(&location, WriteOpts),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.create_dir(&location),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.remove(&location, false),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.remove(&location, true),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            vfs.rename(&location, &location),
            Err(VfsError::Unsupported)
        ));
    }
}
