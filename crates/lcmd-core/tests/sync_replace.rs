//! A synchronization never loses the old item before the new one is there:
//! replacements that fail, are cancelled or cannot rename, and names that
//! differ only in case on a target that ignores it.
// The fake backend puts local paths into its addresses as they are.
#![cfg(unix)]

#[path = "sync_replace/case_pairs.rs"]
mod case_pairs;
#[path = "sync_replace/changed_after_the_comparison.rs"]
mod changed_after_the_comparison;
#[path = "../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcmd_core::Mask;
use lcmd_core::location::ArchivePath;
use lcmd_core::sync::{CaseClash, check_actions};
use lcmd_core::vfs::{CaseSensitivity, DirectoryModel, ReadSeek, VfsCaps, WriteOpts};
use lcmd_core::{
    Answer, BasicPlatform, CancelToken, DiffItem, DiffStatus, Entry, FsInfo, JobEvent, JobManager,
    JobQuestion, JobState, LocalVfs, Location, Outcome, Side, SyncAction, SyncOptions, SyncRun,
    Vfs, VfsError, VfsRegistry, compare, plan_sync,
};

/// What the fake backend does wrong. Names are the last part of a path.
#[derive(Default)]
struct Faults {
    /// Reading this file fails after its first byte.
    broken: Option<String>,
    /// Reading past the first byte of this file cancels the job.
    cancels: Option<String>,
    /// Renaming from a name to a name, matched by the end of each.
    no_rename: Vec<(String, String)>,
    /// Folders are key prefixes, as on an object store.
    emulated_folders: bool,
    /// Roots under this folder take names that differ only in case for one.
    ignores_case: Vec<String>,
    /// Listings give times to the hour only, one file's `stat` the exact one,
    /// as FTP servers without `MLSD` do.
    coarse_listings: bool,
}

/// Local files behind `fake://host/...` addresses, with faults.
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Faults>>);

const PREFIX: &str = "fake://host";

fn fake(path: &Path) -> Location {
    Location::Remote {
        uri: format!("{PREFIX}{}", path.display()),
    }
}

fn real(location: &Location) -> Location {
    let Location::Remote { uri } = location else {
        panic!("{location}");
    };
    Location::local(uri.strip_prefix(PREFIX).unwrap())
}

fn renamed(location: &Location, entry: Entry) -> Entry {
    Entry {
        location: location.clone(),
        ..entry
    }
}

fn to_the_hour(time: std::time::SystemTime) -> std::time::SystemTime {
    let since = time.duration_since(std::time::UNIX_EPOCH).unwrap();
    std::time::UNIX_EPOCH + Duration::from_secs(since.as_secs() / 3600 * 3600)
}

struct Faulty {
    inner: Box<dyn ReadSeek + Send>,
    cancel: Option<CancelToken>,
    given: bool,
}

impl Read for Faulty {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if !self.given {
            self.given = true;
            let end = buffer.len().min(1);
            return self.inner.read(&mut buffer[..end]);
        }
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
            return self.inner.read(buffer);
        }
        Err(std::io::ErrorKind::ConnectionReset.into())
    }
}

impl Seek for Faulty {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

impl Fake {
    fn set(&self, change: impl FnOnce(&mut Faults)) {
        change(&mut self.0.lock().unwrap());
    }

