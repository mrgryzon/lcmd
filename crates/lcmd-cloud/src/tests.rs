//! The backend against `object_store`'s in-memory store, through the same code
//! paths as S3 and Azure (listing with delimiters, markers, rename, delete,
//! multipart uploads, range reads, errors, cancellation).

#[path = "../tests/support/counting.rs"]
mod counting;

use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use counting::{CountingStore, ListMode};
use lcmd_core::network::CloudUri;
use lcmd_core::{CancelToken, Location, Vfs, VfsError, WriteOpts};
use object_store::path::{Path, PathPart};
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};

use crate::{CloudVfs, Tuning};

const BUCKET: &str = "s3://bucket/";

fn setup(tuning: Tuning) -> (CloudVfs, Arc<CountingStore>) {
    let vfs = CloudVfs::with_tuning(tuning).unwrap();
    let store = Arc::new(CountingStore::default());
    vfs.insert_store(&CloudUri::parse(BUCKET).unwrap(), store.clone());
    (vfs, store)
}

fn location(key: &str) -> Location {
    Location::Remote {
        uri: format!("{BUCKET}{key}"),
    }
}

fn block<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

fn put(store: &CountingStore, key: &str, data: &[u8]) {
    let path = if let Some(folder) = key.strip_suffix('/') {
        Path::parse(folder).unwrap().join(PathPart::default())
    } else {
        Path::parse(key).unwrap()
    };
    block(store.inner.put(&path, PutPayload::from(data.to_vec()))).unwrap();
}

fn exists(store: &CountingStore, key: &str) -> bool {
    let path = if let Some(folder) = key.strip_suffix('/') {
        Path::parse(folder).unwrap().join(PathPart::default())
    } else {
        Path::parse(key).unwrap()
    };
    block(store.inner.head(&path)).is_ok()
}

fn names(vfs: &CloudVfs, key: &str) -> Vec<String> {
    let mut names = Vec::new();
    vfs.read_dir(&location(key), &CancelToken::default(), &mut |batch| {
        names.extend(batch.into_iter().map(|entry| {
            let marker = if entry.is_dir() { "/" } else { "" };
            format!("{}{marker}", entry.name.to_string_lossy())
        }));
    })
    .unwrap();
    names.sort();
    names
}

fn write(vfs: &CloudVfs, key: &str, data: &[u8]) {
    let mut writer = vfs.open_write(&location(key), WriteOpts).unwrap();
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
}

fn read(vfs: &CloudVfs, key: &str) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(&location(key))
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    data
}

#[test]
fn listings_show_key_prefixes_and_markers_as_folders() {
    let (vfs, store) = setup(Tuning::default());
    put(&store, "readme.txt", b"hello");
    put(&store, "photos/2026/a.jpg", b"0123456789");
    put(&store, "photos/b.jpg", b"b");
    put(&store, "photos/", b"");
    put(&store, "empty/", b"");
    put(&store, "photos-old/c.jpg", b"c");

    assert_eq!(
        names(&vfs, ""),
        ["empty/", "photos-old/", "photos/", "readme.txt"]
    );
    assert_eq!(names(&vfs, "photos"), ["2026/", "b.jpg"]);
    assert_eq!(names(&vfs, "photos/"), ["2026/", "b.jpg"]);
    assert_eq!(names(&vfs, "empty"), Vec::<String>::new());

    let mut entries = Vec::new();
    vfs.read_dir(
        &location("photos/2026"),
        &CancelToken::default(),
        &mut |batch| {
            entries.extend(batch);
        },
    )
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].size, Some(10));
    assert!(entries[0].modified.is_some());
    assert_eq!(entries[0].location, location("photos/2026/a.jpg"));
    assert!(entries[0].extra.get("s3.etag").is_some());

    assert!(vfs.stat(&location("photos")).unwrap().is_dir());
    assert!(vfs.stat(&location("photos/2026")).unwrap().is_dir());
    assert!(vfs.stat(&location("empty")).unwrap().is_dir());
    assert!(vfs.stat(&location("")).unwrap().is_dir());
    let file = vfs.stat(&location("readme.txt")).unwrap();
    assert_eq!(file.name, OsStr::new("readme.txt"));
    assert_eq!(file.size, Some(5));
    assert!(matches!(
        vfs.stat(&location("missing")),
        Err(VfsError::NotFound(_))
    ));
    assert!(matches!(
        vfs.read_dir(&location("missing"), &CancelToken::default(), &mut |_| {}),
        Err(VfsError::NotFound(_))
    ));
}

