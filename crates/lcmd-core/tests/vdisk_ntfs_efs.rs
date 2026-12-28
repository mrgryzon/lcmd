//! NTFS files encrypted with EFS (`fixtures/vdisk/ntfs-efs.img`, made by
//! `ntfs_tree.py efs` with `efs_make.py` and checked with ntfs-3g's
//! `ntfsdecrypt`, see the fixtures README) browsed through `ArchiveVfs`:
//! listed with their sizes; read once a certificate of a user (or recovery
//! agent) the file is encrypted for is loaded, byte for byte; without one
//! their reads fail and say who they are encrypted for; forgetting the
//! passwords forgets the certificates. Copying them out asks for a
//! certificate (`JobQuestion::Certificate`), or skips them.

#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::vdisk::crypt::efs::CertificateError;
use lcmd_core::{
    Answer, BasicPlatform, CancelToken, Copy, JobEvent, JobManager, JobQuestion, JobState,
    Location, Outcome, Vfs, VfsError, VfsRegistry,
};
use sha2::Digest as _;

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn image(dir: &Path) -> Location {
    let path = dir.join("ntfs-efs.img");
    std::fs::write(&path, fixtures::vdisk("ntfs-efs.img")).unwrap();
    Location::local(&path)
}

fn read(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, VfsError> {
    let mut out = Vec::new();
    vfs.open_read(location)?
        .read_to_end(&mut out)
        .map_err(|error| VfsError::from_io(location, error))?;
    Ok(out)
}

fn sha256(data: &[u8]) -> String {
    sha2::Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The files of the fixture and the SHA-256 of their data.
fn digests() -> Vec<(&'static str, &'static str)> {
    include_str!("../../lcmd-formats/tests/fixtures/vdisk/ntfs-efs.sha256")
        .lines()
        .filter_map(|line| line.split_once("  "))
        .map(|(digest, path)| (path, digest))
        .filter(|(path, _)| !path.contains(':'))
        .collect()
}

fn load(vfs: &ArchiveVfs, name: &str, password: &str) -> Result<usize, CertificateError> {
    vfs.load_certificate(
        &fixtures::vdisk(&format!("efs-{name}.pfx")),
        password,
        &CancelToken::default(),
    )
}

/// The users a certificate error names.
fn needed(result: Result<Vec<u8>, VfsError>) -> Vec<String> {
    let error = result.expect_err("needs a certificate");
    error
        .certificate()
        .unwrap_or_else(|| panic!("not a certificate error: {error}"))
        .users
        .clone()
}

#[test]
fn encrypted_files_read_with_a_loaded_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let container = image(dir.path());
    let vfs = ArchiveVfs::default();
    let file = |path: &str| at(&container, path);
    // Listed with their sizes, encrypted or not.
    let mut listed = Vec::new();
    vfs.read_dir(&file("Secret"), &CancelToken::default(), &mut |chunk| {
        listed.extend(chunk);
    })
    .unwrap();
    let aes = listed
        .iter()
        .find(|entry| entry.name.to_string_lossy() == "aes.txt")
        .unwrap();
    assert_eq!(aes.size, Some(9000));
    // Without a certificate: who it is for.
    assert_eq!(needed(read(&vfs, &file("Secret/aes.txt"))), ["lcmd user"]);
    let error = read(&vfs, &file("Secret/aes.txt")).unwrap_err();
    assert!(error.to_string().contains("lcmd user"), "{error}");
    assert_eq!(read(&vfs, &file("plain.txt")).unwrap(), b"not encrypted\n");
    // Wrong passwords load nothing.
    assert_eq!(
        load(&vfs, "user", "wrong").unwrap_err(),
        CertificateError::WrongPassword
    );
    assert!(vfs.certificates().is_empty());
    // The listing made before reads with the certificate loaded after.
    assert_eq!(load(&vfs, "user", "Zażółć user").unwrap(), 1);
    assert_eq!(load(&vfs, "recovery", "recovery password").unwrap(), 1);
    assert_eq!(load(&vfs, "stranger", "stranger password").unwrap(), 1);
    for (path, digest) in digests() {
        let result = read(&vfs, &file(path));
        if path == "Secret/damaged.txt" {
            let error = result.unwrap_err();
            assert!(error.certificate().is_none(), "{error}");
            assert!(error.to_string().contains("damaged"), "{error}");
            continue;
        }
        assert_eq!(sha256(&result.unwrap()), digest, "{path}");
    }
    // Forgotten with the passwords.
    vfs.forget_passwords();
    assert!(vfs.certificates().is_empty());
    assert_eq!(needed(read(&vfs, &file("Secret/desx.txt"))), ["lcmd user"]);
}

/// Copies `sources` (members of the image) into `target`, answering the
/// certificate questions by loading `answers` in turn (`None`: skip), and
/// returns the questions' users and the outcome.
fn copy(
    sources: Vec<Location>,
    target: &Path,
    answers: &[Option<(&str, &str)>],
) -> (Vec<Vec<String>>, Outcome) {
    let registry = Arc::new(VfsRegistry::default());
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(sources, Location::local(target)));
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Certificate { users, .. },
                reply,
                ..
            } => {
                let answer = match answers.get(asked.len()) {
                    Some(Some((name, password))) => {
                        load(&registry.archives(), name, password).unwrap();
                        Answer::Retry
                    }
                    Some(None) => Answer::Skip,
                    None => Answer::Abort,
                };
                asked.push(users);
                let _ = reply.send(answer);
            }
            JobEvent::Question { question, .. } => panic!("unexpected question {question:?}"),
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return (asked, outcome),
            _ => {}
        }
    }
}

#[test]
fn copying_encrypted_files_asks_for_a_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let container = image(dir.path());
    let target = dir.path().join("out");
    std::fs::create_dir(&target).unwrap();
    let sources = ["Secret/aes.txt", "Secret/desx.txt", "Secret/stranger.txt"]
        .iter()
        .map(|path| at(&container, path))
        .collect();
    let (asked, outcome) = copy(sources, &target, &[Some(("user", "Zażółć user")), None]);
    assert_eq!(asked, [vec!["lcmd user"], vec!["lcmd stranger"]]);
    // The skipped file is reported with the reason.
    let Outcome::Partial { errors, .. } = &outcome else {
        panic!("expected a partial outcome, got {outcome:?}");
    };
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].message.contains("lcmd stranger"), "{errors:?}");
    let written = |name: &str| sha256(&std::fs::read(target.join(name)).unwrap());
    let digest = |path: &str| {
        digests()
            .into_iter()
            .find(|(file, _)| *file == path)
            .unwrap()
            .1
    };
    assert_eq!(written("aes.txt"), digest("Secret/aes.txt"));
    assert_eq!(written("desx.txt"), digest("Secret/desx.txt"));
    assert!(!target.join("stranger.txt").exists());
    // A folder: cancelled at the question, nothing more is copied.
    let folder = dir.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    let (asked, outcome) = copy(vec![at(&container, "Secret")], &folder, &[]);
    assert_eq!(asked.len(), 1);
    assert_eq!(outcome, Outcome::Cancelled);
    let copied: Vec<PathBuf> = walk(&folder);
    assert!(
        copied.iter().all(|path| !path.ends_with("aes.txt")),
        "{copied:?}"
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        }
        out.push(path);
    }
    out
}
