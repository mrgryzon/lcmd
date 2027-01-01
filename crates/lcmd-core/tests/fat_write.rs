//! Writing into FAT disk images (floppies, superfloppies) through `ArchiveVfs`
//! and the copy, move, mkdir, rename and delete jobs: the image stays a
//! consistent FAT volume (checked by the FAT writer's own check), failures and
//! cancellation leave it as it was, and images that cannot be changed say why.
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "support/vfs_conformance.rs"]
mod support;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fat_builder::{FatBuilder, Preset};
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::fat::write::FatWriter;
use lcmd_core::vfs::archive::fat::{Limits, Region};
use lcmd_core::{
    Answer, ArchivesConfig, BasicPlatform, CancelToken, ConflictPolicy, Copy, Delete, DenialCode,
    Entry, FsOperation, JobEvent, JobManager, JobQuestion, JobState, Location, Mkdir, Move,
    Operation, Outcome, ReadOnlyReason, Vfs, VfsCaps, VfsError, VfsRegistry, WriteOpts,
};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut names = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk: Vec<
        Entry,
    >| {
        names.extend(chunk.iter().map(|e| e.name.to_string_lossy().into_owned()));
    })
    .unwrap();
    names.sort();
    names
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

/// A temporary folder with `floppy.img` (an image with a file and a folder).
struct Image {
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Image {
    fn new(builder: &FatBuilder) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("floppy.img");
        fs::write(&path, builder.build().bytes).unwrap();
        Self { dir, path }
    }

    fn sample() -> Self {
        Self::new(
            &FatBuilder::floppy()
                .label("WRITE TEST")
                .file("README.TXT", b"readme")
                .file("Docs/Old notes.txt", b"old notes")
                .dir("EMPTY"),
        )
    }

    fn container(&self) -> Location {
        Location::local(&self.path)
    }

    fn at(&self, inner: &str) -> Location {
        at(&self.container(), inner)
    }

    fn local(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.dir.path().join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, data).unwrap();
        path
    }

    /// Checks the volume as the FAT writer does when it opens one (FAT copies,
    /// chains, cross-links) and that no cluster is lost.
    fn assert_consistent(&self) {
        let file = fs::File::open(&self.path).unwrap();
        let size = file.metadata().unwrap().len();
        let cancel = CancelToken::default();
        let mut writer =
            FatWriter::open(file, Region::whole(size), true, Limits::default(), &cancel)
                .expect("the image is a safe FAT volume");
        let usage = writer.check(&cancel).unwrap();
        assert_eq!(usage.lost, 0, "lost clusters: {usage:?}");
    }
}

fn run<T: Operation + 'static>(operation: T, answer: &Answer) -> (Vec<String>, Outcome) {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                questions.push(match question {
                    JobQuestion::Conflict { dst, .. } => format!("conflict {dst}"),
                    JobQuestion::Error { err, .. } => format!("error {err}"),
                    other => format!("{other:?}"),
                });
                let _ = reply.send(answer.clone());
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (questions, outcome),
            _ => {}
        }
    }
}

/// A fresh empty floppy image per conformance test.
struct ImageRoot(Image);

impl support::Root for ImageRoot {
    fn location(&self, name: &str) -> Location {
        self.0.at(name)
    }

    fn root_location(&self) -> Location {
        self.0.at("")
    }
}

mod conformance {
    use super::*;

    super::support::vfs_conformance_tests!(make: || {
        (
            Box::new(ArchiveVfs::default()) as Box<dyn lcmd_core::Vfs>,
            Box::new(ImageRoot(Image::new(&FatBuilder::floppy())))
                as Box<dyn super::support::Root>,
        )
    });
}

