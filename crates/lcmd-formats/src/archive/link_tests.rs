//! Link targets and special entries of TAR and ZIP indexes: bounded, never a
//! panic, never data of another member.
use super::*;
use crate::tar_headers::MAX_HEADER_BYTES;
use proptest::prelude::*;
use std::io::Cursor;
use zip::write::SimpleFileOptions;

fn index_of(name: &str, bytes: Vec<u8>) -> Result<Vec<Entry>, VfsError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, bytes).unwrap();
    let location = member_location(&Location::local(&path), Path::new(""));
    let mut entries = Vec::new();
    ArchiveVfs::default().read_dir(&location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })?;
    Ok(entries)
}

/// A TAR with one symbolic link `link` whose target is `target`, stored as a
/// PAX `linkpath` record.
fn tar_with_pax_link(target: &[u8]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    tar.append_pax_extensions([("linkpath", target)]).unwrap();
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_path("link").unwrap();
    header.set_link_name("placeholder").unwrap();
    header.set_cksum();
    tar.append(&header, &[][..]).unwrap();
    tar.into_inner().unwrap()
}

/// A TAR with one symbolic link whose target is stored in a GNU long-link
/// header of `target` (raw bytes, NUL included).
fn tar_with_gnu_long_link(target: &[u8]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    let mut long = tar::Header::new_gnu();
    long.set_entry_type(tar::EntryType::GNULongLink);
    long.as_gnu_mut().unwrap().name[..13].copy_from_slice(b"././@LongLink");
    long.set_size(target.len() as u64);
    long.set_mode(0o644);
    long.set_cksum();
    tar.append(&long, target).unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_path("link").unwrap();
    header.set_cksum();
    tar.append(&header, &[][..]).unwrap();
    tar.into_inner().unwrap()
}

fn only_link(entries: &[Entry]) -> (std::ffi::OsString, bool) {
    assert_eq!(entries.len(), 1, "{entries:?}");
    match &entries[0].kind {
        EntryKind::Symlink { target, broken, .. } => (target.clone(), *broken),
        other => panic!("{other:?}"),
    }
}

#[test]
fn unusable_link_targets_are_listed_as_broken_links() {
    // NUL inside, not UTF-8, longer than a path: kept unknown, shown broken.
    for target in [
        b"a\0b".to_vec(),
        b"\xff\xfe".to_vec(),
        vec![b'a'; MAX_LINK_TARGET_BYTES + 1],
    ] {
        for bytes in [tar_with_pax_link(&target), tar_with_gnu_long_link(&target)] {
            let entries = index_of("links.tar", bytes).unwrap();
            assert_eq!(only_link(&entries), ("".into(), true));
        }
    }
    // The longest kept target (broken: no such member).
    let longest = "a/".repeat(MAX_LINK_TARGET_BYTES / 2);
    let entries = index_of("links.tar", tar_with_pax_link(longest.as_bytes())).unwrap();
    assert_eq!(only_link(&entries), (longest.into(), true));
    // An empty target (no link name at all).
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_path("link").unwrap();
    header.set_cksum();
    tar.append(&header, &[][..]).unwrap();
    let entries = index_of("links.tar", tar.into_inner().unwrap()).unwrap();
    assert_eq!(only_link(&entries), ("".into(), true));
}

#[test]
fn huge_link_targets_fail_cleanly_without_reading_them() {
    // Declared larger than an extension header may be: refused before reading.
    let mut long = tar::Header::new_gnu();
    long.set_entry_type(tar::EntryType::GNULongLink);
    long.as_gnu_mut().unwrap().name[..13].copy_from_slice(b"././@LongLink");
    long.set_size(u64::from(u32::MAX));
    long.set_cksum();
    let mut bytes = long.as_bytes().to_vec();
    bytes.extend_from_slice(&[0; 1024]);
    let error = index_of("huge.tar", bytes).unwrap_err().to_string();
    assert!(error.contains("archive metadata is too large"), "{error}");
    let error = index_of(
        "huge.tar",
        tar_with_pax_link(&vec![b'a'; usize::try_from(MAX_HEADER_BYTES).unwrap()]),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("archive metadata is too large"), "{error}");
}

#[test]
fn hard_links_read_as_the_file_stored_before_them_and_nothing_else() {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(6);
    header.set_mode(0o644);
    header.set_path("secret").unwrap();
    header.set_cksum();
    tar.append(&header, &b"secret"[..]).unwrap();
    for (name, target) in [
        ("to_secret", "secret"),
        ("to_missing", "missing"),
        ("to_outside", "../../etc/shadow"),
        ("to_self", "to_self"),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Link);
        header.set_size(0);
        header.set_path(name).unwrap();
        header.set_link_name(target).unwrap();
        header.set_cksum();
        tar.append(&header, &[][..]).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hard.tar");
    fs::write(&path, tar.into_inner().unwrap()).unwrap();
    let container = Location::local(&path);
    let vfs = ArchiveVfs::default();
    let location = member_location(&container, Path::new("to_secret"));
    assert_eq!(vfs.stat(&location).unwrap().kind, EntryKind::File);
    let mut data = Vec::new();
    vfs.open_read(&location)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"secret");
    for name in ["to_missing", "to_outside", "to_self"] {
        let location = member_location(&container, Path::new(name));
        let entry = vfs.stat(&location).unwrap();
        assert_eq!(entry.kind, EntryKind::Special, "{name}");
        assert_eq!(entry.size, Some(0), "{name}");
        let error = vfs.open_read(&location).err().unwrap().to_string();
        assert!(
            error.contains("special files inside archives are not read"),
            "{error}"
        );
    }
}

