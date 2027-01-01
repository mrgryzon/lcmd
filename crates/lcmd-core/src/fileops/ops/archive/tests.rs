use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::file_id::FileId;
use crate::jobs::{Answer, ConflictPolicy, Operation, Outcome};
use crate::{Location, PasswordError, VfsError};

use super::external::{
    ExternalEntry, StagedFiles, parse_external_listing, seven_zip_command, staged_names,
    test_seven_zip_arguments, test_unrar_arguments,
};
use super::extract::symlink_target_safe;
#[cfg(unix)]
use super::extract::{open_staged_folders, process_umask, set_folder_metadata};
use super::limits::{COPY_BUFFER, MAX_RATIO};
use super::names::external_member;
use super::time::{
    dos_date, dos_fields_at, dos_local_time, dos_time, exfat_fields_at, exfat_time, zip_datetime,
    zip_datetime_at, zip_item_modified, zip_timestamp, zip_timestamp_at,
};
use super::zip_extract::with_utc_mtime;
use super::{AddToArchive, DeleteFromZip, Pack, PackFormat, PackOptions, TestArchive, Unpack};
#[cfg(windows)]
use std::io::{BufRead, BufReader};

use crate::{BasicPlatform, Encryption, JobManager, Password, VfsRegistry};
use std::process::Command;
use std::sync::Arc;
use std::thread;

fn parse_listing(text: &str) -> Result<Vec<ExternalEntry>, VfsError> {
    parse_external_listing(
        text.as_bytes(),
        Path::new("disc.iso"),
        Path::new("list.txt"),
        &crate::CancelToken::default(),
    )
}

#[test]
fn stored_dos_names_map_to_their_decoded_paths() {
    let archive = Path::new("dos.rar");
    let entry = |decoded: &str, stored: Option<&[u8]>| ExternalEntry {
        path: external_member(decoded, archive).unwrap(),
        renamed: false,
        symlink: false,
        dir: false,
        size: 1,
        stored: stored.map(<[u8]>::to_vec),
        link: None,
        odd_name: false,
        modified: None,
    };
    let entries = [
        entry("DêR/çü.TXT", Some(b"D\x88R/\x87\x81.TXT")),
        entry("AêB.TXT", Some(b"A\x88B.TXT")),
        entry("PLAIN.TXT", None),
    ];
    let staged = staged_names(&entries, archive);
    // Windows arguments are UTF-16: a stored name that is not UTF-8 cannot be
    // passed to the tool and is refused (7-Zip for Windows never lists one, it
    // decodes such names itself).
    #[cfg(not(unix))]
    assert!(staged.is_err());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let staged = staged.unwrap();
        let at = |bytes: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
        // The folder is mapped too, although it is not an entry of its own.
        assert_eq!(staged.get(&at(b"D\x88R")), Some(&PathBuf::from("DêR")));
        assert_eq!(
            staged.get(&at(b"D\x88R/\x87\x81.TXT")),
            Some(&PathBuf::from("DêR/çü.TXT"))
        );
        assert_eq!(
            staged.get(&at(b"A\x88B.TXT")),
            Some(&PathBuf::from("AêB.TXT"))
        );
        assert_eq!(staged.len(), 3);
    }
    // A stored name whose structure differs from its decoded path, or a folder
    // stored once but decoded into two places, refuses the archive.
    for entries in [
        vec![entry("AêB.TXT", Some(b"x/A\x88B.TXT"))],
        vec![entry("a/b", Some(b"a/../b"))],
        vec![entry("a/b", Some(b"./b"))],
        vec![entry("a/b", Some(b"/b"))],
        vec![
            entry("DêR/a", Some(b"D\x88R/a")),
            entry("DłR/b", Some(b"D\x88R/b")),
        ],
    ] {
        assert!(staged_names(&entries, archive).is_err(), "{entries:?}");
    }
    // Decoded names get the same checks as any listed name: a traversal stays one.
    for decoded in ["../ê.TXT", "ê/../../x", "/ê", ""] {
        assert!(external_member(decoded, archive).is_err(), "{decoded}");
    }
}

#[test]
fn listings_of_udf_images_give_folders_no_size() {
    // As 7-Zip lists a UDF disc image: folders with an empty size.
    let entries = parse_listing(
        "Type = Udf\n----------\nPath = boot\nFolder = +\nSize = \nPacked Size = \n\n\
             Path = boot/bcd\nFolder = -\nSize = 5\nPacked Size = 2048\n",
    )
    .unwrap();
    let summary: Vec<_> = entries
        .iter()
        .map(|entry| (entry.path.clone(), entry.size))
        .collect();
    assert_eq!(
        summary,
        [(PathBuf::from("boot"), 0), (PathBuf::from("boot/bcd"), 5)]
    );
    // A file without a size, or with an empty one, is refused.
    for listing in [
        "----------\nPath = a.txt\nFolder = -\nSize = \n",
        "----------\nPath = a.txt\n\nPath = b.txt\nSize = 1\n",
    ] {
        let error = parse_listing(listing).unwrap_err().to_string();
        assert!(error.contains("has no size"), "{error}");
    }
    let error = parse_listing("----------\nPath = a.txt\nSize = x\n")
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid entry size"), "{error}");
    // Names the tool would have to write somewhere else are refused (the
    // browser shows them under safe names); `:` is a name character.
    assert!(parse_listing("----------\nPath = ../a.txt\nSize = 1\n").is_err());
    assert!(parse_listing("----------\nPath = /a.txt\nSize = 1\n").is_err());
    #[cfg(unix)]
    assert_eq!(
        parse_listing("----------\nPath = a:b.txt\nSize = 1\n").unwrap()[0].path,
        PathBuf::from("a:b.txt")
    );
}

#[test]
fn zip_times_are_local_wall_clock_times_and_read_back_as_the_same_instant() {
    // 2026-12-10 13:30:06 UTC (DOS times have two second resolution).
    let utc = UNIX_EPOCH + Duration::from_secs(1_796_909_406);
    for offset in [-5 * 3_600, 0, 2 * 3_600 + 1_800, 9 * 3_600] {
        let stored = zip_timestamp_at(utc, |_| offset);
        let wall = i64::from(stored.hour()) * 3_600
            + i64::from(stored.minute()) * 60
            + i64::from(stored.second());
        let expected = (13 * 3_600 + 30 * 60 + 6 + offset).rem_euclid(86_400);
        assert_eq!(wall, expected, "offset {offset}");
        assert_eq!(
            zip_datetime_at(stored, |_| offset),
            Some(UNIX_EPOCH + Duration::from_secs(1_796_909_406)),
            "offset {offset}"
        );
    }
    let east = zip_timestamp_at(utc, |_| 9 * 3_600);
    assert_eq!((east.day(), east.hour()), (10, 22));
    let west = zip_timestamp_at(utc, |_| -5 * 3_600);
    assert_eq!((west.day(), west.hour(), west.minute()), (10, 8, 30));
}

#[test]
fn dos_fields_are_local_wall_clock_times_and_clamped() {
    // 2026-12-10 13:30:07.250 UTC.
    let utc = UNIX_EPOCH + Duration::from_millis(1_796_909_407_250);
    let (date, time, hundredths) = dos_fields_at(utc, |_| 0);
    assert_eq!(date, dos_date(2026, 12, 10));
    assert_eq!(time, dos_time(13, 30, 6));
    assert_eq!(hundredths, 125);
    assert_eq!(
        dos_local_time(date, time),
        Some(UNIX_EPOCH + Duration::from_secs(1_796_909_406))
    );
    let (date, time, _) = dos_fields_at(utc, |_| 11 * 3_600);
    assert_eq!(date & 0x1F, 11);
    assert_eq!(time >> 11, 0);
    let (date, time, _) = dos_fields_at(utc, |_| -14 * 3_600);
    assert_eq!((date & 0x1F, time >> 11), (9, 23));
    assert_eq!(
        dos_fields_at(UNIX_EPOCH, |_| 0),
        (dos_date(1980, 1, 1), 0, 0)
    );
    // Far beyond 2107, but within what a Windows `SystemTime` can hold.
    let far = UNIX_EPOCH + Duration::from_secs(1 << 38);
    assert_eq!(dos_fields_at(far, |_| 0).0, dos_date(2107, 12, 31));
}

#[test]
fn exfat_fields_carry_the_zone_offset_and_hundredths() {
    // 2026-12-10 13:30:07.250 UTC.
    let utc = UNIX_EPOCH + Duration::from_millis(1_796_909_407_250);
    for (offset, byte) in [
        (0, 0x80),
        (2 * 3_600, 0x88),
        (-5 * 3_600, 0x80 | 0x6C),
        (5 * 3_600 + 45 * 60, 0x80 | 0x17),
        (20 * 3_600, 0x80 | 0x3F),
    ] {
        let (timestamp, ten_ms, utc_offset) = exfat_fields_at(utc, |_| offset);
        assert_eq!(utc_offset, byte, "{offset}");
        assert_eq!(ten_ms, 125);
        assert_eq!(
            exfat_time(timestamp, ten_ms, utc_offset),
            Some(UNIX_EPOCH + Duration::from_millis(1_796_909_407_250)),
            "{offset}"
        );
    }
    let (timestamp, _, _) = exfat_fields_at(utc, |_| 0);
    assert_eq!(timestamp >> 16, u32::from(dos_date(2026, 12, 10)));
}

fn read_member_time(bytes: Vec<u8>) -> Option<SystemTime> {
    let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes)).expect("open");
    let item = archive.by_index(0).expect("member");
    zip_item_modified(&item)
}

#[test]
fn zip_member_time_prefers_the_utc_extended_timestamp() {
    let dos = zip::DateTime::from_date_and_time(2020, 1, 1, 0, 0, 0).expect("dos time");
    let options = zip::write::SimpleFileOptions::default()
        .last_modified_time(dos)
        .with_extended_timestamp(Some(1_796_909_406), None, None)
        .expect("extra field");
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    writer.start_file("a.txt", options).expect("start");
    writer.write_all(b"x").expect("write");
    let bytes = writer.finish().expect("finish").into_inner();
    assert_eq!(
        read_member_time(bytes),
        Some(UNIX_EPOCH + Duration::from_secs(1_796_909_406))
    );
}

#[test]
fn zip_member_time_without_extended_timestamp_uses_the_dos_time() {
    let dos = zip::DateTime::from_date_and_time(2020, 1, 1, 0, 0, 0).expect("dos time");
    let options = zip::write::SimpleFileOptions::default().last_modified_time(dos);
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    writer.start_file("a.txt", options).expect("start");
    writer.write_all(b"x").expect("write");
    let bytes = writer.finish().expect("finish").into_inner();
    assert_eq!(read_member_time(bytes), zip_datetime(dos));
}

#[test]
fn packed_zip_members_carry_the_utc_mtime() {
    let time = UNIX_EPOCH + Duration::from_secs(1_796_909_406);
    let options = with_utc_mtime(
        zip::write::SimpleFileOptions::default().last_modified_time(zip_timestamp(time)),
        time,
    )
    .expect("options");
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    writer.start_file("a.txt", options).expect("start");
    writer.write_all(b"x").expect("write");
    let bytes = writer.finish().expect("finish").into_inner();
    assert_eq!(read_member_time(bytes), Some(time));
}

pub(super) fn manager() -> JobManager {
    JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform))
}

pub(super) fn await_job(manager: &JobManager, operation: impl Operation + 'static) -> Outcome {
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(crate::JobEvent::State {
            id: event_id,
            state: crate::JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            return outcome;
        }
    }
}

