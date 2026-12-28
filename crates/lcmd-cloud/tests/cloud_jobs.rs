//! Copy, move, rename and delete jobs between a local folder and an in-memory
//! bucket, through the registry as the app wires it: uploads write in place
//! (atomic replace), copies inside a bucket run on the server, folder renames
//! go entry by entry.

#[path = "support/counting.rs"]
mod counting;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use counting::CountingStore;
use lcmd_cloud::{CloudVfs, Tuning};
use lcmd_core::jobs::{JobEvent, JobManager, JobState, Outcome};
use lcmd_core::network::CloudUri;
use lcmd_core::{
    BasicPlatform, CancelToken, ConflictPolicy, Copy, CopyOptions, Delete, Location, Move, Rename,
    Vfs, VfsRegistry,
};

fn registry(tuning: Tuning) -> (Arc<VfsRegistry>, CloudVfs, Arc<CountingStore>) {
    let registry = Arc::new(VfsRegistry::default());
    let vfs = CloudVfs::with_tuning(tuning).unwrap();
    for scheme in CloudVfs::schemes() {
        registry.register_scheme(scheme, Arc::new(vfs.clone()));
    }
    let store = Arc::new(CountingStore::default());
    vfs.insert_store(&CloudUri::parse("s3://bucket/").unwrap(), store.clone());
    (registry, vfs, store)
}

fn remote(key: &str) -> Location {
    Location::Remote {
        uri: format!("s3://bucket/{key}"),
    }
}

fn run(
    registry: &Arc<VfsRegistry>,
    operation: impl lcmd_core::jobs::Operation + 'static,
) -> Outcome {
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events
            .recv_timeout(Duration::from_secs(60))
            .expect("job events")
        {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            JobEvent::Question { reply, .. } => panic!("unexpected question {reply:?}"),
            _ => {}
        }
    }
}

fn names(vfs: &CloudVfs, key: &str) -> Vec<String> {
    let mut names = Vec::new();
    vfs.read_dir(&remote(key), &CancelToken::default(), &mut |batch| {
        names.extend(
            batch
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })
    .unwrap();
    names.sort();
    names
}

fn options() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    }
}

#[test]
fn cloud_files_go_up_and_down_and_folders_are_renamed_and_deleted() {
    let tuning = Tuning {
        part_size: 64 * 1024,
        ..Tuning::default()
    };
    let (registry, vfs, store) = registry(tuning);
    let local = tempfile_dir();
    let large: Vec<u8> = (0..300_000_u32)
        .map(|index| (index % 253).to_le_bytes()[0])
        .collect();
    fs::create_dir(local.join("upload")).unwrap();
    fs::write(local.join("upload/large.bin"), &large).unwrap();
    fs::write(local.join("upload/small.txt"), b"small").unwrap();
    fs::create_dir(local.join("upload/empty")).unwrap();

    // Upload a folder: multipart for the large file, in place (no temporary names).
    let outcome = run(
        &registry,
        Copy::with_options(
            vec![Location::local(local.join("upload"))],
            remote(""),
            options(),
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&vfs, "upload"), ["empty", "large.bin", "small.txt"]);
    assert_eq!(store.counts.multipart_uploads.load(Ordering::SeqCst), 1);
    assert_eq!(store.counts.copies.load(Ordering::SeqCst), 0);

    // Overwrite in place.
    fs::write(local.join("upload/small.txt"), b"changed").unwrap();
    let outcome = run(
        &registry,
        Copy::with_options(
            vec![Location::local(local.join("upload/small.txt"))],
            remote("upload"),
            options(),
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&vfs, "upload"), ["empty", "large.bin", "small.txt"]);

    // A copy inside the bucket is a server-side copy.
    vfs.create_dir(&remote("copies")).unwrap();
    let outcome = run(
        &registry,
        Copy::with_options(
            vec![remote("upload/large.bin")],
            remote("copies"),
            options(),
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(store.counts.copies.load(Ordering::SeqCst), 1);
    assert_eq!(names(&vfs, "copies"), ["large.bin"]);

    // Rename a folder: entry by entry, then the original is gone.
    let outcome = run(&registry, Rename::new(remote("upload"), remote("renamed")));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&vfs, ""), ["copies", "renamed"]);
    assert_eq!(names(&vfs, "renamed"), ["empty", "large.bin", "small.txt"]);

    // Download and move back out.
    let download = local.join("download");
    fs::create_dir(&download).unwrap();
    let outcome = run(
        &registry,
        Move::new(vec![remote("renamed")], Location::local(&download)),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(download.join("renamed/large.bin")).unwrap(), large);
    assert_eq!(
        fs::read(download.join("renamed/small.txt")).unwrap(),
        b"changed"
    );
    assert!(download.join("renamed/empty").is_dir());
    assert_eq!(names(&vfs, ""), ["copies"]);

    // Delete a folder with everything in it.
    let outcome = run(&registry, Delete::permanent(vec![remote("copies")]));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&vfs, ""), Vec::<String>::new());
    let _ = fs::remove_dir_all(&local);
}

#[test]
fn cloud_policy_refuses_what_buckets_cannot_do() {
    let (registry, _vfs, _store) = registry(Tuning::default());
    let info = registry.info(&remote("folder"));
    for operation in [
        lcmd_core::FsOperation::SetAttributes(lcmd_core::policy::AttributeChange::Permissions),
        lcmd_core::FsOperation::CreateSymlink,
        lcmd_core::FsOperation::Trash,
    ] {
        let denial =
            lcmd_core::policy::check(operation, &lcmd_core::OpContext::at(&info)).unwrap_err();
        assert!(denial.reason.contains("S3 buckets"), "{}", denial.reason);
    }
    for operation in [
        lcmd_core::FsOperation::Copy,
        lcmd_core::FsOperation::Rename,
        lcmd_core::FsOperation::Delete,
        lcmd_core::FsOperation::CreateDir,
        lcmd_core::FsOperation::View,
    ] {
        assert!(
            lcmd_core::policy::check(operation, &lcmd_core::OpContext::at(&info)).is_ok(),
            "{operation:?}"
        );
    }
    assert_eq!(lcmd_core::parent_location(&remote("")), None);
    assert_eq!(
        lcmd_core::parent_location(&remote("a/b")),
        Some(Location::Remote {
            uri: "s3://bucket/a".to_owned()
        })
    );
}

fn tempfile_dir() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lcmd-cloud-jobs-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}
