//! The check a copy or move makes when it starts: free space on the
//! destination (asked about, never refused) and files too large for it (FAT).
//! The free space comes from a fake platform; a FAT destination is the real
//! folder behind a backend that reports the limits of FAT.

use std::borrow::Cow;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tempfile::tempdir;

use super::CopyOptions;
use super::copy::Copy;
use super::move_op::Move;
use crate::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use crate::platform::{BasicPlatform, Capabilities, FreeSpace, PlatformServices, UserDirs, Volume};
use crate::{
    CancelToken, Entry, FsInfo, LocalVfs, Location, Mask, ReadSeek, Vfs, VfsCaps, VfsError,
    VfsRegistry, WriteOpts,
};

/// A platform that reports `free` for every location.
struct Space {
    free: FreeSpace,
}

impl PlatformServices for Space {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
        Ok(Vec::new())
    }
    fn user_dirs(&self) -> UserDirs {
        UserDirs::default()
    }
    fn free_space(&self, _loc: &Location) -> Result<FreeSpace, VfsError> {
        Ok(self.free)
    }
    fn open_default(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn trash(&self, _locs: &[Location]) -> Result<(), VfsError> {
        Ok(())
    }
    fn reveal(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn capabilities(&self) -> Capabilities {
        BasicPlatform.capabilities()
    }
}

fn free(available: u64) -> FreeSpace {
    FreeSpace {
        available,
        total: 1 << 40,
    }
}

/// The real file system with the limits of FAT (files below 4 GiB).
struct Fat(LocalVfs);

impl Vfs for Fat {
    fn capabilities(&self) -> VfsCaps {
        self.0.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        let mut info = self.0.info(location);
        info.label = Cow::Borrowed("Local file system (vfat)");
        info.traits.max_file_size = Some(u64::from(u32::MAX));
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.0.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.0.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.0.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        self.0.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.0.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.0.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.0.rename(from, to)
    }
}

/// Runs `operation` on a manager whose platform has `space`; `answer` replies
/// to every question. Returns the outcome and the questions asked.
fn run_with(
    manager: &JobManager,
    operation: impl Operation + 'static,
    mut answer: impl FnMut(&JobQuestion) -> Answer,
) -> (Outcome, Vec<JobQuestion>) {
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return (outcome, asked),
            JobEvent::Question {
                question, reply, ..
            } => {
                let _ = reply.send(answer(&question));
                asked.push(question);
            }
            _ => {}
        }
    }
}

fn run(
    space: FreeSpace,
    operation: impl Operation + 'static,
    answer: impl FnMut(&JobQuestion) -> Answer,
) -> (Outcome, Vec<JobQuestion>) {
    let manager = JobManager::with_services(
        1,
        Arc::new(VfsRegistry::default()),
        Arc::new(Space { free: space }),
    );
    run_with(&manager, operation, answer)
}

fn never(question: &JobQuestion) -> Answer {
    panic!("unexpected question {question:?}");
}

fn files(root: &Path, files: &[(&str, usize)]) -> Vec<Location> {
    files
        .iter()
        .map(|(name, size)| {
            let path = root.join(name);
            fs::write(&path, vec![1u8; *size]).unwrap();
            Location::local(path)
        })
        .collect()
}

#[test]
fn copy_asks_when_the_destination_has_too_little_room() {
    let root = tempdir().unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let sources = files(root.path(), &[("a.bin", 3000), ("b.bin", 2000)]);

    // Cancel: the question names the sizes, nothing is copied.
    let (outcome, asked) = run(
        free(1000),
        Copy::new(sources.clone(), Location::local(&target)),
        |_| Answer::Abort,
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(
        asked,
        [JobQuestion::NotEnoughSpace {
            destination: Location::local(&target),
            needed: 5000,
            available: 1000,
            moving: false,
        }]
    );
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);

    // Copy anyway.
    let (outcome, asked) = run(
        free(1000),
        Copy::new(sources, Location::local(&target)),
        |_| Answer::Retry,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked.len(), 1);
    assert_eq!(fs::read(target.join("a.bin")).unwrap().len(), 3000);
    assert_eq!(fs::read(target.join("b.bin")).unwrap().len(), 2000);
}

