use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::vfs::ReadSeek;
use crate::{Attrs, Entry, EntryKind};

#[test]
fn the_name_gets_a_floppy_suffix_when_it_has_none() {
    for (typed, name) in [
        ("floppy.img", "floppy.img"),
        ("A.IMA", "A.IMA"),
        ("disk.vfd", "disk.vfd"),
        ("floppy", "floppy.img"),
        ("disk 1.44", "disk 1.44.img"),
        (".img", ".img.img"),
    ] {
        assert_eq!(floppy_file_name(typed), name);
    }
}

#[test]
fn the_serial_changes_with_the_time() {
    let at = |seconds, nanos| volume_serial(UNIX_EPOCH + Duration::new(seconds, nanos));
    // Windows keeps time in steps of 100 ns.
    assert_ne!(at(1_800_000_000, 500), at(1_800_000_001, 500));
    assert_ne!(at(1_800_000_000, 500), at(1_800_000_000, 600));
}

type Files = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

/// A server in memory whose rename replaces, as SFTP's does.
struct Server {
    files: Files,
    caps: VfsCaps,
    /// The write stops with "disk full" after this many bytes.
    room: usize,
}

struct Upload {
    files: Files,
    name: String,
    room: usize,
    data: Vec<u8>,
    atomic: bool,
}

impl Write for Upload {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.data.len() + buffer.len() > self.room {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        self.data.extend_from_slice(buffer);
        if !self.atomic {
            self.files
                .lock()
                .unwrap()
                .insert(self.name.clone(), self.data.clone());
        }
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.files
            .lock()
            .unwrap()
            .insert(self.name.clone(), self.data.clone());
        Ok(())
    }
}

fn key(location: &Location) -> String {
    location.to_string()
}

impl Vfs for Server {
    fn capabilities(&self) -> VfsCaps {
        self.caps
    }

    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        if !self.files.lock().unwrap().contains_key(&key(location)) {
            return Err(VfsError::NotFound(location.to_string()));
        }
        Ok(Entry {
            name: "x".into(),
            location: location.clone(),
            kind: EntryKind::File,
            size: None,
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }

    fn open_read(&self, _location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Ok(Box::new(Upload {
            files: self.files.clone(),
            name: key(location),
            room: self.room,
            data: Vec::new(),
            atomic: self.caps.contains(VfsCaps::ATOMIC_REPLACE),
        }))
    }

    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn remove(&self, location: &Location, _recursive: bool) -> Result<(), VfsError> {
        self.files.lock().unwrap().remove(&key(location));
        Ok(())
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let mut files = self.files.lock().unwrap();
        let data = files
            .remove(&key(from))
            .ok_or_else(|| VfsError::NotFound(from.to_string()))?;
        files.insert(key(to), data);
        Ok(())
    }
}

fn server(caps: VfsCaps, room: usize) -> (VfsRegistry, Files) {
    let registry = VfsRegistry::default();
    let files = Files::default();
    registry.register_scheme(
        "fake",
        Arc::new(Server {
            files: files.clone(),
            caps,
            room,
        }),
    );
    (registry, files)
}

fn remote(uri: &str) -> Location {
    Location::Remote { uri: uri.into() }
}

fn create(registry: &VfsRegistry, data: &[u8], cancel: &CancelToken) -> Result<(), VfsError> {
    create_with_content(
        registry,
        &remote("fake://host/dir"),
        &remote("fake://host/dir/a.img"),
        data,
        cancel,
    )
}

#[test]
fn servers_get_the_whole_file_or_nothing_and_never_over_another() {
    let atomic = VfsCaps::READ | VfsCaps::WRITE | VfsCaps::ATOMIC_REPLACE;
    let renaming = VfsCaps::READ | VfsCaps::WRITE | VfsCaps::RENAME;
    let plain = VfsCaps::READ | VfsCaps::WRITE;
    let data = vec![7; 200_000];
    for caps in [atomic, renaming, plain] {
        let (registry, files) = server(caps, data.len());
        create(&registry, &data, &CancelToken::default()).unwrap();
        assert_eq!(files.lock().unwrap().len(), 1, "{caps:?}");
        assert_eq!(files.lock().unwrap().values().next(), Some(&data));
        let error = create(&registry, b"other", &CancelToken::default()).unwrap_err();
        assert!(error.is_already_exists(), "{error}");
        assert_eq!(files.lock().unwrap().values().next(), Some(&data));

        let (registry, files) = server(caps, 100_000);
        create(&registry, &data, &CancelToken::default()).unwrap_err();
        assert!(files.lock().unwrap().is_empty(), "full: {caps:?}");

        let (registry, files) = server(caps, data.len());
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(matches!(
            create(&registry, &data, &cancel),
            Err(VfsError::Cancelled)
        ));
        assert!(files.lock().unwrap().is_empty());
    }
}

#[test]
fn local_folders_get_a_new_file_only() {
    let folder = tempfile::tempdir().unwrap();
    let registry = VfsRegistry::default();
    let directory = Location::local(folder.path());
    let location = Location::local(folder.path().join("a.img"));
    let cancel = CancelToken::default();
    create_with_content(&registry, &directory, &location, b"one", &cancel).unwrap();
    let error = create_with_content(&registry, &directory, &location, b"two", &cancel).unwrap_err();
    assert!(error.is_already_exists(), "{error}");
    assert_eq!(std::fs::read(folder.path().join("a.img")).unwrap(), b"one");
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    let missing = Location::local(folder.path().join("none/a.img"));
    create_with_content(&registry, &directory, &missing, b"x", &cancel).unwrap_err();
}
