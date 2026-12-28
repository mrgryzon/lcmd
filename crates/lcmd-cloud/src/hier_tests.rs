//! Azure Data Lake Storage (`adls:`) and Azure Files (`azfiles:`) through the
//! backend against stateful fake servers (`rest::fake`), which also verify
//! the Shared Key signature of every request.

use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Mutex, MutexGuard, PoisonError};

use lcmd_core::network::{CloudUri, Secret};
use lcmd_core::{CancelToken, Location, Vfs, VfsCaps, VfsError, WriteOpts};

use crate::rest::fake::{ACCOUNT, Fake, Flavor, SAS, key_text};
use crate::{CloudConfig, CloudCredentials, CloudVfs, Tuning};

/// The registry of accounts browsed at the account level
/// (`lcmd_core::network::set_cloud_account_browsable`) is process-wide and
/// keyed by the account, which every fake shares (`ACCOUNT`): `forget` of one
/// test clears the flag another test is asserting on. Tests that forget the
/// account or read the flag hold this lock.
static BROWSABLE_REGISTRY: Mutex<()> = Mutex::new(());

fn browsable_registry() -> MutexGuard<'static, ()> {
    BROWSABLE_REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

struct Rig {
    vfs: CloudVfs,
    fake: Fake,
    scheme: &'static str,
}

fn rig_with(flavor: Flavor, tuning: Tuning, secret: &str) -> Rig {
    let fake = Fake::start(flavor);
    let scheme = if flavor == Flavor::Dfs {
        "adls"
    } else {
        "azfiles"
    };
    let vfs = CloudVfs::with_tuning(tuning).unwrap();
    let account = CloudUri::parse(&format!("{scheme}://{ACCOUNT}/")).unwrap();
    vfs.configure(
        &account,
        &CloudConfig {
            endpoint: Some(fake.endpoint.clone()),
            credentials: CloudCredentials::Keys {
                id: String::new(),
                secret: Secret::new(secret),
            },
            ..CloudConfig::default()
        },
    )
    .unwrap();
    Rig { vfs, fake, scheme }
}

fn rig(flavor: Flavor) -> Rig {
    rig_with(
        flavor,
        Tuning {
            // Small chunks: a few bytes make several requests.
            part_size: 8,
            min_read_chunk: 4,
            max_read_chunk: 16,
            ..Tuning::default()
        },
        &key_text(),
    )
}

