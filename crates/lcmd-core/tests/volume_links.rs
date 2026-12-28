//! Symbolic links inside the volumes of disk images: followed within their
//! volume only, as if it were mounted at `/` (absolute targets start at its
//! root, `..` stays there), listed as the copy uses them, and copied as what
//! they lead to. An entry that cannot be read or copied costs only itself.
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../lcmd-formats/tests/support/squashfs_builder.rs"]
mod squashfs_builder;
#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::{
    Answer, CancelToken, ConflictPolicy, Copy, CopyOptions, Entry, EntryKind, JobEvent, JobManager,
    JobState, Location, Outcome, Vfs,
};
use squashfs_builder::SquashBuilder;
use vdisk_builder::MbrDisk;

enum Node {
    File(&'static [u8]),
    /// A file whose data cannot be decompressed.
    Damaged,
    Link(String),
    Fifo,
    Dir(Vec<(String, Node)>),
}

fn link(target: &str) -> Node {
    Node::Link(target.to_owned())
}

fn dir(entries: Vec<(&str, Node)>) -> Node {
    Node::Dir(
        entries
            .into_iter()
            .map(|(name, node)| (name.to_owned(), node))
            .collect(),
    )
}

/// Adds `node` to the image: its inode type and reference.
fn add(image: &mut SquashBuilder, node: &Node) -> (u16, u64) {
    match node {
        Node::File(content) => (2, image.file(content)),
        Node::Damaged => {
            let start = image.raw_data(&[0xAB; 100]);
            // One block said to be compressed.
            (2, image.file_inode(start, 4096, (u32::MAX, 0), &[100]))
        }
        Node::Link(target) => (3, image.symlink(target.as_bytes())),
        Node::Fifo => (6, image.raw_inode(6, 0o644, &1_u32.to_le_bytes())),
        Node::Dir(entries) => {
            let mut added: Vec<(&[u8], u16, u64)> = entries
                .iter()
                .map(|(name, node)| {
                    let (kind, inode) = add(image, node);
                    (name.as_bytes(), kind, inode)
                })
                .collect();
            added.sort_unstable();
            (1, image.dir(&added))
        }
    }
}

fn volume(root: &Node) -> Vec<u8> {
    let mut image = SquashBuilder::new(4096);
    let (_, root) = add(&mut image, root);
    image.finish(root)
}

const BASH: &[u8] = b"the shell\n";

/// A small system root: links as `/usr/bin` and `/etc/alternatives` have
/// them, and every kind that must not be followed.
fn system_root(second: &str) -> Node {
    dir(vec![
        ("bin", link("usr/bin")),
        ("dev", dir(vec![("pipe", Node::Fifo)])),
        (
            "etc",
            dir(vec![(
                "alternatives",
                dir(vec![
                    ("doc", link("/usr/share")),
                    ("shell", link("/usr/bin/bash")),
                    ("via", link("/bin/rbash")),
                ]),
            )]),
        ),
        (
            "links",
            dir(vec![
                ("a-file", Node::File(b"first\n")),
                ("beyond", link("../../../../usr/bin/bash")),
                ("chain1", link("chain2")),
                ("chain2", link("./chain3")),
                ("chain3", link("../bin/bash")),
                ("damaged", Node::Damaged),
                ("dangling", link("nowhere")),
                ("drive", link("C:\\Windows")),
                ("filefolder", link("../usr/bin/bash/x")),
                ("here", link(".")),
                ("loop1", link("loop2")),
                ("loop2", link("loop1")),
                // A folder something else is mounted over on the running
                // system: empty in this volume.
                ("mounted", link("/mnt/secret")),
                ("other", Node::Link(format!("../../{second}/secret"))),
                ("pipe", Node::Fifo),
                ("root", link("/")),
                ("self", link("self")),
                ("special", link("../dev/pipe")),
                ("todir", link("../usr/share")),
                ("up", link("..")),
                ("z-last", Node::File(b"last\n")),
            ]),
        ),
        ("mnt", dir(vec![])),
        (
            "usr",
            dir(vec![
                (
                    "bin",
                    dir(vec![
                        ("bash", Node::File(BASH)),
                        ("rbash", link("bash")),
                        ("zsh", Node::File(b"another shell\n")),
                    ]),
                ),
                ("share", dir(vec![("doc.txt", Node::File(b"doc\n"))])),
            ]),
        ),
    ])
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &ArchiveVfs, location: &Location) -> Vec<Entry> {
    let mut entries = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })
    .unwrap_or_else(|error| panic!("{location}: {error}"));
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

