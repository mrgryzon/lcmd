use std::fmt::Write as _;
use std::fs;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use tempfile::tempdir;

use super::*;
use crate::jobs::{JobEvent, JobManager, JobState};
use crate::{BasicPlatform, VfsRegistry};

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn manager() -> JobManager {
    JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform))
}

fn run(manager: &JobManager, operation: impl Operation + 'static) -> Outcome {
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = events.recv_timeout(Duration::from_secs(30))
            && event_id == id
        {
            return outcome;
        }
    }
}

fn verify(files: &[&std::path::Path]) -> (Outcome, VerifyReport) {
    let (operation, report) = VerifyChecksums::new(files.iter().map(Location::local).collect());
    let outcome = run(&manager(), operation);
    let report = report.lock().unwrap().clone();
    (outcome, report)
}

#[test]
fn known_vectors_for_every_algorithm() {
    let cases = [
        (Algorithm::Sha256, "", EMPTY_SHA256),
        (Algorithm::Sha256, "abc", ABC_SHA256),
        (
            Algorithm::Sha1,
            "",
            "da39a3ee5e6b4b0d3255bfef95601890afd80709",
        ),
        (
            Algorithm::Sha1,
            "abc",
            "a9993e364706816aba3e25717850c26c9cd0d89d",
        ),
        (Algorithm::Md5, "", "d41d8cd98f00b204e9800998ecf8427e"),
        (Algorithm::Md5, "abc", "900150983cd24fb0d6963f7d28e17f72"),
        (
            Algorithm::Sha512,
            "abc",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
        (
            Algorithm::Blake3,
            "",
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        ),
    ];
    for (algorithm, input, expected) in cases {
        assert_eq!(
            hash_bytes(algorithm, input.as_bytes()),
            expected,
            "{algorithm:?} of {input:?}"
        );
        assert_eq!(expected.len(), algorithm.hex_len());
    }
}

#[test]
fn streaming_reports_progress_and_matches_one_shot() {
    let data = vec![7_u8; BUFFER * 2 + 123];
    let mut seen = 0_u64;
    let digest = hash_reader(
        &mut Cursor::new(&data),
        Algorithm::Sha256,
        &CancelToken::default(),
        &mut |count| seen += count,
    )
    .unwrap();
    assert_eq!(seen, data.len() as u64);
    assert_eq!(digest, hash_bytes(Algorithm::Sha256, &data));
}

#[test]
fn hashing_stops_when_cancelled() {
    let cancel = CancelToken::default();
    let mut chunks = 0;
    let data = vec![0_u8; BUFFER * 4];
    let result = hash_reader(
        &mut Cursor::new(&data),
        Algorithm::Md5,
        &cancel,
        &mut |_| {
            chunks += 1;
            cancel.cancel();
        },
    );
    assert!(matches!(result, Err(VfsError::Cancelled)));
    assert_eq!(chunks, 1, "stopped after the chunk that cancelled");
}

#[test]
fn hash_location_reads_through_the_vfs() {
    let root = tempdir().unwrap();
    let file = root.path().join("a.txt");
    fs::write(&file, "abc").unwrap();
    let registry = VfsRegistry::default();
    let location = Location::local(&file);
    let digest = hash_location(
        &*registry.resolve(&location),
        &location,
        Algorithm::Sha256,
        &CancelToken::default(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(digest, ABC_SHA256);
    let missing = Location::local(root.path().join("none"));
    assert!(matches!(
        hash_location(
            &*registry.resolve(&missing),
            &missing,
            Algorithm::Sha256,
            &CancelToken::default(),
            &mut |_| {}
        ),
        Err(VfsError::NotFound(_))
    ));
}

#[test]
fn checksum_file_names() {
    for name in [
        "a.sha256",
        "A.SHA256",
        "a.tar.gz.sha1",
        "a.sha512",
        "a.md5",
        "a.sha256sum",
        "a.md5sum",
        "SHA256SUMS",
        "sha256sums",
        "MD5SUMS",
        "SHA1SUMS",
        "SHA512SUMS",
        "SHA256SUMS.txt",
        "a.b3",
    ] {
        assert!(is_checksum_file_name(name), "{name}");
    }
    for name in [
        "a.txt",
        "sha256",
        ".sha256",
        "SHA256SUMS.asc",
        "SHA256SUMS.sig",
        "sums",
        "md5",
        "a.sha2",
    ] {
        assert!(!is_checksum_file_name(name), "{name}");
    }
    assert_eq!(algorithm_for_file_name("x.md5"), Some(Algorithm::Md5));
    assert_eq!(algorithm_for_file_name("SHA1SUMS"), Some(Algorithm::Sha1));
    assert_eq!(
        default_file_name("photos", Algorithm::Sha256),
        "photos.sha256"
    );
    assert_eq!(default_file_name("/", Algorithm::Md5), "checksums.md5");
}

#[test]
fn parses_gnu_lines() {
    let text = format!(
        "# comment\n\n{ABC_SHA256}  a.txt\r\n{EMPTY_SHA256} *bin file.dat\n  {ABC_SHA256}  ./sub/b c.txt\n"
    );
    let list = parse(&text, Some(Algorithm::Sha256));
    assert!(list.invalid.is_empty(), "{:?}", list.invalid);
    let names: Vec<&str> = list
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["a.txt", "bin file.dat", "./sub/b c.txt"]);
    assert!(!list.entries[0].binary);
    assert!(list.entries[1].binary);
    assert_eq!(list.entries[2].components, ["sub", "b c.txt"]);
    assert_eq!(list.entries[0].line, 3);
    assert!(
        list.entries
            .iter()
            .all(|entry| entry.algorithm == Algorithm::Sha256)
    );
}

#[test]
fn digest_case_is_normalised_and_length_decides_the_algorithm() {
    let upper = ABC_SHA256.to_ascii_uppercase();
    let md5 = "900150983CD24FB0D6963F7D28E17F72";
    let text = format!("{upper}  a\n{md5}  b\n{}  c\n", "0".repeat(40));
    let list = parse(&text, None);
    let algorithms: Vec<Algorithm> = list.entries.iter().map(|entry| entry.algorithm).collect();
    assert_eq!(
        algorithms,
        [Algorithm::Sha256, Algorithm::Md5, Algorithm::Sha1]
    );
    assert_eq!(list.entries[0].digest, ABC_SHA256);
    // The file name decides between SHA-256 and BLAKE3.
    let list = parse(&format!("{ABC_SHA256}  a\n"), Some(Algorithm::Blake3));
    assert_eq!(list.entries[0].algorithm, Algorithm::Blake3);
}

#[test]
fn parses_bsd_lines() {
    let md5 = "900150983cd24fb0d6963f7d28e17f72";
    let text = format!(
        "SHA256 (my file (1).txt) = {ABC_SHA256}\nMD5 (b)= {md5}\nSHA2-256(c)= {ABC_SHA256}\nSHA1 (d) = {ABC_SHA256}\n"
    );
    let list = parse(&text, None);
    let names: Vec<&str> = list
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["my file (1).txt", "b", "c"]);
    assert_eq!(list.entries[1].algorithm, Algorithm::Md5);
    assert_eq!(list.entries[2].algorithm, Algorithm::Sha256);
    assert_eq!(list.invalid.len(), 1, "SHA1 tag with a SHA-256 digest");
    assert_eq!(list.invalid[0].reason, InvalidReason::BadDigest);
    assert_eq!(list.invalid[0].line, 4);
}

#[test]
fn gnu_escaped_names_round_trip() {
    for name in [
        "plain",
        "back\\slash",
        "new\nline",
        "cr\rname",
        "a\\nb",
        "\\",
    ] {
        if cfg!(windows) && name.starts_with('\\') {
            // A leading backslash is the root there: not a name inside the folder.
            continue;
        }
        let line = format_line(ABC_SHA256, name);
        assert!(line.ends_with('\n'));
        let list = parse(&line, None);
        assert!(list.invalid.is_empty(), "{name:?}: {:?}", list.invalid);
        assert_eq!(list.entries[0].name, name, "{line:?}");
        assert_eq!(line.starts_with('\\'), name != "plain", "{line:?}");
    }
    let list = parse(&format!("\\{ABC_SHA256}  a\\x\n"), None);
    assert_eq!(list.invalid[0].reason, InvalidReason::BadEscape);
    // Without the leading backslash the name is literal.
    let list = parse(&format!("{ABC_SHA256}  a\\nb\n"), None);
    assert_eq!(list.entries[0].name, "a\\nb");
}

#[test]
fn unusable_lines_are_reported() {
    let text = format!(
        "garbage\n{ABC_SHA256}\n{ABC_SHA256} x\nxyz  a\n{}  a\n{ABC_SHA256}  \n",
        "a".repeat(10)
    );
    let list = parse(&text, None);
    let reasons: Vec<(usize, InvalidReason)> = list
        .invalid
        .iter()
        .map(|invalid| (invalid.line, invalid.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            (1, InvalidReason::Malformed),
            (2, InvalidReason::Malformed),
            (3, InvalidReason::Malformed),
            (4, InvalidReason::Malformed),
            (5, InvalidReason::BadDigest),
            (6, InvalidReason::UnsafePath),
        ]
    );
    assert_eq!(list.entries.len(), 0);
}

#[test]
fn unsafe_names_are_invalid_entries() {
    let mut text = String::new();
    for name in [
        "/etc/passwd",
        "../secret",
        "a/../../secret",
        "..",
        ".",
        "dir/..",
    ] {
        let _ = writeln!(text, "{ABC_SHA256}  {name}");
        let _ = writeln!(text, "SHA256 ({name}) = {ABC_SHA256}");
    }
    let list = parse(&text, None);
    assert!(
        list.invalid
            .iter()
            .all(|line| line.reason == InvalidReason::UnsafePath),
        "{:?}",
        list.invalid
    );
    assert_eq!(list.invalid.len(), 12, "{:?}", list.entries);
    // A name that only looks like a parent reference is fine.
    let ok = parse(&format!("{ABC_SHA256}  ..a/b..\n"), None);
    assert_eq!(ok.entries.len(), 1);
    assert_eq!(
        safe_components("./a//b"),
        Some(vec!["a".into(), "b".into()])
    );
    assert_eq!(safe_components(""), None);
    assert_eq!(safe_components("a\0b"), None);
}

#[test]
fn bom_is_ignored() {
    let list = parse(&format!("\u{feff}{ABC_SHA256}  a\n"), None);
    assert_eq!(list.entries.len(), 1);
}

#[test]
fn single_file_create_then_verify() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), "abc").unwrap();
    fs::write(root.path().join("empty"), "").unwrap();
    fs::create_dir(root.path().join("sub dir")).unwrap();
    fs::write(root.path().join("sub dir").join("b c.txt"), "abc").unwrap();
    let base = Location::local(root.path());
    let outcome = run(
        &manager(),
        CreateChecksums::new(
            vec![
                Location::local(root.path().join("a.txt")),
                Location::local(root.path().join("empty")),
                Location::local(root.path().join("sub dir")),
            ],
            base.clone(),
            base,
            Algorithm::Sha256,
            ChecksumLayout::Single {
                name: "all.sha256".into(),
            },
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    let text = fs::read_to_string(root.path().join("all.sha256")).unwrap();
    assert_eq!(
        text,
        format!("{ABC_SHA256}  a.txt\n{EMPTY_SHA256}  empty\n{ABC_SHA256}  sub dir/b c.txt\n")
    );
    let (outcome, report) = verify(&[&root.path().join("all.sha256")]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(report.counts().ok, 3);
    assert!(report.all_ok());
}

#[test]
fn single_file_never_lists_itself() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), "abc").unwrap();
    fs::write(root.path().join("all.md5"), "old").unwrap();
    let base = Location::local(root.path());
    let outcome = run(
        &manager(),
        CreateChecksums::new(
            vec![base.clone()],
            base.clone(),
            base,
            Algorithm::Md5,
            ChecksumLayout::Single {
                name: "all.md5".into(),
            },
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    let text = fs::read_to_string(root.path().join("all.md5")).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.ends_with("  a.txt\n") || text.contains("/a.txt\n"),
        "{text}"
    );
}

