//! CD images (CUE sheets with BIN track files, raw CD images) through
//! `ArchiveVfs`: fixtures made with genisoimage (`fixtures/cue/`) open like
//! their ISO source, audio tracks read as WAV files, missing or unsafe track
//! files and nested sheets say why, raw `.bin` files open by content, and the
//! Unpack and Test jobs work through the same listing.
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/cue_builder.rs"]
mod cue_builder;
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[cfg(unix)]
#[path = "../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;
#[path = "support/read_only_conformance.rs"]
mod support;

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::property::PropertyValue;
use lcmd_core::vfs::archive::{is_archive_file, is_archive_name, keys};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{
    BasicPlatform, CancelToken, Entry, EntryKind, FsKind, Location, TestArchive, Unpack, Vfs,
    VfsError,
};

const README: &[u8] = b"hello from a cue sheet\n";
const LONG: &[u8] = b"a long name, made by genisoimage\n";

fn numbers() -> Vec<u8> {
    let mut text = String::new();
    for n in 1..=3000 {
        writeln!(text, "{n}").unwrap();
    }
    text.into_bytes()
}

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn names(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect()
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut reader = vfs.open_read(location).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn error_text(result: Result<Vec<Entry>, VfsError>) -> String {
    match result {
        Ok(entries) => panic!("listed {:?}", names(&entries)),
        Err(error) => error.to_string(),
    }
}

/// Writes the fixture files `names` (without `.zst`) of `fixtures/cue/` into `dir`.
fn unpack_fixtures(dir: &Path, names: &[&str]) {
    for name in names {
        std::fs::write(dir.join(name), fixtures::decompressed("cue", name)).unwrap();
    }
}

/// The checks every data track passes: the files of the ISO source with their
/// Rock Ridge names.
fn check_data(vfs: &ArchiveVfs, container: &Location, folder: &str) {
    let prefix = |path: &str| {
        if folder.is_empty() {
            path.to_owned()
        } else {
            format!("{folder}/{path}")
        }
    };
    assert_eq!(
        names(&list(vfs, &at(container, folder)).unwrap()),
        ["README.TXT", "docs"]
    );
    assert_eq!(
        names(&list(vfs, &at(container, &prefix("docs"))).unwrap()),
        ["Long file name.txt", "numbers.txt"]
    );
    assert_eq!(
        read_all(vfs, &at(container, &prefix("README.TXT"))).unwrap(),
        README
    );
    assert_eq!(
        read_all(vfs, &at(container, &prefix("docs/Long file name.txt"))).unwrap(),
        LONG
    );
    assert!(read_all(vfs, &at(container, &prefix("docs/numbers.txt"))).unwrap() == numbers());
}

#[test]
fn data_tracks_of_every_mode_read_like_the_iso() {
    for name in ["mode1-2048", "mode1-2352", "mode2-2352"] {
        let dir = tempfile::tempdir().unwrap();
        unpack_fixtures(
            dir.path(),
            &[&format!("{name}.cue"), &format!("{name}.bin")],
        );
        let cue = dir.path().join(format!("{name}.cue"));
        assert!(is_archive_name(&format!("{name}.cue")));
        let vfs = ArchiveVfs::default();
        let container = Location::local(&cue);
        check_data(&vfs, &container, "");
        let info = vfs.info(&at(&container, ""));
        assert_eq!(info.kind, FsKind::from_static("archive/cue"), "{name}");
        assert_eq!(
            vfs.volume_label(&container, &CancelToken::default())
                .unwrap()
                .as_deref(),
            Some("LCMD CUE")
        );
    }
}

#[test]
fn mixed_mode_discs_list_their_tracks() {
    let dir = tempfile::tempdir().unwrap();
    unpack_fixtures(dir.path(), &["mixed.cue", "mixed.bin"]);
    let vfs = ArchiveVfs::default();
    let container = Location::local(dir.path().join("mixed.cue"));
    let root = list(&vfs, &at(&container, "")).unwrap();
    assert_eq!(names(&root), ["Track 01", "Track 02.wav", "Track 03.wav"]);
    assert!(root[0].is_dir());
    assert_eq!(root[1].size, Some(44 + 20 * 2352));
    assert_eq!(root[2].size, Some(44 + 10 * 2352));
    assert_eq!(
        root[1].property(keys::COMMENT),
        Some(PropertyValue::text("Generator – Sine"))
    );
    assert_eq!(
        root[1].property(keys::METHOD),
        Some(PropertyValue::text("AUDIO"))
    );
    assert_eq!(
        root[0].property(keys::METHOD),
        Some(PropertyValue::text("MODE1/2352"))
    );
    assert_eq!(
        vfs.volume_label(&container, &CancelToken::default())
            .unwrap()
            .as_deref(),
        Some("Mixed mode")
    );
    check_data(&vfs, &container, "Track 01");
    // The audio of track 2 lies after the data and the 150-sector pregap.
    let bin = std::fs::read(dir.path().join("mixed.bin")).unwrap();
    let data = bin.len() - (150 + 20 + 10) * 2352;
    let wav = read_all(&vfs, &at(&container, "Track 02.wav")).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert!(wav[44..] == bin[data + 150 * 2352..data + 170 * 2352]);
    let wav = read_all(&vfs, &at(&container, "Track 03.wav")).unwrap();
    assert!(wav[44..] == bin[data + 170 * 2352..]);
}

/// The PCM of a WAV file made by lcmd, checking its header.
fn pcm(wav: &[u8]) -> &[u8] {
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(&wav[36..40], b"data");
    let len = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
    assert_eq!(len, wav.len() - 44);
    &wav[44..]
}

#[test]
fn audio_only_discs_split_files_motorola_and_wave() {
    let dir = tempfile::tempdir().unwrap();
    unpack_fixtures(
        dir.path(),
        &[
            "mixed.cue",
            "mixed.bin",
            "split.cue",
            "Split (Track 1).bin",
            "split (Track 2).bin",
            "motorola.cue",
            "motorola.bin",
            "wave.cue",
            "wave.wav",
        ],
    );
    let vfs = ArchiveVfs::default();
    let mixed = Location::local(dir.path().join("mixed.cue"));
    let sine20 = read_all(&vfs, &at(&mixed, "Track 02.wav")).unwrap();
    let sine10 = read_all(&vfs, &at(&mixed, "Track 03.wav")).unwrap();

    // One file per track; the data file is found despite its letter case.
    let split = Location::local(dir.path().join("split.cue"));
    assert_eq!(
        names(&list(&vfs, &at(&split, "")).unwrap()),
        ["Track 01", "Track 02.wav"]
    );
    check_data(&vfs, &split, "Track 01");
    assert!(read_all(&vfs, &at(&split, "Track 02.wav")).unwrap() == sine20);

    // Big-endian samples come out little-endian.
    let motorola = Location::local(dir.path().join("motorola.cue"));
    assert_eq!(
        names(&list(&vfs, &at(&motorola, "")).unwrap()),
        ["Track 01.wav", "Track 02.wav"]
    );
    assert!(pcm(&read_all(&vfs, &at(&motorola, "Track 01.wav")).unwrap()) == pcm(&sine20));
    assert!(pcm(&read_all(&vfs, &at(&motorola, "Track 02.wav")).unwrap()) == pcm(&sine10));
    assert_eq!(
        vfs.volume_label(&motorola, &CancelToken::default())
            .unwrap()
            .as_deref(),
        Some("Big endian")
    );

    // A WAVE track file: its PCM data with a header of our own.
    let wave = Location::local(dir.path().join("wave.cue"));
    assert_eq!(
        names(&list(&vfs, &at(&wave, "")).unwrap()),
        ["Track 01.wav"]
    );
    assert!(read_all(&vfs, &at(&wave, "Track 01.wav")).unwrap() == sine20);
}

#[test]
fn missing_and_unsafe_track_files_say_why() {
    let dir = tempfile::tempdir().unwrap();
    unpack_fixtures(dir.path(), &["mode1-2352.bin"]);
    let vfs = ArchiveVfs::default();
    let sheet = |name: &str, file: &str| {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            format!("FILE \"{file}\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n"),
        )
        .unwrap();
        Location::local(path)
    };
    let missing = sheet("missing.cue", "missing.bin");
    let text = error_text(list(&vfs, &at(&missing, "")));
    assert!(
        text.contains("missing.bin") && text.contains("not found"),
        "{text}"
    );
    for unsafe_name in ["../mode1-2352.bin", "/etc/passwd", "C:\\x.bin", "sub/x.bin"] {
        let location = sheet("unsafe.cue", unsafe_name);
        let text = error_text(list(&vfs, &at(&location, "")));
        assert!(text.contains("outside its folder"), "{unsafe_name}: {text}");
    }
    // The only file of a sheet, renamed: the `.bin` named like the sheet.
    std::fs::copy(
        dir.path().join("mode1-2352.bin"),
        dir.path().join("renamed.bin"),
    )
    .unwrap();
    let renamed = sheet("renamed.cue", "Original name.bin");
    check_data(&vfs, &renamed, "");
    // A sheet whose indexes lie beyond its file.
    let path = dir.path().join("long.cue");
    std::fs::write(
        &path,
        "FILE \"mode1-2352.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n\
         TRACK 02 AUDIO\nINDEX 01 70:00:00\n",
    )
    .unwrap();
    let text = error_text(list(&vfs, &at(&Location::local(path), "")));
    assert!(text.contains("beyond the end"), "{text}");
    // A data track without a file system: the reason when its folder is listed.
    let path = dir.path().join("audio-as-data.cue");
    unpack_fixtures(dir.path(), &["motorola.bin"]);
    std::fs::write(
        &path,
        "FILE \"motorola.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n\
         TRACK 02 AUDIO\nINDEX 01 00:00:20\n",
    )
    .unwrap();
    let location = Location::local(path);
    assert_eq!(
        names(&list(&vfs, &at(&location, "")).unwrap()),
        ["Track 01", "Track 02.wav"]
    );
    let text = error_text(list(&vfs, &at(&location, "Track 01")));
    assert!(text.contains("no ISO 9660 file system"), "{text}");
}

