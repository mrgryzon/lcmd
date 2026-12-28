//! The FTP client against vsftpd and `ProFTPD` in their default strictness
//! (data connections must resume the TLS session): the shared VFS conformance
//! suite, many transfers in a row, odd names, times, links, and jobs.

#![cfg(unix)]

mod common;
#[allow(unused_macros, unused_imports)]
#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod support;

use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::{Duration, UNIX_EPOCH};

use common::real::{Kind, Protection, Real};
use common::{
    Scripted, TempFolder, connect, login, names, options, pattern, read, registry, remote, run_job,
    write,
};
use lcmd_core::jobs::Outcome;
use lcmd_core::{
    CancelToken, ConflictPolicy, Copy, CopyOptions, EntryKind, Location, Vfs, VfsError,
};
use lcmd_ftp::{FtpVfs, Login};

const KINDS: [Kind; 2] = [Kind::Vsftpd, Kind::ProFtpd];

/// A running server, a client that is logged in, and the address of the folder
/// it starts in.
fn connected(kind: Kind, protection: Protection) -> Option<(Real, FtpVfs, String)> {
    let server = Real::start(kind, protection)?;
    let vfs = FtpVfs::with_roots(options(), vec![server.certificate.der.clone()]).unwrap();
    let uri = server.uri(if protection == Protection::None {
        "ftp"
    } else {
        "ftps"
    });
    let login = match kind {
        Kind::Vsftpd => Login::default(),
        Kind::ProFtpd => login("tester", "secret"),
    };
    let quiet = Scripted::new(Vec::new());
    let connected = connect(&vfs, &format!("{uri}/"), login, &quiet)
        .unwrap_or_else(|error| panic!("{kind:?}: {error}\n{}", server.output()));
    assert_eq!(connected.encrypted, protection != Protection::None);
    assert_eq!(connected.home, Some(uri.clone()));
    Some((server, vfs, uri))
}

fn everywhere(test: impl Fn(&Real, &FtpVfs, &str)) {
    for kind in KINDS {
        for protection in [Protection::None, Protection::Tls, Protection::Tls13] {
            if let Some((server, vfs, uri)) = connected(kind, protection) {
                println!("{kind:?} {protection:?}");
                test(&server, &vfs, &uri);
            }
        }
    }
}

struct Folder(String);

impl support::Root for Folder {
    fn location(&self, name: &str) -> Location {
        remote(format!("{}/{name}", self.0))
    }

    fn root_location(&self) -> Location {
        remote(self.0.clone())
    }
}

fn conformance(test: fn(&dyn Vfs, &dyn support::Root)) {
    everywhere(|server, vfs, uri| {
        fs::create_dir(server.root().join("suite")).unwrap();
        test(vfs, &Folder(format!("{uri}/suite")));
    });
}

#[test]
fn conformance_capabilities_and_directory_operations() {
    conformance(support::capabilities_and_directory_operations);
}

#[test]
fn conformance_file_io_and_listing() {
    conformance(support::file_io_and_listing);
}

#[test]
fn conformance_rename_and_remove() {
    conformance(support::rename_and_remove);
}

#[test]
fn conformance_info_and_properties() {
    conformance(support::info_and_properties);
}

#[test]
fn conformance_errors_and_cancellation() {
    conformance(support::errors_and_cancellation);
}

#[test]
fn many_transfers_resume_the_session() {
    everywhere(|server, vfs, uri| {
        let data = pattern(300_000);
        for index in 0..12 {
            let file = remote(format!("{uri}/file{index}"));
            write(vfs, &file, &data)
                .unwrap_or_else(|error| panic!("{index}: {error}\n{}", server.output()));
            assert_eq!(names(vfs, &remote(format!("{uri}/"))).len(), index + 1);
            assert_eq!(read(vfs, &file).unwrap(), data);
        }
    });
}

#[test]
fn odd_names_round_trip() {
    everywhere(|server, vfs, uri| {
        let odd: [&[u8]; 9] = [
            b" space",
            b"two  spaces ",
            b"-a",
            b"quote\"'",
            b"star*[x]?",
            b"back\\slash",
            "süß 日本".as_bytes(),
            b"latin\xE9",
            b"telnet\xFF",
        ];
        for name in odd {
            fs::write(server.root().join(OsStr::from_bytes(name)), name).unwrap();
        }
        let mut entries = Vec::new();
        vfs.read_dir(
            &remote(format!("{uri}/")),
            &CancelToken::default(),
            &mut |batch| entries.extend(batch),
        )
        .unwrap();
        assert_eq!(entries.len(), odd.len());
        for entry in entries {
            let name = entry.name.as_bytes();
            assert!(odd.contains(&name), "{:?}", entry.name);
            assert_eq!(vfs.stat(&entry.location).unwrap().name, entry.name);
            assert_eq!(read(vfs, &entry.location).unwrap(), name);
            write(vfs, &entry.location, b"new").unwrap();
            assert_eq!(fs::read(server.root().join(&entry.name)).unwrap(), b"new");
            vfs.remove(&entry.location, false).unwrap();
        }
        assert_eq!(fs::read_dir(server.root()).unwrap().count(), 0);
    });
}

