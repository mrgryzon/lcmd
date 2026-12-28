//! Adding and removing skins: what is taken, every refusal, and that nothing
//! is left behind.

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use proptest::prelude::*;

use super::install::{
    AddError, Existing, MAX_BYTES, MAX_ENTRIES, MAX_FOLDERS_DEEP, Staged, is_taken, prepare,
    remove, safe_folder_name,
};
use super::{BUILTINS, custom_skins, shown};
use crate::{BasicPlatform, CancelToken, VfsError};

const TOML: &str = "name = \"Sand\"\naccent = \"#b5480f\"\n[light]\nwindow_bg = \"#f4ecd8\"\n";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x04\0\0\0\x04\x08\x02\0\0\0";

struct Place {
    root: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("config")).unwrap();
        fs::create_dir(root.path().join("in")).unwrap();
        Self { root }
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn skins(&self) -> PathBuf {
        self.config().join("skins")
    }

    fn input(&self, name: &str) -> PathBuf {
        self.root.path().join("in").join(name)
    }

    fn folder(&self, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let folder = self.input(name);
        fs::create_dir_all(&folder).unwrap();
        for (file, data) in files {
            let path = folder.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        folder
    }

    fn zip(&self, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let path = self.input(name);
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
        for (file, data) in files {
            zip.start_file(*file, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    /// A TAR with the names written as given, `gzip`ped for `.gz` names.
    fn tar(&self, name: &str, members: &[TarMember<'_>]) -> PathBuf {
        let mut builder = tar::Builder::new(Vec::new());
        for member in members {
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().name[..member.name.len()].copy_from_slice(member.name.as_bytes());
            header.set_entry_type(member.kind);
            header.set_mode(0o755);
            header.set_size(member.data.len() as u64);
            if !member.link.is_empty() {
                header.as_old_mut().linkname[..member.link.len()]
                    .copy_from_slice(member.link.as_bytes());
            }
            header.set_cksum();
            builder.append(&header, member.data).unwrap();
        }
        let mut bytes = builder.into_inner().unwrap();
        if name.ends_with("gz") {
            let mut gzip =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gzip.write_all(&bytes).unwrap();
            bytes = gzip.finish().unwrap();
        }
        let path = self.input(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn prepare(&self, source: &Path) -> Result<Staged, AddError> {
        prepare(source, &self.skins(), BUILTINS, &CancelToken::default())
    }

    /// The error of adding `source`, after which nothing may be left behind.
    fn refusal(&self, source: &Path) -> AddError {
        let error = self.prepare(source).expect_err("accepted");
        self.assert_clean();
        error
    }

    fn assert_clean(&self) {
        let left: Vec<_> = fs::read_dir(self.config())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name != "skins")
            .collect();
        assert!(left.is_empty(), "left behind: {left:?}");
    }

    fn install(&self, source: &Path, existing: Existing) -> String {
        let id = self.prepare(source).unwrap().install(existing).unwrap();
        self.assert_clean();
        id
    }

    fn installed(&self, id: &str) -> Vec<String> {
        fn walk(folder: &Path, prefix: &str, into: &mut Vec<String>) {
            for entry in fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
                let kind = entry.file_type().unwrap();
                assert!(!kind.is_symlink(), "{name} is a link");
                if kind.is_dir() {
                    walk(&entry.path(), &format!("{name}/"), into);
                } else {
                    assert!(kind.is_file(), "{name}");
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = entry.metadata().unwrap().permissions().mode();
                        assert_eq!(mode & 0o7111, 0, "{name} is executable");
                    }
                    into.push(name);
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.skins().join(id), "", &mut files);
        files.sort();
        files
    }
}

struct TarMember<'a> {
    name: &'a str,
    kind: tar::EntryType,
    data: &'a [u8],
    link: &'a str,
}

fn file<'a>(name: &'a str, data: &'a [u8]) -> TarMember<'a> {
    TarMember {
        name,
        kind: tar::EntryType::Regular,
        data,
        link: "",
    }
}

fn special<'a>(name: &'a str, kind: tar::EntryType, link: &'a str) -> TarMember<'a> {
    TarMember {
        name,
        kind,
        data: b"",
        link,
    }
}

fn sample() -> [(&'static str, &'static [u8]); 7] {
    [
        ("skin.toml", TOML.as_bytes()),
        ("skin.css", b"button { font-weight: bold; }"),
        ("LICENSE", b"CC0"),
        ("README.md", b"Sand"),
        (
            "icons/folder.svg",
            b"<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'/>",
        ),
        ("run.sh", b"#!/bin/sh\n"),
        (".git/config", b"[core]"),
    ]
}

const TAKEN: [&str; 5] = [
    "LICENSE",
    "README.md",
    "icons/folder.svg",
    "skin.css",
    "skin.toml",
];

#[test]
fn a_folder_a_zip_and_a_tar_gz_are_added_with_only_the_files_of_a_skin() {
    let place = Place::new();
    let folder = place.folder("sand", &sample());
    let nested: Vec<(String, &[u8])> = sample()
        .iter()
        .map(|(name, data)| (format!("sand/{name}"), *data))
        .collect();
    let nested: Vec<(&str, &[u8])> = nested.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let zip = place.zip("sand.zip", &nested);
    let mut members = vec![special("./", tar::EntryType::Directory, "")];
    members.extend(sample().iter().map(|(name, data)| file(name, data)));
    let tar = place.tar("sand.tar.gz", &members);
    for (number, source) in [folder, zip, tar].iter().enumerate() {
        let staged = place.prepare(source).unwrap();
        let summary = &staged.summary;
        assert_eq!(summary.name, "Sand");
        assert!(summary.light && summary.dark);
        assert!(summary.style_sheet);
        assert_eq!(summary.icons, 1);
        assert!(summary.problems.is_empty(), "{:?}", summary.problems);
        assert_eq!(summary.left_out_count, 2, "{:?}", summary.left_out);
        assert_eq!(staged.same_name.is_some(), number > 0);
        let id = staged.install(Existing::KeepBoth).unwrap();
        assert_eq!(id, ["Sand", "Sand 2", "Sand 3"][number]);
        assert_eq!(place.installed(&id), TAKEN);
        place.assert_clean();
    }
    let names: Vec<_> = custom_skins(&place.skins(), BUILTINS)
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(names, ["Sand", "Sand 2", "Sand 3"]);
}

#[test]
fn the_summary_counts_pictures_and_names_problems() {
    let place = Place::new();
    let toml = "base = \"gone\"\n[dark]\nwindow_bg = \"#000000\"\n[images]\nwindow = \"a.png\"\nfile_list = \"a.png\"\nheaderbar = \"missing.png\"\n";
    let folder = place.folder("night", &[("skin.toml", toml.as_bytes()), ("a.png", PNG)]);
    let summary = place.prepare(&folder).unwrap().summary.clone();
    assert_eq!(summary.name, "night", "the folder gives the name");
    assert!(summary.dark && !summary.light);
    assert_eq!(summary.pictures, 1);
    assert!(!summary.style_sheet);
    let problems = summary.problems.join("\n");
    assert!(problems.contains("missing.png"), "{problems}");
    assert!(problems.contains("gone"), "{problems}");
    assert!(!problems.contains("skin/"), "{problems}");
    place.assert_clean();
}

#[test]
fn a_skin_without_a_name_takes_that_of_its_archive() {
    let place = Place::new();
    let zip = place.zip("Blue sky.zip", &[("skin.css", b"button {}")]);
    assert_eq!(place.prepare(&zip).unwrap().summary.name, "Blue sky");
}

#[test]
fn names_that_leave_the_skin_are_refused() {
    let place = Place::new();
    for (number, name) in ["../evil", "a/../../evil", "/etc/evil", "..\\evil", "a\\b"]
        .iter()
        .enumerate()
    {
        let zip = place.zip(
            &format!("{number}.zip"),
            &[("skin.toml", TOML.as_bytes()), (name, b"x")],
        );
        let tar = place.tar(
            &format!("{number}.tar"),
            &[file("skin.toml", TOML.as_bytes()), file(name, b"x")],
        );
        // On Windows a backslash separates folders in a ZIP: see below.
        let inside = cfg!(windows) && *name == "a\\b";
        for source in (!inside).then_some(zip).into_iter().chain([tar]) {
            let error = place.refusal(&source);
            assert!(
                matches!(error, AddError::UnsafeName(_) | AddError::Clash(_)),
                "{name}: {error:?}"
            );
        }
    }
    assert!(!place.root.path().join("evil").exists());
    assert!(!place.config().join("evil").exists());
}

/// PowerShell 5.1 writes ZIP names with backslashes, so on Windows `a\b` in a
/// ZIP is the file `b` in the folder `a`: inside the skin, and no part of it.
#[cfg(windows)]
#[test]
fn a_backslash_name_in_a_zip_stays_inside_the_skin() {
    let place = Place::new();
    let zip = place.zip("a.zip", &[("skin.toml", TOML.as_bytes()), ("a\\b", b"x")]);
    let staged = place.prepare(&zip).unwrap();
    assert_eq!(staged.summary.left_out, ["a/b"]);
    let id = staged.install(Existing::KeepBoth).unwrap();
    assert_eq!(place.installed(&id), ["skin.toml"]);
    place.assert_clean();
}

#[test]
fn links_are_never_made_or_followed() {
    let place = Place::new();
    let tar = place.tar(
        "links.tar",
        &[
            file("skin.toml", TOML.as_bytes()),
            special("out.png", tar::EntryType::Symlink, "../../../etc/passwd"),
            special("in.png", tar::EntryType::Symlink, "skin.toml"),
            special("hard.png", tar::EntryType::Link, "skin.toml"),
        ],
    );
    let staged = place.prepare(&tar).unwrap();
    assert_eq!(staged.summary.left_out, ["hard.png", "in.png", "out.png"]);
    let id = staged.install(Existing::KeepBoth).unwrap();
    assert_eq!(place.installed(&id), ["skin.toml"]);
}

#[test]
fn a_member_below_a_link_is_refused() {
    let place = Place::new();
    let tar = place.tar(
        "below.tar",
        &[
            file("skin.toml", TOML.as_bytes()),
            special("dir", tar::EntryType::Symlink, "/tmp"),
            file("dir/a.png", PNG),
        ],
    );
    assert!(matches!(
        place.refusal(&tar),
        AddError::Clash(_) | AddError::UnsafeName(_)
    ));
}

#[test]
fn a_link_stored_again_under_a_taken_name_is_refused() {
    let place = Place::new();
    let tar = place.tar(
        "twice.tar",
        &[
            file("skin.toml", TOML.as_bytes()),
            special("skin.toml", tar::EntryType::Symlink, "/etc/passwd"),
        ],
    );
    assert!(matches!(place.refusal(&tar), AddError::Clash(_)));
}

#[cfg(unix)]
#[test]
fn links_and_pipes_in_a_folder_are_left_out() {
    let place = Place::new();
    let folder = place.folder("sand", &[("skin.toml", TOML.as_bytes())]);
    fs::write(place.input("secret.png"), PNG).unwrap();
    std::os::unix::fs::symlink(place.input("secret.png"), folder.join("secret.png")).unwrap();
    std::os::unix::fs::symlink(place.root.path(), folder.join("up")).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        folder.join("pipe.png"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    let staged = place.prepare(&folder).unwrap();
    assert_eq!(staged.summary.left_out, ["pipe.png", "secret.png", "up"]);
    let id = staged.install(Existing::KeepBoth).unwrap();
    assert_eq!(place.installed(&id), ["skin.toml"]);
}

#[test]
fn device_files_and_pipes_of_an_archive_are_left_out() {
    let place = Place::new();
    let tar = place.tar(
        "devices.tar",
        &[
            file("skin.toml", TOML.as_bytes()),
            special("zero.png", tar::EntryType::Char, ""),
            special("disk.png", tar::EntryType::Block, ""),
            special("pipe.png", tar::EntryType::Fifo, ""),
        ],
    );
    let id = place.install(&tar, Existing::KeepBoth);
    assert_eq!(place.installed(&id), ["skin.toml"]);
}

#[test]
fn too_much_data_and_bombs_are_refused() {
    let place = Place::new();
    let zeros = vec![0_u8; usize::try_from(MAX_BYTES).unwrap()];
    // Declared sizes over the limit.
    let zip = place.zip(
        "big.zip",
        &[("skin.toml", TOML.as_bytes()), ("a.png", &zeros)],
    );
    let tar = place.tar(
        "big.tar.gz",
        &[file("skin.toml", TOML.as_bytes()), file("a.png", &zeros)],
    );
    // A small archive that unpacks to more than a thousand times its size.
    let ratio = place.input("ratio.tar.zst");
    let mut builder = tar::Builder::new(Vec::new());
    for (name, data) in [
        ("skin.toml", TOML.as_bytes()),
        ("a.png", &zeros[..20_000_000]),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        builder.append_data(&mut header, name, data).unwrap();
    }
    let bytes = builder.into_inner().unwrap();
    fs::write(&ratio, zstd::encode_all(Cursor::new(bytes), 19).unwrap()).unwrap();
    assert!(matches!(place.refusal(&zip), AddError::TooLarge));
    assert!(matches!(place.refusal(&tar), AddError::TooLarge));
    let error = place.refusal(&ratio);
    assert!(error.message().contains("ratio"), "{error:?}");
    // A file that is too big to start with.
    let folder = place.folder("big", &[("skin.toml", TOML.as_bytes())]);
    let big = fs::File::create(folder.join("a.png")).unwrap();
    big.set_len(MAX_BYTES + 1).unwrap();
    assert!(matches!(place.refusal(&folder), AddError::TooLarge));
    let huge = place.input("huge.zip");
    fs::File::create(&huge)
        .unwrap()
        .set_len(MAX_BYTES + 1)
        .unwrap();
    assert!(matches!(place.refusal(&huge), AddError::TooLarge));
}

#[test]
fn a_tar_stream_that_goes_on_is_refused() {
    let place = Place::new();
    // Long names are data that no member declares.
    let long = vec![b'a'; 1_000_000];
    let members: Vec<TarMember<'_>> = (0..70)
        .map(|_| TarMember {
            name: "././@LongLink",
            kind: tar::EntryType::GNULongName,
            data: &long,
            link: "",
        })
        .collect();
    let tar = place.tar("long.tar", &members);
    let error = place.refusal(&tar);
    assert!(
        matches!(error, AddError::TooLarge | AddError::Vfs(_)),
        "{error:?}"
    );
}

#[test]
fn too_many_files_are_refused() {
    let place = Place::new();
    let names: Vec<String> = (0..MAX_ENTRIES).map(|n| format!("{n}.png")).collect();
    let mut files: Vec<(&str, &[u8])> = vec![("skin.toml", TOML.as_bytes())];
    files.extend(names.iter().map(|name| (name.as_str(), b"x".as_slice())));
    for source in [
        place.zip("many.zip", &files),
        place.tar(
            "many.tar",
            &files.iter().map(|(n, d)| file(n, d)).collect::<Vec<_>>(),
        ),
        place.folder("many", &files),
    ] {
        assert!(matches!(place.refusal(&source), AddError::TooMany));
    }
}

#[test]
fn folders_inside_folders_are_refused_before_their_names_cost_anything() {
    let place = Place::new();
    // Each near the longest name, in a first folder of its own.
    let deep: Vec<String> = (0..MAX_ENTRIES - 1)
        .map(|n| format!("{n}/{}x.png", "a/".repeat(2000)))
        .collect();
    let mut files: Vec<(&str, &[u8])> = vec![("skin.toml", TOML.as_bytes())];
    files.extend(deep.iter().map(|name| (name.as_str(), b"x".as_slice())));
    let zip = place.zip("deep.zip", &files);
    let tar = place.input("deep.tar.gz");
    let gzip = flate2::write::GzEncoder::new(
        fs::File::create(&tar).unwrap(),
        flate2::Compression::default(),
    );
    let mut builder = tar::Builder::new(gzip);
    for (name, data) in &files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        builder.append_data(&mut header, name, *data).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap();
    for source in [zip, tar] {
        // The fastest of a few tries: a busy computer may stall any one of them.
        assert!((0..3).any(|_| {
            let started = std::time::Instant::now();
            assert!(matches!(place.refusal(&source), AddError::TooDeep));
            started.elapsed() < std::time::Duration::from_secs(10)
        }));
    }
}

#[test]
fn folders_go_sixteen_deep_in_every_source_hidden_ones_too() {
    let place = Place::new();
    let allowed = format!("{}a.png", "a/".repeat(MAX_FOLDERS_DEEP));
    let deeper = format!("{}a.png", "a/".repeat(MAX_FOLDERS_DEEP + 1));
    let hidden = format!("{}a.png", ".a/".repeat(MAX_FOLDERS_DEEP + 1));
    let toml = TOML.as_bytes();
    let files: [(&str, &[u8]); 2] = [("skin.toml", toml), (&allowed, PNG)];
    for source in [
        place.folder("fits", &files),
        place.zip("fits.zip", &files),
        place.tar("fits.tar", &files.map(|(n, d)| file(n, d))),
    ] {
        drop(place.prepare(&source).unwrap());
    }
    for (number, name) in [&deeper, &hidden].into_iter().enumerate() {
        let files: [(&str, &[u8]); 2] = [("skin.toml", toml), (name, PNG)];
        for source in [
            place.zip(&format!("{number}.zip"), &files),
            place.tar(&format!("{number}.tar"), &files.map(|(n, d)| file(n, d))),
        ] {
            assert!(
                matches!(place.refusal(&source), AddError::TooDeep),
                "{name}"
            );
        }
    }
    let folder = place.folder("deeper", &[("skin.toml", toml), (&deeper, PNG)]);
    assert!(matches!(place.refusal(&folder), AddError::TooDeep));
}

#[test]
fn nothing_shown_can_reorder_or_hide_text() {
    let marks = "\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}\u{200e}\u{200f}\u{061c}\u{2028}\u{2029}\u{7}";
    assert_eq!(shown(&format!("a{marks}b\nc"), 100), "ab c");
    let clean = |text: &str| assert!(!text.contains(|c| marks.contains(c)), "{text:?}");

    let place = Place::new();
    let toml = "name = \"Sa\\u202End\\u2066\"\nbase = \"g\\u202Eone\"\n\"k\\u2028ey\" = 1\n";
    let other = "x\u{202e}gpj.exe";
    let zip = place.zip("sand.zip", &[("skin.toml", toml.as_bytes()), (other, b"x")]);
    let staged = place.prepare(&zip).unwrap();
    let summary = staged.summary.clone();
    assert_eq!(summary.name, "Sand");
    assert_eq!(summary.left_out, ["xgpj.exe"]);
    summary.problems.iter().for_each(|problem| clean(problem));
    let id = staged.install(Existing::KeepBoth).unwrap();
    assert_eq!(id, "Sand");
    for (_, name) in custom_skins(&place.skins(), BUILTINS) {
        clean(&name);
    }
    let unsafe_name = place.zip("bad.zip", &[("skin.toml", b""), ("../\u{202e}x", b"x")]);
    clean(&place.refusal(&unsafe_name).message());
}

#[test]
fn a_source_holds_exactly_one_skin() {
    let place = Place::new();
    let toml = TOML.as_bytes();
    let two = place.zip("two.zip", &[("a/skin.toml", toml), ("b/skin.toml", toml)]);
    let nested = place.zip("nested.zip", &[("skin.toml", toml), ("b/skin.toml", toml)]);
    assert!(matches!(place.refusal(&two), AddError::TwoSkins));
    assert!(matches!(place.refusal(&nested), AddError::TwoSkins));
    let none = place.zip("none.zip", &[("readme.txt", b"x")]);
    let deep = place.zip("deep.zip", &[("a/b/skin.toml", toml)]);
    let beside = place.zip("beside.zip", &[("a/skin.toml", toml), ("b/a.png", PNG)]);
    for source in [none, deep, beside] {
        assert!(
            matches!(place.refusal(&source), AddError::NoSkin),
            "{source:?}"
        );
    }
    // What macOS adds, and files beside the folder, do not count.
    let mac = place.zip(
        "mac.zip",
        &[
            ("a/skin.toml", toml),
            ("__MACOSX/a/._skin.toml", b"x"),
            ("LICENSE", b"x"),
        ],
    );
    let id = place.install(&mac, Existing::KeepBoth);
    assert_eq!(place.installed(&id), ["skin.toml"]);
}

#[test]
fn names_that_differ_only_in_case_are_refused() {
    let place = Place::new();
    let toml = TOML.as_bytes();
    let files: [(&str, &[u8]); 3] = [
        ("skin.toml", toml),
        ("Icons/a.png", PNG),
        ("icons/b.png", PNG),
    ];
    let zip = place.zip("case.zip", &files);
    let tar = place.tar("case.tar", &files.map(|(n, d)| file(n, d)));
    for source in [zip, tar] {
        assert!(matches!(place.refusal(&source), AddError::Clash(_)));
    }
    #[cfg(target_os = "linux")]
    {
        let folder = place.folder(
            "case",
            &[("skin.toml", toml), ("A.png", PNG), ("a.png", PNG)],
        );
        assert!(matches!(place.refusal(&folder), AddError::Clash(_)));
    }
}

#[test]
fn a_broken_skin_toml_is_refused() {
    let place = Place::new();
    let large = vec![b'#'; 70_000];
    for (name, data) in [
        ("syntax", b"name = ".as_slice()),
        ("binary", b"\xff\xfe".as_slice()),
        ("large", large.as_slice()),
    ] {
        let folder = place.folder(name, &[("skin.toml", data)]);
        let error = place.refusal(&folder);
        assert!(
            matches!(error, AddError::BrokenToml(_)),
            "{name}: {error:?}"
        );
        assert!(error.message().contains("skin.toml"), "{}", error.message());
    }
}

#[test]
fn other_files_and_protected_archives_are_refused() {
    let place = Place::new();
    let text = place.input("skin.toml");
    fs::write(&text, TOML).unwrap();
    assert!(matches!(place.refusal(&text), AddError::Unsupported));
    let seven = place.input("skin.7z");
    fs::write(&seven, b"7z\xbc\xaf'\x1c\0\0\0\0").unwrap();
    assert!(matches!(place.refusal(&seven), AddError::Unsupported));
    let locked = place.input("locked.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&locked).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .with_aes_encryption(zip::AesMode::Aes256, "secret");
    zip.start_file("skin.toml", options).unwrap();
    zip.write_all(TOML.as_bytes()).unwrap();
    zip.finish().unwrap();
    assert!(matches!(place.refusal(&locked), AddError::Encrypted));
    let cut = place.input("cut.tar.gz");
    let whole = place.tar("whole.tar.gz", &[file("skin.toml", TOML.as_bytes())]);
    let bytes = fs::read(whole).unwrap();
    fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
    assert!(matches!(place.refusal(&cut), AddError::Vfs(_)));
}

#[test]
fn cancelling_and_dropping_leave_nothing() {
    let place = Place::new();
    let zip = place.zip("sand.zip", &sample());
    let cancel = CancelToken::default();
    cancel.cancel();
    let error = prepare(&zip, &place.skins(), BUILTINS, &cancel).unwrap_err();
    assert!(error.is_cancelled(), "{error:?}");
    assert!(matches!(error, AddError::Vfs(VfsError::Cancelled)));
    place.assert_clean();
    drop(place.prepare(&zip).unwrap());
    place.assert_clean();
    assert!(!place.skins().exists(), "nothing was installed");
}

#[test]
fn an_install_that_fails_leaves_the_old_skin_and_nothing_else() {
    let place = Place::new();
    let zip = place.zip("sand.zip", &sample());
    let id = place.install(&zip, Existing::KeepBoth);
    fs::write(place.skins().join(&id).join("mine"), b"x").unwrap();
    let staged = place.prepare(&zip).unwrap();
    // The old skin went away meanwhile: nothing to move aside.
    fs::rename(place.skins().join(&id), place.input("moved")).unwrap();
    assert!(staged.install(Existing::Replace).is_err());
    place.assert_clean();
}

#[test]
fn replacing_takes_the_folder_of_the_old_skin() {
    let place = Place::new();
    let old = place.folder(
        "old",
        &[("skin.toml", b"name = \"SAND\"\n"), ("old.png", PNG)],
    );
    let id = place.install(&old, Existing::KeepBoth);
    let zip = place.zip("sand.zip", &sample());
    let staged = place.prepare(&zip).unwrap();
    assert_eq!(staged.same_name.as_deref(), Some(id.as_str()));
    assert_eq!(staged.install(Existing::Replace).unwrap(), id);
    assert_eq!(place.installed(&id), TAKEN);
    assert_eq!(custom_skins(&place.skins(), BUILTINS).len(), 1);
    place.assert_clean();
}

#[test]
fn built_in_ids_are_not_taken() {
    let place = Place::new();
    for name in ["ledger", "Adwaita", "desktop"] {
        let toml = format!("name = \"{name}\"\n");
        let folder = place.folder(name, &[("skin.toml", toml.as_bytes())]);
        let id = place.install(&folder, Existing::Replace);
        assert_eq!(id, format!("{name} 2"));
    }
}

#[test]
fn a_skin_is_removed_only_when_it_is_yours() {
    let place = Place::new();
    let zip = place.zip("sand.zip", &sample());
    let id = place.install(&zip, Existing::KeepBoth);
    for other in ["ledger", "desktop", "..", "../skins", "nothing"] {
        let error = remove(&place.skins(), other, BUILTINS, false, &BasicPlatform).unwrap_err();
        assert!(matches!(error, AddError::NotCustom), "{other}");
    }
    remove(&place.skins(), &id, BUILTINS, false, &BasicPlatform).unwrap();
    assert!(!place.skins().join(&id).exists());
}

#[cfg(unix)]
#[test]
fn removing_a_linked_skin_keeps_what_it_points_to() {
    let place = Place::new();
    let folder = place.folder("sand", &[("skin.toml", TOML.as_bytes())]);
    fs::create_dir_all(place.skins()).unwrap();
    std::os::unix::fs::symlink(&folder, place.skins().join("sand")).unwrap();
    remove(&place.skins(), "sand", BUILTINS, false, &BasicPlatform).unwrap();
    assert!(folder.join("skin.toml").exists());
    assert!(fs::symlink_metadata(place.skins().join("sand")).is_err());
}

#[test]
fn what_a_skin_is_made_of() {
    for name in [
        "skin.toml",
        "skin.css",
        "LICENSE",
        "Licence.txt",
        "COPYING.LESSER",
        "LICENSE-icons.md",
        "icons/index.theme",
        "icons/scalable/places/folder.SVG",
        "a/b.jpeg",
    ] {
        let expected = name != "COPYING.LESSER";
        assert_eq!(is_taken(Path::new(name)), expected, "{name}");
    }
    for name in [
        "a/skin.toml",
        "index.theme",
        "readme.sh",
        "licensed",
        "x.desktop",
        "icons/a.gif",
        "a.ttf",
    ] {
        assert!(!is_taken(Path::new(name)), "{name}");
    }
}

#[test]
fn folder_names_are_safe() {
    for (name, folder) in [
        ("Sand", "Sand"),
        ("../../x", "x"),
        ("con", "con_"),
        ("NUL.txt", "NUL_.txt"),
        ("a/b\\c:d*e?", "a-b-c-d-e"),
        (" dots. . ", "dots"),
        ("...", "skin"),
        ("", "skin"),
        ("Ünï 雪", "Ünï 雪"),
    ] {
        assert_eq!(safe_folder_name(name), folder, "{name:?}");
    }
}

proptest! {
    #[test]
    fn any_name_gives_a_folder_every_system_takes(name in "\\PC{0,200}|(?s).{0,40}|(con|PRN|aux|nul|com1|lpt9)[ .]{0,3}.{0,3}") {
        let folder = safe_folder_name(&name);
        prop_assert!(!folder.is_empty() && folder.len() <= 101, "{folder:?}");
        prop_assert!(!folder.starts_with(['.', ' ']) && !folder.ends_with(['.', ' ']));
        prop_assert!(!folder.contains(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c)));
        let windows = lcmd_formats::archive::member_names::windows_component(&folder);
        prop_assert_eq!(&*windows, folder.as_str());
    }
}