impl Rig {
    fn at(&self, path: &str) -> Location {
        Location::Remote {
            uri: format!("{}://{ACCOUNT}/{path}", self.scheme),
        }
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

    fn write(&self, path: &str, data: &[u8]) {
        let mut writer = self.vfs.open_write(&self.at(path), WriteOpts).unwrap();
        writer.write_all(data).unwrap();
        writer.flush().unwrap();
    }

    fn read(&self, path: &str) -> Vec<u8> {
        let mut data = Vec::new();
        self.vfs
            .open_read(&self.at(path))
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        data
    }

    fn count(&self, needle: &str) -> usize {
        self.fake
            .log()
            .iter()
            .filter(|line| line.contains(needle))
            .count()
    }
}

const FLAVORS: [Flavor; 2] = [Flavor::Dfs, Flavor::Files];

#[test]
fn the_account_level_lists_creates_and_deletes_containers() {
    let _registry = browsable_registry();
    for flavor in FLAVORS {
        let rig = rig(flavor);
        for name in ["alpha", "beta", "gamma"] {
            rig.fake.add_container(name);
        }
        // More than one page.
        assert_eq!(rig.names(""), ["alpha/", "beta/", "gamma/"], "{flavor:?}");
        assert!(rig.vfs.stat(&rig.at("")).unwrap().is_dir());
        let info = rig.vfs.info(&rig.at(""));
        assert_eq!(info.label, "Azure storage account");
        assert!(info.allows(VfsCaps::CREATE_DIR | VfsCaps::REMOVE));
        assert!(!info.allows(VfsCaps::WRITE | VfsCaps::RENAME));
        // Share roots lead up to the account level.
        assert_eq!(
            lcmd_core::parent_location(&rig.at("alpha/")),
            Some(rig.at(""))
        );

        rig.vfs.create_dir(&rig.at("delta")).unwrap();
        assert!(
            rig.vfs
                .create_dir(&rig.at("delta"))
                .unwrap_err()
                .is_already_exists()
        );
        let invalid = rig.vfs.create_dir(&rig.at("Bad_Name")).unwrap_err();
        assert!(invalid.to_string().contains("3 to 63"), "{invalid}");
        assert_eq!(rig.names("").len(), 4);
        rig.vfs.remove(&rig.at("delta/"), true).unwrap();
        assert_eq!(rig.names("").len(), 3);
        assert!(rig.vfs.remove(&rig.at(""), true).is_err());
        assert!(matches!(
            rig.vfs.rename(&rig.at("alpha/"), &rig.at("omega/")),
            Err(VfsError::Unsupported)
        ));
        rig.vfs
            .check(
                &CloudUri::parse(&format!("{}://{ACCOUNT}/", rig.scheme)).unwrap(),
                &CancelToken::default(),
            )
            .unwrap();
        assert_eq!(rig.fake.bad_signatures(), 0, "{flavor:?}");
    }
}

#[test]
fn folders_are_real_and_listings_follow_continuations() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.vfs.create_dir(&rig.at("data")).unwrap();
        rig.vfs.create_dir(&rig.at("data/empty")).unwrap();
        rig.vfs.create_dir(&rig.at("data/sub")).unwrap();
        for index in 0..5 {
            rig.write(&format!("data/file{index}.txt"), b"x");
        }
        let names = rig.names("data/");
        assert_eq!(names.len(), 7, "{names:?}");
        assert!(names.contains(&"empty/".to_owned()));
        assert_eq!(rig.names("data/empty").len(), 0);
        assert!(rig.vfs.stat(&rig.at("data/empty")).unwrap().is_dir());
        let file = rig.vfs.stat(&rig.at("data/file3.txt")).unwrap();
        assert_eq!(file.size, Some(1));
        assert!(file.modified.is_some());
        assert!(matches!(
            rig.vfs.stat(&rig.at("data/none")),
            Err(VfsError::NotFound(_))
        ));
        assert!(matches!(
            rig.vfs
                .read_dir(&rig.at("data/none"), &CancelToken::default(), &mut |_| {}),
            Err(VfsError::NotFound(_))
        ));
        let missing = rig
            .vfs
            .read_dir(&rig.at("nothere/"), &CancelToken::default(), &mut |_| {})
            .unwrap_err();
        assert!(missing.to_string().contains("does not exist"), "{missing}");
        assert!(
            rig.vfs
                .create_dir(&rig.at("data/sub"))
                .unwrap_err()
                .is_already_exists()
        );
        // More than one listing request was needed.
        assert!(
            rig.count("GET /data") > 1 || rig.count("comp=list") > 1,
            "{flavor:?}"
        );
        assert_eq!(rig.fake.bad_signatures(), 0, "{flavor:?}");
    }
}

#[test]
fn files_are_written_in_chunks_and_read_in_ranges() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.vfs.create_dir(&rig.at("data")).unwrap();
        let data: Vec<u8> = (0..60u8).collect();
        rig.write("data/big.bin", &data);
        assert_eq!(rig.fake.content("data/big.bin").as_deref(), Some(&data[..]));
        assert_eq!(rig.read("data/big.bin"), data);
        // Chunks of 8 bytes: eight requests that carry data.
        let writes = match flavor {
            Flavor::Dfs => rig.count("action=append"),
            Flavor::Files => rig.count("comp=range"),
            Flavor::Blob | Flavor::BlobHns => unreachable!("not a directory service"),
        };
        assert_eq!(writes, 8, "{flavor:?}");
        // Seek and read: only the ranges needed.
        let mut reader = rig.vfs.open_read(&rig.at("data/big.bin")).unwrap();
        reader.seek(SeekFrom::Start(50)).unwrap();
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, &data[50..]);
        reader.seek(SeekFrom::End(-3)).unwrap();
        let mut last = [0; 3];
        reader.read_exact(&mut last).unwrap();
        assert_eq!(last, [57, 58, 59]);
        // Empty files, overwriting, replacing with a shorter file.
        rig.vfs.create_file(&rig.at("data/new.txt")).unwrap();
        assert_eq!(rig.vfs.stat(&rig.at("data/new.txt")).unwrap().size, Some(0));
        assert!(
            rig.vfs
                .create_file(&rig.at("data/new.txt"))
                .unwrap_err()
                .is_already_exists()
        );
        rig.write("data/big.bin", b"short");
        assert_eq!(rig.read("data/big.bin"), b"short");
        // A file is no folder and a folder no file.
        assert!(rig.vfs.open_read(&rig.at("data")).is_err());
        assert!(rig.vfs.open_read(&rig.at("data/nothing")).is_err());
        assert!(rig.vfs.open_write(&rig.at(""), WriteOpts).is_err());
        let mut info_caps = rig.vfs.info(&rig.at("data/big.bin")).caps;
        info_caps &= VfsCaps::ATOMIC_REPLACE | VfsCaps::SERVER_SIDE_COPY;
        assert!(info_caps.is_empty(), "copies go through temporary names");
        assert_eq!(rig.fake.bad_signatures(), 0, "{flavor:?}");
    }
}

