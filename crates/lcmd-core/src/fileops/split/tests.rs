use std::fs;
use std::sync::Arc;
use std::time::Duration;

use tempfile::tempdir;

use super::*;
use crate::jobs::{JobEvent, JobManager, JobState};
use crate::{BasicPlatform, VfsRegistry};

fn manager(policy: ConflictPolicy) -> JobManager {
    let mut manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    manager.set_conflict_policy(policy);
    manager
}

fn run(manager: &JobManager, operation: impl Operation + 'static) -> Outcome {
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = events.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            return outcome;
        }
    }
}

fn content(length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| u8::try_from((index * 7 + index / 251) % 256).unwrap())
        .collect()
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn part_counts_and_lengths() {
    // (total, part size, parts, length of the last part)
    let cases = [
        (0, 10, 1, 0),
        (1, 10, 1, 1),
        (9, 10, 1, 9),
        (10, 10, 1, 10),
        (11, 10, 2, 1),
        (35, 10, 4, 5),
        (30, 10, 3, 10),
        (u64::MAX, u64::MAX, 1, u64::MAX),
    ];
    for (total, size, count, last) in cases {
        assert_eq!(part_count(total, size), Some(count), "{total}/{size}");
        assert_eq!(part_len(total, size, count - 1), last, "{total}/{size}");
        assert_eq!(
            part_len(total, size, count),
            0,
            "{total}/{size} past the end"
        );
    }
    assert_eq!(part_count(5, 0), None);
    assert_eq!(part_count(MAX_PARTS + 1, 1), None);
    assert_eq!(part_count(MAX_PARTS, 1), Some(MAX_PARTS));
}

#[test]
fn part_names_and_numbers() {
    let cases = [
        ("a.zip", 1, "a.zip.001"),
        ("a.zip", 42, "a.zip.042"),
        ("a.zip", 999, "a.zip.999"),
        ("a.zip", 1000, "a.zip.1000"),
        ("noext", 7, "noext.007"),
    ];
    for (base, number, name) in cases {
        assert_eq!(part_name(base, number), name);
        assert_eq!(part_number(base, name), Some(number));
        assert_eq!(split_part_name(name), Some((base, number)));
    }
    for name in [
        "a.zip",
        "a.zip.01",
        "a.zip.000",
        "a.zip.0001",
        "a.zip.00a",
        "b.001",
    ] {
        assert_eq!(part_number("a.zip", name), None, "{name}");
    }
    assert_eq!(split_part_name(".001"), None);
    assert_eq!(split_part_name("plain"), None);
}

#[test]
fn custom_sizes() {
    assert_eq!(custom_part_size(2, SizeUnit::KiB), Some(2048));
    assert_eq!(custom_part_size(3, SizeUnit::Mb), Some(3_000_000));
    assert_eq!(custom_part_size(1, SizeUnit::GiB), Some(1 << 30));
    assert_eq!(custom_part_size(0, SizeUnit::Kb), None);
    assert_eq!(custom_part_size(u64::MAX, SizeUnit::Gb), None);
}

#[test]
fn crc_file_roundtrip() {
    let text = crc_file_text("a b.zip", 123_456, 0x0A1B_2C3D);
    assert_eq!(text, "filename=a b.zip\nsize=123456\ncrc32=0A1B2C3D\n");
    let info = parse_crc_file(&text).unwrap();
    assert_eq!(info.file_name.as_deref(), Some("a b.zip"));
    assert_eq!(info.size, Some(123_456));
    assert_eq!(info.crc32, Some(0x0A1B_2C3D));
}