fn create_tree(root: &Path) -> (PathBuf, SystemTime) {
    let folder = root.join("tree");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(folder.join("empty")).unwrap();
    fs::write(folder.join("data.txt"), b"archive round trip").unwrap();
    let timestamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::OpenOptions::new()
        .write(true)
        .open(folder.join("data.txt"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        fs::set_permissions(folder.join("data.txt"), fs::Permissions::from_mode(0o640)).unwrap();
        symlink("data.txt", folder.join("link")).unwrap();
    }
    (folder, timestamp)
}

fn pack_unpack(format: PackFormat) {
    let source_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let (source, timestamp) = create_tree(source_root.path());
    let archive = source_root.path().join(match format {
        PackFormat::Zip => "sample.zip",
        PackFormat::Tar => "sample.tar",
        PackFormat::TarGz => "sample.tar.gz",
        PackFormat::TarBz2 => "sample.tar.bz2",
        PackFormat::TarXz => "sample.tar.xz",
        PackFormat::TarZst => "sample.tar.zst",
        PackFormat::SevenZip | PackFormat::Rar => unreachable!(),
    });
    let manager = manager();
    let outcome = await_job(
        &manager,
        Pack::new(
            vec![Location::local(&source)],
            &archive,
            PackOptions {
                format,
                compression_level: 3,
                ..PackOptions::default()
            },
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(await_job(&manager, TestArchive::new(&archive)), Outcome::Ok);
    assert_eq!(
        await_job(
            &manager,
            Unpack::new(&archive, target_root.path())
                .with_conflict_policy(ConflictPolicy::Overwrite)
        ),
        Outcome::Ok
    );
    let result = target_root.path().join("tree");
    assert_eq!(
        fs::read(result.join("data.txt")).unwrap(),
        b"archive round trip"
    );
    assert!(result.join("empty").is_dir(), "{format:?}");
    let extracted_time = fs::metadata(result.join("data.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert!(
        extracted_time
            .duration_since(timestamp)
            .unwrap_or_else(|error| error.duration())
            <= Duration::from_secs(2)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let metadata = fs::metadata(result.join("data.txt")).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
        let link = fs::symlink_metadata(result.join("link")).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!(
            fs::read_link(result.join("link")).unwrap(),
            Path::new("data.txt")
        );
        assert_eq!(metadata.mode() & 0o777, 0o640);
    }
}

#[test]
fn round_trips_supported_archive_formats_and_metadata() {
    for format in [
        PackFormat::Zip,
        PackFormat::Tar,
        PackFormat::TarGz,
        PackFormat::TarBz2,
        PackFormat::TarXz,
        PackFormat::TarZst,
    ] {
        pack_unpack(format);
    }
}

/// Members whose extracted path is longer than the 260 characters of
/// `MAX_PATH` (a 210 character name in a deep folder, as an ext4 image
/// holds them) are written like any other: on Windows the move of the
/// temporary file into place needs the `\\?\` prefix.
#[test]
fn unpack_writes_paths_longer_than_max_path() {
    let source_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let mut folder = source_root.path().join("tree");
    let mut depth = 0;
    while folder.as_os_str().len() < 300 {
        folder.push("a-directory-name-of-some-length");
        depth += 1;
    }
    let name = format!("entry-{}.txt", "0".repeat(210));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(&name), b"long names").unwrap();
    let archive = source_root.path().join("long.zip");
    let manager = manager();
    let outcome = await_job(
        &manager,
        Pack::new(
            vec![Location::local(source_root.path().join("tree"))],
            &archive,
            PackOptions {
                format: PackFormat::Zip,
                compression_level: 3,
                ..PackOptions::default()
            },
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        await_job(&manager, Unpack::new(&archive, target_root.path())),
        Outcome::Ok
    );
    let mut result = target_root.path().join("tree");
    for _ in 0..depth {
        result.push("a-directory-name-of-some-length");
    }
    assert_eq!(fs::read(result.join(&name)).unwrap(), b"long names");
}

#[test]
fn unpack_overwrite_older_skips_newer_destination_and_reports_partial() {
    let source_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let (source, _) = create_tree(source_root.path());
    let archive = source_root.path().join("sample.zip");
    let target = target_root.path().join("tree/data.txt");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, b"newer destination").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&target)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_hours(500_000)))
        .unwrap();
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions::default(),
            ),
        ),
        Outcome::Ok
    );
    let outcome = await_job(
        &manager,
        Unpack::new(&archive, target_root.path())
            .with_conflict_policy(ConflictPolicy::OverwriteOlder),
    );
    assert!(matches!(
        outcome,
        Outcome::Partial { skipped, .. } if skipped.contains(&Location::local(&target))
    ));
    assert_eq!(fs::read(target).unwrap(), b"newer destination");
}

#[test]
fn unpack_selected_member_writes_only_the_selected_path() {
    let source_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let (source, _) = create_tree(source_root.path());
    let archive = source_root.path().join("sample.zip");
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions::default(),
            ),
        ),
        Outcome::Ok
    );
    assert_eq!(
        await_job(
            &manager,
            Unpack::new(&archive, target_root.path())
                .selected(vec![PathBuf::from("tree/data.txt",)]),
        ),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(target_root.path().join("tree/data.txt")).unwrap(),
        b"archive round trip"
    );
    assert!(!target_root.path().join("tree/empty").exists());
    assert!(!target_root.path().join("tree/link").exists());
}

#[test]
fn cancelled_pack_leaves_no_archive_output() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("large");
    let mut file = File::create(&source).unwrap();
    let block = vec![0x5a; COPY_BUFFER];
    for _ in 0..48 {
        file.write_all(&block).unwrap();
    }
    let output = root.path().join("cancelled.zip");
    let manager = manager();
    let receiver = manager.subscribe();
    let id = manager.submit(Pack::new(
        vec![Location::local(&source)],
        &output,
        PackOptions::default(),
    ));
    let manager_clone = manager;
    let cancel = thread::spawn(move || {
        thread::sleep(Duration::from_millis(5));
        manager_clone.cancel(id);
    });
    let outcome = loop {
        if let Ok(crate::JobEvent::State {
            id: event_id,
            state: crate::JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            break outcome;
        }
    };
    cancel.join().unwrap();
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(!output.exists());
    assert_eq!(
        fs::read_dir(root.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .count(),
        0
    );
}

/// Without the ZIP64 fields the writer refused a member over 4 GiB, and the
/// whole archive failed. The source is sparse: it takes no space.
#[test]
fn a_file_over_4_gib_packs_into_a_zip() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("big");
    let size = u64::from(u32::MAX) + 2;
    File::create(&source).unwrap().set_len(size).unwrap();
    let archive = root.path().join("big.zip");
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions {
                    compression_level: 1,
                    ..PackOptions::default()
                },
            ),
        ),
        Outcome::Ok
    );
    let sizes = || {
        let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        (0..zip.len())
            .map(|index| zip.by_index(index).unwrap().size())
            .collect::<Vec<_>>()
    };
    assert_eq!(sizes(), [size]);
    // Added to an archive, which copies the member that is in it already.
    let second = root.path().join("second");
    fs::rename(&source, &second).unwrap();
    let add = AddToArchive::new(&archive, vec![Location::local(&second)], PathBuf::new());
    assert_eq!(await_job(&manager, add), Outcome::Ok);
    assert_eq!(sizes(), [size, size]);
}

#[test]
fn corrupted_zip_fails_crc_test() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("content.txt");
    fs::write(&source, vec![b'x'; 200_000]).unwrap();
    let archive = root.path().join("broken.zip");
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions {
                    compression_level: 0,
                    ..PackOptions::default()
                },
            ),
        ),
        Outcome::Ok
    );
    let mut bytes = fs::read(&archive).unwrap();
    let marker = bytes.windows(4).position(|bytes| bytes == b"xxxx").unwrap();
    bytes[marker] ^= 0xff;
    fs::write(&archive, bytes).unwrap();
    assert!(matches!(
        await_job(&manager, TestArchive::new(&archive)),
        Outcome::Failed(_)
    ));
}

#[test]
fn corrupted_tar_compression_checksum_fails_test() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("content.txt");
    fs::write(&source, vec![b'x'; 200_000]).unwrap();
    let archive = root.path().join("broken.tar.gz");
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions {
                    format: PackFormat::TarGz,
                    ..PackOptions::default()
                },
            ),
        ),
        Outcome::Ok
    );
    let mut bytes = fs::read(&archive).unwrap();
    let checksum = bytes.len() - 8;
    bytes[checksum] ^= 0xff;
    fs::write(&archive, bytes).unwrap();
    assert!(matches!(
        await_job(&manager, TestArchive::new(&archive)),
        Outcome::Failed(_)
    ));
}

#[test]
fn archive_modification_rebuilds_zip_atomically() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("one.txt");
    let added = root.path().join("two.txt");
    fs::write(&source, b"one").unwrap();
    fs::write(&added, b"two").unwrap();
    let archive = root.path().join("files.zip");
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions::default(),
            ),
        ),
        Outcome::Ok
    );
    assert_eq!(
        await_job(
            &manager,
            AddToArchive::new(&archive, vec![Location::local(&added)], PathBuf::new())
        ),
        Outcome::Ok
    );
    assert_eq!(
        await_job(
            &manager,
            DeleteFromZip::new(&archive, vec![PathBuf::from("one.txt")])
        ),
        Outcome::Ok
    );
    let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
    assert!(zip.by_name("one.txt").is_err());
    let mut entry = zip.by_name("two.txt").unwrap();
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"two");
}

#[test]
fn archive_modification_rebuilds_tar_atomically() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("one.txt");
    let added = root.path().join("two.txt");
    fs::write(&source, b"one").unwrap();
    fs::write(&added, b"two").unwrap();
    let archive = root.path().join("files.tar.gz");
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions {
                    format: PackFormat::TarGz,
                    ..PackOptions::default()
                },
            ),
        ),
        Outcome::Ok
    );
    assert_eq!(
        await_job(
            &manager,
            AddToArchive::new(&archive, vec![Location::local(&added)], PathBuf::new())
        ),
        Outcome::Ok
    );
    assert_eq!(await_job(&manager, TestArchive::new(&archive)), Outcome::Ok);
    let extract = tempfile::tempdir().unwrap();
    assert_eq!(
        await_job(
            &manager,
            Unpack::new(&archive, extract.path()).with_conflict_policy(ConflictPolicy::Overwrite)
        ),
        Outcome::Ok
    );
    assert_eq!(fs::read(extract.path().join("one.txt")).unwrap(), b"one");
    assert_eq!(fs::read(extract.path().join("two.txt")).unwrap(), b"two");
}

#[test]
fn generated_archives_agree_with_available_system_testers() {
    let root = tempfile::tempdir().unwrap();
    let (source, _) = create_tree(root.path());
    let has_unzip = Command::new("unzip").arg("-v").output().is_ok();
    let tar_help = Command::new("tar").arg("--help").output().ok();
    let has_tar = tar_help
        .as_ref()
        .is_some_and(|output| output.status.success());
    // GNU tar lists --zstd even where the zstd program it runs is missing.
    let has_zstd = Command::new("zstd").arg("--version").output().is_ok();
    let tar_supports_zstd = has_zstd
        && tar_help.is_some_and(|output| {
            output.status.success()
                && (String::from_utf8_lossy(&output.stdout).contains("--zstd")
                    || String::from_utf8_lossy(&output.stderr).contains("--zstd"))
        });
    let has_7z = Command::new("7z").arg("--help").output().is_ok();
    for format in [
        PackFormat::Zip,
        PackFormat::TarGz,
        PackFormat::TarXz,
        PackFormat::TarZst,
    ] {
        let filename = match format {
            PackFormat::Zip => "check.zip",
            PackFormat::TarGz => "check.tar.gz",
            PackFormat::TarXz => "check.tar.xz",
            PackFormat::TarZst => "check.tar.zst",
            PackFormat::Tar | PackFormat::TarBz2 | PackFormat::SevenZip | PackFormat::Rar => {
                unreachable!()
            }
        };
        let archive = root.path().join(filename);
        let manager = manager();
        assert_eq!(
            await_job(
                &manager,
                Pack::new(
                    vec![Location::local(&source)],
                    &archive,
                    PackOptions {
                        format,
                        compression_level: 3,
                        ..PackOptions::default()
                    },
                ),
            ),
            Outcome::Ok
        );
        if format == PackFormat::Zip && has_unzip {
            let result = Command::new("unzip")
                .args(["-t"])
                .arg(&archive)
                .output()
                .unwrap();
            assert!(result.status.success(), "unzip -t: {:?}", result.stderr);
        }
        if format != PackFormat::Zip && has_tar {
            let result = Command::new("tar")
                .args(["-tf"])
                .arg(&archive)
                .output()
                .unwrap();
            if format != PackFormat::TarZst || tar_supports_zstd {
                assert!(result.status.success(), "tar -tf: {:?}", result.stderr);
                assert!(String::from_utf8_lossy(&result.stdout).contains("tree/data.txt"));
            }
        }
        if format == PackFormat::Zip && has_7z {
            let result = Command::new("7z").arg("t").arg(&archive).output().unwrap();
            assert!(result.status.success(), "7z t: {:?}", result.stderr);
        }
    }
}

#[test]
fn optional_7z_backend_round_trips_when_available() {
    let platform = BasicPlatform;
    if !crate::PlatformServices::capabilities(&platform).seven_zip {
        return;
    }
    let source_root = tempfile::tempdir().unwrap();
    let target_root = tempfile::tempdir().unwrap();
    let (source, _) = create_tree(source_root.path());
    fs::write(source.join("second.txt"), b"another solid-block member").unwrap();
    let archive = source_root.path().join("sample.7z");
    let manager = manager();
    assert_eq!(
        await_job(
            &manager,
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions {
                    format: PackFormat::SevenZip,
                    compression_level: 3,
                    ..PackOptions::default()
                },
            ),
        ),
        Outcome::Ok
    );
    assert_eq!(await_job(&manager, TestArchive::new(&archive)), Outcome::Ok);
    assert_eq!(
        await_job(
            &manager,
            Unpack::new(&archive, target_root.path())
                .with_conflict_policy(ConflictPolicy::Overwrite)
        ),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(target_root.path().join("tree/data.txt")).unwrap(),
        b"archive round trip"
    );
    assert_eq!(
        fs::read(target_root.path().join("tree/second.txt")).unwrap(),
        b"another solid-block member"
    );
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(target_root.path().join("tree/link")).unwrap(),
        Path::new("data.txt")
    );
}

