//! The count of names changed on the way out of an archive, for the job's
//! final notice.

use std::io::Write;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use super::Unpack;
use crate::jobs::{JobEvent, JobManager, JobState};
use crate::{ConflictPolicy, Outcome};

fn finished(events: &Receiver<JobEvent>) -> (u64, Outcome) {
    let mut renamed = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            JobEvent::Progress { progress, .. } => renamed = progress.renamed,
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return (renamed, outcome),
            _ => {}
        }
    }
}

/// How many names an unpack of a ZIP with `members` says it changed.
fn changed(members: &[&str]) -> u64 {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("a.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    for member in members {
        zip.start_file(*member, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
    }
    zip.finish().unwrap();
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let mut unpack = Unpack::new(archive, root.path().join("out"));
    unpack.conflict_policy = ConflictPolicy::Overwrite;
    manager.submit(unpack);
    let (renamed, outcome) = finished(&events);
    assert_eq!(outcome, Outcome::Ok);
    renamed
}

#[test]
fn a_folder_unpacked_under_another_name_counts_once() {
    // A file has the folder's name, so the folder gets another one.
    assert_eq!(changed(&["a", "a/x", "a/y", "b"]), 1);
}

#[test]
fn names_kept_as_stored_are_not_counted() {
    assert_eq!(changed(&["a", "./b", "c/d"]), 0);
}

#[cfg(windows)]
#[test]
fn every_name_windows_does_not_allow_is_counted() {
    assert_eq!(changed(&["a:b", "what?/x", "what?/y*", "plain"]), 3);
}

/// What 7-Zip for Windows lists of an archive with these members.
fn listed_on_windows(
    members: &[(&str, &str)],
) -> Result<Vec<super::external::ExternalEntry>, crate::VfsError> {
    let mut listing = b"----------\n".to_vec();
    for (name, more) in members {
        writeln!(listing, "Path = {name}\nSize = 1\n{more}").unwrap();
    }
    super::external::parse_external_listing_for(
        &listing[..],
        std::path::Path::new("a.7z"),
        std::path::Path::new("list.txt"),
        &crate::CancelToken::default(),
        true,
    )
}

#[test]
fn an_archive_with_names_windows_does_not_allow_is_not_left_to_the_tool() {
    let archive = std::path::Path::new("a.7z");
    let may_write = |members: &[(&str, &str)]| {
        super::external::tool_may_write(&listed_on_windows(members).unwrap(), archive)
    };
    assert!(may_write(&[("plain", ""), ("d\\e", "")]).unwrap());
    for name in ["con", "dot.", "space ", "a:b", "d\\nul.txt", "aux\\x"] {
        assert!(!may_write(&[("plain", ""), (name, "")]).unwrap(), "{name}");
    }
    // The browser reads no archive with links.
    for link in ["Symbolic Link = plain\n", "Hard Link = plain\n"] {
        assert!(may_write(&[("plain", ""), ("con", ""), ("l", link)]).is_err());
        assert!(may_write(&[("plain", ""), ("l", link)]).unwrap());
    }
}

#[test]
fn an_unsafe_name_refuses_the_archive_also_next_to_one_that_is_changed() {
    for name in ["..\\x", "a\\..\\..\\x", "C:\\x", "\\x", "\\\\server\\x"] {
        for members in [[("con", ""), (name, "")], [(name, ""), ("con", "")]] {
            let error = listed_on_windows(&members).unwrap_err();
            assert!(
                matches!(error, crate::VfsError::InvalidArchive { .. }),
                "{name}"
            );
        }
    }
}

/// Changed names may meet each other or a member that has the name already: the
/// browser keeps them apart. Two members of one name stay refused.
#[test]
fn only_names_that_meet_as_stored_are_duplicates() {
    let check = |members: &[(&str, &str)]| {
        super::external::check_external_entries(
            std::path::Path::new("a.7z"),
            &listed_on_windows(members).unwrap(),
            100,
            super::limits::Limits::DEFAULT,
        )
    };
    assert!(check(&[("con", ""), ("con_", "")]).is_ok());
    assert!(check(&[("con", ""), ("x", ""), ("x", "")]).is_err());
}

/// `a:b`, `con`, `dot.` and `fine.txt` in one solid block, made on Linux.
#[cfg(windows)]
const REFUSED_NAMES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../lcmd-formats/tests/fixtures/7z/refused-names.7z"
));

#[cfg(windows)]
#[test]
fn a_7z_with_names_windows_does_not_allow_is_unpacked_under_others() {
    use crate::vfs::archive::tool::ToolKind;

    let tools = crate::vfs::rar::detect_tools(None);
    if !tools.iter().any(|tool| tool.kind == ToolKind::SevenZip) {
        eprintln!("skipped: 7-Zip is not installed");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("a.7z");
    std::fs::write(&archive, REFUSED_NAMES).unwrap();
    let out = root.path().join("out");
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let mut unpack = Unpack::new(archive.clone(), out.clone());
    unpack.conflict_policy = ConflictPolicy::Overwrite;
    manager.submit(unpack);
    assert_eq!(finished(&events), (3, Outcome::Ok));
    let mut names: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    // The last character of the second is not a dot, which Windows would drop.
    assert_eq!(names, ["a\u{FF1A}b", "con_", "dot\u{FF0E}", "fine.txt"]);
    assert_eq!(std::fs::read(out.join("a\u{FF1A}b")).unwrap(), b"one\n");
    // A test writes nothing, so the tool may do it.
    manager.submit(super::TestArchive::new(archive));
    assert_eq!(finished(&events).1, Outcome::Ok);
}
