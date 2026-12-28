//! ext4 folders encrypted as fscrypt encrypts them (`fixtures/vdisk/ext-fscrypt.img`,
//! made by `fscrypt_make.py`, see its README) browsed through `ArchiveVfs`:
//! folders whose key a passphrase protector of the `fscrypt` tool holds ask
//! for their password when entered (inside the partition folder, itself
//! deferred), refuse wrong ones, then list and read like the source tree;
//! folders without a usable key list their no-key names and refuse reads
//! with the reason; forgetting the passwords locks them again.

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::Read;
use std::path::Path;

use lcmd_formats::archive::ArchiveVfs;
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::secret::Password;
use lcmd_vfs::{CancelToken, EntryKind, Location, Vfs, VfsError};

const PARTITION: &str = "linux – ext4 – 2 MiB";
const LONG: &str = "a-long-name-that-takes-several-aes-blocks-when-encrypted.txt";

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    let mut names: Vec<String> = all
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn read(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, VfsError> {
    let mut out = Vec::new();
    vfs.open_read(location)?
        .read_to_end(&mut out)
        .map_err(|error| VfsError::from_io(location, error))?;
    Ok(out)
}

fn password_problem<T: std::fmt::Debug>(result: Result<T, VfsError>) -> (Location, bool) {
    let error = result.unwrap_err();
    let problem = error
        .password()
        .unwrap_or_else(|| panic!("not a password error: {error}"));
    (problem.archive.clone(), problem.wrong)
}

fn check(vfs: &ArchiveVfs, location: &Location, password: &str) -> Result<(), VfsError> {
    vfs.check_password(location, &Password::new(password), &CancelToken::default())
}

fn path_of(location: &Location) -> std::path::PathBuf {
    let Location::Local(path) = location else {
        unreachable!()
    };
    path.clone()
}

fn image(dir: &Path) -> Location {
    let path = dir.join("ext-fscrypt.img");
    std::fs::write(&path, fixtures::vdisk("ext-fscrypt.img")).unwrap();
    Location::local(&path)
}

fn big() -> Vec<u8> {
    (0..2100_u32)
        .map(|i| u8::try_from(i * 7 % 251).unwrap())
        .collect()
}

/// The unlocked folder `folder` holds the source tree of `name`.
fn assert_folder(vfs: &ArchiveVfs, folder: &Location, name: &str) {
    let inside = |path: &str| {
        let Location::Archive { container, inner } = folder else {
            unreachable!()
        };
        at(container, &format!("{}/{path}", inner.0.display()))
    };
    assert_eq!(
        names(vfs, folder).unwrap(),
        [
            LONG,
            "big.bin",
            "exactly-16-bytes",
            "link",
            "nested",
            "readme.txt"
        ]
    );
    assert_eq!(
        read(vfs, &inside("readme.txt")).unwrap(),
        format!("secret {name}\n").as_bytes()
    );
    assert_eq!(read(vfs, &inside("big.bin")).unwrap(), big());
    assert_eq!(read(vfs, &inside("nested/deep.txt")).unwrap(), b"deep\n");
    let link = vfs.stat(&inside("link")).unwrap();
    assert!(
        matches!(&link.kind, EntryKind::Symlink { target, .. } if target == Path::new("readme.txt")),
        "{:?}",
        link.kind
    );
    // The link reads as the file it leads to, in the encrypted folder.
    assert_eq!(
        read(vfs, &inside("link")).unwrap(),
        format!("secret {name}\n").as_bytes()
    );
    // Its members count as encrypted (nothing of them is cached on disk).
    assert!(vfs.is_encrypted_member(&inside("readme.txt")));
}

#[test]
fn encrypted_folders_ask_for_their_passphrase_and_then_open() {
    let dir = tempfile::tempdir().unwrap();
    let container = image(dir.path());
    let vfs = ArchiveVfs::default();
    let partition = at(&container, PARTITION);
    assert_eq!(
        names(&vfs, &partition).unwrap(),
        [
            ".fscrypt",
            "adiantum",
            "lblk32",
            "lblk64",
            "lost+found",
            "nokey",
            "plain.txt",
            "v1",
            "v2"
        ]
    );
    for (name, password) in [
        ("v1", "correct horse"),
        ("v2", "correct horse"),
        ("lblk64", "login secret"),
        ("lblk32", "correct horse"),
    ] {
        let folder = at(&container, &format!("{PARTITION}/{name}"));
        // The folder itself is listed (it is a plain folder's entry).
        assert!(vfs.stat(&folder).unwrap().is_dir());
        // Entering it asks for its password, named by the folder.
        assert_eq!(
            password_problem(names(&vfs, &folder)),
            (folder.clone(), false)
        );
        assert_eq!(
            password_problem(read(
                &vfs,
                &at(&container, &format!("{PARTITION}/{name}/readme.txt"))
            )),
            (folder.clone(), false)
        );
        // A wrong one is refused and asks again.
        assert_eq!(
            password_problem(check(&vfs, &folder, "wrong")),
            (folder.clone(), true)
        );
        assert_eq!(
            password_problem(names(&vfs, &folder)),
            (folder.clone(), false)
        );
        check(&vfs, &folder, password).unwrap();
        assert_folder(&vfs, &folder, name);
    }
    // ext stays read-only, inside the unlocked folders too.
    let before = std::fs::read(path_of(&container)).unwrap();
    let v2 = at(&container, &format!("{PARTITION}/v2"));
    assert!(
        vfs.create_dir(&at(&container, &format!("{PARTITION}/v2/new")))
            .is_err()
    );
    assert!(
        vfs.remove(
            &at(&container, &format!("{PARTITION}/v2/readme.txt")),
            false
        )
        .is_err()
    );
    assert_eq!(std::fs::read(path_of(&container)).unwrap(), before);
    assert_folder(&vfs, &v2, "v2");
    // Forgetting the passwords locks them again.
    vfs.forget_passwords();
    let folder = at(&container, &format!("{PARTITION}/v2"));
    assert_eq!(
        password_problem(names(&vfs, &folder)),
        (folder.clone(), false)
    );
    assert_eq!(names(&vfs, &partition).unwrap().len(), 9);
}

#[test]
fn folders_without_a_usable_key_list_no_key_names() {
    let dir = tempfile::tempdir().unwrap();
    let container = image(dir.path());
    let vfs = ArchiveVfs::default();
    let nokey = at(&container, &format!("{PARTITION}/nokey"));
    let listed = names(&vfs, &nokey).unwrap();
    assert_eq!(listed.len(), 4);
    // The folder has one block: Linux puts its folder hash (the volume's
    // seed and hash) before the ciphertext, not zeros.
    assert!(
        listed.iter().all(|name| !name.starts_with("AAAAAAAAAA")
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')),
        "{listed:?}"
    );
    let file = listed
        .iter()
        .map(|name| at(&container, &format!("{PARTITION}/nokey/{name}")))
        .find(|location| vfs.stat(location).unwrap().size == Some(13))
        .unwrap();
    let error = read(&vfs, &file).unwrap_err().to_string();
    assert!(error.contains("no fscrypt metadata"), "{error}");
    let adiantum = at(&container, &format!("{PARTITION}/adiantum"));
    let file = names(&vfs, &adiantum)
        .unwrap()
        .into_iter()
        .map(|name| at(&container, &format!("{PARTITION}/adiantum/{name}")))
        .find(|location| vfs.stat(location).unwrap().size == Some(16))
        .unwrap();
    let error = read(&vfs, &file).unwrap_err().to_string();
    assert!(error.contains("Adiantum"), "{error}");
}