#[test]
fn writable_images_report_write_capabilities_and_fat_traits() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let root = image.at("");
    assert_eq!(list(&vfs, &root), ["Docs", "EMPTY", "README.TXT"]);
    let info = vfs.info(&root);
    assert_eq!(info.read_only, None);
    for cap in [
        VfsCaps::READ,
        VfsCaps::WRITE,
        VfsCaps::CREATE_DIR,
        VfsCaps::REMOVE,
        VfsCaps::RENAME,
        VfsCaps::MOVE,
        VfsCaps::ATOMIC_REPLACE,
    ] {
        assert!(info.allows(cap), "{cap:?}");
    }
    assert!(!info.allows(VfsCaps::TRASH));
    assert!(!info.allows(VfsCaps::SYMLINK));
    assert_eq!(info.traits.max_file_size, Some(u64::from(u32::MAX)));
    assert_eq!(info.traits.mtime_resolution, Duration::from_secs(2));
    assert!(info.traits.case.same_name("readme.txt", "README.TXT"));
    assert!(lcmd_core::check_name("a:b", &info).is_err());
    assert!(lcmd_core::check_name("CON", &info).is_err());
    assert!(lcmd_core::check_name("dot.", &info).is_err());
    assert!(lcmd_core::check_file("big.bin", 1 << 32, &info).is_err());
    let space = vfs
        .free_space(&image.container(), &CancelToken::default())
        .unwrap();
    assert!(space.available > 1_400_000 && space.available < space.total);
    // Deleting is permanent: the policy allows it, the trash does not.
    let registry = VfsRegistry::default();
    assert!(
        registry
            .check(FsOperation::Delete, &[image.at("README.TXT")], None)
            .is_ok()
    );
    assert!(
        registry
            .check(FsOperation::Trash, &[image.at("README.TXT")], None)
            .is_err()
    );
}

#[test]
fn jobs_copy_into_create_rename_move_and_delete_inside_an_image() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let big = pattern(300_000, 7);
    let file = image.local("source/Big file.bin", &big);
    image.local("source/tree/inner/deep.txt", b"deep");
    let tree = image.dir.path().join("source/tree");

    // F5 into the image: a file and a folder tree.
    let (questions, outcome) = run(
        Copy::new(
            vec![Location::local(&file), Location::local(&tree)],
            image.at("Docs"),
        ),
        &Answer::Skip,
    );
    assert_eq!((questions, outcome), (Vec::new(), Outcome::Ok));
    assert_eq!(read(&vfs, &image.at("Docs/Big file.bin")), big);
    assert_eq!(read(&vfs, &image.at("Docs/tree/inner/deep.txt")), b"deep");
    image.assert_consistent();

    // F7.
    let (_, outcome) = run(Mkdir::new(image.at("New folder")), &Answer::Skip);
    assert_eq!(outcome, Outcome::Ok);
    assert!(vfs.stat(&image.at("New folder")).unwrap().is_dir());

    // F2: a rename is a move to the exact sibling.
    let destination =
        lcmd_core::rename_sibling(&image.at("README.TXT"), "Read me first.txt").unwrap();
    let mut rename = Move::new(vec![image.at("README.TXT")], destination);
    rename.options.copy_options.exact_destination = true;
    assert_eq!(run(rename, &Answer::Skip).1, Outcome::Ok);
    assert_eq!(read(&vfs, &image.at("Read me first.txt")), b"readme");
    assert!(matches!(
        vfs.stat(&image.at("README.TXT")),
        Err(VfsError::NotFound(_))
    ));

    // F6 inside the image: renamed into another folder, not copied.
    let (_, outcome) = run(
        Move::new(
            vec![image.at("Docs/tree"), image.at("Read me first.txt")],
            image.at("New folder"),
        ),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        list(&vfs, &image.at("New folder")),
        ["Read me first.txt", "tree"]
    );
    assert_eq!(
        read(&vfs, &image.at("New folder/tree/inner/deep.txt")),
        b"deep"
    );
    assert_eq!(
        list(&vfs, &image.at("Docs")),
        ["Big file.bin", "Old notes.txt"]
    );

    // Copies within the image read and write the same file.
    let (_, outcome) = run(
        Copy::new(vec![image.at("Docs/Big file.bin")], image.at("EMPTY")),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(read(&vfs, &image.at("EMPTY/Big file.bin")), big);

    // F6 out of the image: copied, then deleted inside.
    let out = image.dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let (_, outcome) = run(
        Move::new(vec![image.at("EMPTY/Big file.bin")], Location::local(&out)),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(out.join("Big file.bin")).unwrap(), big);
    assert_eq!(list(&vfs, &image.at("EMPTY")), Vec::<String>::new());

    // F8: a folder with everything in it.
    let (_, outcome) = run(
        Delete::permanent(vec![image.at("New folder")]),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(list(&vfs, &image.at("")), ["Docs", "EMPTY"]);
    image.assert_consistent();
}

#[test]
fn overwriting_asks_and_replaces_the_file() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let source = image.local("README.TXT", b"the new readme");
    let (questions, outcome) = run(
        Copy::new(vec![Location::local(&source)], image.at("")),
        &Answer::Overwrite,
    );
    assert_eq!(questions.len(), 1, "{questions:?}");
    assert!(questions[0].starts_with("conflict"), "{questions:?}");
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(read(&vfs, &image.at("README.TXT")), b"the new readme");
    // Matched without case, as FAT does.
    let lower = image.local("readme.txt", b"lower");
    let mut copy = Copy::new(vec![Location::local(&lower)], image.at(""));
    copy.options.conflict_policy = ConflictPolicy::Skip;
    let (_, outcome) = run(copy, &Answer::Skip);
    assert!(
        matches!(outcome, Outcome::Partial { .. } | Outcome::Ok),
        "{outcome:?}"
    );
    assert_eq!(read(&vfs, &image.at("README.TXT")), b"the new readme");
    image.assert_consistent();
}

