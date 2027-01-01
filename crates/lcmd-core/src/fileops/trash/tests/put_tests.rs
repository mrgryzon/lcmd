use std::collections::BTreeMap;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;

use super::*;
use crate::fileops::fault::{Action, Point, arm, hits};

/// A folder with `home` (its trash below it) and `disk`, which the mount table
/// calls another mount.
struct Setup {
    root: tempfile::TempDir,
    places: Places,
}

fn setup_places() -> Setup {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().canonicalize().unwrap();
    fs::create_dir(real.join("home")).unwrap();
    fs::create_dir(real.join("disk")).unwrap();
    let places = Places {
        home: Some(real.join("home/Trash")),
        mounts: vec!["/".into(), real.join("disk")],
        no_trash: Vec::new(),
        user: current_user(),
    };
    Setup { root, places }
}

impl Setup {
    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().canonicalize().unwrap().join(relative)
    }

    fn file(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// The user's own trash folder on the disk.
    fn own(&self) -> String {
        format!("disk/.Trash-{}", self.places.user)
    }

    /// Everything below the root: its mode, and the content of a file or link.
    fn snapshot(&self) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
        fn walk(folder: &Path, out: &mut BTreeMap<PathBuf, (u32, Vec<u8>)>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let content = if metadata.is_file() {
                    fs::read(&path).unwrap()
                } else if metadata.is_symlink() {
                    fs::read_link(&path).unwrap().into_os_string().into_vec()
                } else {
                    Vec::new()
                };
                out.insert(path.clone(), (metadata.mode(), content));
                if metadata.is_dir() {
                    walk(&path, out);
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.path(""), &mut out);
        out
    }
}

