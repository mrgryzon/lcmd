//! What the helper gives away, and to whom: only what it made itself.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use super::created::Created;
use super::protocol::{Given, Owner, WireError};

fn place(path: &Path) -> super::place::Place {
    super::place::Trust::new().place(path, false).unwrap()
}

fn myself() -> Given {
    Given::Owner(Owner {
        uid: nix::unistd::geteuid().as_raw(),
        gid: nix::unistd::getegid().as_raw(),
    })
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn refused(result: &Result<Option<super::protocol::WireIoError>, WireError>) -> bool {
    matches!(result, Err(WireError::Invalid(_)))
}

/// A file of the helper's: `source` is the file it is a copy of.
fn made(created: &Created, path: &Path, source: Option<&Path>) {
    let file = std::fs::File::create_new(path).unwrap();
    let source = source.map(|source| source.metadata().unwrap());
    created.note_file(&file, source.as_ref());
}

#[test]
fn only_what_the_helper_made_changes_its_owner() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    let created = Created::default();
    std::fs::write(at("theirs"), "theirs").unwrap();
    std::fs::create_dir(at("folder")).unwrap();
    for name in ["theirs", "folder"] {
        assert!(
            refused(&created.give(&place(&at(name)), myself(), Some(0o777))),
            "{name}"
        );
    }
    assert_ne!(mode(&at("theirs")), 0o777);

    made(&created, &at("copy"), None);
    assert!(
        created
            .give(&place(&at("copy")), myself(), Some(0o640))
            .unwrap()
            .is_none()
    );
    assert_eq!(mode(&at("copy")), 0o640);
    std::fs::create_dir(at("new")).unwrap();
    created.note_folder(&at("new"));
    std::fs::write(at("new/in"), "").unwrap();
    // Also a second time, after the folder was copied again.
    for bits in [0o2750, 0o1700] {
        assert!(
            created
                .give(&place(&at("new")), myself(), Some(bits))
                .unwrap()
                .is_none()
        );
        assert_eq!(mode(&at("new")), bits);
    }
    std::os::unix::fs::symlink("theirs", at("link")).unwrap();
    created.note_link(&at("link"));
    assert!(
        created
            .give(&place(&at("link")), myself(), Some(0o777))
            .unwrap()
            .is_none()
    );
    assert_ne!(mode(&at("theirs")), 0o777);
}

/// What takes the place of a copy, and how.
type Swap<'a> = (&'a str, &'a dyn Fn(&Path));

/// Whoever may write to the folder can put something else under the name.
#[test]
fn what_took_the_place_of_a_copy_keeps_its_owner_and_mode() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    let created = Created::default();
    std::fs::write(at("secret"), "secret").unwrap();
    std::fs::set_permissions(at("secret"), std::fs::Permissions::from_mode(0o600)).unwrap();

    let secret = at("secret");
    let swaps: [Swap<'_>; 3] = [
        ("link", &|path| {
            std::os::unix::fs::symlink(&secret, path).unwrap();
        }),
        ("hard link", &|path| {
            std::fs::hard_link(&secret, path).unwrap();
        }),
        ("file", &|path| std::fs::write(path, "other").unwrap()),
    ];
    for (name, swap) in swaps {
        made(&created, &at("copy"), None);
        std::fs::rename(at("copy"), at("aside")).unwrap();
        swap(&at("copy"));
        assert!(
            refused(&created.give(&place(&at("copy")), myself(), Some(0o666))),
            "{name}"
        );
        assert_eq!(mode(&secret), 0o600, "{name}");
        // The copy itself is still known, wherever it is.
        assert!(
            created
                .give(&place(&at("aside")), myself(), None)
                .unwrap()
                .is_none()
        );
        for name in ["copy", "aside"] {
            std::fs::remove_file(at(name)).unwrap();
        }
    }

    // A folder that something was put into before the helper looked at it.
    std::fs::create_dir(at("full")).unwrap();
    std::fs::write(at("full/in"), "").unwrap();
    created.note_folder(&at("full"));
    assert!(refused(&created.give(&place(&at("full")), myself(), None)));
    std::os::unix::fs::symlink("full", at("to folder")).unwrap();
    created.note_folder(&at("to folder"));
    assert!(refused(&created.give(
        &place(&at("to folder")),
        myself(),
        None
    )));
}

