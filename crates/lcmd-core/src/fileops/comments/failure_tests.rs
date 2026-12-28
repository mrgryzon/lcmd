//! `descript.ion` on a full disk, without permission, with a read or write
//! error and with a process that ends in the middle: the file keeps the
//! comments it had or gets the new ones, a comment never leaves its folder
//! without arriving, and what did not work is said.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

use nix::libc::{EACCES, EEXIST, EIO, ENOSPC};

use super::{
    CommentBatch, CommentChange, CommentMove, CommentSync, DescriptStore, FILE_NAME, transfer,
};
use crate::code_page::CodePage;
use crate::config::CommentStorage;
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::vfs::{LocalVfs, ReadSeek, WriteOpts};
use crate::{CancelToken, Entry, Location, Vfs, VfsCaps, VfsError};

const CP: CodePage = CodePage::Cp1250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Read,
    Create,
    Write,
    Flush,
    Rename,
}

/// The local file system where one step fails for paths that contain
/// `below`. With `refuses`, a rename does not replace a file, as with `GVfs`.
struct Faulty {
    step: Step,
    errno: i32,
    below: PathBuf,
    refuses: bool,
}

impl Faulty {
    fn new(step: Step, errno: i32, below: &Path) -> Self {
        Self {
            step,
            errno,
            below: below.to_path_buf(),
            refuses: false,
        }
    }

    fn fails(&self, step: Step, location: &Location) -> io::Result<()> {
        let here = matches!(location, Location::Local(path) if path.starts_with(&self.below));
        if step == self.step && here {
            return Err(io::Error::from_raw_os_error(self.errno));
        }
        Ok(())
    }

    fn check(&self, step: Step, location: &Location) -> Result<(), VfsError> {
        self.fails(step, location)
            .map_err(|error| VfsError::from_io(location, error))
    }
}

struct Failing(Box<dyn Write + Send>, Option<i32>, Option<i32>);

impl Write for Failing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self.1 {
            // Half of it arrives.
            Some(errno) => {
                self.0.write_all(&buffer[..buffer.len() / 2])?;
                Err(io::Error::from_raw_os_error(errno))
            }
            None => self.0.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.2 {
            Some(errno) => Err(io::Error::from_raw_os_error(errno)),
            None => self.0.flush(),
        }
    }
}

impl Vfs for Faulty {
    fn capabilities(&self) -> VfsCaps {
        LocalVfs.capabilities()
    }
    fn info(&self, location: &Location) -> crate::FsInfo {
        LocalVfs.info(location)
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        LocalVfs.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        LocalVfs.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.check(Step::Read, location)?;
        LocalVfs.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.check(Step::Create, location)?;
        let file = LocalVfs.open_write(location, opts)?;
        let write = self.fails(Step::Write, location).is_err();
        let flush = self.fails(Step::Flush, location).is_err();
        Ok(Box::new(Failing(
            file,
            write.then_some(self.errno),
            flush.then_some(self.errno),
        )))
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        LocalVfs.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        LocalVfs.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        if self.refuses && LocalVfs.stat(to).is_ok() {
            return Err(VfsError::already_exists(to));
        }
        self.check(Step::Rename, to)?;
        LocalVfs.rename(from, to)
    }
}

fn set(name: &str, comment: &str) -> CommentChange {
    CommentChange::set(name, comment)
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The comments of `folder`, sorted by name.
fn comments(folder: &Path) -> Vec<(String, String)> {
    let store = DescriptStore::new(&LocalVfs, CP);
    let location = Location::local(folder);
    let Some(file) = store.locate(&location, &CancelToken::default()).unwrap() else {
        return Vec::new();
    };
    let document = store.read_file(&file, &CancelToken::default()).unwrap();
    let mut all: Vec<(String, String)> = document
        .comments()
        .into_iter()
        .map(|(name, comment)| (name.to_owned(), comment.to_owned()))
        .collect();
    all.sort();
    all
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(name, comment)| ((*name).to_owned(), (*comment).to_owned()))
        .collect()
}

/// A folder with comments of `a` and `b`.
fn commented() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    DescriptStore::new(&LocalVfs, CP)
        .update(
            &Location::local(folder.path()),
            &[set("a", "about a"), set("b", "about b")],
            &CancelToken::default(),
        )
        .unwrap();
    folder
}

