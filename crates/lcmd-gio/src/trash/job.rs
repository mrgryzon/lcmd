//! `GVfs`'s trash as one job that takes many items out sees it.
//!
//! After every change in the trash, the next request about it makes the daemon do
//! work that grows with the trash (about 1 ms at 1,000 items, 18 ms at 20,000), so a
//! job that asked about or for each item took minutes for 20,000. Here the daemon
//! lists the trash once; each item is then checked against its record in the trash
//! directory and renamed out by this process
//! ([`lcmd_core::trash::restore_local`]). An item whose record this process cannot
//! see, or that does not say what the daemon said, is left to the daemon.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use lcmd_core::trash::{RecordStamp, TrashBackend, TrashItem};
use lcmd_core::vfs::TrashArrivals;
use lcmd_core::{Entry, LocalVfs, Location, Vfs, VfsError};

use super::{ATTRIBUTES, GioTrash, local_paths, parse_deletion_date};

#[derive(Default)]
pub(super) struct JobTrash {
    /// The record and the data of the listed items that are in a local trash
    /// directory, by id.
    local: Mutex<HashMap<String, (PathBuf, PathBuf)>>,
}

impl JobTrash {
    fn paths(&self, id: &str) -> Option<(PathBuf, PathBuf)> {
        let local = self.local.lock().unwrap_or_else(PoisonError::into_inner);
        local.get(id).cloned()
    }
}

/// The value of `key` in a `.trashinfo` record.
fn value<'a>(record: &'a [u8], key: &str) -> Option<&'a [u8]> {
    record.split(|byte| *byte == b'\n').find_map(|line| {
        let value = line.strip_prefix(key.as_bytes())?.strip_prefix(b"=")?;
        Some(value.strip_suffix(b"\r").unwrap_or(value))
    })
}