    fn reader(
        &self,
        location: &Location,
        cancel: Option<&CancelToken>,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let inner = LocalVfs.open_read(&real(location))?;
        let faults = self.0.lock().unwrap();
        let named = |name: &Option<String>| {
            name.as_ref()
                .is_some_and(|name| location.to_string().ends_with(&format!("/{name}")))
        };
        if named(&faults.broken) {
            return Ok(Box::new(Faulty {
                inner,
                cancel: None,
                given: false,
            }));
        }
        if named(&faults.cancels) {
            return Ok(Box::new(Faulty {
                inner,
                cancel: cancel.cloned(),
                given: false,
            }));
        }
        Ok(inner)
    }
}

impl Vfs for Fake {
    fn capabilities(&self) -> VfsCaps {
        LocalVfs.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        let mut info = LocalVfs.info(&real(location));
        if self.0.lock().unwrap().emulated_folders {
            info.traits.directories = DirectoryModel::Emulated;
        }
        let text = location.to_string();
        if self
            .0
            .lock()
            .unwrap()
            .ignores_case
            .iter()
            .any(|side| text.ends_with(side.as_str()))
        {
            info.traits.case = CaseSensitivity::InsensitivePreserving;
        }
        if self.0.lock().unwrap().coarse_listings {
            info.traits.mtime_resolution = Duration::from_hours(24);
        }
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let parent = location.to_string();
        let coarse = self.0.lock().unwrap().coarse_listings;
        LocalVfs.read_dir(&real(location), cancel, &mut |batch| {
            sink(
                batch
                    .into_iter()
                    .map(|mut entry| {
                        if coarse {
                            entry.modified = entry.modified.map(to_the_hour);
                        }
                        let at = Location::Remote {
                            uri: format!("{parent}/{}", entry.name.to_string_lossy()),
                        };
                        renamed(&at, entry)
                    })
                    .collect(),
            );
        })
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        LocalVfs
            .stat(&real(location))
            .map(|entry| renamed(location, entry))
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.reader(location, None)
    }
    fn open_read_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.reader(location, Some(cancel))
    }
    fn open_write(
        &self,
        location: &Location,
        options: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        LocalVfs.open_write(&real(location), options)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        LocalVfs.create_dir(&real(location))
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        LocalVfs.remove(&real(location), recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let refused = self.0.lock().unwrap().no_rename.iter().any(|(a, b)| {
            from.to_string().ends_with(a.as_str()) && to.to_string().ends_with(b.as_str())
        });
        if refused {
            return Err(VfsError::from_io(
                from,
                std::io::ErrorKind::PermissionDenied.into(),
            ));
        }
        LocalVfs.rename(&real(from), &real(to))
    }
}

/// Two folders, a fake backend and how to reach each side.
struct Trees {
    dir: tempfile::TempDir,
    faults: Fake,
    registry: Arc<VfsRegistry>,
    options: SyncOptions,
}

impl Trees {
    fn new(left: &[&str], right: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (side, names) in [("left", left), ("right", right)] {
            let root = dir.path().join(side);
            fs::create_dir(&root).unwrap();
            for name in names {
                if let Some(folder) = name.strip_suffix('/') {
                    fs::create_dir_all(root.join(folder)).unwrap();
                } else {
                    fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
                    fs::write(root.join(name), format!("{side} {name}")).unwrap();
                }
            }
        }
        let faults = Fake::default();
        let registry = VfsRegistry::default();
        registry.register_scheme("fake", Arc::new(faults.clone()));
        Self {
            dir,
            faults,
            registry: Arc::new(registry),
            options: SyncOptions::default(),
        }
    }

    fn path(&self, side: &str) -> PathBuf {
        self.dir.path().join(side)
    }

