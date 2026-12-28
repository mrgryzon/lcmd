//! Plain TAR detection: archives GNU tar writes in each header format
//! (`fixtures/tar/`, see its `generate.sh`) open whatever their name, empty
//! archives (zero blocks only) too, but files without a valid TAR header (random
//! data, text, a bare ext volume) are not taken for an empty TAR archive.

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::Read;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, FsKind, Location, Vfs, VfsError};
use proptest::prelude::*;

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(
            chunk
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })?;
    all.sort();
    Ok(all)
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

const LONG: &str = "a-file-with-a-name-longer-than-one-hundred-bytes-a-file-with-a-name-longer-than-one-hundred-bytes-a-file-with-a-name-longer-than-one-hundred-bytes-.txt";

#[test]
fn tar_archives_of_every_header_format_open() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for (format, long) in [
        ("v7", false),
        ("ustar", false),
        ("gnu", true),
        ("pax", true),
    ] {
        let bytes = fixtures::decompressed("tar", &format!("{format}.tar"));
        // By content: also under a name that is not a TAR name.
        for name in [format!("{format}.tar"), format!("{format}.data")] {
            let path = dir.path().join(&name);
            std::fs::write(&path, &bytes).unwrap();
            let container = Location::local(&path);
            assert_eq!(
                vfs.info(&at(&container, "")).kind,
                FsKind::from_static("archive/tar"),
                "{name}"
            );
            let mut expected = vec!["folder", "readme.txt"];
            if long {
                expected.insert(0, LONG);
            }
            assert_eq!(
                names(&vfs, &at(&container, "")).unwrap(),
                expected,
                "{name}"
            );
            assert_eq!(
                read_all(&vfs, &at(&container, "readme.txt")),
                b"hello from tar\n",
                "{name}"
            );
            assert_eq!(
                read_all(&vfs, &at(&container, "folder/inner.txt")),
                b"inner\n",
                "{name}"
            );
        }
    }
}

/// An empty archive (GNU tar writes 10 KiB of zeros) is an empty TAR.
#[test]
fn empty_tar_archives_open_empty() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for len in [1024, 10_240] {
        let path = dir.path().join(format!("empty-{len}.tar"));
        std::fs::write(&path, vec![0; len]).unwrap();
        let container = Location::local(&path);
        assert_eq!(
            vfs.info(&at(&container, "")).kind,
            FsKind::from_static("archive/tar")
        );
        assert_eq!(
            names(&vfs, &at(&container, "")).unwrap(),
            Vec::<String>::new()
        );
    }
}

fn opens(vfs: &ArchiveVfs, dir: &std::path::Path, name: &str, bytes: &[u8]) -> bool {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    names(vfs, &at(&Location::local(&path), "")).is_ok()
}

/// Files without a TAR header are not archives: they used to open as empty
/// TAR archives once they were 1 KiB long.
#[test]
fn files_without_a_tar_header_are_not_tar() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let text = "Not an archive, just a long text.\n".repeat(100);
    assert!(!opens(&vfs, dir.path(), "text.tar", text.as_bytes()));
    // Zeros, then data: not an empty archive.
    let mut zeros_then_data = vec![0; 4096];
    zeros_then_data[1500] = 1;
    assert!(!opens(&vfs, dir.path(), "zeros.tar", &zeros_then_data));
    // A short zero file is not even an empty archive.
    assert!(!opens(&vfs, dir.path(), "short.tar", &[0; 600]));
    // A real header with its checksum changed.
    let mut damaged = fixtures::decompressed("tar", "ustar.tar");
    damaged[150] = if damaged[150] == b'1' { b'2' } else { b'1' };
    assert!(!opens(&vfs, dir.path(), "damaged.tar", &damaged));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random bytes are not a TAR archive (nor any other archive here).
    #[test]
    fn random_data_is_not_tar(bytes in proptest::collection::vec(any::<u8>(), 1024..8192)) {
        let dir = tempfile::tempdir().unwrap();
        let vfs = ArchiveVfs::default();
        prop_assume!(bytes[..512].iter().any(|&b| b != 0));
        prop_assert!(!opens(&vfs, dir.path(), "random.tar", &bytes));
    }
}
