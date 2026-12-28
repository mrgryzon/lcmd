//! Conformance checks for read-only backends (archives, virtual listings) that cannot
//! create their own fixtures: the caller builds a tree and passes its locations.
use std::io::{Read, Seek, SeekFrom};

use lcmd_core::property::{keys, standard_descriptor};
use lcmd_core::{CancelToken, Entry, Location, Vfs, VfsCaps, VfsError, WriteOpts};

fn list(vfs: &dyn Vfs, location: &Location) -> Vec<Entry> {
    let mut entries = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })
    .unwrap();
    entries
}

/// Read-only variant of `info_and_properties`: `info()` agrees with
/// `capabilities()`, says why nothing can be modified and declares every key once;
/// every entry under `root` (walked recursively) has only standard or declared extra
/// properties of the declared type, readable through `Entry::property`, and stats to
/// the same entry.
pub(crate) fn read_only_info_and_properties(vfs: &dyn Vfs, root: &Location) {
    let info = vfs.info(root);
    assert!(
        vfs.capabilities().contains(info.caps),
        "info caps {:?} exceed capabilities {:?}",
        info.caps,
        vfs.capabilities()
    );
    assert!(info.allows(VfsCaps::READ));
    let mutating =
        VfsCaps::WRITE | VfsCaps::CREATE_DIR | VfsCaps::REMOVE | VfsCaps::RENAME | VfsCaps::MOVE;
    assert!(
        info.read_only.is_some(),
        "read-only backend without a reason"
    );
    assert!(
        !info.caps.intersects(mutating),
        "read-only info with {:?}",
        info.caps
    );
    assert_ne!(info.kind.as_str(), "");
    assert_ne!(info.label, "");
    let mut declared = std::collections::HashSet::new();
    for descriptor in info.properties.iter() {
        assert!(
            declared.insert(descriptor.key.as_str()),
            "{} declared twice",
            descriptor.key
        );
        assert_ne!(descriptor.label, "");
    }

    let mut pending = vec![root.clone()];
    let mut seen = 0;
    while let Some(directory) = pending.pop() {
        for entry in list(vfs, &directory) {
            seen += 1;
            for (key, value) in entry.extra.iter() {
                let descriptor = info
                    .property(key)
                    .or_else(|| standard_descriptor(key))
                    .unwrap_or_else(|| {
                        panic!(
                            "{}: extra property {key} is neither standard nor declared",
                            entry.location
                        )
                    });
                assert_eq!(descriptor.ty, value.ty(), "{key} has the wrong type");
                assert_eq!(entry.property(key).as_ref(), Some(value), "{key}");
            }
            assert!(entry.property(keys::NAME).is_some());
            assert!(entry.property(keys::KIND).is_some());
            let stat = vfs.stat(&entry.location).unwrap();
            assert_eq!(stat.location, entry.location);
            assert_eq!(stat.kind, entry.kind);
            assert_eq!(stat.extra, entry.extra);
            if entry.is_dir() {
                pending.push(entry.location);
            }
        }
    }
    assert!(seen > 0, "no entries under {root}");
}

/// `file` holds `contents`; reads seek.
pub(crate) fn read_only_file_io(vfs: &dyn Vfs, file: &Location, contents: &[u8]) {
    let entry = vfs.stat(file).unwrap();
    assert_eq!(entry.size, Some(contents.len() as u64));
    let mut reader = vfs.open_read(file).unwrap();
    assert_eq!(reader.seek(SeekFrom::Start(4)).unwrap(), 4);
    let mut suffix = Vec::new();
    reader.read_to_end(&mut suffix).unwrap();
    assert_eq!(suffix, &contents[4..]);
    reader.seek(SeekFrom::Start(0)).unwrap();
    let mut all = Vec::new();
    reader.read_to_end(&mut all).unwrap();
    assert_eq!(all, contents);
}

/// Every modification of `existing` (a file) or a new name next to it fails.
pub(crate) fn read_only_refuses_writes(vfs: &dyn Vfs, existing: &Location, new: &Location) {
    assert!(vfs.open_write(existing, WriteOpts).is_err());
    assert!(vfs.open_write(new, WriteOpts).is_err());
    assert!(vfs.create_dir(new).is_err());
    assert!(vfs.remove(existing, false).is_err());
    assert!(vfs.rename(existing, new).is_err());
    assert!(
        vfs.stat(existing).is_ok(),
        "a refused write changed the tree"
    );
    assert!(vfs.stat(new).is_err_and(|error| error.is_not_found()));
}

/// `missing` does not exist under `root`; cancelled requests fail with `Cancelled`.
pub(crate) fn read_only_errors_and_cancellation(
    vfs: &dyn Vfs,
    root: &Location,
    file: &Location,
    missing: &Location,
) {
    assert!(vfs.stat(missing).is_err_and(|error| error.is_not_found()));
    assert!(matches!(
        vfs.stat(&Location::Virtual {
            id: "unsupported".to_owned()
        }),
        Err(VfsError::Unsupported)
    ));
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        vfs.stat_with_cancel(root, &cancel),
        Err(VfsError::Cancelled)
    ));
    assert!(matches!(
        vfs.open_read_with_cancel(file, &cancel),
        Err(VfsError::Cancelled)
    ));
    let mut batches = 0;
    assert!(matches!(
        vfs.read_dir(root, &cancel, &mut |_| batches += 1),
        Err(VfsError::Cancelled)
    ));
    assert_eq!(batches, 0);
}