fn read(vfs: &ArchiveVfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .map_err(|error| error.to_string())?
        .read_to_end(&mut data)
        .map_err(|error| error.to_string())?;
    Ok(data)
}

fn state(entry: &Entry) -> &'static str {
    match entry.kind {
        EntryKind::Symlink { broken: true, .. } => "broken",
        EntryKind::Symlink { to_dir: true, .. } => "folder",
        EntryKind::Symlink { .. } => "file",
        _ => "no link",
    }
}

/// A job's outcome, with every question answered "Skip": the entries it asked
/// about, and those it reports as not copied, by their paths in the image.
struct Copied {
    asked: Vec<String>,
    left_out: BTreeSet<String>,
}

fn inner(location: &Location) -> String {
    match location {
        Location::Archive { inner, .. } => inner.0.to_string_lossy().replace('\\', "/"),
        other => panic!("{other:?}"),
    }
}

fn copy(source: Location, target: &Path) -> Copied {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(
        vec![source],
        Location::local(target),
        CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        },
    ));
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                let lcmd_core::JobQuestion::Error { loc, .. } = question else {
                    panic!("{question:?}");
                };
                asked.push(inner(&loc));
                reply.send(Answer::Skip).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                let left_out = match outcome {
                    Outcome::Ok => BTreeSet::new(),
                    Outcome::Partial { errors, links, .. } => errors
                        .iter()
                        .chain(links.listed())
                        .map(|error| inner(&error.location))
                        .collect(),
                    other => panic!("{other:?}"),
                };
                return Copied { asked, left_out };
            }
            _ => {}
        }
    }
}