/// Packs `source` with `options` and returns the outcome.
pub(super) fn pack_with(source: &Path, archive: &Path, options: PackOptions) -> Outcome {
    await_job(
        &manager(),
        Pack::new(vec![Location::local(source)], archive, options),
    )
}

pub(super) fn have(program: &str) -> bool {
    Command::new(program)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// `7z t` with the password on stdin (7z prompts for it when no `-p` switch is given;
/// the test never uses `-p<password>`).
fn seven_zip_tests_ok(archive: &Path, password: &str) -> bool {
    let mut child = Command::new("7z")
        .arg("t")
        .arg(archive)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(format!("{password}\n").as_bytes());
    drop(stdin);
    child.wait().unwrap().success()
}

fn big_tree(root: &Path) -> PathBuf {
    let folder = root.join("big");
    fs::create_dir(&folder).unwrap();
    fs::write(
        folder.join("text.txt"),
        "compressible line of text\n".repeat(20_000),
    )
    .unwrap();
    let mut state = 0x1234_5678_u32;
    let noise: Vec<u8> = (0..300_000)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    fs::write(folder.join("noise.bin"), noise).unwrap();
    folder
}

fn assert_extracts_big(archive: &Path, source: &Path) {
    let target = tempfile::tempdir().unwrap();
    assert_eq!(
        await_job(
            &manager(),
            Unpack::new(archive, target.path()).with_conflict_policy(ConflictPolicy::Overwrite)
        ),
        Outcome::Ok,
        "{archive:?}"
    );
    for name in ["text.txt", "noise.bin"] {
        assert_eq!(
            fs::read(target.path().join("big").join(name)).unwrap(),
            fs::read(source.join(name)).unwrap(),
            "{archive:?} {name}"
        );
    }
}

#[test]
fn every_format_packs_valid_archives_at_min_default_and_max_levels() {
    let have_7z = have("7z");
    for format in PackFormat::creatable(have_7z) {
        let spec = format.caps(have_7z).level;
        let levels: Vec<u32> = spec.map_or(vec![0], |spec| vec![spec.min, spec.default, spec.max]);
        for level in levels {
            for extreme in [false, true] {
                if extreme && !format.caps(have_7z).extreme {
                    continue;
                }
                let root = tempfile::tempdir().unwrap();
                let source = big_tree(root.path());
                let archive = root.path().join(format!("a{}", format.suffix()));
                let options = PackOptions {
                    compression_level: level,
                    extreme,
                    ..PackOptions::for_format(format)
                };
                assert_eq!(
                    pack_with(&source, &archive, options),
                    Outcome::Ok,
                    "{format:?} level {level} extreme {extreme}"
                );
                assert_eq!(
                    await_job(&manager(), TestArchive::new(&archive)),
                    Outcome::Ok,
                    "{format:?} level {level}"
                );
                assert_extracts_big(&archive, &source);
                match format {
                    PackFormat::Zip => {
                        if have("unzip") {
                            assert!(
                                Command::new("unzip")
                                    .arg("-tq")
                                    .arg(&archive)
                                    .output()
                                    .unwrap()
                                    .status
                                    .success()
                            );
                        }
                    }
                    PackFormat::SevenZip => assert!(seven_zip_tests_ok(&archive, "")),
                    _ => {
                        if have("bsdtar") {
                            assert!(
                                Command::new("bsdtar")
                                    .arg("-tf")
                                    .arg(&archive)
                                    .output()
                                    .unwrap()
                                    .status
                                    .success(),
                                "{format:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn higher_levels_compress_better_and_store_does_not_compress() {
    let size_of = |format: PackFormat, level: u32, extreme: bool| {
        let root = tempfile::tempdir().unwrap();
        let source = big_tree(root.path());
        let archive = root.path().join(format!("a{}", format.suffix()));
        let options = PackOptions {
            compression_level: level,
            extreme,
            ..PackOptions::for_format(format)
        };
        assert_eq!(pack_with(&source, &archive, options), Outcome::Ok);
        fs::metadata(&archive).unwrap().len()
    };
    let stored = size_of(PackFormat::Zip, 0, false);
    let deflated = size_of(PackFormat::Zip, 9, false);
    assert!(stored > 600_000, "store keeps the data: {stored}");
    assert!(deflated < stored - 200_000, "{deflated} vs {stored}");
    assert!(size_of(PackFormat::TarGz, 9, false) <= size_of(PackFormat::TarGz, 1, false));
    assert!(size_of(PackFormat::TarZst, 19, false) < size_of(PackFormat::Tar, 0, false));
    assert!(size_of(PackFormat::TarBz2, 9, false) < size_of(PackFormat::Tar, 0, false));
    assert!(size_of(PackFormat::TarXz, 6, true) <= size_of(PackFormat::TarXz, 0, false));
}

#[test]
fn encrypted_zip_aes_and_zipcrypto_need_the_password() {
    if !have("7z") {
        return;
    }
    for encryption in [Encryption::Aes256, Encryption::ZipCrypto] {
        let root = tempfile::tempdir().unwrap();
        let source = big_tree(root.path());
        let archive = root.path().join("enc.zip");
        let options = PackOptions {
            encryption,
            password: Some(Password::new("correct horse")),
            ..PackOptions::for_format(PackFormat::Zip)
        };
        assert_eq!(pack_with(&source, &archive, options), Outcome::Ok);
        assert!(
            seven_zip_tests_ok(&archive, "correct horse"),
            "{encryption:?}"
        );
        assert!(!seven_zip_tests_ok(&archive, "wrong"), "{encryption:?}");
        assert!(!seven_zip_tests_ok(&archive, ""), "{encryption:?}");
        if encryption == Encryption::ZipCrypto && have("unzip") {
            let unzip = |password: &str| {
                Command::new("unzip")
                    .args(["-tq", "-P", password])
                    .arg(&archive)
                    .output()
                    .unwrap()
                    .status
                    .success()
            };
            assert!(unzip("correct horse"));
            assert!(!unzip("wrong"));
        }
        if encryption == Encryption::Aes256 {
            // The AES extra field (0x9901) is present; ZipCrypto has none.
            let bytes = fs::read(&archive).unwrap();
            assert!(bytes.windows(2).any(|w| w == [0x01, 0x99]));
        }
        // Without the password the VFS-independent unpack fails and leaves no data.
        let target = tempfile::tempdir().unwrap();
        let unpacked = await_job(
            &manager(),
            Unpack::new(&archive, target.path()).with_conflict_policy(ConflictPolicy::Overwrite),
        );
        assert_ne!(
            unpacked,
            Outcome::Ok,
            "{encryption:?} must not unpack without a password"
        );
    }
}

#[test]
fn encrypted_7z_with_and_without_hidden_names() {
    if !have("7z") {
        return;
    }
    for names in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let source = big_tree(root.path());
        let archive = root.path().join("enc.7z");
        let options = PackOptions {
            encryption: Encryption::Aes256,
            password: Some(Password::new("pässword with spaces")),
            encrypt_names: names,
            ..PackOptions::for_format(PackFormat::SevenZip)
        };
        assert_eq!(pack_with(&source, &archive, options), Outcome::Ok);
        assert!(
            seven_zip_tests_ok(&archive, "pässword with spaces"),
            "names {names}"
        );
        assert!(!seven_zip_tests_ok(&archive, "wrong"), "names {names}");
        assert!(!seven_zip_tests_ok(&archive, ""), "names {names}");
        let listing = Command::new("7z")
            .args(["l", "-slt", "-p"])
            .arg(&archive)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let shows_names = String::from_utf8_lossy(&listing.stdout).contains("text.txt");
        assert_eq!(shows_names, !names, "names {names}");
    }
}

#[test]
fn seven_zip_solid_threads_and_volumes() {
    if !have("7z") {
        return;
    }
    for (solid, multithread) in [(true, true), (false, true), (true, false), (false, false)] {
        let root = tempfile::tempdir().unwrap();
        let source = big_tree(root.path());
        let archive = root.path().join("o.7z");
        let options = PackOptions {
            solid,
            multithread,
            ..PackOptions::for_format(PackFormat::SevenZip)
        };
        assert_eq!(pack_with(&source, &archive, options), Outcome::Ok);
        assert_extracts_big(&archive, &source);
        let listing = Command::new("7z")
            .args(["l", "-slt"])
            .arg(&archive)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&listing.stdout);
        assert_eq!(text.contains("Solid = +"), solid, "{text}");
    }
    let root = tempfile::tempdir().unwrap();
    let source = big_tree(root.path());
    let archive = root.path().join("vol.7z");
    let options = PackOptions {
        volume_size: Some(100 * 1024),
        ..PackOptions::for_format(PackFormat::SevenZip)
    };
    assert_eq!(pack_with(&source, &archive, options), Outcome::Ok);
    assert!(!archive.exists(), "only numbered volumes are written");
    let first = root.path().join("vol.7z.001");
    assert!(first.exists());
    assert!(root.path().join("vol.7z.002").exists());
    assert!(fs::read_dir(root.path()).unwrap().all(|entry| {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        name == "big" || name.starts_with("vol.7z.")
    }));
    assert!(seven_zip_tests_ok(&first, ""));
    let target = tempfile::tempdir().unwrap();
    assert!(
        Command::new("7z")
            .arg("x")
            .arg(format!("-o{}", target.path().display()))
            .arg(&first)
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        fs::read(target.path().join("big/noise.bin")).unwrap(),
        fs::read(source.join("noise.bin")).unwrap()
    );
}

#[test]
fn invalid_pack_options_fail_without_creating_output() {
    let root = tempfile::tempdir().unwrap();
    let source = big_tree(root.path());
    let archive = root.path().join("bad.zip");
    let options = PackOptions {
        encryption: Encryption::Aes256,
        password: None,
        ..PackOptions::for_format(PackFormat::Zip)
    };
    assert!(matches!(
        pack_with(&source, &archive, options),
        Outcome::Failed(_)
    ));
    assert!(!archive.exists());
    let rar = root.path().join("bad.rar");
    assert!(matches!(
        pack_with(&source, &rar, PackOptions::for_format(PackFormat::Rar)),
        Outcome::Failed(_)
    ));
    assert!(!rar.exists());
}

/// Makes an encrypted 7z of a small tree with the installed 7-Zip.
fn encrypted_seven_zip(root: &Path, hide_names: bool) -> PathBuf {
    let source = root.join("src");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("secret.txt"), "secret text\n".repeat(50)).unwrap();
    let archive = root.join("enc.7z");
    let status = Command::new("7z")
        .arg("a")
        .arg(format!("-mhe={}", if hide_names { "on" } else { "off" }))
        .arg("-psecret")
        .arg(&archive)
        .arg("secret.txt")
        .current_dir(&source)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    archive
}

/// Runs `operation`, answering each password question with the next of
/// `passwords` (and aborting once they run out, like Cancel in the dialog).
/// Returns the outcome and the questions asked: (archive, wrong).
pub(super) fn await_job_answering(
    manager: &JobManager,
    operation: impl Operation + 'static,
    passwords: &[&str],
) -> (Outcome, Vec<(Location, bool)>) {
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    let mut passwords = passwords.iter();
    let mut asked = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(left) {
            Ok(crate::JobEvent::State {
                id: event_id,
                state: crate::JobState::Finished(outcome),
            }) if event_id == id => return (outcome, asked),
            Ok(crate::JobEvent::Question {
                id: event_id,
                question,
                reply,
            }) if event_id == id => {
                let answer = match question {
                    crate::JobQuestion::Password { archive, wrong, .. } => {
                        asked.push((archive, wrong));
                        passwords
                            .next()
                            .map_or(Answer::Abort, |text| Answer::Password(Password::new(text)))
                    }
                    other => panic!("unexpected question {other:?}"),
                };
                reply.send(answer).unwrap();
            }
            Ok(_) => {}
            Err(_) => {
                manager.cancel(id);
                panic!("the job did not finish");
            }
        }
    }
}

/// Every file below `root`, relative to it.
pub(crate) fn files_below(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    found.sort();
    found
}

#[test]
fn unpack_and_test_of_encrypted_7z_ask_for_the_password() {
    if !have("7z") {
        return;
    }
    for hide_names in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let archive = encrypted_seven_zip(root.path(), hide_names);
        let local = Location::local(&archive);
        let target = root.path().join("out");
        // Cancel: nothing is unpacked.
        let (outcome, asked) = await_job_answering(&manager(), Unpack::new(&archive, &target), &[]);
        assert_eq!(outcome, Outcome::Cancelled, "names hidden {hide_names}");
        assert_eq!(asked, [(local.clone(), false)]);
        assert_eq!(files_below(&target), [] as [std::path::PathBuf; 0]);
        // Wrong, then right: asked again with "wrong", then unpacked.
        let (outcome, asked) = await_job_answering(
            &manager(),
            Unpack::new(&archive, &target),
            &["hunter2-wrong", "secret"],
        );
        assert_eq!(outcome, Outcome::Ok, "names hidden {hide_names}");
        assert_eq!(asked, [(local.clone(), false), (local.clone(), true)]);
        assert_eq!(
            fs::read_to_string(target.join("secret.txt")).unwrap(),
            "secret text\n".repeat(50)
        );
        // Test: wrong only, then cancelled; then right.
        let (outcome, asked) =
            await_job_answering(&manager(), TestArchive::new(&archive), &["nope"]);
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(asked, [(local.clone(), false), (local.clone(), true)]);
        let (outcome, _) = await_job_answering(&manager(), TestArchive::new(&archive), &["secret"]);
        assert_eq!(outcome, Outcome::Ok);
        // One manager remembers the password: the second job does not ask.
        let shared = manager();
        let again = root.path().join("again");
        let (outcome, asked) =
            await_job_answering(&shared, Unpack::new(&archive, &again), &["secret"]);
        assert_eq!((outcome, asked.len()), (Outcome::Ok, 1));
        let (outcome, asked) = await_job_answering(&shared, TestArchive::new(&archive), &[]);
        assert_eq!((outcome, asked.len()), (Outcome::Ok, 0));
    }
}

/// A ZIP archive at `path` whose members are encrypted with `password`.
fn encrypted_zip(
    path: &Path,
    encryption: ZipEncryption,
    password: &str,
    members: &[(&str, &[u8])],
) {
    use zip::unstable::write::FileOptionsExt as _;
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, data) in members {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let options = match encryption {
            ZipEncryption::ZipCrypto => options
                .with_deprecated_encryption(password.as_bytes())
                .unwrap(),
            ZipEncryption::Aes(mode) => options.with_aes_encryption(mode, password),
        };
        if let Some(target) = name.strip_prefix("link:") {
            let (name, target) = target.split_once('>').unwrap();
            writer.add_symlink(name, target, options).unwrap();
        } else {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
    }
    writer.finish().unwrap();
}

#[derive(Clone, Copy, Debug)]
enum ZipEncryption {
    ZipCrypto,
    Aes(zip::AesMode),
}

const ZIP_ENCRYPTIONS: [ZipEncryption; 4] = [
    ZipEncryption::ZipCrypto,
    ZipEncryption::Aes(zip::AesMode::Aes128),
    ZipEncryption::Aes(zip::AesMode::Aes192),
    ZipEncryption::Aes(zip::AesMode::Aes256),
];

/// A password other than `password` that passes the one-byte `ZipCrypto` check
/// of the first member of `archive` (about one in 256 do).
fn zipcrypto_false_positive(archive: &Path, password: &str) -> String {
    let mut zip = zip::ZipArchive::new(File::open(archive).unwrap()).unwrap();
    (0..100_000)
        .map(|n| format!("guess-{n}"))
        .find(|guess| guess != password && zip.by_index_decrypt(0, guess.as_bytes()).is_ok())
        .expect("a password passing the check byte")
}

#[test]
fn encrypted_zip_unpack_and_test_ask_for_the_password() {
    let data = b"zip secret text\n".repeat(200);
    for encryption in ZIP_ENCRYPTIONS {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("enc.zip");
        encrypted_zip(
            &archive,
            encryption,
            "right",
            &[("a.txt", &data), ("dir/b.txt", b"bee\n")],
        );
        let local = Location::local(&archive);
        let target = root.path().join("out");
        let (outcome, asked) = await_job_answering(&manager(), Unpack::new(&archive, &target), &[]);
        assert_eq!(outcome, Outcome::Cancelled, "{encryption:?}");
        assert_eq!(asked, [(local.clone(), false)]);
        assert!(files_below(&target).is_empty(), "{encryption:?}");
        let (outcome, asked) = await_job_answering(
            &manager(),
            Unpack::new(&archive, &target),
            &["wrong", "right"],
        );
        assert_eq!(outcome, Outcome::Ok, "{encryption:?}");
        assert_eq!(asked, [(local.clone(), false), (local.clone(), true)]);
        assert_eq!(fs::read(target.join("a.txt")).unwrap(), data);
        assert_eq!(fs::read(target.join("dir/b.txt")).unwrap(), b"bee\n");
        let (outcome, asked) =
            await_job_answering(&manager(), TestArchive::new(&archive), &["wrong"]);
        assert_eq!(outcome, Outcome::Cancelled, "{encryption:?}");
        assert_eq!(asked.len(), 2);
        let (outcome, _) = await_job_answering(&manager(), TestArchive::new(&archive), &["right"]);
        assert_eq!(outcome, Outcome::Ok, "{encryption:?}");
    }
}

#[test]
fn a_zipcrypto_password_passing_the_check_byte_is_caught_by_the_crc() {
    let data = b"the real plaintext\n".repeat(100);
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("legacy.zip");
    encrypted_zip(
        &archive,
        ZipEncryption::ZipCrypto,
        "right",
        &[("a.txt", &data)],
    );
    let guess = zipcrypto_false_positive(&archive, "right");
    let local = Location::local(&archive);
    // Unpack: the guess is refused as wrong (asked again), nothing of its
    // garbage stays behind.
    let target = root.path().join("out");
    let (outcome, asked) =
        await_job_answering(&manager(), Unpack::new(&archive, &target), &[&guess]);
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(asked, [(local.clone(), false), (local.clone(), true)]);
    assert!(
        files_below(&target).is_empty(),
        "{:?}",
        files_below(&target)
    );
    let (outcome, _) = await_job_answering(
        &manager(),
        Unpack::new(&archive, &target),
        &[&guess, "right"],
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(target.join("a.txt")).unwrap(), data);
    // Test: the same.
    let (outcome, asked) = await_job_answering(&manager(), TestArchive::new(&archive), &[&guess]);
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(asked.len(), 2);
    // Copy out of the archive (F5): no partial file either.
    let member = Location::Archive {
        container: Box::new(local.clone()),
        inner: crate::location::ArchivePath("a.txt".into()),
    };
    let copied = root.path().join("copied");
    fs::create_dir(&copied).unwrap();
    let (outcome, asked) = await_job_answering(
        &manager(),
        crate::ops::Copy::new(vec![member.clone()], Location::local(&copied)),
        &[&guess],
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(asked, [(local.clone(), false), (local.clone(), true)]);
    assert!(
        files_below(&copied).is_empty(),
        "{:?}",
        files_below(&copied)
    );
    let (outcome, _) = await_job_answering(
        &manager(),
        crate::ops::Copy::new(vec![member], Location::local(&copied)),
        &[&guess, "right"],
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(copied.join("a.txt")).unwrap(), data);
}

#[cfg(unix)]
#[test]
fn decrypted_zip_members_still_pass_the_extraction_checks() {
    use std::os::unix::fs::PermissionsExt as _;
    for encryption in [
        ZipEncryption::ZipCrypto,
        ZipEncryption::Aes(zip::AesMode::Aes256),
    ] {
        // Traversal and absolute names land inside the target, under the
        // names the browser shows.
        let outside = crate::vfs::archive::member_names::outside_folder_name();
        for (name, shown) in [
            ("../evil.txt", Path::new(&outside).join("evil.txt")),
            ("/abs/evil.txt", PathBuf::from("abs/evil.txt")),
        ] {
            let root = tempfile::tempdir().unwrap();
            let archive = root.path().join("odd.zip");
            encrypted_zip(&archive, encryption, "pw", &[(name, &b"evil"[..])]);
            let target = root.path().join("out");
            let (outcome, _) =
                await_job_answering(&manager(), Unpack::new(&archive, &target), &["pw"]);
            assert_eq!(outcome, Outcome::Ok, "{encryption:?} {name}");
            assert_eq!(fs::read(target.join(&shown)).unwrap(), b"evil");
            assert!(!root.path().join("evil.txt").exists());
            assert!(!root.path().join("abs").exists());
        }
        // A link out of the target is left out.
        {
            let members = &[("link:out>../../evil.txt", &b""[..])][..];
            let root = tempfile::tempdir().unwrap();
            let archive = root.path().join("bad.zip");
            encrypted_zip(&archive, encryption, "pw", members);
            let target = root.path().join("out");
            let (outcome, _) =
                await_job_answering(&manager(), Unpack::new(&archive, &target), &["pw"]);
            super::left_out_tests::assert_left_out(
                &outcome,
                &archive,
                &[("out", "../../evil.txt")],
            );
            assert!(!root.path().join("evil.txt").exists());
            assert!(fs::symlink_metadata(target.join("out")).is_err());
        }
        // Special mode bits are dropped.
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("mode.zip");
        {
            use zip::unstable::write::FileOptionsExt as _;
            let mut writer = zip::ZipWriter::new(File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default().unix_permissions(0o4755);
            let options = match encryption {
                ZipEncryption::ZipCrypto => options.with_deprecated_encryption(b"pw").unwrap(),
                ZipEncryption::Aes(mode) => options.with_aes_encryption(mode, "pw"),
            };
            writer.start_file("tool", options).unwrap();
            writer.write_all(b"#!/bin/sh\n").unwrap();
            writer.finish().unwrap();
        }
        let target = root.path().join("out");
        let (outcome, _) = await_job_answering(&manager(), Unpack::new(&archive, &target), &["pw"]);
        assert_eq!(outcome, Outcome::Ok);
        let mode = fs::metadata(target.join("tool"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7000, 0, "{mode:o}");
    }
}

#[test]
fn packed_encrypted_zip_is_written_without_7z_and_reads_back() {
    for encryption in [Encryption::Aes256, Encryption::ZipCrypto] {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("src");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.txt"), "packed secret\n".repeat(30)).unwrap();
        let archive = root.path().join("out.zip");
        let options = PackOptions {
            encryption,
            password: Some(Password::new("packed-pw")),
            ..PackOptions::for_format(PackFormat::Zip)
        };
        assert!(!options.uses_seven_zip());
        assert_eq!(options.validate(false), Ok(()));
        assert_eq!(pack_with(&source, &archive, options), Outcome::Ok);
        let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        for index in 0..zip.len() {
            let raw = zip.by_index_raw(index).unwrap();
            if raw.is_file() {
                assert!(raw.encrypted(), "{encryption:?}: {:?}", raw.name());
            }
        }
        let target = root.path().join("unpacked");
        let (outcome, asked) =
            await_job_answering(&manager(), Unpack::new(&archive, &target), &["packed-pw"]);
        assert_eq!((outcome, asked.len()), (Outcome::Ok, 1), "{encryption:?}");
        let unpacked = files_below(&target);
        assert_eq!(unpacked.len(), 1, "{unpacked:?}");
        assert_eq!(
            fs::read_to_string(target.join(&unpacked[0])).unwrap(),
            "packed secret\n".repeat(30)
        );
    }
}

#[test]
fn seven_zip_commands_with_a_password_carry_none_in_argv_or_env() {
    for password in [false, true] {
        let command = seven_zip_command(&["x".into(), "-y".into()], Path::new("a.7z"), password);
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let flags: Vec<_> = args.iter().filter(|a| a.starts_with("-p")).collect();
        if password {
            assert!(flags.is_empty(), "{args:?}");
        } else {
            assert_eq!(flags, ["-p"]);
        }
        assert!(
            args.last().is_some_and(|last| last.ends_with("a.7z")),
            "{args:?}"
        );
    }
}

#[test]
fn job_password_questions_and_answers_never_show_the_password() {
    let answer = Answer::Password(Password::new("hunter2-job"));
    assert!(!format!("{answer:?}").contains("hunter2"));
    let question = crate::JobQuestion::Password {
        archive: Location::local("/a.zip"),
        wrong: true,
        can_skip: false,
    };
    assert!(format!("{question:?}").contains("a.zip"));
    let options = PackOptions {
        encryption: Encryption::Aes256,
        password: Some(Password::new("hunter2-pack")),
        ..PackOptions::for_format(PackFormat::Zip)
    };
    assert!(!format!("{options:?}").contains("hunter2"));
}

#[test]
fn external_tool_commands_never_prompt_for_a_password() {
    let archive = Path::new("-evil.7z");
    let seven = test_seven_zip_arguments(archive);
    assert_eq!(
        seven,
        ["t", "-y", "-bd", "-p", "--"]
            .map(std::ffi::OsString::from)
            .into_iter()
            .chain([Path::new(".").join("-evil.7z").into_os_string()])
            .collect::<Vec<_>>()
    );
    let unrar = test_unrar_arguments(archive);
    assert_eq!(
        unrar,
        ["t", "-p-", "-cfg-", "-idq", "-y", "--"]
            .map(std::ffi::OsString::from)
            .into_iter()
            .chain([Path::new(".").join("-evil.7z").into_os_string()])
            .collect::<Vec<_>>()
    );
    #[cfg(unix)]
    {
        use crate::vfs::rar::{RarTool, ToolKind, extract_all_command};
        for kind in [ToolKind::Unrar, ToolKind::SevenZip] {
            let tool = RarTool {
                kind,
                path: PathBuf::from("/usr/bin/tool"),
            };
            let command = extract_all_command(&tool, archive, Path::new("/tmp/out"));
            let arguments: Vec<_> = command.get_args().collect();
            let separator = arguments.iter().position(|a| *a == "--").unwrap();
            let silent = if kind == ToolKind::Unrar { "-p-" } else { "-p" };
            assert!(
                arguments[..separator].iter().any(|a| *a == silent),
                "{kind:?}: {arguments:?}"
            );
            assert_eq!(arguments[separator + 1], "./-evil.7z");
        }
    }
}

#[cfg(unix)]
fn rar_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../lcmd-formats/tests/fixtures/rar")
        .join(name)
}

#[cfg(unix)]
fn have_rar_tool() -> bool {
    !crate::vfs::rar::detect_tools(None).is_empty()
}

#[cfg(unix)]
#[test]
fn rar_unpack_extracts_whole_archives_and_selected_members() {
    if !have_rar_tool() {
        return;
    }
    for name in ["rar4.rar", "rar5.rar"] {
        let target = tempfile::tempdir().unwrap();
        let outcome = await_job(&manager(), Unpack::new(rar_fixture(name), target.path()));
        assert_eq!(outcome, Outcome::Ok, "{name}");
        assert_eq!(
            fs::read(target.path().join("readme.txt")).unwrap(),
            b"hello rar\n"
        );
        assert_eq!(
            fs::read(target.path().join("docs/deep/nested.txt")).unwrap(),
            b"nested file\n"
        );
        assert_eq!(
            fs::read(target.path().join("docs/zażółć.txt")).unwrap(),
            b"unicode name\n"
        );
        assert!(target.path().join("empty").is_dir());

        let some = tempfile::tempdir().unwrap();
        let outcome = await_job(
            &manager(),
            Unpack::new(rar_fixture(name), some.path()).selected(vec![PathBuf::from("docs/deep")]),
        );
        assert_eq!(outcome, Outcome::Ok, "{name}");
        assert!(some.path().join("docs/deep/nested.txt").is_file());
        assert!(!some.path().join("readme.txt").exists());
    }
}

#[cfg(unix)]
#[test]
fn rar_unpack_refuses_traversal_encrypted_and_bomb_archives() {
    if !have_rar_tool() {
        return;
    }
    for name in [
        "rar4-traversal.rar",
        "rar5-traversal.rar",
        "rar4-encrypted.rar",
        "rar5-encrypted.rar",
        "rar5-bomb.rar",
    ] {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("out");
        // The encrypted fixtures hold random bytes: every password is wrong
        // (with 7-Zip; `unrar` alone refuses them at once).
        let (outcome, asked) = await_job_answering(
            &manager(),
            Unpack::new(rar_fixture(name), &target),
            &["any"],
        );
        if name.contains("encrypted") && have("7z") {
            assert_eq!(outcome, Outcome::Cancelled, "{name}");
            let archive = Location::local(rar_fixture(name));
            assert_eq!(asked, [(archive.clone(), false), (archive, true)], "{name}");
        } else {
            assert!(matches!(outcome, Outcome::Failed(_)), "{name}: {outcome:?}");
        }
        assert!(!root.path().join("evil.txt").exists(), "{name}");
        assert!(!target.join("secret.txt").exists(), "{name}");
        assert!(files_below(&target).is_empty(), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn rar_archives_cannot_be_added_to_or_deleted_from() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("a.rar");
    fs::copy(rar_fixture("rar5.rar"), &archive).unwrap();
    let before = fs::read(&archive).unwrap();
    let file = root.path().join("new.txt");
    fs::write(&file, b"x").unwrap();
    let add = await_job(
        &manager(),
        AddToArchive::new(&archive, vec![Location::local(&file)], PathBuf::new()),
    );
    let Outcome::Failed(message) = add else {
        panic!("{add:?}")
    };
    assert!(message.contains("read-only"), "{message}");
    let delete = await_job(
        &manager(),
        DeleteFromZip::new(&archive, vec![PathBuf::from("readme.txt")]),
    );
    let Outcome::Failed(message) = delete else {
        panic!("{delete:?}")
    };
    assert!(message.contains("read-only"), "{message}");
    assert_eq!(fs::read(&archive).unwrap(), before);
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

pub(super) fn tar_with(build: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    build(&mut builder);
    builder.into_inner().unwrap()
}

/// A ZIP archive whose files have no time: the fields of theirs are zero.
pub(crate) fn undated_zip(files: &[&str]) -> Vec<u8> {
    let options = zip::write::SimpleFileOptions::default();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for name in files {
        zip.start_file(*name, options).unwrap();
        zip.write_all(b"from the archive").unwrap();
    }
    let mut bytes = zip.finish().unwrap().into_inner();
    for (header, time) in [(b"PK\x03\x04", 10), (b"PK\x01\x02", 12)] {
        for at in 0..bytes.len() - 4 {
            if bytes[at..].starts_with(header) {
                bytes[at + time..at + time + 4].fill(0);
            }
        }
    }
    bytes
}

pub(super) fn tar_entry_bytes(
    builder: &mut tar::Builder<Vec<u8>>,
    path: &str,
    kind: tar::EntryType,
    mode: u32,
    link: Option<&str>,
    data: &[u8],
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_path(path).unwrap();
    header.set_mode(mode);
    header.set_mtime(1_700_000_000);
    header.set_size(data.len() as u64);
    if let Some(link) = link {
        header.set_link_name(link).unwrap();
    }
    header.set_cksum();
    builder.append(&header, data).unwrap();
}

#[cfg(unix)]
#[test]
fn unpack_strips_setuid_setgid_and_sticky_bits() {
    use zip::write::SimpleFileOptions;
    let umask = process_umask();
    let root = tempfile::tempdir().unwrap();
    let tar_path = root.path().join("special.tar");
    fs::write(
        &tar_path,
        tar_with(|builder| {
            use tar::EntryType::{Directory, Regular};
            tar_entry_bytes(builder, "sticky/", Directory, 0o1777, None, b"");
            tar_entry_bytes(builder, "sticky/suid", Regular, 0o4755, None, b"x");
            tar_entry_bytes(builder, "sgid", Regular, 0o2755, None, b"x");
            tar_entry_bytes(builder, "open", Regular, 0o666, None, b"x");
        }),
    )
    .unwrap();
    let zip_path = root.path().join("special.zip");
    let mut zip = zip::ZipWriter::new(File::create(&zip_path).unwrap());
    // `unix_permissions` drops the special bits, so store the raw mode.
    let raw = |mode: u32| SimpleFileOptions::default().external_attributes(mode << 16);
    zip.add_directory("sticky/", raw(0o041_777)).unwrap();
    zip.start_file("sticky/suid", raw(0o104_755)).unwrap();
    zip.write_all(b"x").unwrap();
    zip.start_file("sgid", raw(0o102_755)).unwrap();
    zip.write_all(b"x").unwrap();
    zip.start_file("open", raw(0o100_666)).unwrap();
    zip.write_all(b"x").unwrap();
    zip.finish().unwrap();
    {
        let mut check = zip::ZipArchive::new(File::open(&zip_path).unwrap()).unwrap();
        // The archive really carries the bits (zip's own `unix_mode`
        // already hides them; lcmd must not rely on that alone).
        assert_eq!(
            check.by_name("sticky/suid").unwrap().external_attributes() >> 16,
            0o104_755
        );
    }
    for archive in [&tar_path, &zip_path] {
        let target = root.path().join(format!(
            "out-{}",
            archive.extension().unwrap().to_string_lossy()
        ));
        assert_eq!(
            await_job(&manager(), Unpack::new(archive, &target)),
            Outcome::Ok,
            "{archive:?}"
        );
        assert_eq!(mode_of(&target.join("sticky/suid")), 0o755 & !umask);
        assert_eq!(mode_of(&target.join("sgid")), 0o755 & !umask);
        assert_eq!(mode_of(&target.join("sticky")), 0o777 & !umask);
        assert_eq!(mode_of(&target.join("open")), 0o666 & !umask);
    }
}

#[cfg(unix)]
#[test]
fn seven_zip_unpack_strips_setuid_bits() {
    use std::os::unix::fs::PermissionsExt;
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("tool");
    fs::write(&source, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o4755)).unwrap();
    assert_eq!(mode_of(&source), 0o4755);
    let archive = root.path().join("tool.7z");
    let status = Command::new("7z")
        .arg("a")
        .arg(&archive)
        .arg(&source)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let target = root.path().join("out");
    assert_eq!(
        await_job(&manager(), Unpack::new(&archive, &target)),
        Outcome::Ok
    );
    assert_eq!(mode_of(&target.join("tool")) & 0o7000, 0);
}

/// Unpacks `archive` into `target` and checks that each of `folders` has the
/// bits given for group and others (before the umask) and is open to its
/// owner, then that the whole result can be deleted.
#[cfg(unix)]
fn unpacks_to_open_folders(archive: &Path, target: &Path, folders: &[(&str, u32)]) {
    assert_eq!(
        await_job(&manager(), Unpack::new(archive, target)),
        Outcome::Ok,
        "{archive:?}"
    );
    for (folder, mode) in folders {
        let path = target.join(folder);
        assert_eq!(
            mode_of(&path),
            0o700 | (mode & 0o077 & !process_umask()),
            "{archive:?}: {folder}"
        );
        fs::read_dir(&path).unwrap();
        fs::write(path.join("new"), b"x").unwrap();
    }
    fs::remove_dir_all(target).unwrap();
}

#[cfg(unix)]
#[test]
fn unpacked_zip_folders_are_open_to_their_owner() {
    use zip::write::SimpleFileOptions;
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("odd.zip");
    let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
    let raw = |mode: u32| SimpleFileOptions::default().external_attributes(mode << 16);
    zip.add_directory("plain/", raw(0o040_644)).unwrap();
    zip.add_directory("none/", raw(0o040_000)).unwrap();
    zip.add_directory("wide/", raw(0o041_577)).unwrap();
    // Folders written as file entries.
    zip.start_file("slash/", raw(0o100_644)).unwrap();
    zip.start_file("backslash\\", raw(0o040_644)).unwrap();
    zip.start_file("slash/inner/", raw(0o100_000)).unwrap();
    zip.start_file("slash/inner/file", raw(0o100_444)).unwrap();
    zip.write_all(b"x").unwrap();
    zip.finish().unwrap();
    unpacks_to_open_folders(
        &archive,
        &root.path().join("out"),
        &[
            ("plain", 0o644),
            ("none", 0),
            ("wide", 0o577),
            ("slash", 0o644),
            // In a name made on Unix, `\` is a character of it: a folder only
            // by its mode.
            ("backslash\\", 0o644),
            ("slash/inner", 0),
        ],
    );
}

#[cfg(unix)]
#[test]
fn unpacked_tar_folders_are_open_to_their_owner() {
    use std::os::unix::fs::PermissionsExt;
    use tar::EntryType::{Directory, Regular};
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("odd.tar");
    fs::write(
        &archive,
        tar_with(|builder| {
            tar_entry_bytes(builder, "read/", Directory, 0o555, None, b"");
            tar_entry_bytes(builder, "read/none/", Directory, 0, None, b"");
            tar_entry_bytes(builder, "read/none/file", Regular, 0o400, None, b"x");
        }),
    )
    .unwrap();
    let folders = [("read", 0o555), ("read/none", 0)];
    let target = root.path().join("out");
    unpacks_to_open_folders(&archive, &target, &folders);
    // Folders that were there keep theirs, those of the archive too.
    fs::create_dir_all(target.join("read")).unwrap();
    fs::create_dir(target.join("other")).unwrap();
    for (path, mode) in [("read", 0o700), ("other", 0o500), ("", 0o711)] {
        fs::set_permissions(target.join(path), fs::Permissions::from_mode(mode)).unwrap();
    }
    assert_eq!(
        await_job(&manager(), Unpack::new(&archive, &target)),
        Outcome::Ok
    );
    assert_eq!(mode_of(&target.join("read")), 0o700);
    assert_eq!(mode_of(&target.join("other")), 0o500);
    assert_eq!(mode_of(&target), 0o711);
}

#[cfg(unix)]
#[test]
fn folder_modes_are_not_set_through_links() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o500)).unwrap();
    let staging = root.path().join("staging");
    fs::create_dir(&staging).unwrap();
    let link = staging.join("link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(set_folder_metadata(&link, 0o777, None).is_err());
    crate::perms::chmod_no_follow(&link, 0o777).unwrap();
    open_staged_folders(&staging).unwrap();
    assert_eq!(mode_of(&outside), 0o500);
}

#[cfg(unix)]
#[test]
fn staged_folders_without_access_are_opened_before_reading() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let staging = root.path().join("staging");
    fs::create_dir_all(staging.join("none/deep")).unwrap();
    fs::write(staging.join("none/deep/file"), b"x").unwrap();
    for (path, mode) in [("none/deep", 0o444), ("none", 0)] {
        fs::set_permissions(staging.join(path), fs::Permissions::from_mode(mode)).unwrap();
    }
    open_staged_folders(&staging).unwrap();
    // Group and others keep what the archive said.
    assert_eq!(mode_of(&staging.join("none")), 0o700);
    assert_eq!(mode_of(&staging.join("none/deep")), 0o744);
    fs::remove_dir_all(&staging).unwrap();
}

#[cfg(unix)]
#[test]
fn folders_unpacked_by_seven_zip_are_open_to_their_owner() {
    use std::os::unix::fs::PermissionsExt;
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("read");
    fs::create_dir_all(source.join("inner")).unwrap();
    fs::write(source.join("inner/file"), b"x").unwrap();
    let set = |mode| {
        for folder in [source.join("inner"), source.clone()] {
            fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    set(0o555);
    let archive = root.path().join("read.7z");
    let status = Command::new("7z")
        .arg("a")
        .arg(&archive)
        .arg(&source)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    set(0o755);
    assert!(status.success());
    unpacks_to_open_folders(
        &archive,
        &root.path().join("out"),
        &[("read", 0o555), ("read/inner", 0o555)],
    );
}

#[test]
fn symlink_targets_cannot_climb_through_other_links() {
    assert!(symlink_target_safe(Path::new("a/b"), Path::new("..")));
    assert!(symlink_target_safe(Path::new("a/l"), Path::new("../x/y")));
    assert!(symlink_target_safe(Path::new("l"), Path::new("a/b/c")));
    assert!(!symlink_target_safe(Path::new("l"), Path::new("..")));
    assert!(!symlink_target_safe(Path::new("l"), Path::new("/etc")));
    // Absolute on Windows: refused everywhere.
    for target in ["\\\\server\\share", "\\etc", "C:\\Users", "c:x", "Z:"] {
        assert!(
            !symlink_target_safe(Path::new("l"), Path::new(target)),
            "{target}"
        );
    }
    assert!(symlink_target_safe(Path::new("l"), Path::new("C")));
    assert!(symlink_target_safe(Path::new("l"), Path::new("ab:c")));
    // `a/b` may be a link to `..`; its `..` is then outside the root.
    assert!(!symlink_target_safe(Path::new("c"), Path::new("a/b/..")));
    assert!(!symlink_target_safe(Path::new("c"), Path::new("a/b/../..")));
    assert!(!symlink_target_safe(
        Path::new("d/c"),
        Path::new("../a/./../x")
    ));
}

#[cfg(unix)]
#[test]
fn unpack_leaves_out_symlink_chains_that_escape() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("chain.tar");
    fs::write(
        &archive,
        tar_with(|builder| {
            use tar::EntryType::{Directory, Symlink};
            tar_entry_bytes(builder, "a/", Directory, 0o755, None, b"");
            tar_entry_bytes(builder, "a/b", Symlink, 0o777, Some(".."), b"");
            tar_entry_bytes(builder, "escape", Symlink, 0o777, Some("a/b/.."), b"");
        }),
    )
    .unwrap();
    let target = root.path().join("out");
    let outcome = await_job(&manager(), Unpack::new(&archive, &target));
    super::left_out_tests::assert_left_out(&outcome, &archive, &[("escape", "a/b/..")]);
    assert!(fs::symlink_metadata(target.join("escape")).is_err());
    assert_eq!(fs::read_link(target.join("a/b")).unwrap(), Path::new(".."));
}

/// ZIP and TAR leave out absolute links as disk images do, and Test has
/// nothing against them. Names with a drive are unpacked under the names the
/// browser shows (`member_names`: the drive dropped; `c:d` is a name on Unix).
#[test]
fn archives_leave_out_what_disk_images_leave_out() {
    use zip::write::SimpleFileOptions;
    let root = tempfile::tempdir().unwrap();
    // The TAR test helpers are Unix-only.
    #[cfg(unix)]
    {
        let archive = root.path().join("absolute.tar");
        fs::write(
            &archive,
            tar_with(|builder| {
                use tar::EntryType::{Regular, Symlink};
                tar_entry_bytes(builder, "ok.txt", Regular, 0o644, None, b"ok");
                tar_entry_bytes(
                    builder,
                    "localtime",
                    Symlink,
                    0o777,
                    Some("/etc/passwd"),
                    b"",
                );
            }),
        )
        .unwrap();
        let target = root.path().join("out-tar");
        let outcome = await_job(&manager(), Unpack::new(&archive, &target));
        super::left_out_tests::assert_left_out(&outcome, &archive, &[("localtime", "/etc/passwd")]);
        assert_eq!(fs::read(target.join("ok.txt")).unwrap(), b"ok");
        assert!(fs::symlink_metadata(target.join("localtime")).is_err());
        let outcome = await_job(&manager(), TestArchive::new(&archive));
        assert_eq!(outcome, Outcome::Ok);
    }
    let colon = if cfg!(windows) { "c\u{FF1A}d" } else { "c:d" };
    for (name, shown) in [("C:/escape", "escape"), ("c:d", colon)] {
        let archive = root.path().join("drive.zip");
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("ok.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"ok").unwrap();
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(b"bad").unwrap();
        fs::write(&archive, zip.finish().unwrap().into_inner()).unwrap();
        let target = root.path().join("out-zip");
        let outcome = await_job(&manager(), Unpack::new(&archive, &target));
        assert_eq!(outcome, Outcome::Ok, "{name}");
        assert_eq!(fs::read(target.join(shown)).unwrap(), b"bad", "{name}");
        fs::remove_dir_all(&target).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn unpack_does_not_follow_an_existing_link_for_a_directory_entry() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o750)).unwrap();
    let target = root.path().join("out");
    fs::create_dir(&target).unwrap();
    symlink(&outside, target.join("d")).unwrap();
    let archive = root.path().join("dir.tar");
    fs::write(
        &archive,
        tar_with(|builder| {
            tar_entry_bytes(builder, "d/", tar::EntryType::Directory, 0o700, None, b"");
        }),
    )
    .unwrap();
    let outcome = await_job(&manager(), Unpack::new(&archive, &target));
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(mode_of(&outside), 0o750);
}

/// `root` joined with the `/`-separated `relative`, as unpacking builds it.
fn under(root: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(root.to_path_buf(), |path, name| path.join(name))
}

/// The skipped destinations of a partial outcome (panics otherwise).
pub(super) fn skipped_of(outcome: Outcome) -> Vec<Location> {
    let Outcome::Partial { skipped, .. } = outcome else {
        panic!("not partial: {outcome:?}");
    };
    skipped
}

#[test]
fn unpack_tar_skips_special_files_and_copies_hard_links() {
    use tar::EntryType::{Block, Char, Directory, Fifo, Link, Regular};
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("rootfs.tar");
    fs::write(
        &archive,
        tar_with(|builder| {
            tar_entry_bytes(builder, "etc/", Directory, 0o755, None, b"");
            tar_entry_bytes(builder, "etc/data", Regular, 0o640, None, b"shared data");
            tar_entry_bytes(builder, "dev/pipe", Fifo, 0o644, None, b"");
            tar_entry_bytes(builder, "dev/null", Char, 0o666, None, b"");
            tar_entry_bytes(builder, "dev/sda", Block, 0o660, None, b"");
            tar_entry_bytes(builder, "sock", tar::EntryType::new(b'Z'), 0o644, None, b"");
            tar_entry_bytes(builder, "bin/copy", Link, 0o640, Some("etc/data"), b"");
            tar_entry_bytes(builder, "again", Link, 0o640, Some("./bin/copy"), b"");
            tar_entry_bytes(builder, "after", Regular, 0o644, None, b"after");
        }),
    )
    .unwrap();
    let target = root.path().join("out");
    let skipped = skipped_of(await_job(&manager(), Unpack::new(&archive, &target)));
    for special in ["dev/pipe", "dev/null", "dev/sda", "sock"] {
        assert!(
            skipped.contains(&Location::local(under(&target, special))),
            "{special}: {skipped:?}"
        );
        assert!(
            fs::symlink_metadata(under(&target, special)).is_err(),
            "{special}"
        );
    }
    assert_eq!(skipped.len(), 4, "{skipped:?}");
    assert_eq!(
        fs::read(under(&target, "etc/data")).unwrap(),
        b"shared data"
    );
    assert_eq!(fs::read(target.join("after")).unwrap(), b"after");
    for copy in ["bin/copy", "again"] {
        let path = under(&target, copy);
        assert_eq!(fs::read(&path).unwrap(), b"shared data", "{copy}");
        // A copy, not a hard link to the extracted file.
        let metadata = fs::symlink_metadata(&path).unwrap();
        let (_, links) = FileId::with_link_count(&path, &metadata).unwrap();
        assert_eq!(links, 1, "{copy}");
        #[cfg(unix)]
        assert_eq!(mode_of(&path), 0o640 & !process_umask(), "{copy}");
    }
}

#[cfg(unix)]
#[test]
fn unpack_tar_leaves_out_hard_links_that_lead_out_or_to_no_extracted_file() {
    use std::os::unix::fs::symlink;
    use tar::EntryType::{Directory, Link, Regular, Symlink};
    let root = tempfile::tempdir().unwrap();
    let secret = root.path().join("secret");
    fs::write(&secret, b"secret").unwrap();
    let target = root.path().join("out");
    fs::create_dir(&target).unwrap();
    // Left in the target folder by the user, not by this unpack.
    symlink(&secret, target.join("planted")).unwrap();
    fs::write(target.join("existing"), b"user file").unwrap();
    let archive = root.path().join("links.tar");
    fs::write(
        &archive,
        tar_with(|builder| {
            tar_entry_bytes(builder, "file", Regular, 0o644, None, b"file");
            tar_entry_bytes(builder, "dir/", Directory, 0o755, None, b"");
            tar_entry_bytes(builder, "inner", Symlink, 0o777, Some("file"), b"");
            tar_entry_bytes(builder, "up", Link, 0o644, Some("../secret"), b"");
            tar_entry_bytes(builder, "abs", Link, 0o644, Some("/etc/passwd"), b"");
            tar_entry_bytes(builder, "early", Link, 0o644, Some("late"), b"");
            tar_entry_bytes(builder, "planted_link", Link, 0o644, Some("planted"), b"");
            tar_entry_bytes(builder, "existing_link", Link, 0o644, Some("existing"), b"");
            tar_entry_bytes(builder, "to_symlink", Link, 0o644, Some("inner"), b"");
            tar_entry_bytes(builder, "to_dir", Link, 0o644, Some("dir"), b"");
            tar_entry_bytes(builder, "to_self", Link, 0o644, Some("to_self"), b"");
            tar_entry_bytes(builder, "late", Regular, 0o644, None, b"late");
        }),
    )
    .unwrap();
    let outcome = await_job(&manager(), Unpack::new(&archive, &target));
    let Outcome::Partial { links, .. } = &outcome else {
        panic!("{outcome:?}");
    };
    let outside: Vec<_> = links
        .listed()
        .iter()
        .map(|link| link.location.to_string())
        .collect();
    let inside = |name: &str| format!("{}!{name}", archive.display());
    assert_eq!(outside, [inside("up"), inside("abs")]);
    for link in ["up", "abs"] {
        assert!(fs::symlink_metadata(target.join(link)).is_err(), "{link}");
    }
    let skipped = skipped_of(outcome);
    let links = [
        "early",
        "planted_link",
        "existing_link",
        "to_symlink",
        "to_dir",
        "to_self",
    ];
    for link in links {
        assert!(
            skipped.contains(&Location::local(target.join(link))),
            "{link}: {skipped:?}"
        );
        assert!(fs::symlink_metadata(target.join(link)).is_err(), "{link}");
    }
    assert_eq!(skipped.len(), links.len(), "{skipped:?}");
    assert_eq!(fs::read(target.join("file")).unwrap(), b"file");
    assert_eq!(fs::read(target.join("late")).unwrap(), b"late");
    assert_eq!(fs::read(&secret).unwrap(), b"secret");
    assert_eq!(fs::read(target.join("existing")).unwrap(), b"user file");
}

#[test]
fn unpack_tar_counts_hard_link_copies_against_the_limits() {
    use tar::EntryType::{Link, Regular};
    let root = tempfile::tempdir().unwrap();
    let big = vec![0_u8; 256 * 1024];
    let tgz = |links: usize| {
        let tar = tar_with(|builder| {
            tar_entry_bytes(builder, "big", Regular, 0o644, None, &big);
            for index in 0..links {
                let name = format!("copy{index}");
                tar_entry_bytes(builder, &name, Link, 0o644, Some("big"), b"");
            }
        });
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gz.write_all(&tar).unwrap();
        gz.finish().unwrap()
    };
    // The file alone is within the compression ratio limit.
    let alone = root.path().join("alone.tar.gz");
    fs::write(&alone, tgz(0)).unwrap();
    assert_eq!(
        await_job(&manager(), Unpack::new(&alone, root.path().join("alone"))),
        Outcome::Ok
    );
    // Many links to it are not: each copy counts as unpacked data.
    let bomb = root.path().join("bomb.tar.gz");
    fs::write(&bomb, tgz(100)).unwrap();
    let target = root.path().join("bomb");
    let outcome = await_job(&manager(), Unpack::new(&bomb, &target));
    let Outcome::Failed(error) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(format!("{error:?}").contains("limit exceeded"), "{error:?}");
    // The plan already refuses it, before the target folder is made.
    let written: u64 = fs::read_dir(&target)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum();
    let limit = fs::metadata(&bomb).unwrap().len() * MAX_RATIO;
    assert!(written <= limit, "{written} bytes written, limit {limit}");
    assert!(written < 100 * big.len() as u64, "{written} bytes written");
    // Test has no plan: unpacking counts the copies itself.
    let outcome = await_job(&manager(), TestArchive::new(&bomb));
    let Outcome::Failed(error) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(format!("{error:?}").contains("limit exceeded"), "{error:?}");
}

#[test]
fn unpack_tar_hard_link_follows_selection_and_conflict_policy() {
    use tar::EntryType::{Link, Regular};
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("links.tar");
    fs::write(
        &archive,
        tar_with(|builder| {
            tar_entry_bytes(builder, "a/file", Regular, 0o644, None, b"file");
            tar_entry_bytes(builder, "b/link", Link, 0o644, Some("a/file"), b"");
        }),
    )
    .unwrap();
    // Only the link is selected: its target is not unpacked, so neither is it.
    let target = root.path().join("selected");
    let skipped = skipped_of(await_job(
        &manager(),
        Unpack::new(&archive, &target).selected(vec![PathBuf::from("b/link")]),
    ));
    assert_eq!(skipped, [Location::local(under(&target, "b/link"))]);
    assert!(fs::symlink_metadata(target.join("a")).is_err());
    assert!(fs::symlink_metadata(under(&target, "b/link")).is_err());
    // The link's own destination exists: the conflict policy decides.
    let target = root.path().join("conflict");
    fs::create_dir_all(target.join("b")).unwrap();
    fs::write(under(&target, "b/link"), b"kept").unwrap();
    let skipped = skipped_of(await_job(
        &manager(),
        Unpack::new(&archive, &target).with_conflict_policy(ConflictPolicy::Skip),
    ));
    assert_eq!(skipped, [Location::local(under(&target, "b/link"))]);
    assert_eq!(fs::read(under(&target, "b/link")).unwrap(), b"kept");
    assert_eq!(fs::read(under(&target, "a/file")).unwrap(), b"file");
    let target = root.path().join("renamed");
    fs::create_dir_all(target.join("b")).unwrap();
    fs::write(under(&target, "b/link"), b"kept").unwrap();
    assert_eq!(
        await_job(
            &manager(),
            Unpack::new(&archive, &target).with_conflict_policy(ConflictPolicy::AutoRename),
        ),
        Outcome::Ok
    );
    assert_eq!(fs::read(under(&target, "b/link")).unwrap(), b"kept");
    assert_eq!(fs::read(under(&target, "b/link (1)")).unwrap(), b"file");
}

#[test]
fn unpack_zip_skips_special_file_modes() {
    use zip::write::SimpleFileOptions;
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("special.zip");
    let raw = |mode: u32| {
        SimpleFileOptions::default()
            .system(zip::System::Unix)
            .external_attributes(mode << 16)
    };
    let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
    zip.start_file("pipe", raw(0o010_644)).unwrap();
    zip.start_file("null", raw(0o020_644)).unwrap();
    zip.start_file("socket", raw(0o140_644)).unwrap();
    zip.write_all(b"never written").unwrap();
    zip.start_file("file", raw(0o100_644)).unwrap();
    zip.write_all(b"file").unwrap();
    zip.finish().unwrap();
    let target = root.path().join("out");
    let skipped = skipped_of(await_job(&manager(), Unpack::new(&archive, &target)));
    for special in ["pipe", "null", "socket"] {
        assert!(
            skipped.contains(&Location::local(target.join(special))),
            "{special}: {skipped:?}"
        );
        assert!(
            fs::symlink_metadata(target.join(special)).is_err(),
            "{special}"
        );
    }
    assert_eq!(skipped.len(), 3, "{skipped:?}");
    assert_eq!(fs::read(target.join("file")).unwrap(), b"file");
}

#[test]
fn unpack_refuses_zip_member_larger_than_declared() {
    use zip::write::SimpleFileOptions;
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("liar.zip");
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    zip.start_file(
        "big",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(&vec![0_u8; 1024 * 1024]).unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    // Declare 5 bytes in the local and the central header.
    let local = 22;
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    bytes[local..local + 4].copy_from_slice(&5_u32.to_le_bytes());
    let central = memchr::memmem::find(&bytes, b"PK\x01\x02").unwrap() + 24;
    bytes[central..central + 4].copy_from_slice(&5_u32.to_le_bytes());
    fs::write(&archive, bytes).unwrap();
    let target = root.path().join("out");
    let outcome = await_job(&manager(), Unpack::new(&archive, &target));
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert!(
        fs::metadata(target.join("big")).map_or(true, |metadata| metadata.len() <= 5),
        "the oversized member was written out"
    );
}

/// A tar with a PAX global header (as `git archive` writes), a member and
/// a symlink with GNU long names, and a member named by a PAX header.
#[cfg(unix)]
fn long_name_tar(long_dir: &str) -> Vec<u8> {
    tar_with(|builder| {
        let mut global = tar::Header::new_ustar();
        let comment = b"52 comment=0123456789012345678901234567890123456789\n";
        global.set_entry_type(tar::EntryType::XGlobalHeader);
        global.set_path("pax_global_header").unwrap();
        global.set_size(comment.len() as u64);
        global.set_mode(0o644);
        global.set_cksum();
        builder.append(&global, &comment[..]).unwrap();

        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_size(4);
        builder
            .append_data(&mut header, format!("{long_dir}/file.txt"), &b"long"[..])
            .unwrap();

        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_mode(0o777);
        link.set_size(0);
        builder
            .append_link(
                &mut link,
                format!("{long_dir}/sub/link"),
                format!("../../../{long_dir}/file.txt"),
            )
            .unwrap();

        builder
            .append_pax_extensions([("path", format!("{long_dir}/pax.txt").as_bytes())])
            .unwrap();
        tar_entry_bytes(
            builder,
            "short-pax-name",
            tar::EntryType::Regular,
            0o644,
            None,
            b"pax",
        );
    })
}

#[cfg(unix)]
#[test]
fn unpack_tar_with_long_names_and_link_targets() {
    let long_dir = format!("{}/{}", "d".repeat(80), "e".repeat(80));
    let bytes = long_name_tar(&long_dir);
    let root = tempfile::tempdir().unwrap();
    let tar_path = root.path().join("long.tar");
    fs::write(&tar_path, &bytes).unwrap();
    let gz_path = root.path().join("long.tar.gz");
    let mut encoder =
        flate2::write::GzEncoder::new(File::create(&gz_path).unwrap(), flate2::Compression::fast());
    encoder.write_all(&bytes).unwrap();
    encoder.finish().unwrap();
    for archive in [&tar_path, &gz_path] {
        let target = root.path().join(format!(
            "out-{}",
            archive.file_name().unwrap().to_string_lossy()
        ));
        assert_eq!(
            await_job(&manager(), Unpack::new(archive, &target)),
            Outcome::Ok,
            "{archive:?}"
        );
        let dir = target.join(&long_dir);
        assert_eq!(fs::read(dir.join("file.txt")).unwrap(), b"long");
        assert_eq!(fs::read(dir.join("pax.txt")).unwrap(), b"pax");
        assert_eq!(
            fs::read_link(dir.join("sub/link")).unwrap(),
            PathBuf::from(format!("../../../{long_dir}/file.txt"))
        );
        assert_eq!(fs::read(dir.join("sub/link")).unwrap(), b"long");
        assert!(!target.join("short-pax-name").exists());
        assert!(!target.join("pax_global_header").exists());
        assert!(!target.join("././@LongLink").exists());
    }

    // Adding to the archive keeps each long name with its member.
    let added = root.path().join("added.txt");
    fs::write(&added, b"added").unwrap();
    assert_eq!(
        await_job(
            &manager(),
            AddToArchive::new(&tar_path, vec![Location::local(&added)], PathBuf::new()),
        ),
        Outcome::Ok
    );
    let target = root.path().join("out-added");
    assert_eq!(
        await_job(&manager(), Unpack::new(&tar_path, &target)),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(target.join(&long_dir).join("file.txt")).unwrap(),
        b"long"
    );
    assert_eq!(
        fs::read(target.join(&long_dir).join("pax.txt")).unwrap(),
        b"pax"
    );
    assert_eq!(fs::read(target.join("added.txt")).unwrap(), b"added");
}

#[test]
fn unpack_refuses_oversized_tar_metadata_without_reading_it() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("huge-name.tar");
    // A long-name header claiming 1 GiB, with no data behind it: it must
    // be refused from its size, not read into memory.
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::GNULongName);
    header.set_path("././@LongLink").unwrap();
    header.set_size(1 << 30);
    header.set_mode(0o644);
    header.set_cksum();
    let mut bytes = header.as_bytes().to_vec();
    bytes.extend_from_slice(&[0; 1024]);
    fs::write(&archive, bytes).unwrap();
    let outcome = await_job(&manager(), Unpack::new(&archive, root.path().join("out")));
    let Outcome::Failed(message) = outcome else {
        panic!("{outcome:?}")
    };
    assert!(message.contains("too large"), "{message}");
    // An orphan long name (no member after it) is refused too.
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::GNULongName);
    header.set_path("././@LongLink").unwrap();
    header.set_size(4);
    header.set_mode(0o644);
    header.set_cksum();
    fs::write(
        &archive,
        tar_with(|builder| builder.append(&header, &b"name"[..]).unwrap()),
    )
    .unwrap();
    let outcome = await_job(&manager(), Unpack::new(&archive, root.path().join("out2")));
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
}

#[test]
fn staged_hard_links_to_outside_files_are_not_opened() {
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("secret");
    fs::write(&outside, b"secret").unwrap();
    let staging = root.path().join("staging");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("plain"), b"x").unwrap();
    fs::write(staging.join("a"), b"x").unwrap();
    fs::hard_link(staging.join("a"), staging.join("b")).unwrap();
    fs::hard_link(&outside, staging.join("evil")).unwrap();
    let staged = StagedFiles::scan(&staging, &crate::CancelToken::default()).unwrap();
    let check = |name: &str| {
        let path = staging.join(name);
        let metadata = fs::symlink_metadata(&path).unwrap();
        staged
            .open(&path, &metadata, Path::new("archive"))
            .unwrap()
            .is_some()
    };
    assert!(check("plain"));
    assert!(check("a"));
    assert!(check("b"));
    assert!(!check("evil"));
}

/// Collects the command lines of every running 7-Zip process (any user, any
/// parent) from `start` until `finish`. Linux reads `/proc`; Windows runs one
/// PowerShell that polls `Win32_Process`. Command lines are the only thing other
/// local users can read of a running process, so this is what a password must
/// stay out of.
struct CommandLines {
    stop: Arc<std::sync::atomic::AtomicBool>,
    reader: thread::JoinHandle<std::collections::BTreeSet<String>>,
    #[cfg(windows)]
    poller: std::process::Child,
}

/// Whether the process at `/proc/<pid>` is a descendant of this test
/// process (parent links from `/proc/<pid>/stat`).
#[cfg(not(windows))]
fn descends_from_us(process: &Path) -> bool {
    let us = std::process::id();
    let parent = |path: &Path| -> Option<u32> {
        let stat = fs::read_to_string(path.join("stat")).ok()?;
        // `pid (comm) state ppid …`; comm may contain spaces and parentheses.
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    };
    let mut current = process.to_path_buf();
    for _ in 0..64 {
        match parent(&current) {
            Some(pid) if pid == us => return true,
            Some(pid) if pid > 1 => current = Path::new("/proc").join(pid.to_string()),
            _ => return false,
        }
    }
    false
}

impl CommandLines {
    #[cfg(not(windows))]
    fn start() -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let reader = thread::spawn(move || {
            let mut seen = std::collections::BTreeSet::new();
            while !flag.load(Ordering::Acquire) {
                for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
                    let Ok(raw) = fs::read(entry.path().join("cmdline")) else {
                        continue;
                    };
                    let text = String::from_utf8_lossy(&raw).replace('\0', " ");
                    let program = text.split(' ').next().unwrap_or_default();
                    let name = Path::new(program)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    // Only this process's own runs: other test processes
                    // (other checkouts, parallel runs) make their fixtures
                    // with `-p<password>` at the same time.
                    if name.starts_with("7z") && descends_from_us(&entry.path()) {
                        seen.insert(text.trim_end().to_owned());
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
            seen
        });
        Self { stop, reader }
    }

    #[cfg(windows)]
    fn start() -> Self {
        use std::os::windows::process::CommandExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        let script = "$ErrorActionPreference='SilentlyContinue'; \
                while ($true) { \
                  Get-CimInstance Win32_Process -Filter \"Name like '7z%'\" | \
                    ForEach-Object { [Console]::Out.WriteLine('CMD ' + $_.CommandLine) }; \
                  [Console]::Out.WriteLine('TICK'); [Console]::Out.Flush(); \
                  Start-Sleep -Milliseconds 20 }";
        let mut poller = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = poller.stdout.take().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (ready_sender, ready) = std::sync::mpsc::channel();
        let reader = thread::spawn(move || {
            let mut seen = std::collections::BTreeSet::new();
            let mut announced = false;
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if line == "TICK" && !announced {
                    announced = true;
                    let _ = ready_sender.send(());
                } else if let Some(text) = line.strip_prefix("CMD ") {
                    seen.insert(text.trim().to_owned());
                }
                if flag.load(Ordering::Acquire) {
                    break;
                }
            }
            seen
        });
        ready
            .recv_timeout(Duration::from_secs(60))
            .expect("the PowerShell poller started");
        Self {
            stop,
            reader,
            poller,
        }
    }

    fn finish(self) -> Vec<String> {
        use std::sync::atomic::Ordering;
        thread::sleep(Duration::from_millis(300));
        self.stop.store(true, Ordering::Release);
        #[cfg(windows)]
        {
            let mut poller = self.poller;
            let _ = poller.kill();
            let _ = poller.wait();
        }
        self.reader.join().unwrap().into_iter().collect()
    }
}

/// 7-Zip must never get a password as an argument, while it lists, reads a member,
/// unpacks, tests or packs (command lines are public to local users), and none of
/// those may wait for a console: the password comes through standard input.
#[test]
fn seven_zip_passwords_stay_out_of_command_lines_while_7z_runs() {
    use crate::Vfs as _;
    const PASSWORD: &str = "hunter2-cmdline-probe";
    const WRONG: &str = "wrong-cmdline-probe";
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("src");
    fs::create_dir(&source).unwrap();
    // Incompressible data keeps 7-Zip busy for a while in every operation.
    let mut state = 0x9e37_79b9_u32;
    let noise: Vec<u8> = (0..24_000_000)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    fs::write(source.join("big.bin"), &noise).unwrap();
    fs::write(source.join("note.txt"), "note\n").unwrap();
    // Fixtures made with 7-Zip's own switch (the one place `-p<password>` is fine).
    let make = |name: &str, extra: &[&str]| {
        let archive = root.path().join(name);
        let status = Command::new("7z")
            .args(["a", "-mx=1"])
            .args(extra)
            .arg(format!("-p{PASSWORD}"))
            .arg(&archive)
            .arg("big.bin")
            .arg("note.txt")
            .current_dir(&source)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        archive
    };
    let content = make("content.7z", &["-mhe=off"]);
    let names = make("names.7z", &["-mhe=on"]);

    let lines = CommandLines::start();
    let started = std::time::Instant::now();
    let manager = manager();
    let vfs = crate::vfs::ArchiveVfs::default();
    let cancel = crate::CancelToken::default();
    for archive in [&content, &names] {
        let container = Location::local(archive);
        // Browse, wrong password, right password, read a member (no console wait).
        if archive == &names {
            assert!(
                vfs.read_dir(
                    &Location::Archive {
                        container: Box::new(container.clone()),
                        inner: crate::location::ArchivePath(String::new().into()),
                    },
                    &cancel,
                    &mut |_| {},
                )
                .is_err_and(|error| error.password().is_some())
            );
        }
        let wrong = vfs
            .check_password(&container, &Password::new(WRONG), &cancel)
            .unwrap_err();
        assert_eq!(wrong.password(), Some(&PasswordError::wrong(&container)));
        assert!(!wrong.to_string().contains(WRONG), "{wrong}");
        vfs.check_password(&container, &Password::new(PASSWORD), &cancel)
            .unwrap();
        let member = Location::Archive {
            container: Box::new(container.clone()),
            inner: crate::location::ArchivePath("big.bin".into()),
        };
        let mut data = Vec::new();
        vfs.open_read(&member)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert!(data == noise, "{archive:?}: member read back differs");
        // Unpack and test, each asking once; wrong first.
        let out = root
            .path()
            .join(format!("out-{}", archive.display().to_string().len()));
        let (outcome, asked) =
            await_job_answering(&manager, Unpack::new(archive, &out), &[WRONG, PASSWORD]);
        assert_eq!(outcome, Outcome::Ok, "{archive:?}");
        assert_eq!(asked.len(), 2);
        assert_eq!(fs::read(out.join("big.bin")).unwrap(), noise);
        // The manager remembers the password: the test does not ask again.
        let (outcome, asked) = await_job_answering(&manager, TestArchive::new(archive), &[]);
        assert_eq!((outcome, asked.len()), (Outcome::Ok, 0), "{archive:?}");
    }
    // Pack with a password, names encrypted and not.
    for encrypt_names in [false, true] {
        let archive = root.path().join(format!("packed-{encrypt_names}.7z"));
        let options = PackOptions {
            encryption: Encryption::Aes256,
            password: Some(Password::new(PASSWORD)),
            encrypt_names,
            ..PackOptions::for_format(PackFormat::SevenZip)
        };
        let outcome = await_job(
            &manager,
            Pack::new(vec![Location::local(&source)], &archive, options),
        );
        assert_eq!(outcome, Outcome::Ok, "names {encrypt_names}");
        let (outcome, asked) =
            await_job_answering(&manager, TestArchive::new(&archive), &[PASSWORD]);
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(asked.len(), 1);
    }
    let elapsed = started.elapsed();
    let lines = lines.finish();

    assert!(
        lines.iter().any(|line| line.contains("names.7z")),
        "the watcher saw no 7-Zip run on the archives in {elapsed:?}: {lines:?}"
    );
    for line in &lines {
        assert!(
            !line.contains(PASSWORD),
            "password in a command line: {line}"
        );
        assert!(!line.contains(WRONG), "password in a command line: {line}");
    }
    // Every extract, test and pack run is watched for long enough to be seen.
    for action in [" x ", " t ", " a "] {
        assert!(
            lines.iter().any(|line| line.contains(action)),
            "no `{action}` run seen: {lines:?}"
        );
    }
}

#[test]
fn an_archives_own_folder_is_made_only_when_something_is_unpacked() {
    if !have("7z") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let archive = encrypted_seven_zip(root.path(), false);
    let target = root.path().join("new").join("secret");
    let unpack = || Unpack::new(&archive, &target).into_own_folder();
    // Cancelled at the password question: neither the folder nor the
    // destination that would have been made for it.
    let (outcome, _) = await_job_answering(&manager(), unpack(), &[]);
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(!root.path().join("new").exists());
    // A damaged archive.
    let damaged = root.path().join("damaged.zip");
    fs::write(&damaged, b"PK\x03\x04 not really").unwrap();
    let outcome = await_job(
        &manager(),
        Unpack::new(&damaged, root.path().join("new/damaged")).into_own_folder(),
    );
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert!(!root.path().join("new").exists());
    // The right password makes both.
    let (outcome, _) = await_job_answering(&manager(), unpack(), &["secret"]);
    assert_eq!(outcome, Outcome::Ok);
    assert!(target.join("secret.txt").is_file());
}

/// Runs the unpacks of `archives` as one batch into `target`, answering each
/// password question with the next of `answers`. Returns the outcomes and the
/// archives asked about.
fn unpack_batch(
    archives: &[PathBuf],
    target: &Path,
    answers: &[Answer],
) -> (Vec<Outcome>, Vec<Location>) {
    // A manager for each job, so that only the batch carries passwords over.
    let batch = crate::JobBatch::of_archives();
    let mut answers = answers.iter();
    let mut asked = Vec::new();
    let outcomes = archives
        .iter()
        .map(|archive| {
            let manager = manager();
            let events = manager.subscribe();
            let id = manager.submit(Unpack::new(archive, target).in_batch(&batch));
            loop {
                match events.recv_timeout(Duration::from_secs(60)).unwrap() {
                    crate::JobEvent::Question {
                        question:
                            crate::JobQuestion::Password {
                                archive, can_skip, ..
                            },
                        reply,
                        ..
                    } => {
                        assert!(can_skip);
                        asked.push(archive);
                        reply
                            .send(answers.next().cloned().unwrap_or(Answer::Abort))
                            .unwrap();
                    }
                    crate::JobEvent::State {
                        id: event_id,
                        state: crate::JobState::Finished(outcome),
                    } if event_id == id => break outcome,
                    _ => {}
                }
            }
        })
        .collect();
    (outcomes, asked)
}

#[test]
fn a_batch_of_archives_tries_the_password_and_can_skip_the_locked_ones() {
    let root = tempfile::tempdir().unwrap();
    let archives: Vec<PathBuf> = [("a", "one"), ("b", "one"), ("c", "two"), ("d", "three")]
        .iter()
        .map(|(name, password)| {
            let path = root.path().join(format!("{name}.zip"));
            let member = format!("{name}.txt");
            encrypted_zip(
                &path,
                ZipEncryption::Aes(zip::AesMode::Aes256),
                password,
                &[(member.as_str(), b"data")],
            );
            path
        })
        .collect();
    let target = root.path().join("out");
    let (outcomes, asked) = unpack_batch(
        &archives,
        &target,
        &[
            Answer::Password(Password::new("one")),
            Answer::ApplyToAll(Box::new(Answer::Skip)),
        ],
    );
    // "b" opens with the password of "a"; "c" is skipped with all the rest.
    assert_eq!(
        asked,
        [Location::local(&archives[0]), Location::local(&archives[2])]
    );
    assert_eq!(outcomes[..2], [Outcome::Ok, Outcome::Ok]);
    for (outcome, archive) in outcomes[2..].iter().zip(&archives[2..]) {
        assert!(
            matches!(outcome, Outcome::Partial { skipped, .. }
                if *skipped == [Location::local(archive)]),
            "{outcome:?}"
        );
    }
    assert_eq!(
        files_below(&target),
        [PathBuf::from("a.txt"), "b.txt".into()]
    );
}

/// A selected link is packed as the link, like a link inside a selected
/// folder: a link to a folder is not walked into, a broken one is no error.
#[cfg(unix)]
#[test]
fn pack_stores_a_selected_link_as_a_link() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("file"), "data").unwrap();
    let folder_link = root.path().join("folder-link");
    std::os::unix::fs::symlink("real", &folder_link).unwrap();
    let broken = root.path().join("broken");
    std::os::unix::fs::symlink("nowhere", &broken).unwrap();
    let manager = manager();
    for (format, name) in [(PackFormat::Zip, "l.zip"), (PackFormat::TarGz, "l.tar.gz")] {
        let archive = root.path().join(name);
        let pack = Pack::new(
            vec![Location::local(&folder_link), Location::local(&broken)],
            &archive,
            PackOptions {
                format,
                ..PackOptions::default()
            },
        );
        assert_eq!(await_job(&manager, pack), Outcome::Ok, "{name}");
        let out = root.path().join(format!("out-{name}"));
        fs::create_dir(&out).unwrap();
        let unpack = Unpack::new(&archive, &out).with_conflict_policy(ConflictPolicy::Overwrite);
        // "real" is not in the archive, so both links dangle in the new folder.
        assert_eq!(await_job(&manager, unpack), Outcome::Ok, "{name}");
        for (link, target) in [("folder-link", "real"), ("broken", "nowhere")] {
            assert_eq!(
                fs::read_link(out.join(link)).unwrap(),
                Path::new(target),
                "{name}: {link}"
            );
        }
        assert_eq!(fs::read_dir(&out).unwrap().count(), 2, "{name}");
    }
}

/// A read-only file is replaced by a rename of its own, which must not leave the
/// new file marked as temporary.
#[cfg(windows)]
#[test]
fn a_file_unpacked_over_a_read_only_one_is_not_marked_temporary() {
    use std::io::Write as _;
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("a.txt");
    fs::write(&target, "old").unwrap();
    let mut permissions = fs::metadata(&target).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&target, permissions).unwrap();
    let mut temporary = tempfile::NamedTempFile::new_in(root.path()).unwrap();
    temporary.write_all(b"new").unwrap();
    super::extract::persist_extracted(temporary, &target).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    let attributes = fs::metadata(&target).unwrap().file_attributes();
    assert_eq!(attributes & FILE_ATTRIBUTE_TEMPORARY, 0, "{attributes:#x}");
}