/// Names that differ only in case are the same entry on FAT. The
/// copy and move jobs find the existing entry before writing and ask about it
/// (naming it as stored); overwriting replaces it, keeping its name (as
/// Windows Explorer does) and leaving one entry; skipping and renaming work;
/// a case-only rename (F2, F6) renames the entry.
#[test]
fn names_differing_only_in_case_are_asked_about_before_writing() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let lower = image.local("lower/readme.txt", b"lower case");
    // Looked up as stored.
    let entry = vfs.stat(&image.at("readme.txt")).unwrap();
    assert_eq!(entry.name, "README.TXT");
    assert_eq!(entry.location, image.at("README.TXT"));
    assert_eq!(read(&vfs, &image.at("docs/OLD NOTES.TXT")), b"old notes");
    assert_eq!(list(&vfs, &image.at("docs")), ["Old notes.txt"]);

    // Skip: nothing changes.
    let (questions, outcome) = run(
        Copy::new(vec![Location::local(&lower)], image.at("")),
        &Answer::Skip,
    );
    assert_eq!(questions, [format!("conflict {}", image.at("README.TXT"))]);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(read(&vfs, &image.at("README.TXT")), b"readme");
    // Rename: a new file beside it.
    let (_, outcome) = run(
        Copy::new(vec![Location::local(&lower)], image.at("")),
        &Answer::Rename(String::new()),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(read(&vfs, &image.at("readme (1).txt")), b"lower case");
    // Overwrite: the existing entry, with its name.
    let (questions, outcome) = run(
        Copy::new(vec![Location::local(&lower)], image.at("")),
        &Answer::Overwrite,
    );
    assert_eq!(questions.len(), 1, "{questions:?}");
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        list(&vfs, &image.at("")),
        ["Docs", "EMPTY", "README.TXT", "readme (1).txt"]
    );
    assert_eq!(read(&vfs, &image.at("README.TXT")), b"lower case");
    image.assert_consistent();

    // A folder merged into one named in another case, overwriting a file
    // named in another case inside it.
    let docs = image.local("source/docs/old NOTES.txt", b"new notes");
    let docs = docs.parent().unwrap();
    let (questions, outcome) = run(
        Copy::new(vec![Location::local(docs)], image.at("")),
        &Answer::Overwrite,
    );
    assert_eq!(questions, [format!("conflict {}", image.at("Docs"))]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(list(&vfs, &image.at("Docs")), ["Old notes.txt"]);
    assert_eq!(read(&vfs, &image.at("Docs/Old notes.txt")), b"new notes");
    image.assert_consistent();

    // F6 into the image, overwriting: the source is moved away.
    let moved = image.local("moved/readme.TXT", b"moved");
    let (questions, outcome) = run(
        Move::new(vec![Location::local(&moved)], image.at("")),
        &Answer::Overwrite,
    );
    assert_eq!(questions, [format!("conflict {}", image.at("README.TXT"))]);
    assert_eq!(outcome, Outcome::Ok);
    assert!(!moved.exists());
    assert_eq!(read(&vfs, &image.at("README.TXT")), b"moved");

    // F2: a case-only rename renames the entry, without a question.
    for name in ["readme.txt", "ReadMe.Txt"] {
        let destination = lcmd_core::rename_sibling(&image.at("README.TXT"), name).unwrap();
        let source = vfs.stat(&image.at(name)).unwrap().location;
        let mut rename = Move::new(vec![source], destination);
        rename.options.copy_options.exact_destination = true;
        let (questions, outcome) = run(rename, &Answer::Abort);
        assert_eq!((questions, outcome), (Vec::new(), Outcome::Ok), "{name}");
        let mut expected = vec!["Docs", "EMPTY", name, "readme (1).txt"];
        expected.sort_unstable();
        assert_eq!(list(&vfs, &image.at("")), expected);
        assert_eq!(read(&vfs, &image.at(name)), b"moved");
    }
    // F6 of a file onto itself through another spelling of its folder.
    let (questions, outcome) = run(
        Move::new(vec![image.at("Docs/Old notes.txt")], image.at("DOCS")),
        &Answer::Abort,
    );
    assert_eq!((questions, outcome), (Vec::new(), Outcome::Ok));
    assert_eq!(read(&vfs, &image.at("Docs/Old notes.txt")), b"new notes");
    // F6 inside the image onto a name in another case: asked, then replaced.
    let (questions, outcome) = run(
        Move::new(vec![image.at("readme (1).txt")], image.at("Docs")),
        &Answer::Skip,
    );
    assert!(questions.is_empty(), "{questions:?}");
    assert_eq!(outcome, Outcome::Ok);
    let destination =
        lcmd_core::rename_sibling(&image.at("Docs/readme (1).txt"), "old notes.TXT").unwrap();
    let mut rename = Move::new(vec![image.at("Docs/readme (1).txt")], destination);
    rename.options.copy_options.exact_destination = true;
    let (questions, outcome) = run(rename, &Answer::Overwrite);
    // The job joins the member path with the platform's separator.
    let native = Path::new("Docs").join("Old notes.txt");
    assert_eq!(
        questions,
        [format!("conflict {}", image.at(native.to_str().unwrap()))]
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(list(&vfs, &image.at("Docs")), ["Old notes.txt"]);
    assert_eq!(read(&vfs, &image.at("Docs/Old notes.txt")), b"lower case");
    // A new ArchiveVfs (the image read again) sees the same.
    let fresh = ArchiveVfs::default();
    assert_eq!(list(&fresh, &image.at("")), ["Docs", "EMPTY", "ReadMe.Txt"]);
    image.assert_consistent();
}

#[test]
fn unflushed_writers_and_aborted_jobs_leave_the_image_consistent() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let before = fs::read(&image.path).unwrap();
    // A writer dropped without a flush (a cancelled copy) changes nothing.
    {
        let mut writer = vfs.open_write(&image.at("README.TXT"), WriteOpts).unwrap();
        writer.write_all(&pattern(100_000, 1)).unwrap();
    }
    {
        let mut writer = vfs.open_write(&image.at("partial.bin"), WriteOpts).unwrap();
        writer.write_all(&pattern(100_000, 2)).unwrap();
    }
    assert_eq!(fs::read(&image.path).unwrap(), before);

    // A job aborted at its second file keeps the first one and nothing else.
    let first = image.local("in/first.bin", &pattern(200_000, 3));
    let second = image.local("in/README.TXT", b"conflicts");
    let third = image.local("in/third.bin", b"never copied");
    let (questions, outcome) = run(
        Copy::new(
            vec![
                Location::local(&first),
                Location::local(&second),
                Location::local(&third),
            ],
            image.at(""),
        ),
        &Answer::Abort,
    );
    assert_eq!(questions.len(), 1);
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(
        list(&vfs, &image.at("")),
        ["Docs", "EMPTY", "README.TXT", "first.bin"]
    );
    assert_eq!(read(&vfs, &image.at("README.TXT")), b"readme");
    image.assert_consistent();
}

