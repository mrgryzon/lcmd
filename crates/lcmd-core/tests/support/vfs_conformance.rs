// Shared by several test crates; each uses a part (the local or another root).
#![allow(dead_code)]

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use lcmd_core::{CancelToken, Entry, EntryKind, Location, Vfs, VfsCaps, VfsError, WriteOpts};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Where a conformance test creates its entries: a fresh, empty folder of the
/// backend under test.
pub(crate) trait Root {
    /// The location of `name` (a relative, `/`-separated path) in the folder.
    fn location(&self, name: &str) -> Location;
    fn root_location(&self) -> Location;
}

/// A temporary local directory (for backends of local paths).
pub(crate) struct TestDir(PathBuf);

impl TestDir {
    pub(crate) fn new() -> Self {
        loop {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("lcmd-vfs-conformance-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create VFS conformance directory: {error}"),
            }
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Root for TestDir {
    fn location(&self, name: &str) -> Location {
        Location::local(self.path(name))
    }

    fn root_location(&self) -> Location {
        Location::local(self.0.clone())
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn capabilities_and_directory_operations(vfs: &dyn Vfs, root: &dyn Root) {
    let required = VfsCaps::READ | VfsCaps::WRITE | VfsCaps::RENAME;
    assert!(vfs.capabilities().contains(required));

    let directory = root.location("directory");
    vfs.create_dir(&directory).unwrap();

    let entry = vfs.stat(&directory).unwrap();
    assert!(entry.is_dir());
    assert_eq!(entry.kind, EntryKind::Dir);
    assert_eq!(entry.location, directory);

    let mut entries = Vec::new();
    vfs.read_dir(
        &root.root_location(),
        &CancelToken::default(),
        &mut |batch| entries.extend(batch),
    )
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, OsStr::new("directory"));
    assert!(entries[0].is_dir());
}

pub(crate) fn file_io_and_listing(vfs: &dyn Vfs, root: &dyn Root) {
    let directory = root.location("data");
    vfs.create_dir(&directory).unwrap();
    let file = root.location("data/report.txt");
    let contents = b"VFS conformance data";

    {
        let mut writer = vfs.open_write(&file, WriteOpts).unwrap();
        writer.write_all(contents).unwrap();
        writer.flush().unwrap();
    }

    let entry = vfs.stat(&file).unwrap();
    assert_eq!(entry.name, OsStr::new("report.txt"));
    assert_eq!(entry.location, file);
    assert_eq!(entry.kind, EntryKind::File);
    assert_eq!(entry.size, Some(contents.len() as u64));

    let mut reader = vfs.open_read(&file).unwrap();
    assert_eq!(reader.seek(SeekFrom::Start(4)).unwrap(), 4);
    let mut suffix = Vec::new();
    reader.read_to_end(&mut suffix).unwrap();
    assert_eq!(suffix, &contents[4..]);

    let mut entries = Vec::new();
    vfs.read_dir(&directory, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, OsStr::new("report.txt"));
    assert_eq!(entries[0].location, file);
    assert_eq!(entries[0].size, Some(contents.len() as u64));
}

pub(crate) fn rename_and_remove(vfs: &dyn Vfs, root: &dyn Root) {
    let original = root.location("original.txt");
    let renamed = root.location("renamed.txt");
    {
        let mut writer = vfs.open_write(&original, WriteOpts).unwrap();
        writer.write_all(b"rename me").unwrap();
        writer.flush().unwrap();
    }

    vfs.rename(&original, &renamed).unwrap();
    assert_eq!(vfs.stat(&renamed).unwrap().size, Some(9));
    assert!(vfs.stat(&original).is_err_and(|error| error.is_not_found()));

    // Never over something, else as an ordinary rename.
    let taken = root.location("taken.txt");
    {
        let mut writer = vfs.open_write(&taken, WriteOpts).unwrap();
        writer.write_all(b"keep").unwrap();
        writer.flush().unwrap();
    }
    let error = vfs.rename_new(&renamed, &taken).unwrap_err();
    assert!(error.is_already_exists(), "{error:?}");
    assert_eq!(vfs.stat(&renamed).unwrap().size, Some(9));
    assert_eq!(vfs.stat(&taken).unwrap().size, Some(4));
    vfs.remove(&taken, false).unwrap();
    vfs.rename_new(&renamed, &original).unwrap();
    assert!(vfs.stat(&renamed).is_err_and(|error| error.is_not_found()));
    vfs.rename_new(&original, &renamed).unwrap();
    vfs.remove(&renamed, false).unwrap();
    assert!(vfs.stat(&renamed).is_err_and(|error| error.is_not_found()));

    let tree = root.location("tree");
    let nested = root.location("tree/nested");
    vfs.create_dir(&tree).unwrap();
    vfs.create_dir(&nested).unwrap();
    let nested_file = root.location("tree/nested/file.txt");
    {
        let mut writer = vfs.open_write(&nested_file, WriteOpts).unwrap();
        writer.write_all(b"remove recursively").unwrap();
        writer.flush().unwrap();
    }

    vfs.remove(&tree, true).unwrap();
    assert!(vfs.stat(&tree).is_err_and(|error| error.is_not_found()));
}

pub(crate) fn errors_and_cancellation(vfs: &dyn Vfs, root: &dyn Root) {
    let missing = root.location("missing");
    assert!(vfs.stat(&missing).is_err_and(|error| error.is_not_found()));
    assert!(matches!(
        vfs.stat(&Location::Virtual {
            id: "unsupported".to_owned()
        }),
        Err(VfsError::Unsupported)
    ));

    let existing = root.location("existing");
    {
        let mut writer = vfs.open_write(&existing, WriteOpts).unwrap();
        writer.write_all(b"cancel listing").unwrap();
        writer.flush().unwrap();
    }

    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        vfs.stat_with_cancel(&root.root_location(), &cancel),
        Err(VfsError::Cancelled)
    ));
    assert!(matches!(
        vfs.open_read_with_cancel(&missing, &cancel),
        Err(VfsError::Cancelled)
    ));
    let mut batches = 0;
    assert!(matches!(
        vfs.read_dir(&root.root_location(), &cancel, &mut |_| batches += 1),
        Err(VfsError::Cancelled)
    ));
    assert_eq!(batches, 0);
}

/// `info()` agrees with `capabilities()`, and every extra property of listed and
/// stat'ed entries is standard or declared in `info().properties`.
pub(crate) fn info_and_properties(vfs: &dyn Vfs, root: &dyn Root) {
    let file = root.location("file.txt");
    {
        let mut writer = vfs.open_write(&file, WriteOpts).unwrap();
        writer.write_all(b"properties").unwrap();
        writer.flush().unwrap();
    }
    vfs.create_dir(&root.location("directory")).unwrap();

    let info = vfs.info(&root.root_location());
    assert!(
        vfs.capabilities().contains(info.caps),
        "info caps {:?} exceed capabilities {:?}",
        info.caps,
        vfs.capabilities()
    );
    let mutating =
        VfsCaps::WRITE | VfsCaps::CREATE_DIR | VfsCaps::REMOVE | VfsCaps::RENAME | VfsCaps::MOVE;
    if info.read_only.is_some() {
        assert!(
            !info.caps.intersects(mutating),
            "read-only info with {:?}",
            info.caps
        );
    } else {
        assert!(info.allows(VfsCaps::WRITE), "writable info without WRITE");
    }
    assert_ne!(info.kind.as_str(), "");
    assert_ne!(info.label, "");
    let mut declared = std::collections::HashSet::new();
    for descriptor in info.properties.iter() {
        assert!(
            declared.insert(descriptor.key.as_str()),
            "{} declared twice",
            descriptor.key
        );
    }

    let check = |entry: &Entry| {
        for (key, value) in entry.extra.iter() {
            assert!(
                info.knows_property(key),
                "{}: extra property {key} is neither standard nor declared",
                entry.location
            );
            if let Some(descriptor) = info
                .property(key)
                .or_else(|| lcmd_core::property::standard_descriptor(key))
            {
                assert_eq!(descriptor.ty, value.ty(), "{key} has the wrong type");
            }
            assert!(entry.property(key).is_some(), "{key} not readable");
        }
        assert!(entry.property(lcmd_core::property::keys::NAME).is_some());
        assert!(entry.property(lcmd_core::property::keys::KIND).is_some());
    };
    let mut entries = Vec::new();
    vfs.read_dir(
        &root.root_location(),
        &CancelToken::default(),
        &mut |batch| {
            entries.extend(batch);
        },
    )
    .unwrap();
    assert_eq!(entries.len(), 2);
    entries.iter().for_each(check);
    check(&vfs.stat(&file).unwrap());
}

macro_rules! vfs_conformance_tests {
    ($backend:ty) => {
        $crate::support::vfs_conformance_tests!(make: || {
            (
                Box::new(<$backend>::default()) as Box<dyn lcmd_core::Vfs>,
                Box::new($crate::support::TestDir::new()) as Box<dyn $crate::support::Root>,
            )
        });
    };
    // `$make` returns the backend and a fresh, empty folder on it.
    (make: $make:expr) => {
        #[test]
        fn capabilities_and_directory_operations() {
            let (vfs, root) = ($make)();
            $crate::support::capabilities_and_directory_operations(&*vfs, &*root);
        }

        #[test]
        fn file_io_and_listing() {
            let (vfs, root) = ($make)();
            $crate::support::file_io_and_listing(&*vfs, &*root);
        }

        #[test]
        fn rename_and_remove() {
            let (vfs, root) = ($make)();
            $crate::support::rename_and_remove(&*vfs, &*root);
        }

        #[test]
        fn info_and_properties() {
            let (vfs, root) = ($make)();
            $crate::support::info_and_properties(&*vfs, &*root);
        }

        #[test]
        fn errors_and_cancellation() {
            let (vfs, root) = ($make)();
            $crate::support::errors_and_cancellation(&*vfs, &*root);
        }
    };
}

pub(crate) use vfs_conformance_tests;