#[test]
fn a_writer_dropped_before_its_flush_leaves_no_file() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.vfs.create_dir(&rig.at("data")).unwrap();
        let mut writer = rig
            .vfs
            .open_write(&rig.at("data/partial"), WriteOpts)
            .unwrap();
        writer.write_all(&[7; 20]).unwrap();
        assert!(rig.fake.has("data/partial"), "chunks were sent");
        drop(writer);
        assert!(!rig.fake.has("data/partial"), "{flavor:?}");
        // Nothing was created for a writer that sent nothing.
        let writer = rig
            .vfs
            .open_write(&rig.at("data/never"), WriteOpts)
            .unwrap();
        drop(writer);
        assert!(!rig.fake.has("data/never"));
    }
}

#[test]
fn renames_are_single_requests_for_files_and_folders() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.vfs.create_dir(&rig.at("data")).unwrap();
        rig.vfs.create_dir(&rig.at("data/old")).unwrap();
        rig.write("data/old/a.txt", b"alpha");
        rig.write("data/b.txt", b"bravo");
        let before = rig.count("PUT");
        rig.vfs
            .rename(&rig.at("data/b.txt"), &rig.at("data/c.txt"))
            .unwrap();
        assert_eq!(rig.read("data/c.txt"), b"bravo");
        assert!(!rig.fake.has("data/b.txt"));
        rig.vfs
            .rename(&rig.at("data/old"), &rig.at("data/new"))
            .unwrap();
        assert_eq!(rig.read("data/new/a.txt"), b"alpha");
        assert!(!rig.fake.has("data/old"));
        // One request each (after the stat of source and target).
        assert_eq!(rig.count("PUT") - before, 2, "{flavor:?}");
        assert!(
            rig.vfs
                .rename(&rig.at("data/c.txt"), &rig.at("data/new"))
                .unwrap_err()
                .is_already_exists()
        );
        assert!(matches!(
            rig.vfs.rename(&rig.at("data/none"), &rig.at("data/x")),
            Err(VfsError::NotFound(_))
        ));
        assert!(rig.count("rename").max(rig.count("x-ms-rename")) > 0 || flavor == Flavor::Dfs);
        assert_eq!(rig.fake.bad_signatures(), 0, "{flavor:?}");
    }
}

#[test]
fn removing_files_and_folders() {
    for flavor in FLAVORS {
        let rig = rig(flavor);
        rig.vfs.create_dir(&rig.at("data")).unwrap();
        rig.vfs.create_dir(&rig.at("data/tree")).unwrap();
        rig.vfs.create_dir(&rig.at("data/tree/deep")).unwrap();
        rig.write("data/tree/deep/x", b"1");
        rig.write("data/tree/y", b"2");
        let not_empty = rig.vfs.remove(&rig.at("data/tree"), false).unwrap_err();
        assert!(
            not_empty.to_string().contains("not empty"),
            "{flavor:?}: {not_empty}"
        );
        rig.vfs.remove(&rig.at("data/tree/y"), false).unwrap();
        rig.vfs.remove(&rig.at("data/tree"), true).unwrap();
        assert!(!rig.fake.has("data/tree"));
        assert!(!rig.fake.has("data/tree/deep/x"));
        assert!(matches!(
            rig.vfs.remove(&rig.at("data/tree"), true),
            Err(VfsError::NotFound(_))
        ));
        rig.vfs.create_dir(&rig.at("data/solo")).unwrap();
        rig.vfs.remove(&rig.at("data/solo"), false).unwrap();
        // A container with contents needs `recursive`.
        let full = rig.vfs.remove(&rig.at("data/"), false);
        assert!(full.is_ok(), "empty now");
        assert_eq!(rig.names(""), Vec::<String>::new());
        assert_eq!(rig.fake.bad_signatures(), 0, "{flavor:?}");
    }
}

