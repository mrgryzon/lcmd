use std::io::{Read, Seek, SeekFrom};

use super::*;

fn names(set: &VolumeSet) -> Vec<&str> {
    set.volumes()
        .iter()
        .map(|volume| volume.name.as_str())
        .collect()
}

fn folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, contents) in files {
        fs::write(dir.path().join(name), contents).unwrap();
    }
    dir
}

#[test]
fn volume_names_are_recognised() {
    for name in [
        "backup.7z.001",
        "backup.7z.002",
        "Backup.7Z.0010",
        "movie.part1.rar",
        "movie.part02.rar",
        "MOVIE.PART3.RAR",
        "old.r00",
        "old.r99",
        "old.s00",
        "span.z01",
        "span.z10",
        "span.z100",
        "data.zip.001",
        "data.tar.gz.002",
        "data.tgz.003",
        "notes.txt.gz.001",
    ] {
        assert!(is_volume_name(name), "{name}");
    }
    for name in [
        // Archives in one file (or main volumes known by name only).
        "backup.7z",
        "old.rar",
        "span.zip",
        // Split disk images are the disk image layer's.
        "disk.img.001",
        "mbr.001",
        "disk.vhd.001",
        // Other names.
        "backup.7z.01",
        "backup.7z.part",
        "movie.part.rar",
        "movie.partx.rar",
        "old.r0",
        "span.z00",
        "notes.txt.001",
        "program.exe",
        ".7z.001",
    ] {
        assert!(!is_volume_name(name), "{name}");
    }
    assert_eq!(volume_kind("a.7z.002"), Some(VolumeKind::SevenZip));
    assert_eq!(volume_kind("a.part2.rar"), Some(VolumeKind::RarParts));
    assert_eq!(volume_kind("a.rar"), Some(VolumeKind::RarOld));
    assert_eq!(volume_kind("a.r05"), Some(VolumeKind::RarOld));
    assert_eq!(volume_kind("a.zip"), Some(VolumeKind::ZipSpanned));
    assert_eq!(volume_kind("a.tar.xz.001"), Some(VolumeKind::Joined));
    assert!(joinable("a.tar.zst") && joinable("a.zip") && joinable("a.gz"));
    assert!(!joinable("a.7z") && !joinable("a.rar") && !joinable("a.iso") && !joinable("a.img"));
}

#[test]
fn patterns_name_every_volume() {
    let (pattern, position) = Pattern::parse("x.part07.rar").unwrap();
    assert_eq!(position, 6);
    assert_eq!(pattern.name(0), "x.part01.rar");
    assert_eq!(pattern.name(10), "x.part11.rar");
    assert_eq!(pattern.position_of("x.part9.rar"), Some(8));
    assert_eq!(pattern.position_of("x.PART9.RAR"), Some(8));
    assert_eq!(pattern.position_of("y.part9.rar"), None);
    assert_eq!(pattern.position_of("x.7z.009"), None);
    let (pattern, position) = Pattern::parse("x.s01").unwrap();
    assert_eq!(position, 102);
    assert_eq!(pattern.name(0), "x.rar");
    assert_eq!(pattern.name(1), "x.r00");
    assert_eq!(pattern.name(100), "x.r99");
    assert_eq!(pattern.name(101), "x.s00");
    let (pattern, position) = Pattern::parse("X.Z02").unwrap();
    assert_eq!(position, 1);
    assert_eq!(pattern.name(u64::MAX), "X.ZIP");
    assert_eq!(pattern.name(0), "X.Z01");
    let (pattern, position) = Pattern::parse("x.tar.gz.010").unwrap();
    assert_eq!((pattern.kind, position), (VolumeKind::Joined, 9));
    assert_eq!(pattern.name(0), "x.tar.gz.001");
}

#[test]
fn a_set_opens_from_its_main_volume_in_order() {
    let dir = folder(&[
        ("a.7z.001", b"1"),
        ("a.7z.002", b"22"),
        ("a.7z.003", b"333"),
        ("other.7z.004", b"x"),
    ]);
    let set = open(&dir.path().join("a.7z.001")).unwrap().unwrap();
    assert_eq!(set.kind(), VolumeKind::SevenZip);
    assert_eq!(names(&set), ["a.7z.001", "a.7z.002", "a.7z.003"]);
    assert_eq!(set.total_len(), 6);
    assert_eq!(set.main_path(), dir.path().join("a.7z.001"));

    let dir = folder(&[("s.z02", b"22"), ("s.zip", b"end"), ("s.z01", b"1")]);
    let set = open(&dir.path().join("s.zip")).unwrap().unwrap();
    assert_eq!(set.kind(), VolumeKind::ZipSpanned);
    assert_eq!(names(&set), ["s.z01", "s.z02", "s.zip"]);
    assert_eq!(set.main_name(), "s.zip");

    let dir = folder(&[("o.rar", b"1"), ("o.r00", b"2"), ("o.r01", b"3")]);
    let set = open(&dir.path().join("o.rar")).unwrap().unwrap();
    assert_eq!(names(&set), ["o.rar", "o.r00", "o.r01"]);

    let dir = folder(&[("m.part1.rar", b"1"), ("m.part2.rar", b"2")]);
    let set = open(&dir.path().join("m.part1.rar")).unwrap().unwrap();
    assert_eq!(names(&set), ["m.part1.rar", "m.part2.rar"]);
}