#[test]
fn raw_bin_files_open_by_content() {
    let dir = tempfile::tempdir().unwrap();
    unpack_fixtures(
        dir.path(),
        &[
            "mode1-2352.bin",
            "mode2-2352.bin",
            "mode1-2048.bin",
            "motorola.bin",
        ],
    );
    let vfs = ArchiveVfs::default();
    for name in ["mode1-2352.bin", "mode2-2352.bin"] {
        let path = dir.path().join(name);
        assert!(!is_archive_name(name));
        assert!(is_archive_file(name, Some(&path)), "{name}");
        let container = Location::local(&path);
        check_data(&vfs, &container, "");
        assert_eq!(
            vfs.info(&at(&container, "")).kind,
            FsKind::from_static("archive/bin")
        );
    }
    // 2048-byte sectors and audio are not raw CD images with a file system.
    for name in ["mode1-2048.bin", "motorola.bin"] {
        assert!(
            !is_archive_file(name, Some(&dir.path().join(name))),
            "{name}"
        );
    }
    // Raw sectors without a file system say why.
    let mut raw = cue_builder::raw_sectors(&vec![0; 40 * 2048], 1);
    raw.truncate(20 * 2352);
    let path = dir.path().join("empty.bin");
    std::fs::write(&path, &raw).unwrap();
    assert!(!is_archive_file("empty.bin", Some(&path)));
    let text = error_text(list(&vfs, &at(&Location::local(&path), "")));
    assert!(text.contains("no ISO 9660 file system"), "{text}");
}