/// The bytes of a percent-encoded `Path=` value.
fn unescape(value: &[u8]) -> PathBuf {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((&byte, after)) = rest.split_first() {
        let hex = after
            .get(..2)
            .filter(|hex| byte == b'%' && hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(decoded) = hex {
            bytes.push(decoded);
            rest = &after[2..];
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    OsString::from_vec(bytes).into()
}

/// Whether `record` still describes `item`: the same original path (relative to
/// the mount point in the trash of another mount) and the same deletion date.
fn describes(record: &[u8], item: &TrashItem) -> bool {
    let Some(path) = value(record, "Path").map(unescape) else {
        return false;
    };
    let same_path = if path.is_absolute() {
        path == item.original_path
    } else {
        !path.as_os_str().is_empty() && item.original_path.ends_with(&path)
    };
    let deleted = value(record, "DeletionDate")
        .and_then(|date| std::str::from_utf8(date).ok())
        .and_then(parse_deletion_date);
    same_path && deleted == item.deleted
}

impl TrashBackend for JobTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        let attributes = format!("{ATTRIBUTES},standard::target-uri");
        let mut local = HashMap::new();
        let items = GioTrash::enumerate(&attributes)?
            .iter()
            .map(|info| {
                let item = GioTrash::item_from(info);
                if let Some(paths) = info
                    .attribute_string("standard::target-uri")
                    .and_then(|target| local_paths(&target))
                {
                    local.insert(item.id.clone(), paths);
                }
                item
            })
            .collect();
        *self.local.lock().unwrap_or_else(PoisonError::into_inner) = local;
        Ok(items)
    }

    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        GioTrash.find(id)
    }

    fn watch(&self, sources: &[PathBuf]) -> Option<TrashArrivals> {
        GioTrash.watch(sources)
    }

    fn takes_record_ids(&self) -> bool {
        GioTrash.takes_record_ids()
    }

    /// `None` also when the record no longer describes the item, or its data is
    /// gone.
    fn stamp(&self, item: &TrashItem) -> Option<RecordStamp> {
        let (record, data) = self.paths(&item.id)?;
        let metadata = std::fs::symlink_metadata(&record).ok()?;
        if !metadata.is_file()
            || std::fs::symlink_metadata(data).is_err()
            || !describes(&std::fs::read(record).ok()?, item)
        {
            return None;
        }
        Some(RecordStamp {
            file: metadata.ino(),
            modified: metadata.modified().ok()?,
            len: metadata.len(),
        })
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        GioTrash.content(item)
    }

    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        self.paths(&item.id)
            .and_then(|(_, data)| LocalVfs.stat(&Location::Local(data)).ok())
            .or_else(|| GioTrash.own_entry(item))
    }

    fn data_path(&self, item: &TrashItem) -> Option<PathBuf> {
        self.paths(&item.id)
            .filter(|(_, data)| std::fs::symlink_metadata(data).is_ok())
            .map(|(_, data)| data)
            .or_else(|| GioTrash.data_path(item))
    }

    fn content_vfs(&self) -> Arc<dyn Vfs> {
        GioTrash.content_vfs()
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        match self.paths(&item.id) {
            Some((record, data)) if self.stamp(item).is_some() => {
                lcmd_core::trash::restore_local(&record, &data, destination)
            }
            _ => GioTrash.restore(item, destination),
        }
    }

    /// What a restore that had to copy deletes from the trash.
    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        match self.paths(&item.id) {
            Some((record, data)) if self.stamp(item).is_some() => {
                lcmd_core::trash::purge_local(&record, &data)
            }
            _ => GioTrash.purge(item),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;

    #[test]
    fn a_record_is_the_items_only_with_its_path_and_date() {
        let date = "2024-05-01T12:34:56";
        let item = TrashItem {
            id: "a b".into(),
            name: "a b".into(),
            original_path: "/mnt/disk/dir/a b%".into(),
            deleted: parse_deletion_date(date),
            size: Some(1),
            is_dir: false,
            link: None,
        };
        assert!(item.deleted.is_some_and(|time| time > UNIX_EPOCH));
        let record = |path: &str, date: &str| {
            format!("[Trash Info]\nPath={path}\nDeletionDate={date}\n").into_bytes()
        };
        assert!(describes(&record("/mnt/disk/dir/a%20b%25", date), &item));
        // As in the trash of another mount, and with a stray "%".
        assert!(describes(&record("dir/a%20b%", date), &item));
        assert!(!describes(&record("/mnt/disk/other/a%20b%25", date), &item));
        assert!(!describes(&record("ir/a%20b%25", date), &item));
        assert!(!describes(&record("", date), &item));
        assert!(!describes(
            &record("dir/a%20b%25", "2024-05-01T12:34:57"),
            &item
        ));
        assert!(!describes(b"[Trash Info]\n", &item));
    }

    /// As in the trash of another mount (`$topdir/.Trash-uid`), with no daemon.
    #[test]
    fn an_item_is_brought_back_only_while_its_record_describes_it() {
        let top = std::env::temp_dir().join(format!("lcmd-gio-job-{}", std::process::id()));
        let trash = top.join(".Trash-1000");
        std::fs::create_dir_all(trash.join("files")).unwrap();
        std::fs::create_dir_all(trash.join("info")).unwrap();
        let (record, data) = local_paths(&format!("file://{}/files/a.txt", trash.display()))
            .expect("a trash directory");
        assert_eq!(record, trash.join("info/a.txt.trashinfo"));
        assert_eq!(local_paths("file:///somewhere/a.txt"), None);
        let write = |date: &str| {
            std::fs::write(
                &record,
                format!("[Trash Info]\nPath=a.txt\nDeletionDate={date}\n"),
            )
            .unwrap();
        };
        write("2024-05-01T12:34:56");
        std::fs::write(&data, "payload").unwrap();
        let item = TrashItem {
            id: "a".into(),
            name: "a.txt".into(),
            original_path: top.join("a.txt"),
            deleted: parse_deletion_date("2024-05-01T12:34:56"),
            size: Some(7),
            is_dir: false,
            link: None,
        };
        let job = JobTrash::default();
        job.local
            .lock()
            .unwrap()
            .insert("a".into(), (record.clone(), data.clone()));
        let listed = job.stamp(&item).expect("listed");

        // Another item of the same name has taken its place.
        write("2025-01-01T00:00:00");
        assert_eq!(job.stamp(&item), None);
        // The same item trashed again within the same second: another record.
        std::fs::rename(&record, trash.join("old")).unwrap();
        write("2024-05-01T12:34:56");
        assert_ne!(job.stamp(&item), Some(listed));
        std::fs::remove_file(&data).unwrap();
        assert_eq!(job.stamp(&item), None);

        std::fs::write(&data, "payload").unwrap();
        job.restore(&item, &item.original_path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&item.original_path).unwrap(),
            "payload"
        );
        assert!(!record.exists() && !data.exists());
        std::fs::remove_dir_all(&top).unwrap();
    }
}