#[test]
fn formats_refuse_to_open_links_and_special_members() {
    let mut link = Member::file(10);
    link.link_target = Some(Arc::from("target"));
    let mut special = Member::file(10);
    special.special = Some(SpecialFile::HardLink);
    let cancel = CancelToken::default();
    let archive = Location::local("/nonexistent.tar");
    let context = OpenContext {
        cancel: &cancel,
        state: None,
        subtree_state: None,
        archive: &archive,
        inner: Path::new("link"),
        password: None,
    };
    let formats: [Arc<dyn ArchiveFormat>; 2] =
        [Arc::new(TarFormat::new(Codec::None)), Arc::new(ZipFormat)];
    for format in formats {
        for member in [&link, &special] {
            let input = ArchiveInput::Reader(Box::new(Cursor::new(vec![0; 4096])));
            assert!(format.open_member(input, member, &context).is_err());
        }
    }
}

#[test]
fn zip_link_targets_are_read_bounded() {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.add_symlink("ok", "a/b", stored).unwrap();
    zip.add_symlink(
        "long",
        "x".repeat(MAX_LINK_TARGET_BYTES + 1),
        SimpleFileOptions::default(),
    )
    .unwrap();
    // Not named `nul`: Windows shows that device name as `nul_`.
    zip.add_symlink("zero", "a\0b", SimpleFileOptions::default())
        .unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    let entries = index_of("links.zip", bytes.clone()).unwrap();
    let link = |entries: &[Entry], name: &str| match &entries
        .iter()
        .find(|entry| entry.name == name)
        .unwrap()
        .kind
    {
        EntryKind::Symlink { target, broken, .. } => (target.clone(), *broken),
        other => panic!("{other:?}"),
    };
    // Kept, broken as the archive holds no `a/b`.
    assert_eq!(link(&entries, "ok"), ("a/b".into(), true));
    assert_eq!(link(&entries, "long"), ("".into(), true));
    assert_eq!(link(&entries, "zero"), ("".into(), true));
    // A damaged target (CRC mismatch) is unknown, the archive still lists.
    let at = bytes
        .windows(3)
        .position(|window| window == b"a/b")
        .unwrap();
    bytes[at] = b'c';
    let entries = index_of("links.zip", bytes).unwrap();
    assert_eq!(link(&entries, "ok"), ("".into(), true));
}

/// An index with a volume at the root, the folder of its snapshots, and
/// `links` (path and target).
fn volume_index(links: &[(&str, &str)]) -> index::Index {
    let location = Location::local("/disk.img");
    let config = ArchivesConfig::default();
    let cancel = CancelToken::default();
    let mut builder = IndexBuilder::new(&location, &config, 1 << 20, &cancel, None);
    builder.link_root(Path::new(""), LinkRoot::Volume);
    builder.link_root(Path::new("Snapshots"), LinkRoot::Archive);
    builder.link_root(Path::new("Snapshots/one"), LinkRoot::Volume);
    for name in ["etc/passwd", "Snapshots/one/etc/passwd"] {
        builder
            .add_volume_entry(name.as_bytes(), Member::file(1))
            .unwrap();
    }
    for (path, target) in links {
        let mut member = Member::file(0);
        member.link_target = Some(Arc::from(*target));
        builder.add_volume_entry(path.as_bytes(), member).unwrap();
    }
    builder.finish(Arc::new(ZipFormat))
}

#[test]
fn links_never_leave_their_volume() {
    let links = [
        ("absolute", "/etc/passwd"),
        ("beyond", "../../etc/passwd"),
        ("into-snapshot", "/Snapshots/one/etc/passwd"),
        ("into-snapshots", "Snapshots/one"),
        ("rooted", "\\etc"),
        ("Snapshots/one/absolute", "/etc/passwd"),
        ("Snapshots/one/beyond", "../../../etc/passwd"),
        ("Snapshots/one/out", "../../absolute"),
        ("Snapshots/one/root", "/"),
    ];
    let index = volume_index(&links);
    let follow = |path: &str| {
        index
            .follow(Path::new(path), true)
            .unwrap()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
    };
    let own = Some("etc/passwd".to_owned());
    let snapshot = Some("Snapshots/one/etc/passwd".to_owned());
    assert_eq!(follow("absolute"), own);
    assert_eq!(follow("beyond"), own);
    assert_eq!(follow("into-snapshot"), None);
    assert_eq!(follow("into-snapshots"), None);
    assert_eq!(follow("rooted"), None);
    assert_eq!(follow("Snapshots/one/absolute"), snapshot);
    assert_eq!(follow("Snapshots/one/beyond"), snapshot);
    assert_eq!(follow("Snapshots/one/root/etc/passwd"), snapshot);
    assert_eq!(
        index.link_state(Path::new("Snapshots/one/root")),
        (false, true)
    );
    // `absolute` of the snapshot, which has none of its own at its root.
    assert_eq!(follow("Snapshots/one/out"), snapshot);
}