fn reason(error: &io::Error) -> Option<CannotRecycle> {
    error.get_ref()?.downcast_ref().copied()
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// The `Path=` line of a record; the rest has the specified form.
fn recorded(record: &Path) -> String {
    let text = fs::read_to_string(record).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(lines[0], "[Trash Info]");
    let date = lines[2].strip_prefix("DeletionDate=").unwrap();
    assert!(
        jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", date).is_ok(),
        "{date}"
    );
    lines[1].strip_prefix("Path=").unwrap().to_owned()
}

#[test]
fn an_item_of_the_home_mount_goes_to_the_private_home_trash() {
    let setup = setup_places();
    let source = setup.file("home/a b%ü.txt", "data");
    setup.places.put(&source).unwrap();
    assert!(!source.exists());
    let trash = setup.path("home/Trash");
    for folder in [&trash, &trash.join("files"), &trash.join("info")] {
        assert_eq!(mode(folder), 0o700, "{}", folder.display());
    }
    assert_eq!(
        fs::read_to_string(trash.join("files/a b%ü.txt")).unwrap(),
        "data"
    );
    assert_eq!(
        recorded(&trash.join("info/a b%ü.txt.trashinfo")),
        format!("{}/a%20b%25%C3%BC.txt", setup.path("home").display())
    );
}

/// The record of an item is listed only when its path is text.
#[test]
fn a_name_that_is_no_text_gets_one_in_the_trash_and_keeps_its_own_in_the_record() {
    let setup = setup_places();
    let mut name = vec![b'f'; 100];
    name.extend([0xff; 100]);
    let source = setup.path("home").join(OsString::from_vec(name));
    fs::write(&source, "data").unwrap();
    setup.places.put(&source).unwrap();
    let info: Vec<_> = fs::read_dir(setup.path("home/Trash/info"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    let [info] = info.as_slice() else {
        panic!("{info:?}");
    };
    let slot = info.strip_suffix(SUFFIX).unwrap();
    // Room is left for the suffix of the record and a number.
    assert!(slot.len() + SUFFIX.len() + 8 <= 255, "{slot}");
    assert!(slot.starts_with("fff"), "{slot}");
    let record = recorded(&setup.path("home/Trash/info").join(info));
    assert!(record.ends_with(&"%FF".repeat(100)), "{record}");
}

#[test]
fn an_item_of_another_mount_goes_to_the_trash_of_its_top_folder() {
    let setup = setup_places();
    let source = setup.file("disk/docs/f", "data");
    let link = setup.path("disk/docs/link");
    symlink("nowhere", &link).unwrap();
    setup.places.put(&source).unwrap();
    setup.places.put(&link).unwrap();
    let trash = setup.path(&setup.own());
    for folder in [&trash, &trash.join("files"), &trash.join("info")] {
        assert_eq!(mode(folder), 0o700, "{}", folder.display());
    }
    assert_eq!(recorded(&trash.join("info/f.trashinfo")), "docs/f");
    assert_eq!(
        fs::read_link(trash.join("files/link")).unwrap(),
        Path::new("nowhere")
    );
    assert!(!setup.path("home/Trash").exists());
}

#[test]
fn a_shared_trash_is_used_only_with_the_sticky_bit_and_as_a_folder() {
    let user = current_user().to_string();
    let setup = setup_places();
    fs::create_dir(setup.path("disk/.Trash")).unwrap();
    chmod(&setup.path("disk/.Trash"), 0o1777);
    setup.places.put(&setup.file("disk/f", "")).unwrap();
    let shared = setup.path("disk/.Trash").join(&user);
    assert_eq!(mode(&shared), 0o700);
    assert_eq!(recorded(&shared.join("info/f.trashinfo")), "f");

    // Without the sticky bit: the folder of the user's own.
    chmod(&setup.path("disk/.Trash"), 0o777);
    setup.places.put(&setup.file("disk/g", "")).unwrap();
    assert!(setup.path(&setup.own()).join("files/g").exists());
    assert!(!shared.join("files/g").exists());

    // A link in its place, or in place of the user's folder in it.
    let setup = setup_places();
    fs::create_dir(setup.path("elsewhere")).unwrap();
    chmod(&setup.path("elsewhere"), 0o1777);
    symlink(setup.path("elsewhere"), setup.path("disk/.Trash")).unwrap();
    setup.places.put(&setup.file("disk/f", "")).unwrap();
    assert!(setup.path(&setup.own()).join("files/f").exists());
    assert_eq!(fs::read_dir(setup.path("elsewhere")).unwrap().count(), 0);
    fs::remove_file(setup.path("disk/.Trash")).unwrap();
    fs::create_dir(setup.path("disk/.Trash")).unwrap();
    chmod(&setup.path("disk/.Trash"), 0o1777);
    symlink(
        setup.path("elsewhere"),
        setup.path("disk/.Trash").join(&user),
    )
    .unwrap();
    setup.places.put(&setup.file("disk/g", "")).unwrap();
    assert!(setup.path(&setup.own()).join("files/g").exists());
    assert_eq!(fs::read_dir(setup.path("elsewhere")).unwrap().count(), 0);
}

#[test]
fn a_link_or_a_foreign_folder_in_place_of_the_trash_is_never_used() {
    for part in ["", "/files", "/info"] {
        let setup = setup_places();
        fs::create_dir(setup.path("elsewhere")).unwrap();
        let place = setup.path(&format!("{}{part}", setup.own()));
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        symlink(setup.path("elsewhere"), &place).unwrap();
        let source = setup.file("disk/f", "data");
        let error = setup.places.put(&source).unwrap_err();
        assert_eq!(reason(&error), Some(CannotRecycle::NoBin), "{part}");
        assert_eq!(fs::read_to_string(&source).unwrap(), "data");
        assert_eq!(fs::read_dir(setup.path("elsewhere")).unwrap().count(), 0);
    }
    // Made by someone else.
    let mut setup = setup_places();
    setup.places.user += 1;
    let trash = setup.path(&format!("disk/.Trash-{}", setup.places.user));
    fs::create_dir(&trash).unwrap();
    let source = setup.file("disk/f", "data");
    let error = setup.places.put(&source).unwrap_err();
    assert_eq!(reason(&error), Some(CannotRecycle::NoBin));
    assert!(source.exists());
    assert_eq!(fs::read_dir(trash).unwrap().count(), 0);
}

/// What lost files before: the disk has no trash folder to use, and the item
/// holds a read-only folder, so a copy and removal would stop half-way.
#[test]
fn without_a_trash_on_its_disk_an_item_stays_whole() {
    let setup = setup_places();
    for number in 0..20 {
        setup.file(&format!("disk/folder/a{number}"), "a");
        setup.file(&format!("disk/folder/locked/b{number}"), "b");
    }
    chmod(&setup.path("disk/folder/locked"), 0o555);
    chmod(&setup.path("disk"), 0o555);
    let before = setup.snapshot();
    let error = setup.places.put(&setup.path("disk/folder")).unwrap_err();
    assert_eq!(reason(&error), Some(CannotRecycle::NoBin));
    assert_eq!(setup.snapshot(), before);
    chmod(&setup.path("disk"), 0o755);
    chmod(&setup.path("disk/folder/locked"), 0o755);
}

#[test]
fn a_mount_without_trash_or_with_something_mounted_inside_is_left_alone() {
    let mut setup = setup_places();
    let source = setup.file("disk/folder/inner/f", "data");
    let folder = setup.path("disk/folder");
    setup.places.no_trash = vec![setup.path("disk")];
    let before = setup.snapshot();
    let error = setup.places.put(&source).unwrap_err();
    assert_eq!(reason(&error), Some(CannotRecycle::NoBin));
    assert_eq!(setup.snapshot(), before);

    setup.places.no_trash.clear();
    setup.places.mounts.push(setup.path("disk/folder/inner"));
    let error = setup.places.put(&folder).unwrap_err();
    assert_eq!(reason(&error), Some(CannotRecycle::Mounted));
    // The mount point itself, and the top folder of the disk.
    for top in ["disk/folder/inner", "disk"] {
        let error = setup.places.put(&setup.path(top)).unwrap_err();
        assert_eq!(reason(&error), None);
        assert!(error.to_string().contains("top folder"), "{error}");
    }
    assert_eq!(setup.snapshot(), before);
}

/// A name of the full length goes to the trash under a shorter one, also a
/// second time; the record keeps every byte of it.
#[test]
fn a_name_too_long_for_its_record_is_shortened_in_the_trash() {
    let setup = setup_places();
    let trash = setup.path("home/Trash");
    for name in [
        format!("{}.txt", "a".repeat(251)),
        format!("a{}.d", "\u{444}".repeat(126)),
    ] {
        assert_eq!(name.len(), 255);
        let extension = Path::new(&name).extension().unwrap().to_str().unwrap();
        for (number, text) in ["first", "second"].into_iter().enumerate() {
            let source = setup.file(&format!("home/{name}"), text);
            setup.places.put(&source).unwrap();
            assert!(!source.exists());
            let slot = super::super::record::slot_name(OsStr::new(&name))
                .into_string()
                .unwrap();
            assert!(slot.ends_with(&format!(".{extension}")), "{slot}");
            let slot = if number == 0 {
                slot
            } else {
                format!("{slot}.2")
            };
            assert_eq!(
                fs::read_to_string(trash.join("files").join(&slot)).unwrap(),
                text
            );
            assert_eq!(
                recorded(&trash.join(format!("info/{slot}.trashinfo"))),
                encoded(&source)
            );
        }
    }
}

#[test]
fn a_taken_name_gets_a_number_and_nothing_is_replaced() {
    let setup = setup_places();
    let trash = setup.path("home/Trash");
    // Data without a record, and a record without data.
    setup.file("home/Trash/files/f", "orphan data");
    setup.file("home/Trash/info/f.2.trashinfo", "orphan record");
    let source = setup.file("home/f", "new");
    setup.places.put(&source).unwrap();
    assert_eq!(
        fs::read_to_string(trash.join("files/f")).unwrap(),
        "orphan data"
    );
    assert!(!trash.join("info/f.trashinfo").exists());
    assert_eq!(
        fs::read_to_string(trash.join("info/f.2.trashinfo")).unwrap(),
        "orphan record"
    );
    assert_eq!(fs::read_to_string(trash.join("files/f.3")).unwrap(), "new");
    assert!(recorded(&trash.join("info/f.3.trashinfo")).ends_with("/home/f"));
    // An empty folder, which a plain rename of a folder would replace.
    fs::create_dir(trash.join("files/d")).unwrap();
    let folder = setup.path("home/d");
    fs::create_dir(&folder).unwrap();
    setup.places.put(&folder).unwrap();
    assert!(trash.join("files/d.2").is_dir());
}

#[test]
fn a_failure_after_the_record_leaves_no_record() {
    for (disk, errno) in [("home", 5), ("disk", 1)] {
        let setup = setup_places();
        let source = setup.file(&format!("{disk}/f"), "data");
        let armed = arm(&setup.path(""), Point::Rename, 1, Action::Fail(errno));
        let error = setup.places.put(&source).unwrap_err();
        assert_eq!(hits(&armed), 1);
        assert_eq!(error.raw_os_error(), Some(errno));
        assert_eq!(fs::read_to_string(&source).unwrap(), "data");
        let trash = if disk == "home" {
            setup.path("home/Trash")
        } else {
            setup.path(&setup.own())
        };
        for part in ["files", "info"] {
            assert_eq!(fs::read_dir(trash.join(part)).unwrap().count(), 0);
        }
    }
}

#[test]
fn without_write_permission_nothing_is_left_in_the_trash() {
    let setup = setup_places();
    let source = setup.file("home/kept/f", "data");
    chmod(&setup.path("home/kept"), 0o555);
    let error = setup.places.put(&source).unwrap_err();
    chmod(&setup.path("home/kept"), 0o755);
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(source.exists());
    let info = setup.path("home/Trash/info");
    assert_eq!(fs::read_dir(info).unwrap().count(), 0);
}

#[test]
fn a_read_only_folder_keeps_its_mode_in_the_trash() {
    let setup = setup_places();
    setup.file("home/ro/f", "data");
    chmod(&setup.path("home/ro"), 0o555);
    setup.places.put(&setup.path("home/ro")).unwrap();
    let moved = setup.path("home/Trash/files/ro");
    assert_eq!(mode(&moved), 0o555);
    chmod(&moved, 0o755);
}

#[test]
fn the_folders_of_the_trash_are_not_moved_into_it() {
    let setup = setup_places();
    setup.places.put(&setup.file("home/sub/f", "")).unwrap();
    let before = setup.snapshot();
    for held in ["home", "home/Trash", "home/Trash/files", "home/Trash/info"] {
        let error = setup.places.put(&setup.path(held)).unwrap_err();
        assert_eq!(reason(&error), None);
        assert!(
            error.to_string().contains("holds the trash"),
            "{held}: {error}"
        );
    }
    assert_eq!(setup.snapshot(), before);
}

/// A real second file system: the rename into the home trash cannot cross to it.
#[test]
fn an_item_of_another_file_system_is_never_copied() {
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        eprintln!("skipped: no /dev/shm");
        return;
    };
    let mut setup = setup_places();
    if fs::metadata(other.path()).unwrap().dev() == fs::metadata(setup.path("")).unwrap().dev() {
        eprintln!("skipped: /dev/shm is not another file system");
        return;
    }
    // As a subvolume: one mount with the home trash, but another device.
    setup.places.mounts = vec!["/".into()];
    let folder = other.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("f"), "data").unwrap();
    let error = setup.places.put(&folder).unwrap_err();
    assert_eq!(reason(&error), Some(CannotRecycle::NoBin));
    assert_eq!(fs::read_to_string(folder.join("f")).unwrap(), "data");
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 1);
    for part in ["files", "info"] {
        let part = setup.path("home/Trash").join(part);
        assert_eq!(fs::read_dir(part).unwrap().count(), 0);
    }
}

#[test]
fn the_mount_option_is_read_from_both_tables() {
    let fstab = b"# x /c ext4 x-gvfs-notrash\n\
        UUID=1 /a\\040b ext4 rw,x-gvfs-notrash 0 2\n\
        UUID=2 /plain ext4 rw 0 2\n";
    assert_eq!(without_trash(fstab, true), [PathBuf::from("/a b")]);
    let utab = b"ID=1 SRC=/dev/x TARGET=/mnt/x\\040y ROOT=/ OPTS=x-gvfs-notrash\n\
        ID=2 SRC=/dev/y TARGET=/mnt/y ROOT=/ OPTS=x-gvfs-show\n";
    assert_eq!(without_trash(utab, false), [PathBuf::from("/mnt/x y")]);
}