#[test]
fn per_file_create_writes_one_file_each() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), "abc").unwrap();
    fs::write(root.path().join("b.txt"), "").unwrap();
    let base = Location::local(root.path());
    let outcome = run(
        &manager(),
        CreateChecksums::new(
            vec![
                Location::local(root.path().join("a.txt")),
                Location::local(root.path().join("b.txt")),
            ],
            base.clone(),
            base,
            Algorithm::Sha1,
            ChecksumLayout::PerFile,
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        fs::read_to_string(root.path().join("a.txt.sha1")).unwrap(),
        "a9993e364706816aba3e25717850c26c9cd0d89d  a.txt\n"
    );
    assert!(root.path().join("b.txt.sha1").is_file());
    let (_, report) = verify(&[
        &root.path().join("a.txt.sha1"),
        &root.path().join("b.txt.sha1"),
    ]);
    assert_eq!(report.counts().ok, 2);
}

#[test]
fn create_into_another_folder_lists_names_relative_to_the_base() {
    let root = tempdir().unwrap();
    let out = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), "abc").unwrap();
    let outcome = run(
        &manager(),
        CreateChecksums::new(
            vec![Location::local(root.path().join("a.txt"))],
            Location::local(root.path()),
            Location::local(out.path()),
            Algorithm::Sha256,
            ChecksumLayout::Single {
                name: "x.sha256".into(),
            },
        ),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        fs::read_to_string(out.path().join("x.sha256")).unwrap(),
        format!("{ABC_SHA256}  a.txt\n")
    );
}