#[test]
fn cue_sheets_inside_archives_are_refused_raw_images_open() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("discs.zip");
    {
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for name in ["mode1-2352.cue", "mode1-2352.bin"] {
            zip.start_file(name, options).unwrap();
            zip.write_all(&fixtures::decompressed("cue", name)).unwrap();
        }
        zip.finish().unwrap();
    }
    let vfs = ArchiveVfs::default();
    let zip = Location::local(&zip_path);
    let text = error_text(list(&vfs, &at(&at(&zip, "mode1-2352.cue"), "")));
    assert!(text.contains("inside another archive"), "{text}");
    check_data(&vfs, &at(&zip, "mode1-2352.bin"), "");
}

fn await_job(operation: impl Operation + 'static) -> Outcome {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(30))
            && event_id == id
        {
            return outcome;
        }
    }
}

fn tree(root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(root.join(&folder)).unwrap() {
            let entry = entry.unwrap();
            let path = folder.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                stack.push(path.clone());
            }
            // Slash-separated on every platform.
            paths.push(path.to_string_lossy().replace('\\', "/"));
        }
    }
    paths.sort();
    paths
}

#[test]
fn unpack_and_test_go_through_the_listing() {
    let dir = tempfile::tempdir().unwrap();
    unpack_fixtures(dir.path(), &["mixed.cue", "mixed.bin", "mode2-2352.bin"]);
    let target = dir.path().join("out");
    let outcome = await_job(Unpack::new(dir.path().join("mixed.cue"), &target));
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(
        tree(&target),
        [
            "Track 01",
            "Track 01/README.TXT",
            "Track 01/docs",
            "Track 01/docs/Long file name.txt",
            "Track 01/docs/numbers.txt",
            "Track 02.wav",
            "Track 03.wav",
        ]
    );
    assert!(std::fs::read(target.join("Track 01/docs/numbers.txt")).unwrap() == numbers());
    let vfs = ArchiveVfs::default();
    let container = Location::local(dir.path().join("mixed.cue"));
    assert!(
        std::fs::read(target.join("Track 02.wav")).unwrap()
            == read_all(&vfs, &at(&container, "Track 02.wav")).unwrap()
    );
    // One selected track.
    let selected = dir.path().join("selected");
    let mut unpack = Unpack::new(dir.path().join("mixed.cue"), &selected);
    unpack.selected = Some(vec![PathBuf::from("Track 03.wav")]);
    let outcome = await_job(unpack);
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(tree(&selected), ["Track 03.wav"]);
    // A raw image.
    let raw = dir.path().join("raw");
    let outcome = await_job(Unpack::new(dir.path().join("mode2-2352.bin"), &raw));
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(std::fs::read(raw.join("README.TXT")).unwrap(), README);
    // Test reads everything; a track file cut short of its last track fails it.
    let outcome = await_job(TestArchive::new(dir.path().join("mixed.cue")));
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    let bin = dir.path().join("mixed.bin");
    let len = std::fs::metadata(&bin).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&bin)
        .unwrap()
        .set_len(len - 15 * 2352)
        .unwrap();
    let outcome = await_job(TestArchive::new(dir.path().join("mixed.cue")));
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    unpack_fixtures(dir.path(), &["mixed.cue", "mixed.bin"]);
    let vfs = ArchiveVfs::default();
    let container = Location::local(dir.path().join("mixed.cue"));
    let root = at(&container, "");
    support::read_only_info_and_properties(&vfs, &root);
    support::read_only_file_io(&vfs, &at(&container, "Track 01/README.TXT"), README);
    support::read_only_refuses_writes(
        &vfs,
        &at(&container, "Track 01/README.TXT"),
        &at(&container, "new.txt"),
    );
    support::read_only_errors_and_cancellation(
        &vfs,
        &root,
        &at(&container, "Track 01/README.TXT"),
        &at(&container, "missing"),
    );
    assert!(list(&vfs, &at(&container, "Track 02.wav")).is_err());
    let entry = vfs.stat(&at(&container, "Track 02.wav")).unwrap();
    assert!(matches!(entry.kind, EntryKind::File));
}

