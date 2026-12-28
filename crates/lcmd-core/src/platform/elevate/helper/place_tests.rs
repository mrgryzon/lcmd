//! Where the helper works when somebody puts links in its way. Tests cannot act
//! as two users, so the user is trusted ([`Trust::new`]) or is taken for a
//! stranger ([`Trust::nobody`]).

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use super::HelperError;
use super::place::Trust;
use super::protocol::{WireError, WireIoError};
use super::server::Tuning;
use super::tests::Running;
use crate::perms::{
    AttributeFailure, AttributeStep, BitChange, NativeChange, PermissionChange, Recursion,
};
use crate::{CancelToken, Location, Vfs as _, VfsError};

fn write(trust: &Trust, path: &Path) -> Result<(), WireError> {
    let place = trust.place(path, false)?;
    fs::write(place.path(), "new").unwrap();
    Ok(())
}

fn is_foreign(result: Result<(), WireError>, link: &Path) -> bool {
    matches!(result, Err(WireError::ForeignLink(found)) if Path::new(&found) == link)
}

#[test]
fn a_folder_that_was_opened_stays_the_one_that_is_written_into() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    fs::create_dir(at("folder")).unwrap();
    fs::create_dir(at("elsewhere")).unwrap();
    let place = Trust::nobody().place(&at("folder/file"), false).unwrap();
    fs::rename(at("folder"), at("moved")).unwrap();
    symlink(at("elsewhere"), at("folder")).unwrap();
    fs::write(place.path(), "new").unwrap();
    assert!(at("moved/file").exists());
    assert!(!at("elsewhere/file").exists());
}

#[test]
fn a_link_of_another_user_leads_only_to_what_is_theirs() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    fs::create_dir(at("mine")).unwrap();
    symlink("mine", at("own")).unwrap();
    symlink("/etc", at("out")).unwrap();
    symlink("out", at("twice")).unwrap();
    symlink("../../../../../../../../etc", at("mine/up")).unwrap();
    let stranger = Trust::nobody();
    write(&stranger, &at("own/file")).unwrap();
    assert!(at("mine/file").exists());
    // Root's folder: refused before anything is written, also half way.
    assert!(is_foreign(write(&stranger, &at("out/x")), &at("out")));
    assert!(is_foreign(write(&stranger, &at("twice/x")), &at("out")));
    assert!(is_foreign(
        write(&stranger, &at("own/up/ssl/x")),
        &at("own/up")
    ));
    // Folders that are missing are not made through it either.
    let made = stranger.place(&at("out/t657/x"), true).map(drop);
    assert!(is_foreign(made, &at("out")));
    // Nor where a link leads to nothing yet, whoever it belongs to.
    symlink(at("absent"), at("dangling")).unwrap();
    for trust in [Trust::nobody(), Trust::new()] {
        assert!(trust.place(&at("dangling/x"), true).is_err());
        assert!(!at("absent").exists());
    }
    // Links of one's own and of root's lead anywhere.
    assert!(Trust::new().place(&at("twice/x"), false).is_ok());
}

#[test]
fn a_file_is_written_through_links_of_ones_own_only() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    fs::write(at("file"), "").unwrap();
    symlink("file", at("link")).unwrap();
    symlink("loop", at("loop")).unwrap();
    let place = Trust::new().file(&at("link")).unwrap();
    assert!(!place.path().is_symlink());
    assert!(is_foreign(
        Trust::nobody().file(&at("link")).map(drop),
        &at("link")
    ));
    assert!(matches!(
        Trust::new().file(&at("loop")).map(drop),
        Err(WireError::Io { .. })
    ));
}