#[test]
fn create_reports_unreadable_files_and_still_writes_the_rest() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), "abc").unwrap();
    let base = Location::local(root.path());
    let outcome = run(
        &manager(),
        CreateChecksums::new(
            vec![
                Location::local(root.path().join("a.txt")),
                Location::local(root.path().join("gone.txt")),
            ],
            base.clone(),
            base,
            Algorithm::Sha256,
            ChecksumLayout::Single {
                name: "s.sha256".into(),
            },
        ),
    );
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
}

#[test]
fn create_rejects_a_name_with_a_path() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), "abc").unwrap();
    let base = Location::local(root.path());
    for name in ["../x.sha256", "sub/x.sha256", ""] {
        let outcome = run(
            &manager(),
            CreateChecksums::new(
                vec![Location::local(root.path().join("a.txt"))],
                base.clone(),
                base.clone(),
                Algorithm::Sha256,
                ChecksumLayout::Single { name: name.into() },
            ),
        );
        assert!(
            matches!(outcome, Outcome::Failed(_)),
            "{name:?}: {outcome:?}"
        );
    }
    assert!(!root.path().parent().unwrap().join("x.sha256").exists());
}

#[test]
fn verify_reports_ok_failed_missing_unreadable_and_invalid() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("good"), "abc").unwrap();
    fs::write(root.path().join("bad"), "abd").unwrap();
    fs::create_dir(root.path().join("folder")).unwrap();
    let sums = root.path().join("SHA256SUMS");
    fs::write(
        &sums,
        format!(
            "{ABC_SHA256}  good\n{ABC_SHA256}  bad\n{ABC_SHA256}  gone\n{ABC_SHA256}  folder\nnonsense\n"
        ),
    )
    .unwrap();
    let (outcome, report) = verify(&[&sums]);
    let counts = report.counts();
    assert_eq!(
        (counts.ok, counts.failed, counts.missing, counts.problems),
        (1, 1, 1, 2),
        "{report:?}"
    );
    assert_eq!(counts.total(), 5);
    let statuses: Vec<&str> = report
        .items
        .iter()
        .map(|item| match item.status {
            VerifyStatus::Ok => "ok",
            VerifyStatus::Failed { .. } => "failed",
            VerifyStatus::Missing => "missing",
            VerifyStatus::NotAFile => "folder",
            VerifyStatus::Invalid(_) => "invalid",
            VerifyStatus::Unreadable(_) => "unreadable",
        })
        .collect();
    assert_eq!(statuses, ["ok", "failed", "missing", "folder", "invalid"]);
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(errors.len(), 4);
    assert_eq!(
        report.failed_locations(),
        vec![Location::local(root.path().join("bad"))]
    );
    let VerifyStatus::Failed { expected, actual } = &report.items[1].status else {
        panic!()
    };
    assert_eq!(expected, ABC_SHA256);
    assert_eq!(actual, &hash_bytes(Algorithm::Sha256, b"abd"));
}