#[test]
fn credentials_and_errors() {
    for flavor in FLAVORS {
        // A wrong key is rejected, with a sentence and no secret in it.
        let wrong = rig_with(flavor, Tuning::default(), "d3Jvbmcta2V5LXZhbHVl");
        let error = wrong
            .vfs
            .read_dir(&wrong.at(""), &CancelToken::default(), &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(error.contains("Authentication failed"), "{error}");
        assert!(!error.contains("d3Jvbmcta"), "{error}");
        assert!(wrong.fake.bad_signatures() > 0);

        // A shared access signature goes in the query and nowhere else.
        let sas = rig_with(flavor, Tuning::default(), &format!("?{SAS}"));
        sas.fake.add_container("alpha");
        assert_eq!(sas.names(""), ["alpha/"]);
        assert!(
            sas.fake
                .log()
                .iter()
                .all(|line| line.contains("sig=FAKE-SAS-SECRET"))
        );
        sas.fake.force(
            403,
            b"<Error><Code>AuthorizationPermissionMismatch</Code></Error>",
        );
        let denied = sas
            .vfs
            .read_dir(&sas.at(""), &CancelToken::default(), &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(denied.contains("Access denied"), "{denied}");
        assert!(!denied.contains("FAKE-SAS-SECRET"), "{denied}");

        // Hostile answers are errors, never panics or huge allocations.
        sas.fake.force(200, b"\x00\xFF not json and not xml <<<");
        assert!(
            sas.vfs
                .read_dir(&sas.at(""), &CancelToken::default(), &mut |_| {})
                .is_err()
        );
        sas.fake.force(200, &vec![b'['; 100_000]);
        assert!(
            sas.vfs
                .read_dir(&sas.at("alpha/"), &CancelToken::default(), &mut |_| {})
                .is_err()
        );
        sas.fake.force(500, b"");
        assert!(sas.vfs.stat(&sas.at("alpha/file")).is_err());
        sas.fake.unforce();

        // An account nobody configured asks to connect first.
        let vfs = CloudVfs::new().unwrap();
        let unconfigured = vfs
            .read_dir(
                &Location::Remote {
                    uri: format!("{}://other/c/", wrong.scheme),
                },
                &CancelToken::default(),
                &mut |_| {},
            )
            .unwrap_err()
            .to_string();
        assert!(
            unconfigured.contains("Connect to the account first"),
            "{unconfigured}"
        );
    }
}

#[test]
fn properties_and_information() {
    let _registry = browsable_registry();
    let rig = rig(Flavor::Dfs);
    rig.fake.add_file("fs/dir/file.txt", b"hello");
    let entry = rig.vfs.stat(&rig.at("fs/dir/file.txt")).unwrap();
    assert!(entry.extra.get("adls.etag").is_some());
    assert!(entry.extra.get("adls.permissions").is_some());
    let mut listed = Vec::new();
    rig.vfs
        .read_dir(&rig.at("fs/dir"), &CancelToken::default(), &mut |batch| {
            listed.extend(batch);
        })
        .unwrap();
    assert!(listed[0].extra.get("adls.owner").is_some());
    let info = rig.vfs.info(&rig.at("fs/dir"));
    assert_eq!(info.kind.as_str(), "adls");
    assert_eq!(info.label, "Azure Data Lake file system");
    assert_eq!(
        info.traits.directories,
        lcmd_core::vfs::DirectoryModel::Real
    );
    assert!(info.allows(VfsCaps::RENAME | VfsCaps::CREATE_DIR | VfsCaps::WRITE));

    let rig = rig_with(Flavor::Files, Tuning::default(), &key_text());
    let info = rig.vfs.info(&rig.at("share/dir"));
    assert_eq!(info.kind.as_str(), "azfiles");
    assert_eq!(info.label, "Azure Files share");
    assert_eq!(
        info.traits.directories,
        lcmd_core::vfs::DirectoryModel::Real
    );
    assert!(info.traits.names.forbidden_chars.contains('*'));
    assert!(
        rig.vfs
            .is_configured(&CloudUri::parse("azfiles://fakeacct/share/").unwrap())
    );
    rig.vfs
        .forget(&CloudUri::parse("azfiles://fakeacct/").unwrap());
    assert!(
        !rig.vfs
            .is_configured(&CloudUri::parse("azfiles://fakeacct/share/").unwrap())
    );
}

#[test]
fn cancelling_stops_a_listing() {
    let rig = rig(Flavor::Dfs);
    rig.fake.add_container("alpha");
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        rig.vfs.read_dir(&rig.at(""), &cancel, &mut |_| {}),
        Err(VfsError::Cancelled)
    ));
}

#[test]
fn failed_checks_over_rest_carry_status_code_and_message() {
    let rig = rig(Flavor::Dfs);
    rig.fake.force(
        403,
        b"<Error><Code>AuthorizationFailure</Code><Message>This request is not authorized to perform this operation. sig=LEAK</Message></Error>",
    );
    let account = CloudUri::parse(&format!("adls://{ACCOUNT}/")).unwrap();
    let error = rig
        .vfs
        .check(&account, &lcmd_core::CancelToken::default())
        .unwrap_err();
    let detail = crate::detail_of(&error).expect("details");
    assert!(detail.contains("HTTP status: 403"), "{detail}");
    assert!(
        detail.contains("Error code: AuthorizationFailure"),
        "{detail}"
    );
    assert!(detail.contains("not authorized"), "{detail}");
    assert!(!detail.contains("LEAK"), "{detail}");
}
