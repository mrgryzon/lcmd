//! A folder or file moved or copied to its own name in another case, where case
//! is ignored: the name typed leads to the item itself.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use tempfile::tempdir;

use super::tests::{RemoteTestVfs, run_answering, test_remote};
use super::{Copy, Move};
use crate::jobs::Outcome;
use crate::{
    Answer, CancelToken, CaseSensitivity, Entry, FsInfo, Location, ReadSeek, Vfs, VfsCaps,
    VfsError, VfsRegistry, WriteOpts,
};

/// A server that ignores case, on a disk that does not.
struct IgnoresCase {
    server: RemoteTestVfs,
}

impl IgnoresCase {
    /// `location` under the names the server has for it.
    fn stored(&self, location: &Location) -> Location {
        let Location::Remote { uri } = location else {
            return location.clone();
        };
        let path = uri.strip_prefix("test://host/").unwrap_or_default();
        let mut folder = self.server.root.clone();
        let mut names = Vec::new();
        for part in path.split('/') {
            // The exact name first, for a disk that holds both.
            let listed = fs::read_dir(&folder).ok().and_then(|entries| {
                let listed: Vec<_> = entries
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                    .collect();
                let exact = listed.iter().find(|name| *name == part);
                exact
                    .or_else(|| listed.iter().find(|name| name.eq_ignore_ascii_case(part)))
                    .cloned()
            });
            let name = listed.unwrap_or_else(|| part.to_owned());
            folder.push(&name);
            names.push(name);
        }
        test_remote(&names.join("/"))
    }
}

impl Vfs for IgnoresCase {
    fn capabilities(&self) -> VfsCaps {
        self.server.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        let mut info = self.server.info(location);
        info.traits.case = CaseSensitivity::InsensitivePreserving;
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.server.read_dir(&self.stored(location), cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.server.stat(&self.stored(location))
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.server.open_read(&self.stored(location))
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.server.open_write(&self.stored(location), opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.server.create_dir(&self.stored(location))
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.server.remove(&self.stored(location), recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.server.rename(&self.stored(from), to)
    }
}

/// A folder with `docs/a.txt` and `readme`, and the registry that reaches it.
fn server() -> (tempfile::TempDir, PathBuf, Arc<VfsRegistry>) {
    let root = tempdir().unwrap();
    let disk = root.path().join("server");
    fs::create_dir_all(disk.join("docs")).unwrap();
    fs::write(disk.join("docs/a.txt"), "a").unwrap();
    fs::write(disk.join("readme"), "r").unwrap();
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(
        "test",
        Arc::new(IgnoresCase {
            server: RemoteTestVfs {
                root: disk.clone(),
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            },
        }),
    );
    (root, disk, registry)
}

fn names(folder: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_move_to_the_own_name_in_another_case_renames() {
    let (_root, disk, registry) = server();
    for (from, to) in [("docs", "Docs"), ("readme", "Readme")] {
        let operation = Move::new(vec![test_remote(from)], test_remote(to));
        let (_, outcome) = run_answering(registry.clone(), operation, &Answer::Skip);
        assert_eq!(outcome, Outcome::Ok, "{from}");
    }
    assert_eq!(names(&disk), ["Docs", "Readme"]);
    assert_eq!(names(&disk.join("Docs")), ["a.txt"]);
}

#[test]
fn a_copy_to_the_own_name_in_another_case_is_refused_in_its_own_words() {
    let (_root, disk, registry) = server();
    let operation = Copy::new(vec![test_remote("docs")], test_remote("Docs"));
    let (_, outcome) = run_answering(registry, operation, &Answer::Skip);
    assert!(
        matches!(&outcome, Outcome::Failed(text) if text.contains("upper and lower case")),
        "{outcome:?}"
    );
    assert_eq!(names(&disk), ["docs", "readme"]);
    assert_eq!(names(&disk.join("docs")), ["a.txt"]);
}

/// A folder of the same name in another case that is somewhere else, or that
/// the server does hold beside the source, is one to move into.
#[test]
fn a_move_into_another_folder_of_that_name_stays_one() {
    let (_root, disk, registry) = server();
    fs::create_dir_all(disk.join("other/Docs")).unwrap();
    let operation = Move::new(vec![test_remote("docs")], test_remote("other/Docs"));
    let (_, outcome) = run_answering(registry.clone(), operation, &Answer::Skip);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&disk.join("other/Docs/docs")), ["a.txt"]);

    // Both spellings side by side: not the rule the server was said to have.
    fs::create_dir(disk.join("new")).unwrap();
    // A disk that ignores case (Windows) cannot hold both.
    if disk.join("New").exists() {
        return;
    }
    fs::create_dir(disk.join("New")).unwrap();
    let operation = Move::new(vec![test_remote("new")], test_remote("New"));
    let (_, outcome) = run_answering(registry, operation, &Answer::Skip);
    assert_eq!(outcome, Outcome::Ok);
    assert!(disk.join("New/new").is_dir());
}

/// Local files, where the test folder ignores case (Windows), as typed in the
/// box of Move and Copy: the name, or the full path with the folder spelled in
/// another case too.
#[test]
fn a_local_move_to_the_own_name_in_another_case_renames() {
    let root = tempdir().unwrap();
    let folder = root.path().join("Folder");
    fs::create_dir_all(folder.join("docs")).unwrap();
    fs::write(folder.join("docs/a.txt"), "a").unwrap();
    fs::write(folder.join("readme"), "r").unwrap();
    if !folder.join("DOCS").exists() {
        return;
    }
    let registry = Arc::new(VfsRegistry::default());
    let operation = Copy::new(
        vec![Location::local(folder.join("docs"))],
        Location::local(folder.join("Docs")),
    );
    let (_, outcome) = run_answering(registry.clone(), operation, &Answer::Skip);
    assert!(
        matches!(&outcome, Outcome::Failed(text) if text.contains("upper and lower case")),
        "{outcome:?}"
    );
    for (from, to) in [
        ("docs", folder.join("Docs")),
        ("readme", folder.join("Readme")),
        ("Docs", root.path().join("FOLDER").join("DOCS")),
        ("Readme", root.path().join("FOLDER").join("README")),
    ] {
        let operation = Move::new(
            vec![Location::local(folder.join(from))],
            Location::local(to),
        );
        let (_, outcome) = run_answering(registry.clone(), operation, &Answer::Skip);
        assert_eq!(outcome, Outcome::Ok, "{from}");
    }
    assert_eq!(names(&folder), ["DOCS", "README"]);
    assert_eq!(names(&folder.join("DOCS")), ["a.txt"]);
}