/// The files under `root` with their contents; folders with `None`. A link
/// among them fails the test.
fn tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
            assert!(!kind.is_symlink(), "{name}");
            if kind.is_dir() {
                found.insert(name, None);
                folders.push(path);
            } else {
                found.insert(name, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    found
}

/// The system root in the first partition, another volume with a file
/// `secret` in the second: the container and the folders of both.
fn two_partitions(dir: &Path) -> (Location, String, String) {
    let second = volume(&self::dir(vec![("secret", Node::File(b"secret\n"))]));
    let build = |name: &str| {
        let first = volume(&system_root(name));
        MbrDisk::new()
            .primary(0x83, 64, &first)
            .primary(0x83, 1024, &second)
            .build()
            .bytes
    };
    let path = dir.join("system.img");
    // The folder names are known once the disk was listed.
    std::fs::write(&path, build("?")).unwrap();
    let container = Location::local(&path);
    let folders = |vfs: &ArchiveVfs| -> Vec<String> {
        list(vfs, &at(&container, ""))
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    let names = folders(&ArchiveVfs::default());
    std::fs::write(&path, build(&names[1])).unwrap();
    assert_eq!(folders(&ArchiveVfs::default()), names);
    (container, names[0].clone(), names[1].clone())
}

const STATES: [(&str, &str); 21] = [
    ("a-file", "no link"),
    ("beyond", "file"),
    ("chain1", "file"),
    ("chain2", "file"),
    ("chain3", "file"),
    ("damaged", "no link"),
    ("dangling", "broken"),
    ("drive", "broken"),
    ("filefolder", "broken"),
    ("here", "folder"),
    ("loop1", "broken"),
    ("loop2", "broken"),
    ("mounted", "broken"),
    ("other", "broken"),
    ("pipe", "no link"),
    ("root", "folder"),
    ("self", "broken"),
    ("special", "file"),
    ("todir", "folder"),
    ("up", "folder"),
    ("z-last", "no link"),
];

/// The links of the system root at `base` of `container`, listed, read and
/// entered.
fn check_links(container: &Location, base: &str) {
    let vfs = ArchiveVfs::default();
    let place = |inner: &str| match (base, inner) {
        ("", inner) => at(container, inner),
        (base, "") => at(container, base),
        (base, inner) => at(container, &format!("{base}/{inner}")),
    };
    // Read before anything was listed: the volume is indexed on the way.
    assert_eq!(read(&vfs, &place("usr/bin/rbash")).unwrap(), BASH);
    for entry in list(&vfs, &place("links")) {
        let name = entry.name.to_string_lossy().into_owned();
        let (_, expected) = STATES.iter().find(|(link, _)| *link == name).unwrap();
        assert_eq!(state(&entry), *expected, "{base}: {name}");
        // The copy asks for the entry on its own.
        let alone = vfs.stat(&entry.location).unwrap();
        assert_eq!(alone.kind, entry.kind, "{base}: {name}");
        match (name.as_str(), state(&entry)) {
            ("special", _) => {
                let error = read(&vfs, &entry.location).unwrap_err();
                assert!(error.contains("special files"), "{error}");
            }
            (_, "file") => assert_eq!(read(&vfs, &entry.location).unwrap(), BASH, "{name}"),
            (_, "broken") => {
                let error = read(&vfs, &entry.location).unwrap_err();
                assert!(error.contains("are not followed"), "{name}: {error}");
                assert!(
                    vfs.read_dir(&entry.location, &CancelToken::default(), &mut |_| {})
                        .is_err(),
                    "{name}"
                );
            }
            _ => {}
        }
    }
    let names = |inner: &str| -> Vec<String> {
        list(&vfs, &place(inner))
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    let root = ["bin", "dev", "etc", "links", "mnt", "usr"];
    assert_eq!(names("links/root"), root, "{base}");
    assert_eq!(names("links/up"), root, "{base}");
    assert_eq!(names("links/todir"), ["doc.txt"]);
    // A folder entered through a link keeps the link's path; its links work.
    for entry in list(&vfs, &place("bin")) {
        let expected = place(&format!("bin/{}", entry.name.to_string_lossy()));
        assert_eq!(entry.location, expected);
        assert!(read(&vfs, &entry.location).is_ok(), "{expected}");
    }
    for name in ["shell", "via"] {
        let link = place(&format!("etc/alternatives/{name}"));
        assert_eq!(read(&vfs, &link).unwrap(), BASH, "{name}");
    }
    assert_eq!(
        read(&vfs, &place("links/root/links/up/bin/rbash")).unwrap(),
        BASH
    );
    // No path through a link reaches the other volume.
    for path in ["links/other", "links/up/../secret", "links/root/secret"] {
        assert!(read(&vfs, &place(path)).is_err(), "{path}");
    }
}

#[test]
fn links_are_followed_inside_their_volume_only() {
    let dir = tempfile::tempdir().unwrap();
    let (container, first, second) = two_partitions(dir.path());
    check_links(&container, &first);
    let vfs = ArchiveVfs::default();
    let secret = at(&container, &format!("{second}/secret"));
    assert_eq!(read(&vfs, &secret).unwrap(), b"secret\n");
    // Also once both volumes are indexed.
    let link = at(&container, &format!("{first}/links/other"));
    assert_eq!(state(&vfs.stat(&link).unwrap()), "broken");
    assert!(read(&vfs, &link).is_err());
    // A volume without a partition table, at the root.
    let path = dir.path().join("system.squashfs");
    std::fs::write(&path, volume(&system_root("other"))).unwrap();
    check_links(&Location::local(&path), "");
}

#[test]
fn copying_a_folder_leaves_out_only_what_cannot_be_copied() {
    let dir = tempfile::tempdir().unwrap();
    let (container, first, _) = two_partitions(dir.path());
    let target = dir.path().join("out");
    std::fs::create_dir(&target).unwrap();
    // The links of `/usr/bin` arrive as the files they lead to.
    let copied = copy(at(&container, &format!("{first}/usr/bin")), &target);
    assert!(copied.asked.is_empty(), "{:?}", copied.asked);
    assert!(copied.left_out.is_empty(), "{:?}", copied.left_out);
    assert_eq!(
        tree(&target),
        BTreeMap::from([
            ("bin".to_owned(), None),
            ("bin/bash".to_owned(), Some(BASH.to_vec())),
            ("bin/rbash".to_owned(), Some(BASH.to_vec())),
            ("bin/zsh".to_owned(), Some(b"another shell\n".to_vec())),
        ])
    );
    // Everything that cannot be copied is left out alone; what comes after
    // it arrives.
    let target = dir.path().join("links out");
    std::fs::create_dir(&target).unwrap();
    let copied = copy(at(&container, &format!("{first}/links")), &target);
    let path = |name: &str| format!("{first}/links/{name}");
    // Only what fails while it is read is asked about.
    assert_eq!(copied.asked, [path("damaged"), path("special")]);
    let mut left_out: BTreeSet<String> = STATES
        .iter()
        .filter(|(_, state)| matches!(*state, "broken" | "folder"))
        .map(|(name, _)| path(name))
        .collect();
    left_out.extend(["damaged", "pipe", "special"].map(path));
    assert_eq!(copied.left_out, left_out);
    let file = |name: &str, content: &[u8]| (format!("links/{name}"), Some(content.to_vec()));
    assert_eq!(
        tree(&target),
        BTreeMap::from([
            ("links".to_owned(), None),
            file("a-file", b"first\n"),
            file("beyond", BASH),
            file("chain1", BASH),
            file("chain2", BASH),
            file("chain3", BASH),
            file("z-last", b"last\n"),
        ])
    );
    // A link to a folder above itself, copied on its own, ends: the links to
    // folders in it are left out.
    let target = dir.path().join("root out");
    std::fs::create_dir(&target).unwrap();
    let copied = copy(at(&container, &path("root")), &target);
    assert!(copied.left_out.contains(&path("root/links/root")));
    let found = tree(&target);
    assert_eq!(found["root/usr/bin/rbash"].as_deref(), Some(BASH));
    assert_eq!(found["root/etc/alternatives/shell"].as_deref(), Some(BASH));
    assert!(!found.contains_key("root/bin"));
}

/// Everything below `folder`, not entering links.
fn walk(vfs: &ArchiveVfs, folder: &Location) -> Vec<Entry> {
    let mut found = Vec::new();
    let mut folders = vec![folder.clone()];
    while let Some(folder) = folders.pop() {
        for entry in list(vfs, &folder) {
            if entry.is_dir() {
                folders.push(entry.location.clone());
            }
            found.push(entry);
        }
    }
    found
}

/// Volumes made by the tools of each file system: their links read, enter and
/// copy as listed, and copying a whole volume loses nothing else.
#[test]
fn every_file_system_with_links_follows_them() {
    // The image, the volume in it, links to files and links to folders in it.
    for (name, folder, files, folders) in [
        ("ext-mbr.img", "Partition 1 – ext2 – 2 MiB", 2, 0),
        ("ext-mbr.img", "Partition 2 – ext3 – 3 MiB", 2, 0),
        ("ext-mbr.img", "Partition 3 – ext4 – 3 MiB", 2, 0),
        ("ext4-bare.qcow2", "", 2, 0),
        ("btrfs-bare.img", "", 1, 0),
        ("ntfs-mbr.img", "*", 1, 0),
        ("xfs-mbr.img", "Partition 1 – XFS – 16 MiB", 3, 0),
        ("xfs-mbr.img", "Partition 2 – XFS – 16 MiB", 3, 0),
        (
            "xfs-lvm.img",
            "Partition 1 – LVM2 (rhel)/root – XFS – 16 MiB",
            3,
            0,
        ),
        ("squashfs-gpt.qcow2", "*", 2, 0),
        ("squashfs-gzip.squashfs", "", 2, 0),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, fixtures::vdisk(name)).unwrap();
        let container = Location::local(&path);
        let vfs = ArchiveVfs::default();
        let root = if folder == "*" {
            list(&vfs, &at(&container, ""))[0].location.clone()
        } else {
            at(&container, folder)
        };
        let context = format!("{name}: {folder}");
        let entries = walk(&vfs, &root);
        let (mut to_files, mut to_folders) = (0, 0);
        for entry in entries.iter().filter(|entry| entry.is_link()) {
            match state(entry) {
                "file" => {
                    to_files += 1;
                    read(&vfs, &entry.location)
                        .unwrap_or_else(|error| panic!("{context}: {error}"));
                }
                "folder" => {
                    to_folders += 1;
                    list(&vfs, &entry.location);
                }
                _ => assert!(read(&vfs, &entry.location).is_err(), "{context}"),
            }
        }
        assert_eq!((to_files, to_folders), (files, folders), "{context}");
        let target = dir.path().join("out");
        std::fs::create_dir(&target).unwrap();
        let copied = copy(root, &target);
        assert!(copied.asked.is_empty(), "{context}: {:?}", copied.asked);
        let expected: BTreeSet<String> = entries
            .iter()
            .filter(|entry| {
                matches!(state(entry), "broken" | "folder") || entry.kind == EntryKind::Special
            })
            .map(|entry| inner(&entry.location))
            .collect();
        assert_eq!(copied.left_out, expected, "{context}");
    }
}

/// A folder like `/usr/bin` of a large system, and links made to take long.
#[test]
fn listing_thousands_of_links_stays_fast() {
    let long = format!("{}usr/bin/bash", "../links/".repeat(440));
    let mut links = Vec::new();
    for number in 0..5000 {
        links.push((format!("far{number:04}"), link("/usr/bin/bash")));
        // A target of its own for each: nothing is remembered.
        links.push((
            format!("near{number:04}"),
            Node::Link(format!("./target{number:04}")),
        ));
        links.push((format!("target{number:04}"), link("../usr/bin/bash")));
    }
    for number in 0..100 {
        links.push((
            format!("long{number:03}"),
            Node::Link(format!("{}{long}", "./".repeat(number % 60))),
        ));
    }
    let root = dir(vec![
        ("links", Node::Dir(links)),
        (
            "usr",
            dir(vec![("bin", dir(vec![("bash", Node::File(BASH))]))]),
        ),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("many.img");
    let disk = MbrDisk::new().primary(0x83, 64, &volume(&root)).build();
    std::fs::write(&path, disk.bytes).unwrap();
    let container = Location::local(&path);
    let vfs = ArchiveVfs::default();
    let partition = list(&vfs, &at(&container, ""))[0].name.clone();
    let folder = format!("{}/links", partition.to_string_lossy());
    // The volume is indexed first: only the listing is measured.
    vfs.stat(&at(&container, &folder)).unwrap();
    let started = Instant::now();
    let entries = list(&vfs, &at(&container, &folder));
    let taken = started.elapsed();
    println!("{} links listed in {taken:?}", entries.len());
    assert_eq!(entries.len(), 15_100);
    assert!(
        entries
            .iter()
            .filter(|entry| !entry.name.to_string_lossy().starts_with("long"))
            .all(|entry| state(entry) == "file")
    );
    // Far more than it takes (tens of milliseconds, in a debug build a few
    // hundred), so that a loaded machine passes.
    assert!(taken < Duration::from_secs(20), "{taken:?}");
}