#[test]
fn a_file_swapped_for_a_link_is_not_copied_from_elsewhere() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    fs::write(at("file"), "mine").unwrap();
    symlink("file", at("own")).unwrap();
    symlink("/etc/profile", at("out")).unwrap();
    symlink("/etc", at("folder")).unwrap();
    let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata(at("out")).unwrap());
    assert_eq!(owner, 0, "the test needs a file of root's");
    let stranger = Trust::nobody();
    for name in ["file", "own"] {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut stranger.source(&at(name)).unwrap(), &mut text).unwrap();
        assert_eq!(text, "mine", "{name}");
    }
    assert!(is_foreign(
        stranger.source(&at("out")).map(drop),
        &at("out")
    ));
    assert!(is_foreign(
        stranger.source(&at("folder/profile")).map(drop),
        &at("folder")
    ));
    assert!(Trust::new().source(&at("out")).is_ok());
}

#[test]
fn folders_that_are_missing_are_made_and_errors_name_the_path_of_lcmd() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    let trust = Trust::new();
    let gone = trust.place(&at("a/b/c"), false).map(drop).unwrap_err();
    assert_eq!(gone, WireError::NotFound(at("a/b/c").display().to_string()));
    let place = trust.place(&at("a/b/c"), true).unwrap();
    assert!(at("a/b").is_dir());
    assert!(!at("a/b/c").exists());

    let used = place.path().display().to_string();
    assert_ne!(used, at("a/b/c").display().to_string());
    let error = WireIoError::new(&std::io::Error::from_raw_os_error(5));
    let shown = |name: &str| at("a/b").join(name).display().to_string();
    assert_eq!(
        place.named(WireError::Io {
            location: format!("{used}/d"),
            error: error.clone(),
        }),
        WireError::Io {
            location: shown("c/d"),
            error,
        }
    );
    // A file in the way, and the root folder.
    fs::write(at("file"), "").unwrap();
    assert!(matches!(
        trust.place(&at("file/x"), false).map(drop),
        Err(WireError::Io { .. })
    ));
    assert_eq!(
        trust.place(Path::new("/"), false).unwrap().path(),
        Path::new("/")
    );
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

/// Closes `paths` and everything in them to others, calling `progress` for each.
fn close(
    trust: &Trust,
    paths: &[PathBuf],
    mut progress: impl FnMut(&Path),
) -> Vec<AttributeFailure> {
    let change = PermissionChange {
        mode: BitChange::exactly(0o700, 0o7777),
        modified: Some(UNIX_EPOCH + Duration::from_secs(5)),
        ..PermissionChange::default()
    };
    let change = NativeChange {
        files: &change,
        folders: &change,
        recursion: Recursion::All,
    };
    trust.change(paths, &change, &CancelToken::default(), &mut progress)
}

#[test]
fn permissions_are_not_changed_through_a_link_of_another_user() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    fs::create_dir_all(at("mine/in")).unwrap();
    fs::write(at("mine/in/file"), "").unwrap();
    symlink("mine", at("own")).unwrap();
    symlink("/etc", at("out")).unwrap();
    symlink("/etc", at("mine/in/out")).unwrap();
    let stranger = Trust::nobody();
    let paths = [at("out/profile"), at("out/ssl"), at("own/in")];
    let mut done = Vec::new();
    let failures = close(&stranger, &paths, |path| done.push(path.to_owned()));
    // The items by the names lcmd gave them, the message with the link.
    for (failure, path) in failures.iter().zip(&paths) {
        assert_eq!(&failure.path, path);
        assert_eq!(failure.step, AttributeStep::ForeignLink);
        let link = HelperError::ForeignLink(at("out").display().to_string());
        assert_eq!(failure.message(), link.to_string());
    }
    assert_eq!(failures.len(), 2, "{failures:?}");
    for name in ["own/in", "own/in/file"] {
        assert!(done.contains(&at(name)), "{done:?}");
        assert_eq!(mode(&at(name)), 0o700, "{name}");
        assert_eq!(fs::metadata(at(name)).unwrap().mtime(), 5, "{name}");
    }
    // A link in the tree is changed itself, not followed.
    assert!(done.contains(&at("own/in/out")));
    assert_eq!(done.len(), 5, "{done:?}");
    assert_eq!(fs::symlink_metadata(at("mine/in/out")).unwrap().mtime(), 5);

    let count = |paths: &[PathBuf]| {
        let cancel = CancelToken::default();
        stranger.count(paths, Recursion::All, &cancel).unwrap()
    };
    // What will be reported counts as one, whatever is there.
    assert_eq!(count(&paths), 5);
}