#[test]
fn a_write_that_fails_at_any_step_keeps_the_old_file() {
    for refuses in [false, true] {
        for step in [
            Step::Read,
            Step::Create,
            Step::Write,
            Step::Flush,
            Step::Rename,
        ] {
            for errno in [ENOSPC, EACCES, EIO] {
                let what = format!("{step:?}, error {errno}, refuses {refuses}");
                let folder = commented();
                let before = fs::read(folder.path().join(FILE_NAME)).unwrap();
                let mut vfs = Faulty::new(step, errno, folder.path());
                vfs.refuses = refuses;
                let result = DescriptStore::new(&vfs, CP).update(
                    &Location::local(folder.path()),
                    &[set("a", "new")],
                    &CancelToken::default(),
                );
                assert!(result.is_err(), "{what}");
                assert_eq!(
                    fs::read(folder.path().join(FILE_NAME)).unwrap(),
                    before,
                    "{what}"
                );
                assert_eq!(names(folder.path()), [FILE_NAME], "{what}");
            }
        }
    }
}

#[test]
fn a_full_or_failing_disk_at_the_rename_never_removes_the_old_file() {
    for (point, errno) in [
        (Point::Rename, ENOSPC),
        (Point::Rename, EIO),
        (Point::Flush, ENOSPC),
        (Point::Flush, EIO),
    ] {
        let folder = commented();
        let before = fs::read(folder.path().join(FILE_NAME)).unwrap();
        let fault = arm(folder.path(), point, 1, Action::Fail(errno));
        let result = DescriptStore::new(&LocalVfs, CP).update(
            &Location::local(folder.path()),
            &[set("a", "new")],
            &CancelToken::default(),
        );
        assert_eq!(hits(&fault), 1, "{point:?}");
        assert!(result.is_err(), "{point:?}, error {errno}");
        assert_eq!(fs::read(folder.path().join(FILE_NAME)).unwrap(), before);
        assert_eq!(names(folder.path()), [FILE_NAME]);
    }
}

/// A mounted file system used by its path can refuse to replace a file.
#[test]
fn a_local_rename_that_finds_the_name_taken_still_saves_the_comment() {
    let folder = commented();
    let fault = arm(folder.path(), Point::Rename, 1, Action::Fail(EEXIST));
    DescriptStore::new(&LocalVfs, CP)
        .update(
            &Location::local(folder.path()),
            &[set("a", "new")],
            &CancelToken::default(),
        )
        .unwrap();
    assert!(hits(&fault) >= 1);
    assert_eq!(
        comments(folder.path()),
        pairs(&[("a", "new"), ("b", "about b")])
    );
    assert_eq!(names(folder.path()), [FILE_NAME]);
}

/// Of a rename that does not replace, too: only a file is moved aside.
#[test]
fn a_folder_with_the_name_of_the_comment_file_stays() {
    let folder = tempfile::tempdir().unwrap();
    let inside = folder.path().join(FILE_NAME).join("inside");
    fs::create_dir_all(&inside).unwrap();
    let mut vfs = Faulty::new(Step::Rename, EIO, Path::new("/nowhere"));
    vfs.refuses = true;
    let result = DescriptStore::new(&vfs, CP).update(
        &Location::local(folder.path()),
        &[set("a", "new")],
        &CancelToken::default(),
    );
    assert!(result.is_err());
    assert!(inside.is_dir());
    assert_eq!(names(folder.path()), [FILE_NAME]);
}

#[test]
fn a_folder_without_write_permission_keeps_its_comments() {
    let folder = commented();
    let mode = |mode| {
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o500);
    let result = DescriptStore::new(&LocalVfs, CP).update(
        &Location::local(folder.path()),
        &[set("a", "new")],
        &CancelToken::default(),
    );
    mode(0o700);
    assert!(result.is_err());
    assert_eq!(
        comments(folder.path()),
        pairs(&[("a", "about a"), ("b", "about b")])
    );
}

fn moved(from: &Path, to: &Path, name: &str) -> CommentMove {
    CommentMove {
        from_dir: Location::local(from),
        from_name: name.into(),
        to_dir: Location::local(to),
        to_name: name.into(),
        remove_source: true,
        replaces: true,
    }
}