#[test]
fn new_folders_are_marker_objects() {
    let (vfs, store) = setup(Tuning::default());
    vfs.create_dir(&location("new")).unwrap();
    assert!(exists(&store, "new/"));
    assert!(!exists(&store, "new"));
    assert!(
        vfs.create_dir(&location("new"))
            .unwrap_err()
            .is_already_exists()
    );
    vfs.create_dir(&location("new/inner")).unwrap();
    assert_eq!(names(&vfs, "new"), ["inner/"]);
    assert_eq!(names(&vfs, ""), ["new/"]);
    vfs.create_file(&location("new/empty.txt")).unwrap();
    assert_eq!(read(&vfs, "new/empty.txt"), b"");
    assert!(
        vfs.create_file(&location("new/empty.txt"))
            .unwrap_err()
            .is_already_exists()
    );
}

#[test]
fn rename_copies_on_the_server_then_deletes() {
    let (vfs, store) = setup(Tuning::default());
    write(&vfs, "a.txt", b"rename me");
    vfs.rename(&location("a.txt"), &location("b.txt")).unwrap();
    assert_eq!(read(&vfs, "b.txt"), b"rename me");
    assert!(!exists(&store, "a.txt"));
    assert_eq!(store.counts.copies.load(Ordering::SeqCst), 1);

    write(&vfs, "tree/one.txt", b"1");
    write(&vfs, "tree/sub/two.txt", b"22");
    vfs.create_dir(&location("tree/empty")).unwrap();
    vfs.rename(&location("tree"), &location("moved")).unwrap();
    assert_eq!(names(&vfs, ""), ["b.txt", "moved/"]);
    assert_eq!(names(&vfs, "moved"), ["empty/", "one.txt", "sub/"]);
    assert_eq!(read(&vfs, "moved/sub/two.txt"), b"22");
    assert!(exists(&store, "moved/empty/"));
    assert!(!exists(&store, "tree/empty/"));
    assert!(matches!(
        vfs.stat(&location("tree")),
        Err(VfsError::NotFound(_))
    ));
    assert!(
        vfs.rename(&location("b.txt"), &location("moved"))
            .unwrap_err()
            .is_already_exists()
    );

    vfs.copy_file(
        &location("b.txt"),
        &location("c.txt"),
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(read(&vfs, "c.txt"), b"rename me");
    let other = Location::Remote {
        uri: "s3://other/c.txt".to_owned(),
    };
    assert!(matches!(
        vfs.copy_file(&location("b.txt"), &other, &CancelToken::default()),
        Err(VfsError::Unsupported)
    ));
}

#[test]
fn deleting_a_folder_deletes_everything_under_its_prefix_only() {
    let (vfs, store) = setup(Tuning::default());
    write(&vfs, "folder/a.txt", b"a");
    write(&vfs, "folder/deep/b.txt", b"b");
    vfs.create_dir(&location("folder/deep/empty")).unwrap();
    put(&store, "folder/", b"");
    write(&vfs, "folder-2/keep.txt", b"keep");
    write(&vfs, "folder.txt", b"keep");

    let error = vfs.remove(&location("folder"), false).unwrap_err();
    assert!(error.to_string().contains("not empty"), "{error}");
    vfs.remove(&location("folder"), true).unwrap();
    assert_eq!(names(&vfs, ""), ["folder-2/", "folder.txt"]);
    for key in [
        "folder/",
        "folder/a.txt",
        "folder/deep/b.txt",
        "folder/deep/empty/",
    ] {
        assert!(!exists(&store, key), "{key}");
    }

    vfs.create_dir(&location("gone")).unwrap();
    vfs.remove(&location("gone"), false).unwrap();
    assert!(!exists(&store, "gone/"));
    vfs.remove(&location("folder.txt"), false).unwrap();
    assert!(matches!(
        vfs.remove(&location("folder.txt"), false),
        Err(VfsError::NotFound(_))
    ));
    assert!(vfs.remove(&location(""), true).is_err());
}

#[test]
fn uploads_above_one_part_are_multipart_and_commit_on_flush() {
    let tuning = Tuning {
        part_size: 1024,
        ..Tuning::default()
    };
    let (vfs, store) = setup(tuning);
    let small = vec![7_u8; 1024];
    write(&vfs, "small.bin", &small);
    assert_eq!(store.counts.puts.load(Ordering::SeqCst), 1);
    assert_eq!(store.counts.multipart_uploads.load(Ordering::SeqCst), 0);

    let large: Vec<u8> = (0..3584_u32)
        .map(|index| (index % 251).to_le_bytes()[0])
        .collect();
    let mut writer = vfs.open_write(&location("large.bin"), WriteOpts).unwrap();
    for chunk in large.chunks(500) {
        writer.write_all(chunk).unwrap();
    }
    assert_eq!(store.counts.multipart_uploads.load(Ordering::SeqCst), 1);
    // Nothing is visible before the commit.
    assert!(!exists(&store, "large.bin"));
    writer.flush().unwrap();
    drop(writer);
    assert_eq!(read(&vfs, "large.bin"), large);
    assert_eq!(store.counts.puts.load(Ordering::SeqCst), 1);

    // A writer dropped without the flush leaves the old object as it was.
    let mut writer = vfs.open_write(&location("small.bin"), WriteOpts).unwrap();
    writer.write_all(&vec![1_u8; 3000]).unwrap();
    drop(writer);
    assert_eq!(read(&vfs, "small.bin"), small);
    let mut writer = vfs.open_write(&location("never.bin"), WriteOpts).unwrap();
    writer.write_all(b"partial").unwrap();
    drop(writer);
    assert!(!exists(&store, "never.bin"));
}

#[test]
fn reads_fetch_growing_ranges_and_seek_without_downloading_everything() {
    let tuning = Tuning {
        min_read_chunk: 16,
        max_read_chunk: 64,
        ..Tuning::default()
    };
    let (vfs, store) = setup(tuning);
    let data: Vec<u8> = (0..1000_u32).map(|index| index.to_le_bytes()[0]).collect();
    put(&store, "big.bin", &data);

    let mut reader = vfs.open_read(&location("big.bin")).unwrap();
    reader.seek(SeekFrom::Start(900)).unwrap();
    let mut buffer = [0_u8; 10];
    reader.read_exact(&mut buffer).unwrap();
    assert_eq!(buffer, data[900..910]);
    assert_eq!(
        store.counts.ranges.lock().unwrap().clone(),
        vec![(900..916)]
    );
    assert_eq!(reader.seek(SeekFrom::End(-4)).unwrap(), 996);
    let mut tail = Vec::new();
    reader.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, data[996..]);
    assert!(reader.seek(SeekFrom::Current(-2000)).is_err());

    store.counts.ranges.lock().unwrap().clear();
    let mut all = Vec::new();
    vfs.open_read(&location("big.bin"))
        .unwrap()
        .read_to_end(&mut all)
        .unwrap();
    assert_eq!(all, data);
    let sizes: Vec<u64> = store
        .counts
        .ranges
        .lock()
        .unwrap()
        .iter()
        .map(|range| range.end - range.start)
        .collect();
    assert_eq!(&sizes[..4], [16, 32, 64, 64]);
    assert_eq!(store.counts.whole_gets.load(Ordering::SeqCst), 0);
    assert!(matches!(
        vfs.open_read(&location("missing.bin")),
        Err(VfsError::NotFound(_))
    ));
    vfs.create_dir(&location("folder")).unwrap();
    assert!(vfs.open_read(&location("folder")).is_err());
}

