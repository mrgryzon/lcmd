//! The archive file that lcmd writes: a new one gets the permissions of any
//! new file, and one that is changed (files added, members deleted) keeps its
//! own, a link to it staying a link.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::{
    AddToArchive, ArchivesConfig, BasicPlatform, DeleteFromZip, JobEvent, JobManager, JobState,
    Location, Operation, Outcome, Pack, PackFormat, PackOptions, VfsRegistry,
};

fn run(operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::with_services(
        1,
        Arc::new(VfsRegistry::with_archives_config(ArchivesConfig::default())),
        Arc::new(BasicPlatform),
    );
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let JobEvent::State {
            id: done,
            state: JobState::Finished(outcome),
        } = events.recv_timeout(Duration::from_secs(60)).unwrap()
            && done == id
        {
            return outcome;
        }
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_written_archive_has_the_permissions_of_the_file_it_is() {
    for format in [PackFormat::Zip, PackFormat::TarGz] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["one", "two"] {
            fs::write(root.join(name), name).unwrap();
        }
        // What the umask of this process leaves of a new file.
        let new_file = mode(&root.join("one"));
        let archive = root.join("new.archive");
        let options = PackOptions {
            format,
            ..PackOptions::default()
        };
        let outcome = run(Pack::new(
            vec![Location::local(root.join("one"))],
            &archive,
            options,
        ));
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(mode(&archive), new_file, "{format:?}: a new archive");

        set_mode(&archive, 0o640);
        symlink("new.archive", root.join("link")).unwrap();
        let outcome = run(AddToArchive::new(
            root.join("link"),
            vec![Location::local(root.join("two"))],
            PathBuf::new(),
        ));
        assert_eq!(outcome, Outcome::Ok);
        assert!(root.join("link").is_symlink(), "{format:?}: add");
        assert_eq!(mode(&archive), 0o640, "{format:?}: add");

        if format == PackFormat::Zip {
            let before = fs::metadata(&archive).unwrap().len();
            let outcome = run(DeleteFromZip::new(
                root.join("link"),
                vec![PathBuf::from("one")],
            ));
            assert_eq!(outcome, Outcome::Ok);
            assert!(root.join("link").is_symlink(), "delete");
            assert_eq!(mode(&archive), 0o640, "delete");
            assert!(fs::metadata(&archive).unwrap().len() < before);
        }
    }
}