#[test]
fn a_comment_that_cannot_be_written_where_it_goes_stays_with_the_source() {
    for step in [Step::Create, Step::Write, Step::Flush, Step::Rename] {
        let (from, to, other) = (
            commented(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        DescriptStore::new(&LocalVfs, CP)
            .update(
                &Location::local(to.path()),
                &[set("c", "about c")],
                &CancelToken::default(),
            )
            .unwrap();
        let vfs = Faulty::new(step, ENOSPC, to.path());
        let result = transfer(
            &DescriptStore::new(&vfs, CP),
            &[
                moved(from.path(), to.path(), "a"),
                moved(from.path(), other.path(), "b"),
            ],
            &CancelToken::default(),
        );
        assert!(result.is_err(), "{step:?}");
        // `b` arrived and left; `a` is still where it was.
        assert_eq!(
            comments(from.path()),
            pairs(&[("a", "about a")]),
            "{step:?}"
        );
        assert_eq!(
            comments(other.path()),
            pairs(&[("b", "about b")]),
            "{step:?}"
        );
        assert_eq!(comments(to.path()), pairs(&[("c", "about c")]), "{step:?}");
    }
}

#[test]
fn comments_that_cannot_be_read_are_not_taken_for_none() {
    let (from, to) = (commented(), commented());
    let vfs = Faulty::new(Step::Read, EIO, from.path());
    let result = transfer(
        &DescriptStore::new(&vfs, CP),
        &[moved(from.path(), to.path(), "a")],
        &CancelToken::default(),
    );
    assert!(result.is_err());
    let both = pairs(&[("a", "about a"), ("b", "about b")]);
    assert_eq!(comments(from.path()), both);
    assert_eq!(comments(to.path()), both);
}

fn batch() -> CommentBatch {
    CommentBatch::new(Some(CommentSync::new(CommentStorage::DescriptIon, CP)))
}

#[test]
fn the_comments_of_a_cancelled_job_still_follow_what_it_did() {
    let (from, to) = (commented(), tempfile::tempdir().unwrap());
    let mut batch = batch();
    batch.moved(
        &Location::local(from.path().join("a")),
        &Location::local(to.path().join("a")),
        false,
    );
    let cancel = CancelToken::default();
    cancel.cancel();
    let registry = crate::VfsRegistry::default();
    assert!(batch.finish(&registry, &cancel).is_none());
    assert_eq!(comments(to.path()), pairs(&[("a", "about a")]));
    assert_eq!(comments(from.path()), pairs(&[("b", "about b")]));
}

#[test]
fn a_comment_of_a_deleted_file_that_cannot_be_removed_is_a_warning() {
    let folder = commented();
    let mut batch = batch();
    batch.deleted(&Location::local(folder.path().join("a")));
    let _full = arm(folder.path(), Point::Rename, 1, Action::Fail(ENOSPC));
    let registry = crate::VfsRegistry::default();
    assert!(batch.finish(&registry, &CancelToken::default()).is_some());
    assert_eq!(
        comments(folder.path()),
        pairs(&[("a", "about a"), ("b", "about b")])
    );
}

const CHILD: &str = "LCMD_COMMENT_CHILD";

/// The process that is killed: does nothing unless started by
/// [`a_killed_write_keeps_the_old_file`].
#[test]
fn killed_child() {
    let Ok(plan) = std::env::var(CHILD) else {
        return;
    };
    let (point, folder) = plan.split_once('\n').unwrap();
    let folder = Path::new(folder);
    let point = if point == "flush" {
        Point::Flush
    } else {
        Point::Rename
    };
    let _kill = arm(folder, point, 1, Action::Kill);
    let _ = DescriptStore::new(&LocalVfs, CP).update(
        &Location::local(folder),
        &[set("a", "new")],
        &CancelToken::default(),
    );
}

#[test]
fn a_killed_write_keeps_the_old_file() {
    let test = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    for point in ["flush", "rename"] {
        let folder = commented();
        let before = fs::read(folder.path().join(FILE_NAME)).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test])
            .env(CHILD, format!("{point}\n{}", folder.path().display()))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(9), "{point}: {status}");
        assert_eq!(fs::read(folder.path().join(FILE_NAME)).unwrap(), before);
        let left = names(folder.path());
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left[0].starts_with(".descript.ion.lcmd-part-"), "{left:?}");
    }
}