#[test]
fn a_folder_swapped_during_a_permission_change_leads_nowhere_else() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    for folder in ["work", "elsewhere"] {
        for name in ["one", "two"] {
            fs::create_dir_all(at(folder).join(name)).unwrap();
            fs::write(at(folder).join(name).join("file"), "").unwrap();
            fs::set_permissions(at(folder).join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let mut swapped = false;
    let paths = [at("work/one"), at("work/two")];
    let failures = close(&Trust::nobody(), &paths, |_| {
        if !swapped {
            swapped = true;
            fs::rename(at("work"), at("moved")).unwrap();
            symlink(at("elsewhere"), at("work")).unwrap();
        }
    });
    assert!(failures.is_empty(), "{failures:?}");
    for name in ["one", "two"] {
        assert_eq!(mode(&at("moved").join(name)), 0o700, "{name}");
        assert_eq!(mode(&at("moved").join(name).join("file")), 0o700, "{name}");
        assert_eq!(mode(&at("elsewhere").join(name)), 0o755, "{name}");
    }
}

#[test]
fn a_file_with_a_name_from_another_user_is_left_alone() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    // Everybody may put names into it, as into /tmp.
    fs::create_dir(at("shared")).unwrap();
    fs::set_permissions(at("shared"), fs::Permissions::from_mode(0o1777)).unwrap();
    fs::write(at("file"), "text").unwrap();
    fs::set_permissions(at("file"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::hard_link(at("file"), at("shared/name")).unwrap();
    fs::write(at("shared/single"), "").unwrap();
    symlink("name", at("shared/link")).unwrap();

    let open = Trust::new().with_protected_hard_links(false);
    let failures = close(&open, &[at("shared/name"), at("shared/single")], |_| {});
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].step, AttributeStep::ForeignHardLink);
    assert_eq!(mode(&at("shared/single")), 0o700);
    let refused = |result: Result<(), WireError>| {
        let name = at("shared/name").display().to_string();
        assert_eq!(result, Err(WireError::ForeignHardLink(name)));
    };
    refused(open.source(&at("shared/name")).map(drop));
    refused(open.source(&at("shared/link")).map(drop).map_err(|error| {
        // By the name the link has.
        assert_eq!(
            error,
            WireError::ForeignHardLink(at("shared/name").display().to_string())
        );
        error
    }));
    let place = open.place(&at("shared/name"), false).unwrap();
    refused(open.set_attributes(&place, Some(0o600), None));
    assert_eq!(mode(&at("file")), 0o644);

    // Where nobody else can have made the name, or Linux keeps them from it.
    assert!(open.source(&at("file")).is_ok());
    let protected = Trust::new().with_protected_hard_links(true);
    assert!(protected.source(&at("shared/name")).is_ok());
    let place = protected.place(&at("shared/name"), false).unwrap();
    protected.set_attributes(&place, Some(0o600), None).unwrap();
    assert_eq!(mode(&at("file")), 0o600);
}

#[test]
fn a_pipe_is_refused_instead_of_waited_for() {
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    let root = tempfile::tempdir().unwrap();
    let pipe = root.path().join("pipe");
    mknodat(CWD, &pipe, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    let refused = Trust::new().source(&pipe).map(drop);
    assert!(matches!(refused, Err(WireError::Io { .. })), "{refused:?}");
}

#[test]
fn every_request_refuses_a_link_of_another_user() {
    fn foreign<T: std::fmt::Debug>(result: &Result<T, VfsError>, link: &Path) {
        let refused = matches!(
            result,
            Err(VfsError::Helper(HelperError::ForeignLink(found))) if Path::new(found) == link
        );
        assert!(refused, "{result:?}");
    }
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    let place = |name: &str| Location::local(at(name));
    fs::create_dir_all(at("mine/in")).unwrap();
    fs::write(at("mine/file"), "text").unwrap();
    symlink("mine", at("own")).unwrap();
    symlink("/etc", at("out")).unwrap();
    symlink("/etc/profile", at("file")).unwrap();
    let vfs = Running::start(Tuning {
        trust_nobody: true,
        ..Tuning::default()
    })
    .vfs;
    let cancel = CancelToken::default();
    let list = |name: &str| {
        let mut names = Vec::new();
        vfs.read_dir(&place(name), &cancel, &mut |entries| {
            names.extend(entries.into_iter().map(|entry| entry.location));
        })
        .map(|()| {
            names.sort_by_key(ToString::to_string);
            names
        })
    };
    let read = |name: &str| {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut vfs.open_read(&place(name))?, &mut text).unwrap();
        Ok::<_, VfsError>(text)
    };

    foreign(&list("out"), &at("out"));
    foreign(&list("out/ssl"), &at("out"));
    foreign(&vfs.stat(&place("out/profile")), &at("out"));
    foreign(&read("out/profile"), &at("out"));
    foreign(&read("file"), &at("file"));
    let copied = vfs.copy_file(&place("out/profile"), &place("copy"), &cancel);
    foreign(&copied, &at("out"));
    foreign(
        &vfs.set_permissions(&place("out/profile"), 0o600),
        &at("out"),
    );
    let modified = vfs.set_modified(&place("out/profile"), UNIX_EPOCH);
    foreign(&modified, &at("out"));
    foreign(&vfs.remove(&place("out/t669"), false), &at("out"));

    // The link itself can be looked at, and what is that user's is reached.
    let link = vfs.stat(&place("out")).unwrap();
    assert!(link.is_link());
    assert_eq!(
        (link.name.to_str(), link.location),
        (Some("out"), place("out"))
    );
    assert_eq!(list("own").unwrap(), [place("own/file"), place("own/in")]);
    assert_eq!(read("own/file").unwrap(), "text");
    // A path through `..`, which has no name of its own.
    assert_eq!(list("mine/in/..").unwrap().len(), 2);
    foreign(&list("out/ssl/.."), &at("out"));
    assert!(!vfs.stat(&place("mine/in/..")).unwrap().is_link());
    // A slash at the end names a folder, also the one a link leads to.
    assert!(vfs.stat(&place("mine/file/")).is_err());
    assert!(read("mine/file/").is_err());
    let folder = vfs.stat(&place("own/")).unwrap();
    assert!(folder.is_dir() && folder.name == "own", "{folder:?}");
    foreign(&vfs.stat(&place("out/")), &at("out"));
    // Errors name the path lcmd gave.
    for (name, result) in [
        ("own/file", list("own/file").map(drop)),
        ("own/gone", list("own/gone").map(drop)),
        ("own/gone", vfs.stat(&place("own/gone")).map(drop)),
        ("own/gone", read("own/gone").map(drop)),
    ] {
        let message = result.unwrap_err().to_string();
        assert!(message.contains(at(name).to_str().unwrap()), "{message}");
        assert!(!message.contains("/proc/"), "{message}");
    }
}

#[test]
fn a_file_system_is_not_described_through_a_link_of_another_user() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    symlink("/proc", at("out")).unwrap();
    let stranger = Trust::nobody();
    assert!(is_foreign(
        stranger.target(&at("out")).map(drop),
        &at("out")
    ));
    let vfs = Running::start(Tuning::default()).vfs;
    // As before for one's own, and for what is not there yet.
    assert!(vfs.info(&Location::local(at("out"))).label.contains("proc"));
    let folder = vfs.info(&Location::local(root.path()));
    let missing = vfs.info(&Location::local(at("gone/x")));
    assert_eq!(missing.label, folder.label);
    assert_eq!(missing.caps, folder.caps);
}