#[test]
fn a_file_never_runs_as_an_owner_the_original_did_not_have() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    let created = Created::default();
    std::fs::write(at("tool"), "").unwrap();
    let bits = |bits| {
        std::fs::set_permissions(at("tool"), std::fs::Permissions::from_mode(bits)).unwrap();
    };
    // The mode lcmd saw is not that of the file the helper copied.
    bits(0o755);
    made(&created, &at("swapped"), Some(&at("tool")));
    bits(0o6755);
    made(&created, &at("same"), Some(&at("tool")));
    made(&created, &at("other"), Some(Path::new("/etc/passwd")));
    made(&created, &at("streamed"), None);
    for (name, expected) in [
        ("swapped", 0o755),
        ("same", 0o6755),
        ("other", 0o755),
        ("streamed", 0o755),
    ] {
        assert!(
            created
                .give(&place(&at(name)), myself(), Some(0o6755))
                .unwrap()
                .is_none()
        );
        assert_eq!(mode(&at(name)), expected, "{name}");
    }
    made(&created, &at("mine"), Some(&at("tool")));
    assert!(
        created
            .give(&place(&at("mine")), Given::OfSource, Some(0o600))
            .unwrap()
            .is_none()
    );
    assert_eq!(mode(&at("mine")), 0o600);
}

#[test]
fn owners_that_are_none_are_refused_and_a_refusal_keeps_the_permissions() {
    let root = tempfile::tempdir().unwrap();
    let copy = root.path().join("copy");
    let created = Created::default();
    made(&created, &copy, None);
    for (uid, gid) in [(u32::MAX, 0), (0, u32::MAX)] {
        let owner = Given::Owner(Owner { uid, gid });
        assert!(refused(&created.give(&place(&copy), owner, None)));
    }
    assert!(refused(&created.give(&place(&copy), Given::OfSource, None)));
    // A test never runs as root: the system refuses root as the owner.
    let root_user = Given::Owner(Owner { uid: 0, gid: 0 });
    assert!(
        created
            .give(&place(&copy), root_user, Some(0o600))
            .unwrap()
            .is_some()
    );
    assert_eq!(mode(&copy), 0o600);
    // It may still be given to another one.
    assert!(
        created
            .give(&place(&copy), myself(), None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_set_group_id_bit_is_not_given_to_another_user() {
    const ROOT: u32 = 0;
    let bits = |owner, source| super::created::without_foreign_ids(0o6755, owner, source, ROOT);
    // Their own rights are theirs, those of the group are not.
    assert_eq!(bits((1500, 5), Some((1500, 5, 0o106_755))), 0o4755);
    assert_eq!(bits((ROOT, 5), Some((ROOT, 5, 0o106_755))), 0o6755);
    assert_eq!(bits((ROOT, 5), Some((1500, 5, 0o106_755))), 0o2755);
    assert_eq!(bits((ROOT, 5), Some((ROOT, 6, 0o106_755))), 0o4755);
    assert_eq!(bits((ROOT, 5), None), 0o755);
}

/// NFS with `root_squash` stores what root writes for nobody.
#[test]
fn what_a_server_stores_for_somebody_else_is_still_the_helpers_own() {
    use super::created::is_own;
    const NOBODY: u32 = 65_534;
    assert!(is_own((1, 0), 0, || panic!("nothing to find out")));
    assert!(is_own((1, NOBODY), 0, || Some((1, NOBODY))));
    // Somebody else's: on a file system that keeps root's files root's, of a
    // third user, on another file system, or where nothing can be found out.
    assert!(!is_own((1, NOBODY), 0, || Some((1, 0))));
    assert!(!is_own((1, 1500), 0, || Some((1, NOBODY))));
    assert!(!is_own((1, NOBODY), 0, || Some((2, NOBODY))));
    assert!(!is_own((1, NOBODY), 0, || None));
}