#[test]
fn failures_become_clear_errors() {
    let (vfs, store) = setup(Tuning::default());
    store.set_mode(ListMode::Unauthenticated);
    let error = vfs
        .read_dir(&location(""), &CancelToken::default(), &mut |_| {})
        .unwrap_err();
    assert!(
        error.to_string().contains("Authentication failed"),
        "{error}"
    );
    let error = vfs
        .check(
            &CloudUri::parse("s3://bucket/x").unwrap(),
            &CancelToken::default(),
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("Authentication failed"),
        "{error}"
    );
    assert!(matches!(
        vfs.stat(&Location::Virtual { id: "x".to_owned() }),
        Err(VfsError::Unsupported)
    ));
    let broken = Location::Remote {
        uri: "s3://user:secret@bucket/".to_owned(),
    };
    let error = vfs.stat(&broken).unwrap_err();
    assert!(
        error.to_string().contains("user name or password"),
        "{error}"
    );
}

#[test]
fn cancelling_aborts_a_request_in_flight() {
    let (vfs, store) = setup(Tuning::default());
    store.set_mode(ListMode::Stall);
    let cancel = CancelToken::default();
    let canceller = cancel.clone();
    let stalled = store.stalled.clone();
    std::thread::spawn(move || {
        while !stalled.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        canceller.cancel();
    });
    let started = Instant::now();
    let result = vfs.read_dir(&location(""), &cancel, &mut |_| {});
    assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(10));

    let already = CancelToken::default();
    already.cancel();
    assert!(matches!(
        vfs.open_read_with_cancel(&location("x"), &already),
        Err(VfsError::Cancelled)
    ));
}