#[test]
fn files_that_do_not_fit_leave_the_image_unchanged() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let before = fs::read(&image.path).unwrap();
    let huge = image.local("huge.bin", &pattern(1_600_000, 4));
    let (_, outcome) = run(
        Copy::new(vec![Location::local(&huge)], image.at("")),
        &Answer::Skip,
    );
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(errors[0].message.contains("space"), "{}", errors[0].message);
    assert_eq!(fs::read(&image.path).unwrap(), before);
    assert!(matches!(
        vfs.stat(&image.at("huge.bin")),
        Err(VfsError::NotFound(_))
    ));
    // The writer's own check, when the data fits the free space only at first:
    // nothing is written either.
    let space = vfs
        .free_space(&image.container(), &CancelToken::default())
        .unwrap();
    let mut first = vfs.open_write(&image.at("one.bin"), WriteOpts).unwrap();
    let mut second = vfs.open_write(&image.at("two.bin"), WriteOpts).unwrap();
    let half = pattern(usize::try_from(space.available / 2 + 4096).unwrap(), 5);
    first.write_all(&half).unwrap();
    second.write_all(&half).unwrap();
    first.flush().unwrap();
    let written = fs::read(&image.path).unwrap();
    let error = second.flush().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::StorageFull, "{error}");
    assert_eq!(fs::read(&image.path).unwrap(), written);
    image.assert_consistent();
}