#[test]
fn archives_in_one_file_are_no_set() {
    let dir = folder(&[
        ("plain.zip", b"PK"),
        ("plain.rar", b"Rar!"),
        ("alone.part1.rar", b"Rar!"),
        ("copied.part3.rar", b"Rar!"),
        ("plain.7z", b"7z"),
    ]);
    for name in [
        "plain.zip",
        "plain.rar",
        "alone.part1.rar",
        "copied.part3.rar",
        "plain.7z",
    ] {
        let path = dir.path().join(name);
        assert!(open(&path).unwrap().is_none(), "{name}");
        assert!(!is_set_member(&path), "{name}");
        assert_eq!(main_volume(&path), None, "{name}");
        assert!(stamps(&path).is_empty(), "{name}");
    }
    // A 7z volume or split file part `.001` is a set even alone.
    let dir = folder(&[("one.7z.001", b"7z"), ("one.zip.001", b"PK")]);
    for name in ["one.7z.001", "one.zip.001"] {
        let set = open(&dir.path().join(name)).unwrap().unwrap();
        assert_eq!(names(&set), [name]);
    }
}

#[test]
fn later_volumes_name_their_main_volume() {
    let dir = folder(&[
        ("a.7z.001", b"1"),
        ("a.7z.002", b"2"),
        ("m.part1.rar", b"1"),
        ("m.part2.rar", b"2"),
        ("s.z01", b"1"),
        ("s.zip", b"2"),
        ("o.rar", b"1"),
        ("o.r00", b"2"),
    ]);
    for (later, main) in [
        ("a.7z.002", "a.7z.001"),
        ("m.part2.rar", "m.part1.rar"),
        ("s.z01", "s.zip"),
        ("o.r00", "o.rar"),
    ] {
        let path = dir.path().join(later);
        assert_eq!(main_volume(&path), Some(dir.path().join(main)), "{later}");
        assert!(is_set_member(&path), "{later}");
        match open(&path) {
            Err(VolumeError::NotMain { name, main: named }) => {
                assert_eq!((name.as_str(), named.as_str()), (later, main));
            }
            other => panic!("{later}: {other:?}"),
        }
        let main_path = dir.path().join(main);
        assert!(is_set_member(&main_path), "{main}");
        assert_eq!(stamps(&main_path).len(), 1, "{main}");
    }
}

#[test]
fn missing_volumes_are_named() {
    // A gap in the middle.
    let dir = folder(&[
        ("a.7z.001", b"1"),
        ("a.7z.002", b"2"),
        ("a.7z.004", b"4"),
        ("m.part1.rar", b"1"),
        ("m.part3.rar", b"3"),
        ("s.z01", b"1"),
        ("s.z03", b"3"),
        ("s.zip", b"e"),
    ]);
    for (main, missing) in [
        ("a.7z.001", "a.7z.003"),
        ("m.part1.rar", "m.part2.rar"),
        ("s.zip", "s.z02"),
    ] {
        match open(&dir.path().join(main)) {
            Err(VolumeError::Missing { name }) => assert_eq!(name, missing, "{main}"),
            other => panic!("{main}: {other:?}"),
        }
    }
    // A later volume whose main volume is missing.
    let dir = folder(&[("b.7z.002", b"2"), ("t.z01", b"1"), ("p.r00", b"1")]);
    for (later, missing) in [
        ("b.7z.002", "b.7z.001"),
        ("t.z01", "t.zip"),
        ("p.r00", "p.rar"),
    ] {
        let path = dir.path().join(later);
        assert_eq!(main_volume(&path), None);
        assert!(!is_set_member(&path));
        match open(&path) {
            Err(VolumeError::Missing { name }) => assert_eq!(name, missing, "{later}"),
            other => panic!("{later}: {other:?}"),
        }
    }
    let message = VolumeError::Missing {
        name: "b.7z.001".into(),
    }
    .to_string();
    assert!(message.contains("b.7z.001"), "{message}");
}

#[cfg(unix)]
#[test]
fn later_volumes_must_be_regular_files() {
    let dir = folder(&[("a.7z.001", b"1"), ("elsewhere", b"2")]);
    std::os::unix::fs::symlink(dir.path().join("elsewhere"), dir.path().join("a.7z.002")).unwrap();
    assert!(matches!(
        open(&dir.path().join("a.7z.001")),
        Err(VolumeError::NotFile { name }) if name == "a.7z.002"
    ));
    let dir = folder(&[("a.7z.001", b"1")]);
    fs::create_dir(dir.path().join("a.7z.002")).unwrap();
    assert!(matches!(
        open(&dir.path().join("a.7z.001")),
        Err(VolumeError::NotFile { .. })
    ));
}