#[test]
fn configured_and_implicit_stores_are_told_apart() {
    let vfs = CloudVfs::new().unwrap();
    let uri = CloudUri::parse("s3://public-data/").unwrap();
    assert!(!vfs.is_configured(&uri));
    vfs.configure(
        &uri,
        &crate::CloudConfig {
            endpoint: Some("http://127.0.0.1:9".to_owned()),
            path_style: true,
            ..crate::CloudConfig::default()
        },
    )
    .unwrap();
    assert!(vfs.is_configured(&uri));
    vfs.forget(&uri);
    assert!(!vfs.is_configured(&uri));
    let info = vfs.info(&Location::Remote {
        uri: "azure://acct/c/".to_owned(),
    });
    assert_eq!(info.kind.as_str(), "azure");
    assert_eq!(info.label, "Azure Blob container");
    assert!(!info.allows(lcmd_core::VfsCaps::PERMISSIONS));
    assert!(!info.allows(lcmd_core::VfsCaps::SYMLINK));
    let store: Arc<dyn ObjectStore> = Arc::new(CountingStore::default());
    vfs.insert_store(&uri, store);
    assert!(vfs.is_configured(&uri));
}

/// The account level from memory: buckets or containers listed as folders,
/// created with "New folder", deleted with their contents.
#[test]
fn account_levels_list_create_and_delete_containers() {
    let vfs = CloudVfs::new().unwrap();
    let account = CloudUri::parse("azure://memacct/").unwrap();
    vfs.insert_memory_account(&account, &["alpha"]);
    assert!(vfs.is_configured(&account));
    let root = Location::Remote {
        uri: "azure://memacct/".to_owned(),
    };
    let at = |name: &str| Location::Remote {
        uri: format!("azure://memacct/{name}"),
    };
    let listed = || {
        let mut names = Vec::new();
        vfs.read_dir(&root, &CancelToken::default(), &mut |batch| {
            names.extend(batch.into_iter().map(|entry| {
                assert!(entry.is_dir());
                (entry.name.to_string_lossy().into_owned(), entry.location)
            }));
        })
        .unwrap();
        names
    };
    assert_eq!(listed(), [("alpha".to_owned(), at("alpha/"))]);
    let info = vfs.info(&root);
    assert_eq!(info.label, "Azure storage account");
    assert!(info.allows(lcmd_core::VfsCaps::CREATE_DIR | lcmd_core::VfsCaps::REMOVE));
    assert!(!info.allows(lcmd_core::VfsCaps::WRITE));
    assert!(!info.allows(lcmd_core::VfsCaps::RENAME));
    assert!(vfs.stat(&root).unwrap().is_dir());
    // The bucket roots lead up to the account level.
    assert_eq!(
        lcmd_core::parent_location(&at("alpha/")),
        Some(root.clone())
    );
    assert_eq!(lcmd_core::parent_location(&root), None);

    vfs.create_dir(&at("beta")).unwrap();
    assert!(vfs.create_dir(&at("beta")).unwrap_err().is_already_exists());
    let invalid = vfs.create_dir(&at("Bad_Name")).unwrap_err();
    assert!(invalid.to_string().contains("3 to 63"), "{invalid}");
    assert!(vfs.create_dir(&root).unwrap_err().is_already_exists());
    assert_eq!(listed().len(), 2);

    // Inside a new container: files and folders as anywhere else.
    let mut writer = vfs.open_write(&at("beta/a/b.txt"), WriteOpts).unwrap();
    writer.write_all(b"data").unwrap();
    writer.flush().unwrap();
    drop(writer);
    vfs.create_dir(&at("beta/empty")).unwrap();
    let not_empty = vfs.remove(&at("beta/"), false).unwrap_err();
    assert!(not_empty.to_string().contains("not empty"), "{not_empty}");
    assert!(vfs.open_write(&root, WriteOpts).is_err());
    assert!(vfs.remove(&root, true).is_err());
    assert!(matches!(
        vfs.rename(&at("beta/"), &at("gamma/")),
        Err(VfsError::Unsupported)
    ));

    vfs.remove(&at("beta/"), true).unwrap();
    assert_eq!(listed(), [("alpha".to_owned(), at("alpha/"))]);
    vfs.remove(&at("alpha/"), false).unwrap();
    assert_eq!(listed(), Vec::new());
    assert!(
        vfs.read_dir(&at("alpha/"), &CancelToken::default(), &mut |_| {})
            .is_err()
    );

    vfs.forget(&account);
    assert!(!vfs.is_configured(&account));
    assert_eq!(lcmd_core::parent_location(&at("alpha/")), None);
}

