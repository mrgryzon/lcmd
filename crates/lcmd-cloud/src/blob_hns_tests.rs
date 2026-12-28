//! Azure Blob folders against a fake Blob service (`rest::fake`), with and
//! without a hierarchical namespace (Data Lake enabled). Without, a folder is
//! the empty blob `key/`; with, such a name is refused (400 `InvalidUri`) and a
//! folder is the blob `key` with the metadata `hdi_isfolder`, found and
//! listed as a directory, which cannot be deleted while it has contents.

use lcmd_core::network::{CloudUri, Secret};
use lcmd_core::{CancelToken, Location, Vfs};

use crate::rest::fake::{ACCOUNT, Fake, Flavor, key_text};
use crate::{CloudConfig, CloudCredentials, CloudVfs};

struct Rig {
    vfs: CloudVfs,
    fake: Fake,
    hns: bool,
}

fn rig(flavor: Flavor) -> Rig {
    let fake = Fake::start(flavor);
    let vfs = CloudVfs::new().unwrap();
    let container = CloudUri::parse(&format!("azure://{ACCOUNT}/data/")).unwrap();
    vfs.configure(
        &container,
        &CloudConfig {
            endpoint: Some(fake.endpoint.clone()),
            credentials: CloudCredentials::Keys {
                id: String::new(),
                secret: Secret::new(key_text()),
            },
            ..CloudConfig::default()
        },
    )
    .unwrap();
    Rig {
        vfs,
        fake,
        hns: flavor == Flavor::BlobHns,
    }
}

impl Rig {
    #[allow(clippy::unused_self)]
    fn at(&self, path: &str) -> Location {
        Location::Remote {
            uri: format!("azure://{ACCOUNT}/data/{path}"),
        }
    }

    fn mkdir(&self, path: &str) {
        self.vfs.create_dir(&self.at(path)).unwrap();
    }

    fn names(&self, path: &str) -> Vec<String> {
        let mut names = Vec::new();
        self.vfs
            .read_dir(&self.at(path), &CancelToken::default(), &mut |batch| {
                names.extend(batch.into_iter().map(|entry| {
                    let marker = if entry.is_dir() { "/" } else { "" };
                    format!("{}{marker}", entry.name.to_string_lossy())
                }));
            })
            .unwrap();
        names.sort();
        names
    }
}

const FLAVORS: [Flavor; 2] = [Flavor::Blob, Flavor::BlobHns];

#[test]
fn a_new_folder_is_a_marker_or_a_directory_blob_and_stats_as_a_folder() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.mkdir("new%20folder");
        let entry = rig.vfs.stat(&rig.at("new%20folder")).unwrap();
        assert!(entry.is_dir(), "{flavor:?}: a folder, not a 0-byte file");
        assert_eq!(rig.names(""), ["new folder/"], "{flavor:?}");
        if rig.hns {
            // The blob `key` with `hdi_isfolder`; no `key/` name was kept.
            assert!(rig.fake.is_directory("data/new folder"));
            assert_eq!(rig.fake.names(), ["data/new folder"]);
        } else {
            assert_eq!(rig.fake.names(), ["data/new folder/"]);
        }
        // Creating it again is reported, in both.
        assert!(
            rig.vfs
                .create_dir(&rig.at("new%20folder"))
                .unwrap_err()
                .is_already_exists(),
            "{flavor:?}"
        );
    }
}

#[test]
fn a_folder_with_content_is_renamed_and_its_markers_move() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.mkdir("a");
        rig.mkdir("a/b");
        rig.fake.add_blob("data/a/b/f.txt", b"deep");
        rig.fake.add_blob("data/a/g.txt", b"shallow");
        rig.vfs.rename(&rig.at("a"), &rig.at("c")).unwrap();
        assert_eq!(rig.names(""), ["c/"], "{flavor:?}");
        assert_eq!(rig.names("c"), ["b/", "g.txt"], "{flavor:?}");
        assert_eq!(rig.names("c/b"), ["f.txt"], "{flavor:?}");
        assert_eq!(rig.fake.content("data/c/b/f.txt").unwrap(), b"deep");
        assert_eq!(rig.fake.content("data/c/g.txt").unwrap(), b"shallow");
        let left = rig.fake.names();
        assert!(
            left.iter().all(|name| !name.starts_with("data/a")),
            "{flavor:?}: the old folder is gone: {left:?}"
        );
        assert!(
            rig.vfs.stat(&rig.at("c/b")).unwrap().is_dir(),
            "{flavor:?}: the empty-of-markers inner folder is still a folder"
        );
    }
}

#[test]
fn nested_folders_are_deleted_recursively_deepest_first() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.mkdir("top");
        rig.mkdir("top/mid");
        rig.mkdir("top/mid/low");
        rig.fake.add_blob("data/top/mid/low/f.txt", b"x");
        rig.fake.add_blob("data/top/g.txt", b"y");
        // Not recursive: refused while there is content.
        assert!(rig.vfs.remove(&rig.at("top"), false).is_err(), "{flavor:?}");
        rig.vfs.remove(&rig.at("top"), true).unwrap();
        assert!(
            rig.fake.names().is_empty(),
            "{flavor:?}: {:?}",
            rig.fake.names()
        );
        assert_eq!(rig.names(""), Vec::<String>::new(), "{flavor:?}");
    }
}

#[test]
fn an_empty_folder_is_deleted_and_a_plain_blob_still_is_a_file() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.fake.add_blob("data/empty.txt", b"");
        // A zero-byte blob without the folder metadata stays a file.
        assert!(
            !rig.vfs.stat(&rig.at("empty.txt")).unwrap().is_dir(),
            "{flavor:?}"
        );
        rig.mkdir("gone");
        rig.vfs.remove(&rig.at("gone"), false).unwrap();
        assert_eq!(rig.names(""), ["empty.txt"], "{flavor:?}");
    }
}