#[test]
fn names_the_image_cannot_store_are_refused_before_writing() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let before = fs::read(&image.path).unwrap();
    let error = vfs.create_dir(&image.at("bad:name")).unwrap_err();
    assert!(error.to_string().contains("bad:name"), "{error}");
    let (_, outcome) = run(Mkdir::new(image.at("CON")), &Answer::Skip);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert!(matches!(
        vfs.create_dir(&image.at("Docs")),
        Err(error) if error.is_already_exists()
    ));
    assert!(
        vfs.create_file(&image.at("readme.txt"))
            .unwrap_err()
            .is_already_exists()
    );
    assert_eq!(fs::read(&image.path).unwrap(), before);
}

#[test]
fn renames_across_images_are_left_to_copy_and_delete() {
    let image = Image::sample();
    let other = Image::sample();
    let vfs = ArchiveVfs::default();
    assert!(matches!(
        vfs.rename(&image.at("README.TXT"), &other.at("README2.TXT")),
        Err(VfsError::Unsupported)
    ));
    assert!(matches!(
        vfs.rename(
            &image.at("README.TXT"),
            &Location::local(image.dir.path().join("x"))
        ),
        Err(VfsError::Unsupported)
    ));
    let (_, outcome) = run(
        Move::new(vec![image.at("README.TXT")], other.at("EMPTY")),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(read(&vfs, &other.at("EMPTY/README.TXT")), b"readme");
    assert!(vfs.stat(&image.at("README.TXT")).is_err());
}

#[test]
fn read_only_image_files_are_read_only_with_the_reason() {
    let image = Image::sample();
    let mut permissions = fs::metadata(&image.path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&image.path, permissions).unwrap();
    let vfs = ArchiveVfs::default();
    let root = image.at("");
    assert_eq!(list(&vfs, &root).len(), 3);
    let info = vfs.info(&root);
    assert_eq!(info.read_only, Some(ReadOnlyReason::Permission));
    assert!(!info.allows(VfsCaps::WRITE));
    let error = vfs.create_dir(&image.at("new")).unwrap_err();
    assert!(
        matches!(&error, VfsError::Denied(denial)
            if denial.code == DenialCode::ReadOnly(ReadOnlyReason::Permission)),
        "{error:?}"
    );
    let (_, outcome) = run(Mkdir::new(image.at("new")), &Answer::Skip);
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    // Its members are read-only too, whatever their attributes say.
    assert!(vfs.stat(&image.at("README.TXT")).unwrap().attrs.readonly);
}

#[test]
fn images_inside_archives_are_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let floppy = FatBuilder::floppy().file("A.TXT", b"a").build().bytes;
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(floppy.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "floppy.img", &floppy[..])
        .unwrap();
    let path = dir.path().join("images.tar");
    fs::write(&path, tar.into_inner().unwrap()).unwrap();
    let vfs = ArchiveVfs::default();
    let nested = at(&Location::local(&path), "floppy.img");
    assert_eq!(list(&vfs, &at(&nested, "")), ["A.TXT"]);
    let info = vfs.info(&at(&nested, ""));
    assert_eq!(info.read_only, Some(ReadOnlyReason::Nested));
    assert!(!info.allows(VfsCaps::WRITE));
    assert!(vfs.create_dir(&at(&nested, "new")).is_err());
    assert!(
        VfsRegistry::default()
            .check(FsOperation::CreateDir, &[], Some(&at(&nested, "")))
            .is_err()
    );
}