    /// Everything on the right: file contents, `None` for folders.
    fn right(&self) -> BTreeMap<String, Option<String>> {
        fn walk(root: &Path, at: &Path, found: &mut BTreeMap<String, Option<String>>) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                if path.is_dir() {
                    found.insert(name, None);
                    walk(root, &path, found);
                } else {
                    found.insert(name, Some(fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let mut found = BTreeMap::new();
        walk(&self.path("right"), &self.path("right"), &mut found);
        found
    }

    fn items(&self, left: &Location, right: &Location) -> Vec<DiffItem> {
        compare(
            &self.registry,
            left,
            right,
            &self.options,
            &CancelToken::default(),
        )
        .unwrap()
    }

    /// Replaces the right `m` by the left one, the rows below it with it,
    /// answering Skip to every question.
    fn replace(&self, left: &Location, right: &Location) -> Outcome {
        let mut items = self.items(left, right);
        for item in &mut items {
            item.action = SyncAction::CopyToRight;
        }
        self.run(&items, left, right)
    }

    fn run(&self, items: &[DiffItem], left: &Location, right: &Location) -> Outcome {
        let steps = plan_sync(items, left, right, &self.options).unwrap();
        run_job(
            &self.registry,
            SyncRun::new(steps, (left.clone(), right.clone()), items.len() as u64, 0),
        )
    }

    fn local(&self, side: &str) -> Location {
        Location::local(self.path(side))
    }

    fn fake(&self, side: &str) -> Location {
        fake(&self.path(side))
    }
}

fn run_job(registry: &Arc<VfsRegistry>, job: SyncRun) -> Outcome {
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    manager.submit(job);
    let mut asked = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Error { .. } | JobQuestion::ReadOnlyFolders { .. },
                reply,
                ..
            } => {
                asked += 1;
                assert!(asked < 30, "endless questions");
                reply.send(Answer::Skip).unwrap();
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return outcome,
            _ => {}
        }
    }
}

/// The messages of a job that ended as partly done.
fn messages(outcome: &Outcome) -> String {
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    errors
        .iter()
        .map(|error| format!("{}: {}", error.location, error.message))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `m` is a file on the left and a folder on the right.
fn file_over_folder() -> Trees {
    Trees::new(&["m"], &["m/a", "m/sub/b"])
}

/// `m` is a folder on the left and a file on the right.
fn folder_over_file() -> Trees {
    Trees::new(&["m/a", "m/z", "m/empty/"], &["m"])
}

#[test]
fn a_replacement_leaves_only_the_new_item_and_overwrites_nothing() {
    for trees in [file_over_folder(), folder_over_file()] {
        // Names the temporary one must not take.
        fs::write(trees.path("right").join("m.lcmd-old"), "mine").unwrap();
        fs::write(trees.path("left").join("m.lcmd-old"), "mine").unwrap();
        let outcome = trees.replace(&trees.local("left"), &trees.local("right"));
        assert_eq!(outcome, Outcome::Ok);
        let right = trees.right();
        assert_eq!(right["m.lcmd-old"].as_deref(), Some("mine"));
        assert!(!right.contains_key("m.lcmd-old-2"), "{right:?}");
        if trees.path("left").join("m").is_dir() {
            assert_eq!(right["m/a"].as_deref(), Some("left m/a"));
            assert_eq!(right["m/z"].as_deref(), Some("left m/z"));
            assert_eq!(right["m/empty"], None);
        } else {
            assert_eq!(right["m"].as_deref(), Some("left m"));
        }
    }
}

#[test]
fn a_source_that_fails_in_the_middle_keeps_the_old_item() {
    for (trees, broken) in [(file_over_folder(), "m"), (folder_over_file(), "z")] {
        let before = trees.right();
        trees
            .faults
            .set(|faults| faults.broken = Some(broken.into()));
        let outcome = trees.replace(&trees.fake("left"), &trees.local("right"));
        assert!(
            messages(&outcome).contains("so the old one is kept"),
            "{outcome:?}"
        );
        assert_eq!(trees.right(), before);
    }
}

/// The copies below a replaced folder are steps of their own when not all of
/// them are wanted or the whole folder cannot be copied at once.
#[test]
fn a_failed_row_below_a_replacing_folder_keeps_the_old_item() {
    let trees = folder_over_file();
    // A row that sorts between `m` and the rows below it by depth.
    fs::write(trees.path("left").join("n"), "left n").unwrap();
    let mut before = trees.right();
    before.insert("n".into(), Some("left n".into()));
    let (left, right) = (trees.fake("left"), trees.local("right"));
    let mut items = trees.items(&left, &right);
    items[0].action = SyncAction::CopyToRight;
    // The comparison does not list what is below a mismatch; a list built
    // by hand can.
    for name in ["a", "z"] {
        let below = trees.items(&fake(&trees.path("left/m")), &trees.local("left/m"));
        let mut row = below
            .into_iter()
            .find(|item| item.rel_path == Path::new(name))
            .unwrap();
        row.rel_path = Path::new("m").join(name);
        row.right = None;
        row.action = SyncAction::CopyToRight;
        items.push(row);
    }
    // One row left out, so that the folder is made and each row copied by
    // itself.
    let mut left_out = items.last().unwrap().clone();
    left_out.rel_path = Path::new("m/left-out").into();
    left_out.action = SyncAction::Skip;
    items.push(left_out);
    trees.faults.set(|faults| faults.broken = Some("z".into()));
    let outcome = trees.run(&items, &left, &right);
    assert!(
        messages(&outcome).contains("so the old one is kept"),
        "{outcome:?}"
    );
    assert_eq!(trees.right(), before);
}

#[test]
fn a_cancelled_replacement_keeps_the_old_item() {
    for (trees, name) in [(file_over_folder(), "m"), (folder_over_file(), "z")] {
        let before = trees.right();
        trees
            .faults
            .set(|faults| faults.cancels = Some(name.into()));
        let outcome = trees.replace(&trees.fake("left"), &trees.local("right"));
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(trees.right(), before);
    }
}

#[test]
fn an_old_item_that_cannot_be_renamed_is_not_replaced() {
    for trees in [file_over_folder(), folder_over_file()] {
        let before = trees.right();
        trees
            .faults
            .set(|faults| faults.no_rename = vec![("/m".into(), ".lcmd-old".into())]);
        let outcome = trees.replace(&trees.local("left"), &trees.fake("right"));
        assert!(
            messages(&outcome).contains("could not be renamed out of the way"),
            "{outcome:?}"
        );
        assert_eq!(trees.right(), before);
    }
}

#[test]
fn a_folder_of_an_object_store_is_not_replaced_but_a_file_is() {
    let trees = file_over_folder();
    let before = trees.right();
    trees.faults.set(|faults| faults.emulated_folders = true);
    let outcome = trees.replace(&trees.local("left"), &trees.fake("right"));
    assert!(
        messages(&outcome).contains("folder on this storage"),
        "{outcome:?}"
    );
    assert_eq!(trees.right(), before);

    let trees = folder_over_file();
    trees.faults.set(|faults| faults.emulated_folders = true);
    let outcome = trees.replace(&trees.local("left"), &trees.fake("right"));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(trees.right()["m/a"].as_deref(), Some("left m/a"));
    assert!(!trees.right().contains_key("m.lcmd-old"));
}

#[test]
fn a_failed_move_back_says_where_the_old_item_is_also_when_cancelled() {
    for cancelled in [false, true] {
        let trees = folder_over_file();
        trees.faults.set(|faults| {
            faults.no_rename = vec![(".lcmd-old".into(), "/m".into())];
            if cancelled {
                faults.cancels = Some("z".into());
            } else {
                faults.broken = Some("z".into());
            }
        });
        let outcome = trees.replace(&trees.fake("left"), &trees.fake("right"));
        let messages = messages(&outcome);
        assert!(
            messages.contains("could not be moved back") && messages.contains("right/m.lcmd-old"),
            "{messages}"
        );
        assert_eq!(trees.right()["m.lcmd-old"].as_deref(), Some("right m"));
    }
}

/// Without "recursive" only an empty folder is deleted; a full one stays.
#[test]
fn without_recursion_a_full_folder_is_not_replaced() {
    let mut trees = file_over_folder();
    trees.options.recursive = false;
    let before = trees.right();
    let outcome = trees.replace(&trees.local("left"), &trees.local("right"));
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(trees.right(), before);
}

/// A floppy image: FAT ignores the case of names.
fn image(trees: &Trees, name: &str) -> Location {
    let path = trees.dir.path().join("floppy.img");
    let image = fat_builder::FatBuilder::floppy()
        .file(name, b"precious")
        .build();
    fs::write(&path, image.bytes).unwrap();
    Location::Archive {
        container: Box::new(Location::local(path)),
        inner: ArchivePath(PathBuf::new()),
    }
}

/// Only the rows without a right item are copied; everything else is skipped.
fn copy_left_only(items: &mut [DiffItem]) {
    for item in items {
        item.action = if item.left.is_some() && item.right.is_none() {
            SyncAction::CopyToRight
        } else {
            SyncAction::Skip
        };
    }
}

/// A floppy image with a folder `dir` holding `a.txt`.
fn image_with_folder(trees: &Trees) -> Location {
    let path = trees.dir.path().join("floppy.img");
    let image = fat_builder::FatBuilder::floppy()
        .dir("dir")
        .file("dir/a.txt", b"precious")
        .build();
    fs::write(&path, image.bytes).unwrap();
    Location::Archive {
        container: Box::new(Location::local(path)),
        inner: ArchivePath(PathBuf::new()),
    }
}