#[test]
fn following_a_link_is_bounded() {
    let wide = "etc/../".repeat(500) + "etc/passwd";
    let mut links: Vec<(String, String)> = (0..index::MAX_LINK_HOPS)
        .map(|number| (format!("l{number}"), format!("l{}", number + 1)))
        .collect();
    links.push((format!("l{}", index::MAX_LINK_HOPS), "etc/passwd".into()));
    // Few links, too many components.
    for number in 0..6 {
        links.push((
            format!("w{number}"),
            "etc/../".repeat(500) + &format!("w{}", number + 1),
        ));
    }
    links.push(("w6".into(), wide));
    let links: Vec<(&str, &str)> = links
        .iter()
        .map(|(path, target)| (path.as_str(), target.as_str()))
        .collect();
    let index = volume_index(&links);
    let broken = |path: &str| index.link_state(Path::new(path)).0;
    assert!(!broken("l1"), "40 links");
    assert!(broken("l0"), "41 links");
    assert!(!broken("w6"));
    assert!(broken("w0"), "7000 components");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Any targets in a volume: following ends, and never outside it.
    #[test]
    fn any_links_stay_in_their_volume(
        targets in proptest::collection::vec("(/|\\.\\./|\\./|a/|b/|c/|etc/|Snapshots/|one/){0,6}(a|b|c|passwd|\\.\\.)?", 3),
    ) {
        let inside = ["Snapshots/one/a", "Snapshots/one/b", "Snapshots/one/etc/c"];
        let links: Vec<(&str, &str)> = inside
            .into_iter()
            .zip(targets.iter().map(String::as_str))
            .collect();
        let index = volume_index(&links);
        for path in inside {
            if let Some(found) = index.follow(Path::new(path), true).unwrap() {
                prop_assert!(found.starts_with("Snapshots/one"), "{path}: {}", found.display());
                prop_assert!(index.nodes.contains_key(&found));
            }
        }
    }

    /// Any link target bytes: the archive lists one link, its target kept
    /// only when it is usable, never a panic.
    #[test]
    fn any_link_target_lists_one_link(
        target in proptest::collection::vec(any::<u8>(), 0..6000),
        gnu in any::<bool>(),
    ) {
        let bytes = if gnu {
            tar_with_gnu_long_link(&target)
        } else {
            tar_with_pax_link(&target)
        };
        let entries = index_of("links.tar", bytes).unwrap();
        let (listed, broken) = only_link(&entries);
        let mut expected = target.clone();
        if gnu {
            while expected.last() == Some(&0) {
                expected.pop();
            }
        }
        match std::str::from_utf8(&expected) {
            Ok(text)
                if expected.len() <= MAX_LINK_TARGET_BYTES
                    && !text.contains('\0')
                    && !text.is_empty() =>
            {
                prop_assert_eq!(listed, std::ffi::OsString::from(text));
            }
            _ => {
                prop_assert_eq!(listed, std::ffi::OsString::new());
                prop_assert!(broken);
            }
        }
    }

    /// Any entry type byte: the archive lists the entry (or refuses the
    /// archive cleanly), and nothing but a regular file is ever read.
    #[test]
    fn any_entry_type_is_listed_or_refused(kind in any::<u8>(), size in 0_usize..2048) {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::new(kind));
        header.set_size(size as u64);
        header.set_mode(0o644);
        header.set_path("entry").unwrap();
        header.set_cksum();
        tar.append(&header, &vec![b'x'; size][..]).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_path("after").unwrap();
        header.set_cksum();
        tar.append(&header, &b"after"[..]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("any.tar");
        fs::write(&path, tar.into_inner().unwrap()).unwrap();
        let container = Location::local(&path);
        let vfs = ArchiveVfs::default();
        let root = member_location(&container, Path::new(""));
        let mut entries = Vec::new();
        if vfs
            .read_dir(&root, &CancelToken::default(), &mut |batch| entries.extend(batch))
            .is_ok()
        {
            let entry = member_location(&container, Path::new("entry"));
            if let Ok(entry) = vfs.stat(&entry)
                && let Ok(mut reader) = vfs.open_read(&entry.location)
            {
                let mut data = Vec::new();
                reader.read_to_end(&mut data).unwrap();
                prop_assert!(matches!(kind, b'0' | b'\0'));
                prop_assert_eq!(data, vec![b'x'; size]);
            }
            // Extension headers (PAX, GNU long names) apply to "after".
            if b"xgLK".contains(&kind) {
                return Ok(());
            }
            let mut after = Vec::new();
            vfs.open_read(&member_location(&container, Path::new("after")))
                .unwrap()
                .read_to_end(&mut after)
                .unwrap();
            prop_assert_eq!(after, b"after");
        }
    }
}