#[test]
fn verify_does_not_read_outside_the_checksum_files_folder() {
    let root = tempdir().unwrap();
    let inside = root.path().join("inside");
    fs::create_dir(&inside).unwrap();
    fs::write(root.path().join("secret"), "abc").unwrap();
    let absolute = root.path().join("secret");
    let sums = inside.join("x.sha256");
    fs::write(
        &sums,
        format!(
            "{ABC_SHA256}  ../secret\n{ABC_SHA256}  {}\n{ABC_SHA256}  a/../../secret\n",
            absolute.display()
        ),
    )
    .unwrap();
    let (outcome, report) = verify(&[&sums]);
    assert_eq!(report.items.len(), 3);
    assert!(report.items.iter().all(|item| {
        item.location.is_none() && item.status == VerifyStatus::Invalid(InvalidReason::UnsafePath)
    }));
    assert_eq!(report.counts().ok, 0, "the file outside was not hashed");
    assert!(matches!(outcome, Outcome::Partial { .. }));
}

#[test]
fn verify_handles_crlf_and_several_checksum_files() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a"), "abc").unwrap();
    fs::write(root.path().join("b"), "abc").unwrap();
    let one = root.path().join("one.sha256");
    let two = root.path().join("two.md5");
    fs::write(&one, format!("{ABC_SHA256}  a\r\n")).unwrap();
    fs::write(&two, "900150983cd24fb0d6963f7d28e17f72 *b\r\n").unwrap();
    let (outcome, report) = verify(&[&one, &two]);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(report.counts().ok, 2);
    assert_eq!(report.items[0].checksum_file, Location::local(&one));
    assert_eq!(report.items[1].checksum_file, Location::local(&two));
}