/// On Unix a `\\` is a character of a name: the file is unpacked under the name
/// the panel shows, not into a folder.
#[cfg(unix)]
#[test]
fn a_backslash_in_a_name_is_unpacked_as_shown() {
    let dir = tempfile::tempdir().unwrap();
    let mut built = iso_builder::IsoBuilder::new("names")
        .file("aaaa.txt", b"1")
        .build();
    let name = built.records["aaaa.txt"].system_use + 44;
    assert_eq!(&built.bytes[name..name + 2], b"NM");
    built.bytes[name + 6] = b'\\';
    std::fs::write(dir.path().join("track.bin"), &built.bytes).unwrap();
    let cue = dir.path().join("disc.cue");
    std::fs::write(
        &cue,
        "FILE \"track.bin\" BINARY\n  TRACK 01 MODE1/2048\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    let shown = names(&list(&ArchiveVfs::default(), &at(&Location::local(&cue), "")).unwrap());
    assert_eq!(shown, ["a\\aa.txt"]);
    let whole = dir.path().join("whole");
    assert_eq!(await_job(Unpack::new(&cue, &whole)), Outcome::Ok);
    let selected = dir.path().join("selected");
    let job = Unpack::new(&cue, &selected).selected(vec!["a\\aa.txt".into()]);
    assert_eq!(await_job(job), Outcome::Ok);
    for target in [whole, selected] {
        assert_eq!(std::fs::read(target.join("a\\aa.txt")).unwrap(), b"1");
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
    }
}