#[test]
fn entries_are_what_they_are() {
    everywhere(|server, vfs, uri| {
        let root = server.root();
        let time = UNIX_EPOCH + Duration::from_secs(1_500_000_001);
        fs::write(root.join("file"), b"12345").unwrap();
        fs::File::options()
            .write(true)
            .open(root.join("file"))
            .unwrap()
            .set_modified(time)
            .unwrap();
        fs::write(root.join(".hidden"), b"").unwrap();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/inside"), b"").unwrap();
        symlink("dir", root.join("link")).unwrap();
        let at = |name: &str| remote(format!("{uri}/{name}"));
        assert_eq!(
            names(vfs, &at("")),
            [".hidden", "dir", "file", "link"],
            "{:?}",
            server.kind
        );
        let file = vfs.stat(&at("file")).unwrap();
        assert_eq!(file.modified, Some(time));
        assert_eq!(file.size, Some(5));
        assert!(vfs.stat(&at(".hidden")).unwrap().attrs.hidden);
        assert!(vfs.stat(&at("link")).unwrap().is_dir_like());
        assert_eq!(vfs.stat(&at("dir")).unwrap().kind, EntryKind::Dir);
        assert!(matches!(
            vfs.open_read(&at("gone")),
            Err(VfsError::NotFound(_))
        ));
        fs::set_permissions(root.join("file"), PermissionsExt::from_mode(0o000)).unwrap();
        assert!(matches!(
            vfs.open_read(&at("file")),
            Err(VfsError::PermissionDenied(_))
        ));
        if server.kind == Kind::ProFtpd {
            vfs.set_permissions(&at("file"), 0o640).unwrap();
            let mode = fs::metadata(root.join("file")).unwrap().permissions();
            assert_eq!(mode.mode() & 0o7777, 0o640);
            vfs.set_modified(&at("file"), UNIX_EPOCH).unwrap();
            let modified = fs::metadata(root.join("file")).unwrap().modified();
            assert_eq!(modified.unwrap(), UNIX_EPOCH);
        }
        // The link goes, not what it leads to.
        vfs.remove(&at("link"), true).unwrap();
        assert!(root.join("dir/inside").exists());
        assert!(!root.join("link").is_symlink());
        vfs.remove(&at("dir"), true).unwrap();
        assert!(!root.join("dir").exists());
    });
}

#[test]
fn an_upload_is_continued() {
    everywhere(|server, vfs, uri| {
        let data = pattern(200_000);
        fs::write(server.root().join("part"), &data[..70_000]).unwrap();
        let part = remote(format!("{uri}/part"));
        let mut writer = vfs.open_append(&part, 70_000).unwrap();
        writer.write_all(&data[70_000..]).unwrap();
        writer.flush().unwrap();
        assert_eq!(fs::read(server.root().join("part")).unwrap(), data);
    });
}

#[test]
fn jobs_copy_up_and_down() {
    everywhere(|server, vfs, uri| {
        let registry = registry(vfs);
        let local = TempFolder::new("real-jobs");
        let tree = local.0.join("tree");
        fs::create_dir_all(tree.join("sub")).unwrap();
        let data = pattern(3_000_000);
        fs::write(tree.join("big"), &data).unwrap();
        for index in 0..10 {
            fs::write(tree.join(format!("sub/{index}")), b"x").unwrap();
        }
        let copy = |from: Location, to: Location| {
            let options = CopyOptions {
                conflict_policy: ConflictPolicy::Overwrite,
                ..CopyOptions::default()
            };
            let outcome = run_job(&registry, Copy::with_options(vec![from], to, options));
            assert_eq!(outcome, Outcome::Ok, "{}", server.output());
        };
        for _ in 0..2 {
            copy(Location::local(tree.clone()), remote(format!("{uri}/")));
        }
        assert_eq!(fs::read(server.root().join("tree/big")).unwrap(), data);
        assert_eq!(
            fs::read_dir(server.root().join("tree/sub"))
                .unwrap()
                .count(),
            10
        );
        let down = local.0.join("down");
        fs::create_dir(&down).unwrap();
        copy(remote(format!("{uri}/tree")), Location::local(down.clone()));
        assert_eq!(fs::read(down.join("tree/big")).unwrap(), data);
        assert_eq!(fs::read_dir(down.join("tree/sub")).unwrap().count(), 10);
    });
}