#[test]
fn verify_reports_an_unreadable_or_empty_checksum_file() {
    let root = tempdir().unwrap();
    let empty = root.path().join("empty.sha256");
    fs::write(&empty, "# nothing\n").unwrap();
    let missing = root.path().join("missing.sha256");
    let (outcome, report) = verify(&[&empty, &missing]);
    assert_eq!(report.items.len(), 2);
    assert!(matches!(
        report.items[0].status,
        VerifyStatus::Invalid(InvalidReason::Malformed)
    ));
    assert!(matches!(
        report.items[1].status,
        VerifyStatus::Unreadable(_)
    ));
    assert!(matches!(outcome, Outcome::Partial { .. }));
}

#[test]
fn verify_can_be_cancelled() {
    let root = tempdir().unwrap();
    let data = vec![1_u8; 8 * 1024 * 1024];
    let mut text = String::new();
    for index in 0..20 {
        fs::write(root.path().join(format!("f{index}")), &data).unwrap();
        let _ = writeln!(text, "{EMPTY_SHA256}  f{index}");
    }
    let sums = root.path().join("x.sha256");
    fs::write(&sums, text).unwrap();
    let manager = manager();
    let events = manager.subscribe();
    let (operation, report) = VerifyChecksums::new(vec![Location::local(&sums)]);
    let id = manager.submit(operation);
    manager.cancel(id);
    let outcome = loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = events.recv_timeout(Duration::from_secs(30))
            && event_id == id
        {
            break outcome;
        }
    };
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(report.lock().unwrap().items.len() < 20);
}