#[test]
fn crc_file_parsing_is_tolerant() {
    let cases = [
        (
            "\u{feff}filename=a\r\nsize=5\r\ncrc32=000000FF\r\n",
            Some("a"),
            Some(5),
            Some(255),
        ),
        (
            "FileName = a b \n SIZE = 7 \n CRC32 = 0xdeadbeef",
            Some("a b"),
            Some(7),
            Some(0xDEAD_BEEF),
        ),
        (
            "[info]\n; comment\n# other\nunknown=1\ncrc32=1f",
            None,
            None,
            Some(0x1F),
        ),
        ("size=0", None, Some(0), None),
        (
            "crc32=0\nfilename=x.bin\nignored line",
            Some("x.bin"),
            None,
            Some(0),
        ),
    ];
    for (text, name, size, crc) in cases {
        let info = parse_crc_file(text).unwrap_or_else(|error| panic!("{text:?}: {error}"));
        assert_eq!(info.file_name.as_deref(), name, "{text:?}");
        assert_eq!(info.size, size, "{text:?}");
        assert_eq!(info.crc32, crc, "{text:?}");
    }
}

#[test]
fn crc_file_rejects_bad_input() {
    let cases = [
        ("", CrcError::Empty),
        ("filename=a\n", CrcError::Empty),
        ("size=abc", CrcError::BadValue("size")),
        ("size=-1", CrcError::BadValue("size")),
        ("crc32=xyz", CrcError::BadValue("crc32")),
        ("crc32=123456789", CrcError::BadValue("crc32")),
        ("crc32=", CrcError::BadValue("crc32")),
        // Untrusted names: nothing but a plain file name is accepted.
        ("filename=../evil\nsize=1", CrcError::UnsafeName),
        ("filename=..\nsize=1", CrcError::UnsafeName),
        ("filename=.\nsize=1", CrcError::UnsafeName),
        ("filename=/etc/passwd\nsize=1", CrcError::UnsafeName),
        ("filename=dir/file\nsize=1", CrcError::UnsafeName),
        ("filename=dir\\file\nsize=1", CrcError::UnsafeName),
        ("filename=C:evil\nsize=1", CrcError::UnsafeName),
        ("filename=\nsize=1", CrcError::UnsafeName),
        ("filename=a\u{0}b\nsize=1", CrcError::UnsafeName),
    ];
    for (text, error) in cases {
        assert_eq!(parse_crc_file(text), Err(error), "{text:?}");
    }
}

#[test]
fn finds_a_set_from_any_of_its_files() {
    let names = strings(&[
        "a.zip.001",
        "a.zip.002",
        "a.zip.003",
        "a.zip.crc",
        "a.zip.sha256",
        "other.txt",
        "b.zip.001",
    ]);
    let expected = JoinSet {
        base: "a.zip".into(),
        parts: strings(&["a.zip.001", "a.zip.002", "a.zip.003"]),
        crc_file: Some("a.zip.crc".into()),
        sha256_file: Some("a.zip.sha256".into()),
    };
    for selected in [
        strings(&["a.zip.001"]),
        strings(&["a.zip.003"]),
        strings(&["a.zip.crc"]),
        strings(&["a.zip.002", "a.zip.003"]),
    ] {
        assert_eq!(find_join_set(&selected, &names).unwrap(), expected);
    }
    let single = find_join_set(&strings(&["b.zip.001"]), &names).unwrap();
    assert_eq!(single.parts, strings(&["b.zip.001"]));
    assert_eq!(single.crc_file, None);
    assert_eq!(single.sha256_file, None);
}

#[test]
fn finds_the_total_commander_crc_name() {
    let names = strings(&["data.001", "data.002", "data.crc"]);
    let set = find_join_set(&strings(&["data.crc"]), &names).unwrap();
    assert_eq!(set.parts.len(), 2);
    assert_eq!(set.crc_file.as_deref(), Some("data.crc"));
    // `a.zip.001` also finds `a.crc`.
    let names = strings(&["a.zip.001", "a.crc"]);
    let set = find_join_set(&strings(&["a.zip.001"]), &names).unwrap();
    assert_eq!(set.crc_file.as_deref(), Some("a.crc"));
}