/// What a fake HTTP server received: request lines and headers.
type Received = Arc<std::sync::Mutex<Vec<String>>>;

/// A local HTTP server answering every request with `answer(method, path)`
/// (status, body); it records each request head.
fn fake_server(answer: fn(&str, &str) -> (u16, &'static str)) -> (String, Received) {
    use std::io::BufRead as _;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let received: Received = Arc::default();
    let log = received.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let mut parts = head.split_whitespace();
            let (method, path) = (
                parts.next().unwrap_or_default().to_owned(),
                parts.next().unwrap_or_default().to_owned(),
            );
            log.lock().unwrap().push(head.clone());
            let (status, text) = answer(&method, &path);
            let body = if method == "HEAD" { "" } else { text };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nContent-Type: application/xml\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (endpoint, received)
}

fn requests(received: &Received) -> Vec<String> {
    received
        .lock()
        .unwrap()
        .iter()
        .map(|head| head.lines().next().unwrap_or_default().to_owned())
        .collect()
}

fn with_keys(endpoint: String, id: &str, secret: &str) -> crate::CloudConfig {
    crate::CloudConfig {
        endpoint: Some(endpoint),
        path_style: true,
        credentials: crate::CloudCredentials::Keys {
            id: id.to_owned(),
            secret: lcmd_core::network::Secret::new(secret),
        },
        ..crate::CloudConfig::default()
    }
}

/// The root cause of folders turning into files: `object_store` drops the
/// trailing `/` of a marker key (on Azure). Markers go through the REST layer
/// as `key/`, signed.
#[test]
fn folder_markers_keep_their_trailing_slash_on_s3_and_azure() {
    let (endpoint, received) = fake_server(|method, path| match method {
        "HEAD" => (404, ""),
        "GET" if path.contains("comp=list") => (
            200,
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ServiceEndpoint=\"http://127.0.0.1/acct\" ContainerName=\"c\"><Prefix>new/</Prefix><Delimiter>/</Delimiter><Blobs /><NextMarker /></EnumerationResults>",
        ),
        "GET" => (
            200,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>bucket</Name><Prefix>new/</Prefix><KeyCount>0</KeyCount><MaxKeys>1000</MaxKeys><Delimiter>/</Delimiter><IsTruncated>false</IsTruncated></ListBucketResult>",
        ),
        _ => (201, ""),
    });
    let vfs = CloudVfs::new().unwrap();
    let bucket = CloudUri::parse("s3://bucket/").unwrap();
    vfs.configure(
        &bucket,
        &with_keys(endpoint.clone(), "AKIDTEST", "s3-secret-value"),
    )
    .unwrap();
    vfs.create_dir(&Location::Remote {
        uri: "s3://bucket/new".to_owned(),
    })
    .unwrap();
    let container = CloudUri::parse("azure://acct/c/").unwrap();
    // An account key is base64.
    vfs.configure(
        &container,
        &with_keys(format!("{endpoint}/acct"), "", "YXp1cmUtc2VjcmV0LXZhbHVl"),
    )
    .unwrap();
    vfs.create_dir(&Location::Remote {
        uri: "azure://acct/c/new".to_owned(),
    })
    .unwrap();
    let lines = requests(&received);
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("PUT /bucket/new/ ")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("PUT /acct/c/new/ ")),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(
            |line| line.starts_with("PUT /bucket/new ") || line.starts_with("PUT /acct/c/new ")
        ),
        "{lines:?}"
    );
    let heads = received.lock().unwrap().join("\n").to_ascii_lowercase();
    assert!(heads.contains("authorization: aws4-hmac-sha256 credential=akidtest/"));
    assert!(heads.contains("authorization: sharedkey acct:"));
    assert!(heads.contains("x-ms-blob-type: blockblob"));
    assert!(!heads.contains("s3-secret-value") && !heads.contains("yxp1cmut"));
}

