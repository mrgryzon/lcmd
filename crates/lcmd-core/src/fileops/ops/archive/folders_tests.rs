use std::fs;

use super::*;
use crate::vfs::archive::builtin_formats;

fn stem(name: &str) -> String {
    folder_stem(OsStr::new(name), builtin_formats(), &NameRules::posix())
        .into_string()
        .expect("UTF-8")
}

#[test]
fn the_folder_is_the_name_without_the_archive_ending() {
    for (name, folder) in [
        ("a.zip", "a"),
        ("a.ZIP", "a"),
        ("Photos 2026.7z", "Photos 2026"),
        ("a.rar", "a"),
        ("a.tar", "a"),
        ("a.tar.gz", "a"),
        ("a.TAR.Bz2", "a"),
        ("a.tar.xz", "a"),
        ("a.tar.zst", "a"),
        ("a.tgz", "a"),
        ("a.tbz2", "a"),
        ("a.txz", "a"),
        ("notes.txt.gz", "notes.txt"),
        ("v1.2.zip", "v1.2"),
        // Multipart sets.
        ("x.part1.rar", "x"),
        ("x.part01.rar", "x"),
        ("x.part1.exe", "x"),
        ("x.7z.001", "x"),
        ("x.zip.001", "x"),
        ("x.tar.gz.001", "x"),
        ("disk.001", "disk"),
        ("spare.part.rar", "spare.part"),
        // Disc and disk images, SquashFS, programs.
        ("cd.iso", "cd"),
        ("Offer.MSG", "Offer"),
        ("form.oft", "form"),
        ("cd.cue", "cd"),
        ("disk.img", "disk"),
        ("disk.vhd", "disk"),
        ("disk.vhdx", "disk"),
        ("disk.vdi", "disk"),
        ("disk.vmdk", "disk"),
        ("disk.qcow2", "disk"),
        ("floppy.ima", "floppy"),
        ("system.squashfs", "system"),
        ("app.snap", "app"),
        ("Tool.AppImage", "Tool"),
        ("setup.exe", "setup"),
        // No usable stem, no known ending.
        (".zip", "zip"),
        (".tar.gz", "tar.gz"),
        (".hidden.zip", ".hidden"),
        ("...zip", "zip"),
        ("archive", "archive"),
        ("backup.2024", "backup.2024"),
        ("data.xyz", "data.xyz"),
    ] {
        assert_eq!(stem(name), folder, "{name}");
    }
}

#[test]
fn a_long_name_leaves_room_for_the_number() {
    let name = format!("{}.zip", "é".repeat(125));
    let stem = stem(&name);
    assert!(stem.len() <= MAX_STEM_BYTES, "{}", stem.len());
    assert!(stem.chars().all(|ch| ch == 'é'));
}

#[test]
fn names_follow_the_windows_rules() {
    let rules = NameRules::windows();
    for (name, folder) in [
        ("CON.zip", "CON_"),
        ("com1.x.zip", "com1_.x"),
        ("trailing. .zip", "trailing"),
        ("a:b?.zip", "a_b_"),
        ("..zip", "zip"),
        ("CON", "CON_"),
    ] {
        let stem = folder_stem(OsStr::new(name), builtin_formats(), &rules);
        assert_eq!(stem, folder, "{name}");
        assert_eq!(rules.validate_os(&stem), Ok(()), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_name_that_is_not_unicode_keeps_its_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let name = OsStr::from_bytes(b"caf\xe9.tar.gz");
    let stem = folder_stem(name, builtin_formats(), &NameRules::posix());
    assert_eq!(stem.as_bytes(), b"caf\xe9");
}

fn planned(target: &Path, names: &[&str], folding: Folding) -> Vec<String> {
    let archives: Vec<PathBuf> = names.iter().map(|name| target.join(name)).collect();
    folders(&VfsRegistry::default(), &archives, target, folding)
        .iter()
        .map(|folder| {
            folder
                .strip_prefix(target)
                .expect("inside the target")
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

#[test]
fn archives_never_share_a_folder_and_files_keep_their_names() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path();
    fs::create_dir(target.join("kept")).unwrap();
    fs::write(target.join("plain"), b"x").unwrap();
    fs::write(target.join("taken"), b"x").unwrap();
    fs::write(target.join("taken (2)"), b"x").unwrap();
    assert_eq!(
        planned(
            target,
            &[
                "a.zip",
                "a (2).zip",
                "a.7z",
                "kept.zip",
                "plain",
                "taken.zip"
            ],
            Folding::Real
        ),
        ["a", "a (2)", "a (3)", "kept", "plain (2)", "taken (3)"]
    );
    // A destination that does not exist yet.
    assert_eq!(
        planned(&target.join("new"), &["a.zip", "a.tar"], Folding::Real),
        ["a", "a (2)"]
    );
}

#[test]
fn names_that_differ_in_case_share_a_folder_only_where_case_counts() {
    let root = tempfile::tempdir().unwrap();
    let names = ["Photos.zip", "photos.7z"];
    assert_eq!(
        planned(root.path(), &names, Folding::Emulated),
        ["Photos", "photos (2)"]
    );
    if cfg!(target_os = "linux") {
        assert_eq!(
            planned(root.path(), &names, Folding::Real),
            ["Photos", "photos"]
        );
        // The probe left nothing.
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}

#[cfg(unix)]
#[test]
fn a_link_with_the_name_is_not_used() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), root.path().join("a")).unwrap();
    assert_eq!(planned(root.path(), &["a.zip"], Folding::Real), ["a (2)"]);
    assert!(OwnFolder::prepare(&VfsRegistry::default(), &root.path().join("a")).is_err());
}

#[test]
fn only_what_the_job_made_and_left_empty_is_removed() {
    let root = tempfile::tempdir().unwrap();
    let registry = VfsRegistry::default();
    let folder = root.path().join("new/sub/a");
    let own = OwnFolder::prepare(&registry, &folder).unwrap();
    fs::create_dir_all(folder.join("x/y")).unwrap();
    own.remove_if_empty(&registry);
    assert!(!root.path().join("new").exists());
    assert!(root.path().exists());

    let own = OwnFolder::prepare(&registry, &folder).unwrap();
    fs::create_dir_all(folder.join("x")).unwrap();
    fs::write(folder.join("x/kept"), b"x").unwrap();
    fs::create_dir(folder.join("empty")).unwrap();
    own.remove_if_empty(&registry);
    assert!(folder.join("x/kept").exists() && folder.join("empty").exists());

    // A folder that was there before stays, empty or not.
    let existing = root.path().join("existing");
    fs::create_dir(&existing).unwrap();
    OwnFolder::prepare(&registry, &existing)
        .unwrap()
        .remove_if_empty(&registry);
    assert!(existing.exists());
}