#[test]
fn sets_have_a_bounded_number_of_volumes() {
    let dir = tempfile::tempdir().unwrap();
    for number in 1..=MAX_VOLUMES + 1 {
        fs::write(dir.path().join(format!("big.7z.{number:03}")), b"x").unwrap();
    }
    assert!(matches!(
        open(&dir.path().join("big.7z.001")),
        Err(VolumeError::TooMany)
    ));
    assert_eq!(
        stamps(&dir.path().join("big.7z.001")).len(),
        usize::try_from(MAX_VOLUMES).unwrap()
    );
}

#[test]
fn split_parts_read_as_one_file() {
    let dir = folder(&[
        ("j.tar.001", b"abcd"),
        ("j.tar.002", b"efgh"),
        ("j.tar.003", b"ij"),
    ]);
    let set = open(&dir.path().join("j.tar.001")).unwrap().unwrap();
    assert_eq!(set.kind(), VolumeKind::Joined);
    assert_eq!(set.joined_name(), Some("j.tar"));
    let mut reader = set.joined_reader();
    let mut all = Vec::new();
    reader.read_to_end(&mut all).unwrap();
    assert_eq!(all, b"abcdefghij");
    // Across a part boundary, backwards, from the end.
    reader.seek(SeekFrom::Start(3)).unwrap();
    let mut two = [0; 2];
    reader.read_exact(&mut two).unwrap();
    assert_eq!(&two, b"de");
    assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), 9);
    reader.read_exact(&mut two[..1]).unwrap();
    assert_eq!(two[0], b'j');
    assert_eq!(reader.read(&mut two).unwrap(), 0);
    assert!(reader.seek(SeekFrom::Current(-100)).is_err());
}

#[test]
fn a_part_changed_after_opening_fails_the_read() {
    let dir = folder(&[("j.zip.001", b"abcd"), ("j.zip.002", b"efgh")]);
    let set = open(&dir.path().join("j.zip.001")).unwrap().unwrap();
    let before = stamps(&dir.path().join("j.zip.001"));
    fs::write(dir.path().join("j.zip.002"), b"ef").unwrap();
    assert_ne!(stamps(&dir.path().join("j.zip.001")), before);
    let mut reader = set.joined_reader();
    let mut all = Vec::new();
    let error = reader.read_to_end(&mut all).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn a_program_can_be_the_first_volume_of_a_rar_set() {
    let dir = folder(&[
        ("game.part01.exe", b"MZ program"),
        ("game.part02.rar", b"two"),
        ("game.part03.rar", b"three"),
        ("old.exe", b"MZ program"),
        ("old.r00", b"one"),
        ("old.r01", b"two"),
        ("text.part1.exe", b"not a program"),
        ("text.part2.rar", b"two"),
        ("alone.exe", b"MZ program"),
    ]);
    let path = |name: &str| dir.path().join(name);
    // Enter runs the program: it is no volume name, but it is in a set.
    assert!(!is_volume_name("game.part01.exe"));
    assert!(sfx_main(&path("game.part01.exe")));
    assert!(sfx_main(&path("old.exe")));
    assert!(!sfx_main(&path("alone.exe")));
    assert!(is_set_member(&path("game.part01.exe")));
    // Later volumes open the set through the program.
    for (later, main) in [
        ("game.part02.rar", "game.part01.exe"),
        ("game.part03.rar", "game.part01.exe"),
        ("old.r00", "old.exe"),
        ("old.r01", "old.exe"),
    ] {
        assert_eq!(main_volume(&path(later)), Some(path(main)), "{later}");
        assert!(is_set_member(&path(later)), "{later}");
        assert!(
            matches!(open(&path(later)), Err(VolumeError::NotMain { main: named, .. }) if named == main),
            "{later}"
        );
    }
    // A file that does not start like a program is no main volume.
    assert_eq!(main_volume(&path("text.part2.rar")), None);
    let set = open(&path("game.part01.exe")).unwrap().unwrap();
    assert_eq!(set.kind(), VolumeKind::RarParts);
    assert_eq!(
        names(&set),
        ["game.part01.exe", "game.part02.rar", "game.part03.rar"]
    );
    let set = open(&path("old.exe")).unwrap().unwrap();
    assert_eq!(set.kind(), VolumeKind::RarOld);
    assert_eq!(names(&set), ["old.exe", "old.r00", "old.r01"]);
    assert_eq!(stamps(&path("game.part01.exe")).len(), 2);
    // A program alone is no set; a missing middle volume is named.
    assert!(open(&path("alone.exe")).unwrap().is_none());
    fs::remove_file(path("game.part02.rar")).unwrap();
    assert!(matches!(
        open(&path("game.part01.exe")),
        Err(VolumeError::Missing { name }) if name == "game.part02.rar"
    ));
}