/// The account level over REST: S3 `ListBuckets`, `CreateBucket` (with the
/// region's location constraint) and errors with the service's code.
#[test]
fn s3_account_level_requests() {
    let (endpoint, received) = fake_server(|method, path| match (method, path) {
        ("GET", "/") => (
            200,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListAllMyBucketsResult><Owner><ID>x</ID></Owner><Buckets><Bucket><Name>alpha</Name></Bucket><Bucket><Name>beta</Name></Bucket></Buckets></ListAllMyBucketsResult>",
        ),
        ("PUT", "/taken") => (
            409,
            "<Error><Code>BucketAlreadyExists</Code><Message>x</Message></Error>",
        ),
        ("DELETE", "/full") => (
            409,
            "<Error><Code>BucketNotEmpty</Code><Message>x</Message></Error>",
        ),
        ("GET", _) => (
            200,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult><Name>b</Name><KeyCount>0</KeyCount><IsTruncated>false</IsTruncated></ListBucketResult>",
        ),
        _ => (200, ""),
    });
    let vfs = CloudVfs::new().unwrap();
    let account = CloudUri::parse("s3:///").unwrap();
    let mut config = with_keys(endpoint, "AKIDTEST", "secret");
    config.region = Some("eu-central-1".to_owned());
    vfs.configure(&account, &config).unwrap();
    vfs.check(&account, &CancelToken::default()).unwrap();
    let root = Location::Remote {
        uri: "s3:///".to_owned(),
    };
    let mut names = Vec::new();
    vfs.read_dir(&root, &CancelToken::default(), &mut |batch| {
        names.extend(batch.into_iter().map(|entry| match entry.location {
            Location::Remote { uri } => uri,
            other => panic!("{other:?}"),
        }));
    })
    .unwrap();
    assert_eq!(names, ["s3://alpha/", "s3://beta/"]);
    let bucket = |name: &str| Location::Remote {
        uri: format!("s3://{name}/"),
    };
    vfs.create_dir(&bucket("gamma")).unwrap();
    let taken = vfs.create_dir(&bucket("taken")).unwrap_err();
    assert!(taken.to_string().contains("Another account"), "{taken}");
    vfs.remove(&bucket("gamma"), true).unwrap();
    let full = vfs.remove(&bucket("full"), true).unwrap_err();
    assert!(full.to_string().contains("not empty"), "{full}");
    let lines = requests(&received);
    assert!(
        lines.iter().any(|line| line.starts_with("PUT /gamma ")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.starts_with("DELETE /gamma ")),
        "{lines:?}"
    );
    let heads = received.lock().unwrap().join("\n");
    assert!(heads.contains("/eu-central-1/s3/aws4_request"), "{heads}");
}