#[test]
fn reports_gaps_and_foreign_files() {
    let names = strings(&["a.001", "a.002", "a.005", "a.007", "a.crc"]);
    assert_eq!(
        find_join_set(&strings(&["a.001"]), &names),
        Err(JoinError::Missing {
            base: "a".into(),
            numbers: vec![3, 4, 6]
        })
    );
    // The first part is gone.
    assert_eq!(
        find_join_set(&strings(&["a.002"]), &strings(&["a.002", "a.003"])),
        Err(JoinError::Missing {
            base: "a".into(),
            numbers: vec![1]
        })
    );
    assert_eq!(
        find_join_set(&strings(&["a.001", "b.001"]), &strings(&["a.001", "b.001"])),
        Err(JoinError::Mixed)
    );
    assert_eq!(
        find_join_set(&strings(&["note.txt"]), &strings(&["note.txt"])),
        Err(JoinError::NotAPart("note.txt".into()))
    );
    // A .crc file without parts.
    assert_eq!(
        find_join_set(&strings(&["x.crc"]), &strings(&["x.crc"])),
        Err(JoinError::NotAPart("x.crc".into()))
    );
    for error in [
        JoinError::Mixed,
        JoinError::NotAPart("x".into()),
        JoinError::Missing {
            base: "a".into(),
            numbers: (1..20).collect(),
        },
    ] {
        assert_ne!(error.describe(), "");
    }
}

fn split(
    manager: &JobManager,
    source: &std::path::Path,
    target: &std::path::Path,
    size: u64,
    sha: bool,
) -> Outcome {
    run(
        manager,
        SplitFile::new(Location::local(source), Location::local(target), size, sha),
    )
}

fn join(
    manager: &JobManager,
    folder: &std::path::Path,
    set: &JoinSet,
    target: &std::path::Path,
) -> (Outcome, JoinReport) {
    let location = |name: &str| Location::local(folder.join(name));
    let (operation, report) = JoinFiles::new(
        set.parts.iter().map(|name| location(name)).collect(),
        Location::local(target),
        set.crc_file.as_deref().map(location),
        set.sha256_file.as_deref().map(location),
        set.base.clone(),
    );
    let outcome = run(manager, operation);
    let report = report.lock().unwrap().clone();
    (outcome, report)
}

fn set_of(folder: &std::path::Path, first: &str) -> JoinSet {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    find_join_set(&[first.to_owned()], &names).unwrap()
}

#[test]
fn split_then_join_reproduces_the_file() {
    // Sizes around the part boundary, including an exact multiple and an empty file.
    for length in [0_usize, 1, 99, 100, 101, 250, 300, 1000] {
        let dir = tempdir().unwrap();
        let source = dir.path().join("file.bin");
        let data = content(length);
        fs::write(&source, &data).unwrap();
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let manager = manager(ConflictPolicy::Ask);
        assert_eq!(
            split(&manager, &source, &out, 100, true),
            Outcome::Ok,
            "{length}"
        );
        let count = part_count(length as u64, 100).unwrap();
        for number in 1..=count {
            let part = fs::read(out.join(part_name("file.bin", number))).unwrap();
            assert_eq!(part.len() as u64, part_len(length as u64, 100, number - 1));
        }
        assert!(!out.join(part_name("file.bin", count + 1)).exists());
        let crc = parse_crc_file(&fs::read_to_string(out.join("file.bin.crc")).unwrap()).unwrap();
        assert_eq!(crc.size, Some(length as u64));
        assert_eq!(crc.crc32, Some(crc32fast::hash(&data)));
        assert_eq!(crc.file_name.as_deref(), Some("file.bin"));
        let sha = fs::read_to_string(out.join("file.bin.sha256")).unwrap();
        assert_eq!(
            sha,
            checksum::format_line(&checksum::hash_bytes(Algorithm::Sha256, &data), "file.bin")
        );

        let set = set_of(&out, "file.bin.001");
        assert_eq!(set.parts.len() as u64, count);
        assert!(set.crc_file.is_some() && set.sha256_file.is_some());
        let joined = dir.path().join("joined.bin");
        let (outcome, report) = join(&manager, &out, &set, &joined);
        assert_eq!(outcome, Outcome::Ok, "{length}");
        assert_eq!(fs::read(&joined).unwrap(), data, "{length}");
        assert!(report.is_verified(), "{length}: {report:?}");
        assert_eq!(report.passed(), ["size", "CRC-32", "SHA-256"]);
    }
}