#[test]
fn volumes_that_need_checking_are_read_only_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mut built = FatBuilder::floppy().file("A.TXT", b"a").build();
    // The second FAT copy differs from the first.
    let reserved = usize::from(u16::from_le_bytes([built.bytes[14], built.bytes[15]]));
    let fat_sectors = usize::from(u16::from_le_bytes([built.bytes[22], built.bytes[23]]));
    let second_fat = (reserved + fat_sectors) * 512;
    built.bytes[second_fat + 10] ^= 0xFF;
    let path = dir.path().join("dirty.img");
    fs::write(&path, &built.bytes).unwrap();
    let vfs = ArchiveVfs::default();
    let root = at(&Location::local(&path), "");
    assert_eq!(list(&vfs, &root), ["A.TXT"]);
    let info = vfs.info(&root);
    assert_eq!(info.read_only, Some(ReadOnlyReason::NeedsCheck));
    let denial = VfsRegistry::default()
        .check(FsOperation::CreateDir, &[], Some(&root))
        .unwrap_err();
    assert!(denial.reason.contains("fsck.fat"), "{}", denial.reason);
    assert!(vfs.create_dir(&at(&Location::local(&path), "new")).is_err());
    assert_eq!(fs::read(&path).unwrap(), built.bytes);
}

#[test]
fn superfloppy_images_are_writable_too() {
    for preset in [Preset::Fat16, Preset::Fat32] {
        let image = Image::new(&FatBuilder::new(preset).file("A.TXT", b"a"));
        let vfs = ArchiveVfs::default();
        assert_eq!(vfs.info(&image.at("")).read_only, None, "{preset:?}");
        vfs.create_dir(&image.at("Folder with a long name"))
            .unwrap();
        let mut writer = vfs
            .open_write(&image.at("Folder with a long name/data.bin"), WriteOpts)
            .unwrap();
        writer.write_all(&pattern(70_000, 6)).unwrap();
        writer.flush().unwrap();
        drop(writer);
        assert_eq!(
            read(&vfs, &image.at("Folder with a long name/data.bin")),
            pattern(70_000, 6)
        );
        vfs.remove(&image.at("Folder with a long name"), true)
            .unwrap();
        assert_eq!(list(&vfs, &image.at("")), ["A.TXT"], "{preset:?}");
        image.assert_consistent();
    }
}