/// A failed check carries the status, the service's code and message and the
/// connection problem as details, and never a signature or a secret.
#[test]
fn failed_checks_carry_details_without_secrets() {
    let (endpoint, _received) = fake_server(|_, _| {
        (
            403,
            "<?xml version=\"1.0\"?><Error><Code>SignatureDoesNotMatch</Code><Message>The request signature we calculated does not match.</Message><AWSAccessKeyId>AKIDTEST</AWSAccessKeyId><StringToSign>AWS4-HMAC-SHA256 STRING-TO-SIGN-LEAK</StringToSign><SignatureProvided>SIGNATURE-LEAK</SignatureProvided></Error>",
        )
    });
    let vfs = CloudVfs::new().unwrap();
    let bucket = CloudUri::parse("s3://bucket/").unwrap();
    vfs.configure(&bucket, &with_keys(endpoint, "AKIDTEST", "SECRET-LEAK"))
        .unwrap();
    let error = vfs.check(&bucket, &CancelToken::default()).unwrap_err();
    assert!(
        error.to_string().contains("Authentication failed"),
        "{error}"
    );
    let detail = crate::detail_of(&error).expect("details");
    assert!(detail.contains("HTTP status: 403"), "{detail}");
    assert!(
        detail.contains("Error code: SignatureDoesNotMatch"),
        "{detail}"
    );
    assert!(detail.contains("does not match"), "{detail}");
    assert!(detail.contains("s3://bucket/"), "{detail}");
    for leak in [
        "SECRET-LEAK",
        "STRING-TO-SIGN-LEAK",
        "SIGNATURE-LEAK",
        "AKIDTEST",
    ] {
        assert!(!detail.contains(leak), "{leak} in {detail}");
    }

    // An unknown key: code and message stay, the echoed key ID does not.
    let (endpoint, _received) = fake_server(|_, _| {
        (
            403,
            "<?xml version=\"1.0\"?><Error><Code>InvalidAccessKeyId</Code><Message>The AWS Access Key Id you provided does not exist in our records.</Message><AWSAccessKeyId>AKIDTEST</AWSAccessKeyId></Error>",
        )
    });
    let vfs = CloudVfs::new().unwrap();
    vfs.configure(&bucket, &with_keys(endpoint, "AKIDTEST", "SECRET-LEAK"))
        .unwrap();
    let error = vfs.check(&bucket, &CancelToken::default()).unwrap_err();
    let detail = crate::detail_of(&error).expect("details");
    assert!(
        detail.contains("Error code: InvalidAccessKeyId"),
        "{detail}"
    );
    assert!(detail.contains("does not exist in our records"), "{detail}");
    assert!(!detail.contains("AKIDTEST"), "{detail}");
    assert!(!format!("{error:?}").contains("AKIDTEST"), "{error:?}");

    // Nothing listens: the connection failure is the detail.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let vfs = CloudVfs::new().unwrap();
    let mut config = with_keys(closed, "AKIDTEST", "SECRET-LEAK");
    config.timeouts.connect = Duration::from_secs(2);
    vfs.configure(&bucket, &config).unwrap();
    let error = vfs.check(&bucket, &CancelToken::default()).unwrap_err();
    let detail = crate::detail_of(&error).expect("details");
    assert!(detail.contains("Location: s3://bucket/"), "{detail}");
    assert!(!detail.contains("SECRET-LEAK"), "{detail}");
}

#[test]
fn a_held_location_reaches_no_server_until_it_is_configured() {
    let vfs = CloudVfs::new().unwrap();
    let read = |uri: &str| {
        vfs.read_dir(
            &Location::Remote {
                uri: uri.to_owned(),
            },
            &CancelToken::default(),
            &mut |_| {},
        )
    };
    for (held, shown) in [
        ("s3://held/", "s3://held/folder"),
        ("s3:///", "s3://any-bucket/"),
        ("s3:///", "s3:///"),
        ("adls://acct/", "adls://acct/fs/"),
    ] {
        let held = CloudUri::parse(held).unwrap();
        vfs.hold(&held);
        assert!(!vfs.is_configured(&held));
        assert!(read(shown).unwrap_err().is_unconnected(), "{shown}");
    }
    let bucket = CloudUri::parse("s3://held/").unwrap();
    vfs.insert_store(
        &bucket,
        std::sync::Arc::new(object_store::memory::InMemory::new()),
    );
    vfs.configure(&bucket, &crate::CloudConfig::default())
        .unwrap();
    assert!(vfs.is_configured(&bucket));
}

#[test]
fn a_bucket_set_apart_is_left_alone_by_its_accounts_hold_and_configuration() {
    let vfs = CloudVfs::new().unwrap();
    let account = CloudUri::parse("s3:///").unwrap();
    let own = CloudUri::parse("s3://own/").unwrap();
    let other = CloudUri::parse("s3://other/").unwrap();
    vfs.set_apart(&own, true);
    vfs.hold(&account);
    // Not held with the account, and not configured either.
    assert!(!vfs.is_held(&own) && !vfs.is_configured(&own));
    vfs.configure(
        &account,
        &crate::CloudConfig {
            endpoint: Some("http://127.0.0.1:9".to_owned()),
            ..crate::CloudConfig::default()
        },
    )
    .unwrap();
    assert!(!vfs.is_configured(&own));
    assert!(vfs.is_configured(&other));
    vfs.set_apart(&own, false);
    assert!(vfs.is_configured(&own));
}
