//! UDF bridge discs (an ISO 9660 and a UDF file system over the same data):
//! those whose ISO 9660 tree is only a stub, as on Windows installation discs,
//! open by their UDF tree through 7-Zip; the others stay ISO 9660. The images
//! come from genisoimage (`tests/fixtures/disc/`).
#![cfg(unix)]

#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::archive::summary::{ImageSummary, SummaryInput, summarize};
use lcmd_core::vfs::archive::{SevenZipFormat, iso};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{BasicPlatform, CancelToken, Entry, FsKind, Location, Unpack, Vfs, VfsError};

const STUB: &str = "udf-bridge-stub.iso";
const BRIDGE: &str = "udf-bridge.iso";

/// The numbers 1 to 3000, one per line: `sources/install.wim` of the fixtures.
fn install_wim() -> Vec<u8> {
    (1..=3000_u32)
        .flat_map(|n| format!("{n}\n").into_bytes())
        .collect()
}

fn has_seven_zip() -> bool {
    let found = !SevenZipFormat::default().tools().is_empty();
    if !found {
        eprintln!("skipped: 7-Zip (7zz, 7z or 7za) is not installed");
    }
    found
}

/// The fixture `name` written to `dir`.
fn fixture(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, fixtures::decompressed("disc", name)).unwrap();
    path
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn names(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect()
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// A file system that finds no 7-Zip.
fn without_seven_zip(empty: &Path) -> ArchiveVfs {
    ArchiveVfs::default().with_seven_zip_search_path(empty.as_os_str())
}

/// Lists the real tree of the fixtures: the root folders, install.wim with its
/// size and contents.
fn check_full_tree(vfs: &dyn Vfs, image: &Path) {
    let root = at(&Location::local(image), "");
    assert_eq!(
        names(&list(vfs, &root).unwrap()),
        ["README.TXT", "boot", "efi", "sources"]
    );
    let sources = list(vfs, &at(&Location::local(image), "sources")).unwrap();
    assert_eq!(names(&sources), ["install.wim"]);
    assert_eq!(sources[0].size, Some(install_wim().len() as u64));
    assert_eq!(
        read_all(vfs, &at(&Location::local(image), "sources/install.wim")),
        install_wim()
    );
    assert_eq!(
        names(&list(vfs, &at(&Location::local(image), "efi/boot")).unwrap()),
        ["bootx64.efi"]
    );
}

#[test]
fn stub_bridges_are_detected_as_udf() {
    let dir = tempfile::tempdir().unwrap();
    let stub = fixture(dir.path(), STUB);
    assert_eq!(iso::probe_file(&stub), Some(iso::DiscKind::Udf));
    let bridge = fixture(dir.path(), BRIDGE);
    assert_eq!(iso::probe_file(&bridge), Some(iso::DiscKind::Iso9660));
}

#[test]
fn stub_bridges_open_by_their_udf_tree() {
    if !has_seven_zip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let stub = fixture(dir.path(), STUB);
    let vfs = ArchiveVfs::default();
    let root = at(&Location::local(&stub), "");
    assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/udf"));
    check_full_tree(&vfs, &stub);
}

#[test]
fn stub_bridges_without_seven_zip_say_it_is_needed() {
    let dir = tempfile::tempdir().unwrap();
    let stub = fixture(dir.path(), STUB);
    let empty = tempfile::tempdir().unwrap();
    let vfs = without_seven_zip(empty.path());
    let root = at(&Location::local(&stub), "");
    assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/udf"));
    let error = list(&vfs, &root).unwrap_err().to_string();
    assert!(error.contains(iso::UDF_NEEDS_TOOL_MESSAGE), "{error}");
}

#[test]
fn complete_bridges_stay_iso_9660_without_seven_zip() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fixture(dir.path(), BRIDGE);
    let empty = tempfile::tempdir().unwrap();
    let vfs = without_seven_zip(empty.path());
    let root = at(&Location::local(&bridge), "");
    assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/iso"));
    check_full_tree(&vfs, &bridge);
    assert_eq!(
        vfs.volume_label(&Location::local(&bridge), &CancelToken::default())
            .unwrap()
            .as_deref(),
        Some("LCMD BRIDGE")
    );
}

#[test]
fn stub_bridges_inside_archives_ask_to_be_unpacked() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("disc.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
    zip.start_file(STUB, zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut zip, &fixtures::decompressed("disc", STUB)).unwrap();
    zip.finish().unwrap();
    let registry = VfsRegistry::default();
    let inner = at(&at(&Location::local(&zip_path), STUB), "");
    let vfs = registry.resolve(&inner);
    let error = list(vfs.as_ref(), &inner).unwrap_err().to_string();
    assert!(error.contains("must be unpacked first"), "{error}");
}

#[test]
fn the_summary_of_a_stub_bridge_leaves_out_the_stub() {
    let dir = tempfile::tempdir().unwrap();
    let stub = fixture(dir.path(), STUB);
    let mut file = std::fs::File::open(&stub).unwrap();
    let size = file.metadata().unwrap().len();
    let input = SummaryInput {
        name: STUB,
        path: Some(&stub),
        cancel: &CancelToken::default(),
        max_contents: 10,
    };
    let Some(ImageSummary::Disc(disc)) = summarize(&mut file, size, &input).unwrap() else {
        panic!("not a disc summary");
    };
    assert_eq!(disc.udf, Some("NSR02"));
    let iso = disc.iso.expect("the ISO 9660 descriptors are described");
    assert_eq!(iso.label.as_deref(), Some("LCMD STUB"));
    assert!(iso.root.is_empty(), "{:?}", iso.root);
}

fn await_job(operation: impl Operation + 'static) -> Outcome {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(30))
            && event_id == id
        {
            return outcome;
        }
    }
}

#[test]
fn stub_bridges_unpack_their_udf_tree() {
    if !has_seven_zip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let stub = fixture(dir.path(), STUB);
    let target = dir.path().join("out");
    assert_eq!(await_job(Unpack::new(&stub, &target)), Outcome::Ok);
    assert_eq!(
        std::fs::read(target.join("sources/install.wim")).unwrap(),
        install_wim()
    );
    assert!(target.join("efi/boot/bootx64.efi").is_file());
    assert!(target.join("boot/bcd").is_file());
}