#[test]
fn split_without_a_checksum_file_writes_no_sha256() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    fs::write(&source, content(150)).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    assert_eq!(
        split(&manager(ConflictPolicy::Ask), &source, &out, 100, false),
        Outcome::Ok
    );
    assert!(out.join("f.bin.crc").exists());
    assert!(!out.join("f.bin.sha256").exists());
}

#[test]
fn join_detects_a_corrupted_part_and_keeps_the_result() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    let data = content(250);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let manager = manager(ConflictPolicy::Ask);
    assert_eq!(split(&manager, &source, &out, 100, true), Outcome::Ok);
    let mut part = fs::read(out.join("f.bin.002")).unwrap();
    part[10] ^= 0xFF;
    fs::write(out.join("f.bin.002"), part).unwrap();
    let joined = dir.path().join("joined.bin");
    let (outcome, report) = join(&manager, &out, &set_of(&out, "f.bin.001"), &joined);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(report.size, Check::Passed);
    assert!(matches!(report.crc32, Check::Mismatch { .. }));
    assert!(matches!(report.sha256, Check::Mismatch { .. }));
    assert!(report.has_mismatch() && !report.is_verified());
    assert_eq!(report.problems().len(), 2);
    // The result is kept.
    assert_eq!(fs::read(&joined).unwrap().len(), 250);

    // A truncated part changes the size too.
    fs::write(out.join("f.bin.002"), b"short").unwrap();
    let manager = self::manager(ConflictPolicy::Overwrite);
    let (outcome, report) = join(&manager, &out, &set_of(&out, "f.bin.001"), &joined);
    assert!(matches!(outcome, Outcome::Partial { .. }));
    assert!(matches!(report.size, Check::Mismatch { .. }));
}

#[test]
fn join_without_checks_is_not_verified() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.001"), b"hello ").unwrap();
    fs::write(dir.path().join("a.002"), b"world").unwrap();
    let manager = manager(ConflictPolicy::Ask);
    let joined = dir.path().join("a");
    let (outcome, report) = join(&manager, dir.path(), &set_of(dir.path(), "a.001"), &joined);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(&joined).unwrap(), b"hello world");
    assert!(!report.is_verified() && !report.has_mismatch());
    assert_eq!(report.passed(), [] as [&str; 0]);
}

#[test]
fn join_reports_an_unusable_crc_file() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.001"), b"x").unwrap();
    fs::write(dir.path().join("a.crc"), "filename=../x\nsize=1").unwrap();
    let joined = dir.path().join("out");
    let (outcome, report) = join(
        &manager(ConflictPolicy::Ask),
        dir.path(),
        &set_of(dir.path(), "a.001"),
        &joined,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert!(matches!(report.crc32, Check::Unusable(_)));
    assert!(!report.is_verified());
}

#[test]
fn a_sha256_file_that_does_not_list_the_original_is_unusable() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.bin.001"), b"x").unwrap();
    let other = checksum::format_line(&checksum::hash_bytes(Algorithm::Sha256, b"x"), "a.bin");
    // Two lines, neither for `a.bin`.
    fs::write(
        dir.path().join("a.bin.sha256"),
        format!(
            "{}{}",
            other.replace("a.bin", "b"),
            other.replace("a.bin", "c")
        ),
    )
    .unwrap();
    let joined = dir.path().join("out");
    let (_, report) = join(
        &manager(ConflictPolicy::Ask),
        dir.path(),
        &set_of(dir.path(), "a.bin.001"),
        &joined,
    );
    assert!(matches!(report.sha256, Check::Unusable(_)));
}