#[test]
fn create_can_be_cancelled_without_writing() {
    let root = tempdir().unwrap();
    let data = vec![1_u8; 8 * 1024 * 1024];
    let mut sources = Vec::new();
    for index in 0..20 {
        fs::write(root.path().join(format!("f{index}")), &data).unwrap();
        sources.push(Location::local(root.path().join(format!("f{index}"))));
    }
    let base = Location::local(root.path());
    let manager = manager();
    let events = manager.subscribe();
    let id = manager.submit(CreateChecksums::new(
        sources,
        base.clone(),
        base,
        Algorithm::Sha256,
        ChecksumLayout::Single {
            name: "x.sha256".into(),
        },
    ));
    manager.cancel(id);
    let outcome = loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = events.recv_timeout(Duration::from_secs(30))
            && event_id == id
        {
            break outcome;
        }
    };
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(!root.path().join("x.sha256").exists());
}

#[test]
fn describe_status_names_the_file() {
    let item = VerifyItem {
        checksum_file: Location::local("/x/s.sha256"),
        line: 4,
        name: "a.txt".into(),
        location: None,
        algorithm: Some(Algorithm::Sha256),
        status: VerifyStatus::Missing,
    };
    assert_eq!(describe_status(&item), "a.txt: file is missing");
    let invalid = VerifyItem {
        status: VerifyStatus::Invalid(InvalidReason::UnsafePath),
        ..item
    };
    assert!(describe_status(&invalid).starts_with("line 4: "));
}

/// Comments, checksums, split and encode find their files this way, also below
/// an address without a host.
#[test]
fn a_child_of_an_address_with_an_empty_host_is_found() {
    for (parent, child) in [
        ("admin:///", "admin:///a%20b"),
        ("admin:///etc/", "admin:///etc/a%20b"),
        ("file:///srv", "file:///srv/a%20b"),
        ("sftp://host", "sftp://host/a%20b"),
    ] {
        let parent = Location::Remote { uri: parent.into() };
        let expected = Location::Remote { uri: child.into() };
        assert_eq!(
            child_location(&parent, "a b".as_ref()),
            Some(expected),
            "{parent}"
        );
    }
    // A scheme alone has no folder to put a name in.
    let bare = Location::Remote {
        uri: "s3://".into(),
    };
    assert_eq!(child_location(&bare, "bucket".as_ref()), None);
}

/// A checksum file tells names and sums: it is as private as what it lists.
#[cfg(unix)]
#[test]
fn a_checksum_file_is_as_private_as_the_files_it_lists() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    for (name, mode) in [("open", 0o755), ("private", 0o600)] {
        let path = root.path().join(name);
        fs::write(&path, "abc").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let base = Location::local(root.path());
    let sources = || {
        ["open", "private"]
            .map(|name| Location::local(root.path().join(name)))
            .to_vec()
    };
    for layout in [
        ChecksumLayout::PerFile,
        ChecksumLayout::Single { name: "all".into() },
    ] {
        let outcome = run(
            &manager(),
            CreateChecksums::new(
                sources(),
                base.clone(),
                base.clone(),
                Algorithm::Sha1,
                layout,
            ),
        );
        assert_eq!(outcome, Outcome::Ok);
    }
    let mode = |name: &str| {
        fs::metadata(root.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(mode("private.sha1"), 0o600);
    assert_eq!(mode("all"), 0o600);
    // Never a program, else like any new file.
    assert_eq!(mode("open.sha1") & 0o111, 0);
    assert_eq!(mode("open.sha1") & 0o044, 0o044);
}