#[test]
fn copy_counts_the_files_of_folders_and_leaves_out_the_mask() {
    let root = tempdir().unwrap();
    let target = root.path().join("target");
    let folder = root.path().join("folder");
    fs::create_dir_all(folder.join("inner")).unwrap();
    fs::create_dir(&target).unwrap();
    files(&folder, &[("a.txt", 1000), ("b.bin", 4000)]);
    files(&folder.join("inner"), &[("c.txt", 500)]);

    // Folders count with everything in them.
    let (_, asked) = run(
        free(4999),
        Copy::new(vec![Location::local(&folder)], Location::local(&target)),
        |_| Answer::Abort,
    );
    assert!(matches!(
        asked.as_slice(),
        [JobQuestion::NotEnoughSpace {
            needed: 5500,
            available: 4999,
            ..
        }]
    ));

    // With "Only files matching" only the matching files count.
    let options = CopyOptions {
        mask: Some(Mask::parse("*.txt").unwrap()),
        ..CopyOptions::default()
    };
    let (outcome, asked) = run(
        free(1499),
        Copy::with_options(
            vec![Location::local(&folder)],
            Location::local(&target),
            options.clone(),
        ),
        |_| Answer::Abort,
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(matches!(
        asked.as_slice(),
        [JobQuestion::NotEnoughSpace { needed: 1500, .. }]
    ));
    let (outcome, _) = run(
        free(1500),
        Copy::with_options(
            vec![Location::local(&folder)],
            Location::local(&target),
            options,
        ),
        never,
    );
    assert_eq!(outcome, Outcome::Ok);
}

#[test]
fn no_question_with_enough_or_unknown_space() {
    let root = tempdir().unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let sources = files(root.path(), &[("a.bin", 3000)]);
    for space in [
        // Exactly enough.
        free(3000),
        // Unknown: many network places and cloud storage report no size.
        FreeSpace {
            available: 0,
            total: 0,
        },
    ] {
        let (outcome, _) = run(
            space,
            Copy::new(sources.clone(), Location::local(&target)),
            never,
        );
        assert_eq!(outcome, Outcome::Ok);
        fs::remove_file(target.join("a.bin")).unwrap();
    }
}

#[test]
fn a_move_within_one_file_system_needs_no_room() {
    let root = tempdir().unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let sources = files(root.path(), &[("a.bin", 3000)]);
    let (outcome, _) = run(
        free(0),
        Move::new(sources.clone(), Location::local(&target)),
        never,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert!(target.join("a.bin").exists());
    assert!(!root.path().join("a.bin").exists());

    // A copy of the same file would not fit.
    let (_, asked) = run(
        free(0),
        Copy::new(
            vec![Location::local(target.join("a.bin"))],
            Location::local(root.path()),
        ),
        |_| Answer::Abort,
    );
    assert!(matches!(
        asked.as_slice(),
        [JobQuestion::NotEnoughSpace { needed: 3000, .. }]
    ));
}

/// A folder on another file system than the temporary directory, when the
/// machine has one (`/dev/shm` is a separate tmpfs in the test containers).
#[cfg(unix)]
fn other_device() -> Option<tempfile::TempDir> {
    use std::os::unix::fs::MetadataExt;
    let here = tempdir().ok()?;
    let there = tempfile::tempdir_in("/dev/shm").ok()?;
    (fs::metadata(here.path()).ok()?.dev() != fs::metadata(there.path()).ok()?.dev())
        .then_some(there)
}

#[test]
#[cfg(unix)]
fn a_move_to_another_file_system_asks_like_a_copy() {
    let Some(other) = other_device() else {
        return;
    };
    let root = tempdir().unwrap();
    let sources = files(root.path(), &[("a.bin", 3000)]);
    let (outcome, asked) = run(
        free(100),
        Move::new(sources.clone(), Location::local(other.path())),
        |_| Answer::Abort,
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(
        asked,
        [JobQuestion::NotEnoughSpace {
            destination: Location::local(other.path()),
            needed: 3000,
            available: 100,
            moving: true,
        }]
    );
    assert!(root.path().join("a.bin").exists());
    assert!(!other.path().join("a.bin").exists());

    let (outcome, _) = run(
        free(100),
        Move::new(sources, Location::local(other.path())),
        |_| Answer::Retry,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert!(!root.path().join("a.bin").exists());
    assert!(other.path().join("a.bin").exists());
}

/// A sparse file of 4 GiB (one byte too many for FAT) and a small one.
fn big_and_small(root: &Path) -> Vec<Location> {
    let big = root.join("big.iso");
    fs::File::create(&big).unwrap().set_len(1 << 32).unwrap();
    let mut sources = vec![Location::local(big)];
    sources.extend(files(root, &[("small.txt", 10)]));
    sources
}

fn fat_manager(target: &Path) -> JobManager {
    let registry = Arc::new(VfsRegistry::default());
    registry.register(Location::local(target), Arc::new(Fat(LocalVfs)));
    JobManager::with_services(
        1,
        registry,
        Arc::new(Space {
            free: free(1 << 40),
        }),
    )
}

fn too_large(question: &JobQuestion, target: &Path, count: usize, moving: bool) {
    let JobQuestion::FilesTooLarge {
        destination,
        files,
        count: found,
        reason,
        moving: asked_moving,
    } = question
    else {
        panic!("unexpected question {question:?}");
    };
    assert_eq!(destination, &Location::local(target));
    assert_eq!(*found, count);
    assert_eq!(*asked_moving, moving);
    assert!(
        files
            .iter()
            .any(|file| file.to_string().ends_with("big.iso"))
    );
    assert!(reason.contains("4 GiB"), "{reason}");
}

#[test]
fn copy_reports_files_fat_cannot_store_before_starting() {
    let root = tempdir().unwrap();
    let target = root.path().join("fat");
    fs::create_dir(&target).unwrap();
    let sources = big_and_small(root.path());

    // Cancel: nothing is copied, not even the small file.
    let (outcome, asked) = run_with(
        &fat_manager(&target),
        Copy::new(sources.clone(), Location::local(&target)),
        |_| Answer::Abort,
    );
    assert_eq!(outcome, Outcome::Cancelled);
    too_large(&asked[0], &target, 1, false);
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);

    // Skip those files: the rest is copied, the file is reported once and not
    // asked about again.
    let (outcome, asked) = run_with(
        &fat_manager(&target),
        Copy::new(sources, Location::local(&target)),
        |_| Answer::Skip,
    );
    assert_eq!(asked.len(), 1);
    assert!(target.join("small.txt").exists());
    assert!(!target.join("big.iso").exists());
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].location,
        Location::local(root.path().join("big.iso"))
    );
}

#[test]
fn files_inside_folders_and_matching_the_mask_are_found_too() {
    let root = tempdir().unwrap();
    let target = root.path().join("fat");
    fs::create_dir(&target).unwrap();
    let folder = root.path().join("folder");
    fs::create_dir(&folder).unwrap();
    big_and_small(&folder);
    for options in [
        CopyOptions::default(),
        CopyOptions {
            mask: Some(Mask::parse("*").unwrap()),
            ..CopyOptions::default()
        },
    ] {
        let (outcome, asked) = run_with(
            &fat_manager(&target),
            Copy::with_options(
                vec![Location::local(&folder)],
                Location::local(&target),
                options,
            ),
            |_| Answer::Skip,
        );
        assert_eq!(asked.len(), 1, "{outcome:?}");
        too_large(&asked[0], &target, 1, false);
        assert!(target.join("folder/small.txt").exists());
        assert!(!target.join("folder/big.iso").exists());
        fs::remove_dir_all(target.join("folder")).unwrap();
    }
}

#[test]
fn files_below_the_limit_raise_no_question() {
    let root = tempdir().unwrap();
    let target = root.path().join("fat");
    fs::create_dir(&target).unwrap();
    let sources = files(root.path(), &[("a.bin", 10)]);
    let (outcome, _) = run_with(
        &fat_manager(&target),
        Copy::new(sources, Location::local(&target)),
        never,
    );
    assert_eq!(outcome, Outcome::Ok);
}

#[test]
#[cfg(unix)]
fn a_move_keeps_the_files_fat_cannot_store() {
    let Some(other) = other_device() else {
        return;
    };
    let root = tempdir().unwrap();
    let sources = big_and_small(root.path());
    let (outcome, asked) = run_with(
        &fat_manager(other.path()),
        Move::new(sources, Location::local(other.path())),
        |_| Answer::Skip,
    );
    assert_eq!(asked.len(), 1);
    too_large(&asked[0], other.path(), 1, true);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    // The file that was left out stays where it was; the other one moved.
    assert!(root.path().join("big.iso").exists());
    assert!(!root.path().join("small.txt").exists());
    assert!(other.path().join("small.txt").exists());
}