#[test]
fn existing_parts_follow_the_conflict_policy() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    fs::write(&source, content(250)).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("f.bin.002"), b"old").unwrap();

    // Skip: nothing is written, the job reports what it skipped.
    let outcome = split(&manager(ConflictPolicy::Skip), &source, &out, 100, true);
    assert!(matches!(&outcome, Outcome::Partial { skipped, .. } if skipped.len() == 1));
    assert!(!out.join("f.bin.001").exists());
    assert_eq!(fs::read(out.join("f.bin.002")).unwrap(), b"old");

    // Overwrite replaces it.
    let outcome = split(
        &manager(ConflictPolicy::Overwrite),
        &source,
        &out,
        100,
        true,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(out.join("f.bin.002")).unwrap().len(), 100);

    // An existing .crc file can be skipped on its own.
    fs::write(out.join("f.bin.crc"), "size=1").unwrap();
    fs::remove_file(out.join("f.bin.001")).unwrap();
    fs::remove_file(out.join("f.bin.002")).unwrap();
    fs::remove_file(out.join("f.bin.003")).unwrap();
    fs::remove_file(out.join("f.bin.sha256")).unwrap();
    let outcome = split(&manager(ConflictPolicy::Skip), &source, &out, 100, true);
    assert!(matches!(&outcome, Outcome::Partial { skipped, .. } if skipped.len() == 1));
    assert!(out.join("f.bin.003").exists());
    assert_eq!(fs::read_to_string(out.join("f.bin.crc")).unwrap(), "size=1");
}

#[test]
fn a_cancelled_split_removes_its_parts() {
    struct Cancelling(SplitFile);
    impl Operation for Cancelling {
        fn kind(&self) -> JobKind {
            self.0.kind()
        }
        fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
            self.0.plan(ctx)
        }
        fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
            // Cancel as soon as the first part has been written.
            let cancel = ctx.cancel.clone();
            let watcher = std::thread::spawn({
                let target = match &self.0.target_dir {
                    Location::Local(path) => path.join("f.bin.001"),
                    _ => unreachable!(),
                };
                move || {
                    let deadline = std::time::Instant::now() + Duration::from_secs(60);
                    while std::time::Instant::now() < deadline {
                        if target.exists() {
                            cancel.cancel();
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    cancel.cancel();
                }
            });
            let outcome = self.0.run(ctx);
            watcher.join().unwrap();
            outcome
        }
    }
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    fs::write(&source, content(3_000_000)).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let operation = Cancelling(SplitFile::new(
        Location::local(&source),
        Location::local(&out),
        1000,
        true,
    ));
    let outcome = run(&manager(ConflictPolicy::Ask), operation);
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "no partial parts");
}

#[test]
fn a_cancelled_join_removes_the_partial_file() {
    let dir = tempdir().unwrap();
    for number in 1..=3 {
        fs::write(
            dir.path().join(format!("a.{number:03}")),
            content(2_000_000),
        )
        .unwrap();
    }
    let joined = dir.path().join("joined");
    let (operation, _) = JoinFiles::new(
        (1..=3)
            .map(|number| Location::local(dir.path().join(format!("a.{number:03}"))))
            .collect(),
        Location::local(&joined),
        None,
        None,
        "a".into(),
    );
    let manager = manager(ConflictPolicy::Ask);
    // Cancel once the output has data. It is written under a temporary name.
    let written = || {
        fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with("a."))
            .map(|entry| {
                let path = entry.path();
                let size = fs::metadata(&path).map_or(0, |meta| meta.len());
                (path, size)
            })
            .collect::<Vec<_>>()
    };
    let id_events = manager.subscribe();
    let id = manager.submit(operation);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if written().iter().any(|(_, size)| *size > 0) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    manager.cancel(id);
    let outcome = loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = id_events.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            break outcome;
        }
    };
    // The cancel may arrive when the file already has its name, before or after
    // the job reports its end; then the file must be complete. Otherwise
    // nothing may be left.
    let complete = vec![(joined, 6_000_000)];
    match outcome {
        Outcome::Cancelled => {
            let left = written();
            assert!(left.is_empty() || left == complete, "{left:?}");
        }
        Outcome::Ok => assert_eq!(written(), complete),
        other => panic!("{other:?}"),
    }
}