#[test]
fn listings_follow_every_change_at_once() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let config = ArchivesConfig::default();
    let other = vfs.with_config(config);
    for index in 0..5 {
        vfs.create_file(&image.at(&format!("f{index}.txt")))
            .unwrap();
        // The same and another `ArchiveVfs` see it, even within the
        // resolution of the file's times (the image keeps its size).
        assert!(list(&vfs, &image.at("")).contains(&format!("f{index}.txt")));
        assert!(list(&other, &image.at("")).contains(&format!("f{index}.txt")));
    }
    let path: &Path = &image.path;
    assert_eq!(fs::metadata(path).unwrap().len(), 1_474_560);
}

#[test]
fn copies_keep_the_modification_time_to_two_seconds() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let source = image.local("dated.txt", b"dated");
    // An odd second: FAT keeps two-second times.
    let modified = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_001);
    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let (_, outcome) = run(
        Copy::new(vec![Location::local(&source)], image.at("Docs")),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    let entry = vfs.stat(&image.at("Docs/dated.txt")).unwrap();
    assert_eq!(entry.modified, Some(modified - Duration::from_secs(1)));
    // Without keeping times the copy gets the current time.
    let mut copy = Copy::new(vec![Location::local(&source)], image.at(""));
    copy.options.preserve_times = false;
    assert_eq!(run(copy, &Answer::Skip).1, Outcome::Ok);
    let fresh = vfs.stat(&image.at("dated.txt")).unwrap().modified.unwrap();
    assert!(fresh > modified + Duration::from_hours(24), "{fresh:?}");
    // The time is set through the VFS as well.
    vfs.set_modified(&image.at("README.TXT"), modified).unwrap();
    assert_eq!(
        vfs.stat(&image.at("README.TXT")).unwrap().modified,
        Some(modified - Duration::from_secs(1))
    );
    image.assert_consistent();
}

#[test]
fn members_of_writable_images_show_their_own_read_only_attribute() {
    let image = Image::new(
        &FatBuilder::floppy()
            .file("LOCKED.TXT", b"locked")
            .attributes("LOCKED.TXT", fat_builder::ATTR_READ_ONLY)
            .file("OPEN.TXT", b"open"),
    );
    let vfs = ArchiveVfs::default();
    let mut entries = Vec::new();
    vfs.read_dir(&image.at(""), &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })
    .unwrap();
    let readonly = |name: &str| {
        entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap()
            .attrs
            .readonly
    };
    assert!(readonly("LOCKED.TXT"));
    assert!(!readonly("OPEN.TXT"));
    assert!(!vfs.stat(&image.at("OPEN.TXT")).unwrap().attrs.readonly);
}

#[test]
fn changes_made_by_others_between_operations_are_picked_up() {
    let image = Image::sample();
    let vfs = ArchiveVfs::default();
    let first = image.local("first.txt", b"first");
    let second = image.local("second.txt", b"second");
    let (_, outcome) = run(
        Copy::new(vec![Location::local(&first)], image.at("")),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    // Another program changes the image (here the FAT writer on its own).
    {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&image.path)
            .unwrap();
        let size = file.metadata().unwrap().len();
        let cancel = CancelToken::default();
        let mut writer =
            FatWriter::open(file, Region::whole(size), true, Limits::default(), &cancel).unwrap();
        writer
            .create_dir("Made elsewhere", std::time::SystemTime::now())
            .unwrap();
        writer.into_inner().unwrap().sync_all().unwrap();
    }
    let (_, outcome) = run(
        Copy::new(vec![Location::local(&second)], image.at("")),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        list(&vfs, &image.at("")),
        [
            "Docs",
            "EMPTY",
            "Made elsewhere",
            "README.TXT",
            "first.txt",
            "second.txt"
        ]
    );
    image.assert_consistent();
}
