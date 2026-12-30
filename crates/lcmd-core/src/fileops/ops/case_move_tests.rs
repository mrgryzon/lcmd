//! A folder or file moved or copied to its own name in another case, where case
//! is ignored: the name typed leads to the item itself. Also where a plugin
//! says it tells case apart, over a folder that does not.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use tempfile::tempdir;

use super::tests::{RemoteTestVfs, run_answering, test_remote};
use super::{Copy, Move};
use crate::jobs::{ConflictPolicy, Outcome};
use crate::{
    Answer, CancelToken, CaseSensitivity, Entry, FsInfo, FsKind, Location, ReadSeek, Vfs, VfsCaps,
    VfsError, VfsRegistry, WriteOpts,
};

/// A server that ignores case, on a disk that does not.
struct IgnoresCase {
    server: RemoteTestVfs,
    /// It is a plugin's place, said to tell case apart.
    plugin: bool,
    /// The folder of the sources cannot be listed.
    unlisted: bool,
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
        if self.plugin {
            info.kind = FsKind::new("plugin/test/folder");
            info.traits.case = CaseSensitivity::Sensitive;
        } else {
            info.traits.case = CaseSensitivity::InsensitivePreserving;
        }
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        if self.unlisted && crate::parent_location(&test_remote("docs")).as_ref() == Some(location)
        {
            return Err(VfsError::PermissionDenied(location.to_string()));
        }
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
    server_of(false, false)
}

fn server_of(plugin: bool, unlisted: bool) -> (tempfile::TempDir, PathBuf, Arc<VfsRegistry>) {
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
            plugin,
            unlisted,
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

fn contents(disk: &std::path::Path) -> (Vec<String>, String, String) {
    (
        names(disk),
        fs::read_to_string(disk.join("readme")).unwrap(),
        fs::read_to_string(disk.join("docs/a.txt")).unwrap(),
    )
}

/// What F6 and F2 give the job: a name, without and with an exact destination.
fn moving(from: &str, to: &str, exact: bool, policy: ConflictPolicy) -> Move {
    let mut operation = Move::new(vec![test_remote(from)], test_remote(to));
    operation.options.copy_options.exact_destination = exact;
    operation.options.copy_options.conflict_policy = policy;
    operation
}

#[test]
fn a_plugin_place_that_turns_out_to_ignore_case_renames() {
    for exact in [false, true] {
        let (_root, disk, registry) = server_of(true, false);
        for (from, to) in [("docs", "Docs"), ("readme", "Readme")] {
            let operation = moving(from, to, exact, ConflictPolicy::Overwrite);
            let (_, outcome) = run_answering(registry.clone(), operation, &Answer::Skip);
            assert_eq!(outcome, Outcome::Ok, "{from} {exact}");
        }
        assert_eq!(names(&disk), ["Docs", "Readme"]);
        assert_eq!(names(&disk.join("Docs")), ["a.txt"]);
        assert_eq!(fs::read_to_string(disk.join("Readme")).unwrap(), "r");
    }
}

#[test]
fn a_copy_in_a_plugin_place_that_ignores_case_writes_nothing() {
    let (_root, disk, registry) = server_of(true, false);
    let before = contents(&disk);
    let mut file = Copy::new(vec![test_remote("readme")], test_remote("Readme"));
    file.options.exact_destination = true;
    file.options.conflict_policy = ConflictPolicy::Overwrite;
    let (_, outcome) = run_answering(registry.clone(), file, &Answer::Skip);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    let folder = Copy::new(vec![test_remote("docs")], test_remote("Docs"));
    let (_, outcome) = run_answering(registry, folder, &Answer::Skip);
    assert!(
        matches!(&outcome, Outcome::Failed(text) if text.contains("upper and lower case")),
        "{outcome:?}"
    );
    assert_eq!(contents(&disk), before);
    assert_eq!(names(&disk.join("docs")), ["a.txt"]);
}

/// Nothing tells whether the other spelling is the item itself: it stays.
#[test]
fn a_plugin_place_that_cannot_be_listed_changes_nothing() {
    let (_root, disk, registry) = server_of(true, true);
    let before = contents(&disk);
    for (from, to) in [("docs", "Docs"), ("readme", "Readme")] {
        for exact in [false, true] {
            let operation = moving(from, to, exact, ConflictPolicy::Overwrite);
            let (_, outcome) = run_answering(registry.clone(), operation, &Answer::Skip);
            assert_ne!(outcome, Outcome::Ok, "{from} {exact}");
            assert_eq!(contents(&disk), before, "{from} {exact}");
        }
        let mut copy = Copy::new(vec![test_remote(from)], test_remote(to));
        copy.options.conflict_policy = ConflictPolicy::Overwrite;
        let (_, outcome) = run_answering(registry.clone(), copy, &Answer::Skip);
        assert_ne!(outcome, Outcome::Ok, "copy {from}");
        assert_eq!(contents(&disk), before, "copy {from}");
        assert_eq!(names(&disk.join("docs")), ["a.txt"]);
    }
}

/// Both spellings are listed: another item, and the usual question about it.
#[test]
fn a_plugin_place_that_holds_both_names_keeps_the_conflict() {
    let (_root, disk, registry) = server_of(true, false);
    // A disk that ignores case (Windows) cannot hold both.
    if disk.join("README").exists() {
        return;
    }
    fs::write(disk.join("Readme"), "other").unwrap();
    let operation = moving("readme", "Readme", true, ConflictPolicy::Skip);
    let (_, outcome) = run_answering(registry.clone(), operation, &Answer::Skip);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(fs::read_to_string(disk.join("readme")).unwrap(), "r");
    assert_eq!(fs::read_to_string(disk.join("Readme")).unwrap(), "other");
    // And it can be replaced like any other file.
    let operation = moving("readme", "Readme", true, ConflictPolicy::Overwrite);
    let (_, outcome) = run_answering(registry, operation, &Answer::Skip);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read_to_string(disk.join("Readme")).unwrap(), "r");
    assert!(!disk.join("readme").exists());
}

/// Several items moved "to" one of them in another case do not put it into itself.
#[test]
fn a_plugin_place_that_ignores_case_takes_no_folder_into_itself() {
    let (_root, disk, registry) = server_of(true, false);
    let mut operation = Move::new(
        vec![test_remote("docs"), test_remote("readme")],
        test_remote("Docs"),
    );
    operation.options.copy_options.conflict_policy = ConflictPolicy::Overwrite;
    let (_, outcome) = run_answering(registry, operation, &Answer::Skip);
    assert_ne!(outcome, Outcome::Ok);
    assert_eq!(contents(&disk).2, "a");
}