#[test]
fn join_conflict_with_an_existing_target() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.001"), b"new").unwrap();
    let joined = dir.path().join("a");
    fs::write(&joined, b"old").unwrap();
    let set = set_of(dir.path(), "a.001");
    let (outcome, _) = join(&manager(ConflictPolicy::Skip), dir.path(), &set, &joined);
    assert!(matches!(outcome, Outcome::Partial { .. }));
    assert_eq!(fs::read(&joined).unwrap(), b"old");
    let (outcome, _) = join(
        &manager(ConflictPolicy::Overwrite),
        dir.path(),
        &set,
        &joined,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(&joined).unwrap(), b"new");
    let (outcome, report) = join(
        &manager(ConflictPolicy::AutoRename),
        dir.path(),
        &set,
        &joined,
    );
    assert_eq!(outcome, Outcome::Ok);
    let renamed = report.target.unwrap();
    assert_ne!(renamed, Location::local(&joined));
}

#[test]
fn splitting_a_folder_or_with_a_zero_part_size_fails() {
    let dir = tempdir().unwrap();
    let manager = manager(ConflictPolicy::Ask);
    let outcome = split(&manager, dir.path(), dir.path(), 10, false);
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    let file = dir.path().join("f");
    fs::write(&file, b"x").unwrap();
    let outcome = split(&manager, &file, dir.path(), 0, false);
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
}

/// Cancel or a part that cannot be read must not cost the file that was to be
/// replaced.
#[cfg(unix)]
#[test]
fn join_that_fails_keeps_the_file_it_was_to_replace() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.001"), b"new").unwrap();
    fs::write(dir.path().join("a.002"), b"more").unwrap();
    let joined = dir.path().join("a");
    fs::write(&joined, b"old").unwrap();
    let set = set_of(dir.path(), "a.001");
    let unreadable = dir.path().join("a.002");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o0)).unwrap();
    let (outcome, _) = join(
        &manager(ConflictPolicy::Overwrite),
        dir.path(),
        &set,
        &joined,
    );
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(fs::read(&joined).unwrap(), b"old");
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        3,
        "a partial file was left"
    );
}

/// The joined file is as private as the one it replaces.
#[cfg(unix)]
#[test]
fn join_keeps_the_permissions_of_the_file_it_replaces() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.001"), b"new").unwrap();
    fs::write(dir.path().join("a.002"), b"more").unwrap();
    let joined = dir.path().join("a");
    fs::write(&joined, b"old").unwrap();
    fs::set_permissions(&joined, fs::Permissions::from_mode(0o600)).unwrap();
    let set = set_of(dir.path(), "a.001");
    let (outcome, _) = join(
        &manager(ConflictPolicy::Overwrite),
        dir.path(),
        &set,
        &joined,
    );
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(fs::read(&joined).unwrap(), b"newmore");
    let mode = fs::metadata(&joined).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// A set whose parts do not give the original back replaces nothing.
#[test]
fn a_damaged_set_leaves_the_file_it_was_to_replace() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.001"), b"new").unwrap();
    fs::write(dir.path().join("a.crc"), "size=3\ncrc32=00000000").unwrap();
    let joined = dir.path().join("a");
    fs::write(&joined, b"good").unwrap();
    let set = set_of(dir.path(), "a.001");
    let (outcome, report) = join(
        &manager(ConflictPolicy::Overwrite),
        dir.path(),
        &set,
        &joined,
    );
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(fs::read(&joined).unwrap(), b"good");
    let aside = dir.path().join("a (1)");
    assert_eq!(fs::read(&aside).unwrap(), b"new");
    assert_eq!(report.target, Some(Location::local(&aside)));
    assert_eq!(report.kept, Some(Location::local(&joined)));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
}

/// The question of Combine names the size of the joined file, and "Overwrite
/// if newer" keeps a newer file.
#[test]
fn join_asks_with_the_joined_size_and_keeps_a_newer_file() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.001"), b"new").unwrap();
    fs::write(dir.path().join("a.002"), b"more").unwrap();
    let joined = dir.path().join("a");
    fs::write(&joined, b"old").unwrap();
    let newer = std::time::SystemTime::now() + Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&joined)
        .unwrap()
        .set_modified(newer)
        .unwrap();
    let set = set_of(dir.path(), "a.001");
    let location = |name: &str| Location::local(dir.path().join(name));
    let (operation, _) = JoinFiles::new(
        set.parts.iter().map(|name| location(name)).collect(),
        Location::local(&joined),
        None,
        None,
        "a".into(),
    );
    let manager = manager(ConflictPolicy::Ask);
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question: crate::jobs::JobQuestion::Conflict { src_meta, .. },
                reply,
                ..
            } => {
                assert!(src_meta.unwrap().starts_with("7 bytes"));
                reply.send(Answer::OverwriteOlder).unwrap();
            }
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => break outcome,
            _ => {}
        }
    };
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(fs::read(&joined).unwrap(), b"old");
}

/// A split that fails over an older set costs none of its parts: the ones it
/// has replaced are complete and stay.
#[cfg(unix)]
#[test]
fn a_failed_split_keeps_the_parts_of_the_older_set() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    let data = content(250);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("f.bin.001"), b"old").unwrap();
    fs::set_permissions(out.join("f.bin.001"), fs::Permissions::from_mode(0o600)).unwrap();
    // The second part cannot be written.
    fs::create_dir(out.join("f.bin.002")).unwrap();
    fs::write(out.join("f.bin.003"), b"old").unwrap();
    let outcome = split(
        &manager(ConflictPolicy::Overwrite),
        &source,
        &out,
        100,
        false,
    );
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(fs::read(out.join("f.bin.001")).unwrap(), data[..100]);
    let mode = fs::metadata(out.join("f.bin.001"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(fs::read(out.join("f.bin.003")).unwrap(), b"old");
    assert_eq!(
        fs::read_dir(&out).unwrap().count(),
        3,
        "a temporary was left"
    );
}

/// Cancel in the middle of a part leaves the older part of that name.
#[test]
fn a_cancelled_split_keeps_the_part_it_was_writing_over() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    fs::write(&source, content(20_000_000)).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let old = out.join("f.bin.001");
    fs::write(&old, b"old").unwrap();
    let manager = manager(ConflictPolicy::Overwrite);
    let events = manager.subscribe();
    let id = manager.submit(SplitFile::new(
        Location::local(&source),
        Location::local(&out),
        100_000_000,
        false,
    ));
    // Cancel once the new part has data, whether beside the old one or in it.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        let started = fs::read_dir(&out).unwrap().count() > 1
            || old.metadata().is_ok_and(|meta| meta.len() != 3);
        if started {
            break;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
    manager.cancel(id);
    let outcome = loop {
        if let Ok(JobEvent::State {
            id: event,
            state: JobState::Finished(outcome),
        }) = events.recv_timeout(Duration::from_secs(60))
            && event == id
        {
            break outcome;
        }
    };
    // On a fast machine the job may finish before the cancel arrives.
    match outcome {
        // On a loaded machine the cancel may also arrive after the new part
        // took the old one's place: then it is complete and stays.
        Outcome::Cancelled => {
            let left = fs::read(&old).unwrap();
            assert!(
                left == b"old" || left == content(20_000_000),
                "half a part: {} bytes",
                left.len()
            );
            assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        }
        Outcome::Ok => assert_eq!(fs::metadata(&old).unwrap().len(), 20_000_000),
        other => panic!("{other:?}"),
    }
}

/// Parts an earlier, longer split left behind are named, never removed: only
/// the run that follows on the new parts, and only files of the same name.
#[test]
fn a_shorter_split_reports_the_parts_left_by_a_longer_one() {
    let folder = tempdir().unwrap();
    let source = folder.path().join("x");
    fs::write(&source, content(25)).unwrap();
    let target = folder.path().join("out");
    fs::create_dir(&target).unwrap();
    for name in [
        "x.001", "x.002", "x.003", "x.004", "x.006", "x.2024", "y.003",
    ] {
        fs::write(target.join(name), "old").unwrap();
    }
    let run_split = |size| {
        let operation = SplitFile::new(
            Location::local(&source),
            Location::local(&target),
            size,
            false,
        );
        let report = operation.report();
        assert_eq!(
            run(&manager(ConflictPolicy::Overwrite), operation),
            Outcome::Ok
        );
        report.lock().unwrap().stale.clone()
    };
    let left = |names: &[&str]| -> Vec<Location> {
        names
            .iter()
            .map(|name| Location::local(target.join(name)))
            .collect()
    };
    assert_eq!(run_split(20), left(&["x.003", "x.004"]));
    // Nothing is removed by the job.
    assert!(target.join("x.003").exists() && target.join("x.004").exists());
    // As many parts as there are: nothing is stale. A folder is not a part.
    assert_eq!(run_split(7), Vec::<Location>::new());
    fs::create_dir(target.join("x.005")).unwrap();
    assert_eq!(run_split(7), Vec::<Location>::new());
}

#[cfg(unix)]
fn mode_of(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// What is made from a private file is as private, never a program, and so is
/// what is made through a link to it.
#[cfg(unix)]
#[test]
fn parts_and_joined_files_get_no_more_rights_than_their_sources() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("f.bin");
    fs::write(&source, content(250)).unwrap();
    set_mode(&source, 0o700);
    let link = dir.path().join("l.bin");
    std::os::unix::fs::symlink(&source, &link).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    for source in [&source, &link] {
        let outcome = split(&manager(ConflictPolicy::Ask), source, &out, 100, true);
        assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    }
    for entry in fs::read_dir(&out).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(mode_of(&path), 0o600, "{}", path.display());
    }

    // One private part is enough, also over a file that everyone could read.
    for part in ["f.bin.001", "f.bin.002", "f.bin.003"] {
        set_mode(&out.join(part), 0o644);
    }
    set_mode(&out.join("f.bin.002"), 0o600);
    let set = set_of(&out, "f.bin.001");
    let fresh = dir.path().join("fresh");
    let replaced = dir.path().join("replaced");
    fs::write(&replaced, b"old").unwrap();
    set_mode(&replaced, 0o755);
    for joined in [&fresh, &replaced] {
        let (outcome, _) = join(&manager(ConflictPolicy::Overwrite), &out, &set, joined);
        assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
        assert_eq!(mode_of(joined), 0o600, "{}", joined.display());
    }
}

/// The file under its temporary name is private before the first byte is in it.
#[cfg(target_os = "linux")]
#[test]
fn a_part_is_private_while_it_is_written() {
    use crate::fileops::fault;

    for replaced in [None, Some(0o600)] {
        let dir = tempdir().unwrap();
        let source = dir.path().join("f.bin");
        fs::write(&source, content(50)).unwrap();
        // Private by itself, or by what it replaces.
        set_mode(&source, if replaced.is_some() { 0o644 } else { 0o600 });
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        if let Some(mode) = replaced {
            fs::write(out.join("f.bin.001"), b"old").unwrap();
            set_mode(&out.join("f.bin.001"), mode);
        }
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let noted = seen.clone();
        let _rule = fault::arm(
            &out,
            fault::Point::Write,
            1,
            fault::Action::Call(Arc::new(move |path| {
                noted.lock().unwrap().push(mode_of(path));
            })),
        );
        let outcome = split(
            &manager(ConflictPolicy::Overwrite),
            &source,
            &out,
            100,
            false,
        );
        assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
        assert_eq!(*seen.lock().unwrap(), [0o600], "replaced: {replaced:?}");
    }
}
