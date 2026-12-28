use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tempfile::tempdir;

use super::*;

/// [`PARTIAL_BYTES`] as a length.
const PARTIAL_LEN: usize = 64 * 1024;
use crate::BasicPlatform;
use crate::jobs::{JobEvent, JobManager, JobState};

fn write(root: &Path, name: &str, content: &[u8]) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

use crate::test_util::hide;

fn search(options: &DuplicateOptions) -> DuplicateReport {
    find(
        options,
        &VfsRegistry::default(),
        &CancelToken::default(),
        &mut |_| {},
    )
    .unwrap()
}

fn options(root: &Path) -> DuplicateOptions {
    DuplicateOptions::new(vec![Location::local(root)])
}

/// The groups as sorted lists of paths relative to `root`.
fn names(report: &DuplicateReport, root: &Path) -> Vec<Vec<String>> {
    let mut groups: Vec<Vec<String>> = report
        .groups
        .iter()
        .map(|group| {
            let mut files: Vec<String> = group
                .files
                .iter()
                .map(|entry| {
                    let Location::Local(path) = &entry.location else {
                        panic!("local file expected");
                    };
                    // Forward slashes on every platform.
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .collect();
            files.sort();
            files
        })
        .collect();
    groups.sort();
    groups
}

fn strings(groups: &[&[&str]]) -> Vec<Vec<String>> {
    groups
        .iter()
        .map(|group| group.iter().map(|name| (*name).to_owned()).collect())
        .collect()
}

#[test]
fn grouping_cases() {
    struct Case {
        name: &'static str,
        files: &'static [(&'static str, &'static [u8])],
        expected: &'static [&'static [&'static str]],
    }
    let cases = [
        Case {
            name: "same size, different content",
            files: &[("a", b"aaaa"), ("b", b"bbbb")],
            expected: &[],
        },
        Case {
            name: "same content, different names and folders",
            files: &[
                ("a.txt", b"hello"),
                ("sub/b.dat", b"hello"),
                ("c", b"other"),
            ],
            expected: &[&["a.txt", "sub/b.dat"]],
        },
        Case {
            name: "two groups and a decoy",
            files: &[
                ("one/x", b"first"),
                ("two/x", b"first"),
                ("one/y", b"second!"),
                ("two/y2", b"second!"),
                ("three/y3", b"second!"),
                ("decoy", b"third"),
            ],
            expected: &[&["one/x", "two/x"], &["one/y", "three/y3", "two/y2"]],
        },
        Case {
            name: "empty files are never duplicates by default",
            files: &[("e1", b""), ("e2", b"")],
            expected: &[],
        },
        Case {
            name: "unique sizes are never compared",
            files: &[("a", b"1"), ("b", b"22"), ("c", b"333")],
            expected: &[],
        },
    ];
    for case in cases {
        let root = tempdir().unwrap();
        for (name, content) in case.files {
            write(root.path(), name, content);
        }
        let report = search(&options(root.path()));
        assert_eq!(
            names(&report, root.path()),
            strings(case.expected),
            "{}",
            case.name
        );
    }
}

#[test]
fn empty_files_group_when_the_minimum_is_zero() {
    let root = tempdir().unwrap();
    write(root.path(), "e1", b"");
    write(root.path(), "e2", b"");
    let mut options = options(root.path());
    options.min_size = 0;
    let report = search(&options);
    assert_eq!(names(&report, root.path()), strings(&[&["e1", "e2"]]));
}

#[test]
fn minimum_size_leaves_out_small_files() {
    let root = tempdir().unwrap();
    write(root.path(), "small1", b"abc");
    write(root.path(), "small2", b"abc");
    write(root.path(), "big1", b"abcdefgh");
    write(root.path(), "big2", b"abcdefgh");
    let mut options = options(root.path());
    options.min_size = 4;
    let report = search(&options);
    assert_eq!(names(&report, root.path()), strings(&[&["big1", "big2"]]));
}

#[test]
fn files_with_the_same_start_but_another_tail_are_not_duplicates() {
    let root = tempdir().unwrap();
    let first = vec![7_u8; PARTIAL_LEN + 1000];
    let mut second = first.clone();
    *second.last_mut().unwrap() = 8;
    write(root.path(), "a", &first);
    write(root.path(), "b", &second);
    // A real duplicate of "a" proves the full hash still groups equal files.
    write(root.path(), "c", &first);
    let report = search(&options(root.path()));
    assert_eq!(names(&report, root.path()), strings(&[&["a", "c"]]));
}

#[test]
fn a_difference_inside_the_partial_range_is_found_by_the_first_step() {
    let root = tempdir().unwrap();
    let mut first = vec![1_u8; 200];
    let second = first.clone();
    first[10] = 2;
    write(root.path(), "a", &first);
    write(root.path(), "b", &second);
    assert!(search(&options(root.path())).groups.is_empty());
}

#[cfg(unix)]
#[test]
fn hard_links_count_as_one_file() {
    let root = tempdir().unwrap();
    let original = write(root.path(), "original", b"content");
    fs::hard_link(&original, root.path().join("link-name")).unwrap();
    let report = search(&options(root.path()));
    assert!(report.groups.is_empty(), "two names of one inode");
    assert_eq!(report.hard_links, 1);

    write(root.path(), "copy", b"content");
    let report = search(&options(root.path()));
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].files.len(), 2, "the inode counts once");
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_never_followed_or_counted() {
    let root = tempdir().unwrap();
    let original = write(root.path(), "original", b"content");
    std::os::unix::fs::symlink(&original, root.path().join("link")).unwrap();
    let folder = root.path().join("folder");
    write(&folder, "inner", b"unique inner");
    std::os::unix::fs::symlink(&folder, root.path().join("folder-link")).unwrap();
    let report = search(&options(root.path()));
    assert!(report.groups.is_empty());
    assert_eq!(report.files_seen, 2, "the file and the file in the folder");
}

#[cfg(unix)]
#[test]
fn unreadable_files_and_folders_are_skipped_and_reported() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempdir().unwrap();
    write(root.path(), "a", b"same");
    write(root.path(), "b", b"same");
    let locked = write(root.path(), "locked", b"same");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let closed = root.path().join("closed");
    write(&closed, "inside", b"same");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let readable_as_root = fs::File::open(&locked).is_ok();
    let report = search(&options(root.path()));
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    if readable_as_root {
        // Root bypasses permissions: nothing to check (tests run as a normal user).
        return;
    }
    assert_eq!(names(&report, root.path()), strings(&[&["a", "b"]]));
    let mut skipped: Vec<String> = report
        .unreadable
        .iter()
        .map(|error| error.location.to_string())
        .collect();
    skipped.sort();
    assert_eq!(
        skipped,
        [closed.display().to_string(), locked.display().to_string()]
    );
}

#[test]
fn name_and_size_mode_reads_nothing_and_needs_both_to_match() {
    let root = tempdir().unwrap();
    write(root.path(), "one/report.txt", b"AAAA");
    write(root.path(), "two/report.txt", b"BBBB");
    write(root.path(), "three/report.txt", b"CCCCC");
    write(root.path(), "one/other.txt", b"AAAA");
    let mut options = options(root.path());
    options.criteria = Criteria::NameAndSize;
    let report = search(&options);
    assert_eq!(
        names(&report, root.path()),
        strings(&[&["one/report.txt", "two/report.txt"]])
    );
    // Content mode sees through the names.
    options.criteria = Criteria::SameContent;
    let report = search(&options);
    assert_eq!(
        names(&report, root.path()),
        strings(&[&["one/other.txt", "one/report.txt"]])
    );
}

#[test]
fn hidden_files_are_left_out_unless_asked_for() {
    let root = tempdir().unwrap();
    write(root.path(), "visible", b"same");
    hide(&write(root.path(), ".hidden", b"same"));
    write(root.path(), ".dir/inside", b"same");
    hide(&root.path().join(".dir"));
    write(root.path(), "copy", b"same");
    let mut options = options(root.path());
    let report = search(&options);
    assert_eq!(
        names(&report, root.path()),
        strings(&[&["copy", "visible"]])
    );
    options.include_hidden = true;
    let report = search(&options);
    assert_eq!(
        names(&report, root.path()),
        strings(&[&[".dir/inside", ".hidden", "copy", "visible"]])
    );
}

#[test]
fn overlapping_roots_list_each_file_once() {
    let root = tempdir().unwrap();
    write(root.path(), "sub/a", b"alone");
    let both = DuplicateOptions::new(vec![
        Location::local(root.path()),
        Location::local(root.path().join("sub")),
        Location::local(root.path()),
    ]);
    let report = search(&both);
    assert!(
        report.groups.is_empty(),
        "one file is not its own duplicate"
    );
    assert_eq!(report.files_seen, 1);
    // Two separate roots do find each other's copies.
    let other = tempdir().unwrap();
    write(other.path(), "copy", b"alone");
    let report = search(&DuplicateOptions::new(vec![
        Location::local(root.path().join("sub")),
        Location::local(other.path()),
    ]));
    assert_eq!(report.groups.len(), 1);
}

#[test]
fn a_file_given_as_a_root_is_compared_too() {
    let root = tempdir().unwrap();
    let a = write(root.path(), "a", b"same");
    write(root.path(), "folder/b", b"same");
    let report = search(&DuplicateOptions::new(vec![
        Location::local(&a),
        Location::local(root.path().join("folder")),
    ]));
    assert_eq!(report.groups.len(), 1);
}

#[test]
fn groups_are_ordered_by_the_space_they_waste() {
    let root = tempdir().unwrap();
    write(root.path(), "small1", b"ab");
    write(root.path(), "small2", b"ab");
    write(root.path(), "big1", &[9_u8; 1000]);
    write(root.path(), "big2", &[9_u8; 1000]);
    write(root.path(), "mid1", &[5_u8; 100]);
    write(root.path(), "mid2", &[5_u8; 100]);
    write(root.path(), "mid3", &[5_u8; 100]);
    let report = search(&options(root.path()));
    let wasted: Vec<u64> = report.groups.iter().map(DuplicateGroup::wasted).collect();
    assert_eq!(wasted, [1000, 200, 2]);
    assert_eq!(
        report.summary(),
        Summary {
            groups: 3,
            files: 7,
            wasted: 1202
        }
    );
    let entries = report.entries();
    let numbers: Vec<u64> = entries
        .iter()
        .map(|entry| group_of(entry).unwrap())
        .collect();
    assert_eq!(numbers, [1, 1, 2, 2, 2, 3, 3]);
    assert!(
        path_of(&entries[0]).unwrap().ends_with("big1"),
        "{:?}",
        path_of(&entries[0])
    );
}

#[test]
fn cancelling_while_hashing_stops_the_search() {
    let root = tempdir().unwrap();
    for index in 0..20 {
        write(root.path(), &format!("f{index}"), b"same content");
    }
    let cancel = CancelToken::default();
    let mut phases = Vec::new();
    let result = find(
        &options(root.path()),
        &VfsRegistry::default(),
        &cancel,
        &mut |progress| {
            phases.push(progress.phase);
            if progress.phase == Phase::Hashing {
                cancel.cancel();
            }
        },
    );
    assert!(matches!(result, Err(VfsError::Cancelled)));
    assert_eq!(phases.last(), Some(&Phase::Hashing));
}

#[test]
fn cancelling_while_listing_stops_the_search() {
    let root = tempdir().unwrap();
    write(root.path(), "a/x", b"1");
    let cancel = CancelToken::default();
    let result = find(
        &options(root.path()),
        &VfsRegistry::default(),
        &cancel,
        &mut |_| cancel.cancel(),
    );
    assert!(matches!(result, Err(VfsError::Cancelled)));
}

#[test]
fn progress_reports_both_phases_and_growing_totals() {
    let root = tempdir().unwrap();
    let big = vec![3_u8; PARTIAL_LEN * 2];
    write(root.path(), "a", &big);
    write(root.path(), "b", &big);
    write(root.path(), "unique", b"x");
    let mut seen: Vec<Progress> = Vec::new();
    find(
        &options(root.path()),
        &VfsRegistry::default(),
        &CancelToken::default(),
        &mut |progress| seen.push(progress.clone()),
    )
    .unwrap();
    assert_eq!(seen.first().unwrap().phase, Phase::Listing);
    let last = seen.last().unwrap();
    assert_eq!(last.phase, Phase::Hashing);
    assert_eq!(last.files_total, 4, "two partial and two full hashes");
    assert_eq!(last.files_done, 4);
    assert_eq!(
        last.bytes_total,
        2 * PARTIAL_BYTES + 2 * 2 * PARTIAL_BYTES,
        "the unique file is never read"
    );
    assert_eq!(last.bytes_done, last.bytes_total);
}

fn mark_entry(path: &str, group: u64, modified: u64) -> Arc<Entry> {
    let entry = Entry {
        name: Path::new(path).file_name().unwrap().to_owned(),
        location: Location::local(path),
        kind: EntryKind::File,
        size: Some(1),
        modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(modified)),
        created: None,
        attrs: crate::Attrs::default(),
        content_type: None,
        extra: crate::Properties::default(),
    };
    Arc::new(tagged(&entry, group))
}

fn marked_paths(entries: &[Arc<Entry>], keep: Keep) -> Vec<String> {
    let mut paths: Vec<String> = marks(entries, keep)
        .into_iter()
        .map(|key| key.location.to_string())
        .collect();
    paths.sort();
    paths
}

#[test]
fn mark_helpers_keep_one_file_per_group() {
    let entries = vec![
        mark_entry("/b/one", 1, 50),
        mark_entry("/a/one", 1, 10),
        mark_entry("/c/one", 1, 90),
        mark_entry("/x/two", 2, 5),
        mark_entry("/y/two", 2, 5),
    ];
    assert_eq!(
        marked_paths(&entries, Keep::First),
        ["/b/one", "/c/one", "/y/two"]
    );
    assert_eq!(
        marked_paths(&entries, Keep::Newest),
        ["/a/one", "/b/one", "/y/two"],
        "equal dates keep the first by path"
    );
    let mut without_group = entries.clone();
    without_group.push(Arc::new(Entry {
        extra: crate::Properties::default(),
        ..(*entries[0]).clone()
    }));
    assert_eq!(
        marks(&without_group, Keep::First).len(),
        3,
        "rows of no group are never marked"
    );
}

#[test]
fn sort_keeps_groups_together_in_path_order() {
    let mut entries = vec![
        mark_entry("/z", 2, 0),
        mark_entry("/b", 1, 0),
        mark_entry("/a", 1, 0),
    ];
    sort_entries(&mut entries);
    let paths: Vec<String> = entries
        .iter()
        .map(|entry| path_of(entry).unwrap())
        .collect();
    assert_eq!(paths, ["/a", "/b", "/z"]);
}

#[test]
fn only_duplicate_namespace_locations_are_results() {
    assert!(is_results_location(&Location::Virtual {
        id: "duplicates-3".into()
    }));
    assert!(!is_results_location(&Location::Virtual {
        id: "search-3".into()
    }));
    assert!(!is_results_location(&Location::local("/tmp")));
}

fn run(operation: FindDuplicates) -> Outcome {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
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

#[test]
fn the_job_fills_the_report_and_says_when_there_is_nothing() {
    let root = tempdir().unwrap();
    write(root.path(), "a", b"same");
    let (operation, report) = FindDuplicates::new(options(root.path()));
    assert_eq!(run(operation), Outcome::NoMatches);
    assert!(report.lock().unwrap().groups.is_empty());

    write(root.path(), "b", b"same");
    let (operation, report) = FindDuplicates::new(options(root.path()));
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(report.lock().unwrap().groups.len(), 1);
}

#[test]
fn the_job_stops_when_cancelled() {
    let root = tempdir().unwrap();
    write(root.path(), "a", b"same");
    write(root.path(), "b", b"same");
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let (operation, _) = FindDuplicates::new(options(root.path()));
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
    // Cancelled at once or after a quick finish: never a failure.
    assert!(matches!(outcome, Outcome::Cancelled | Outcome::Ok));
}

// ----------------------------------------------------------------------------
// Refreshing a result

fn refreshed(
    report: &DuplicateReport,
    criteria: Criteria,
    cancel: &CancelToken,
) -> Result<DuplicateReport, VfsError> {
    let rows: Vec<Arc<Entry>> = report.entries().into_iter().map(Arc::new).collect();
    refresh(groups_of(&rows), criteria, &VfsRegistry::default(), cancel)
}

fn later(path: &Path) {
    // A visible change of the modification time, whatever the clock resolution.
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
}

#[test]
fn refresh_keeps_an_unchanged_result_as_it_is() {
    let dir = tempdir().unwrap();
    write(dir.path(), "a", b"same");
    write(dir.path(), "b", b"same");
    write(dir.path(), "c", b"other!");
    write(dir.path(), "d", b"other!");
    let report = search(&options(dir.path()));
    let again = refreshed(&report, Criteria::SameContent, &CancelToken::default()).unwrap();
    assert_eq!(names(&again, dir.path()), names(&report, dir.path()));
    assert_eq!(again.groups.len(), 2);
}

#[test]
fn refresh_drops_deleted_files_and_groups_left_with_one_file() {
    let dir = tempdir().unwrap();
    write(dir.path(), "a", b"same");
    write(dir.path(), "b", b"same");
    write(dir.path(), "c", b"same");
    write(dir.path(), "x", b"other!");
    write(dir.path(), "y", b"other!");
    let report = search(&options(dir.path()));
    fs::remove_file(dir.path().join("c")).unwrap();
    fs::remove_file(dir.path().join("y")).unwrap();
    let again = refreshed(&report, Criteria::SameContent, &CancelToken::default()).unwrap();
    assert_eq!(names(&again, dir.path()), strings(&[&["a", "b"]]));
    assert_eq!(again.summary().groups, 1);
}

#[test]
fn refresh_drops_a_file_that_became_a_folder() {
    let dir = tempdir().unwrap();
    write(dir.path(), "a", b"same");
    write(dir.path(), "b", b"same");
    let report = search(&options(dir.path()));
    fs::remove_file(dir.path().join("b")).unwrap();
    fs::create_dir(dir.path().join("b")).unwrap();
    let again = refreshed(&report, Criteria::SameContent, &CancelToken::default()).unwrap();
    assert!(again.groups.is_empty());
}

#[test]
fn refresh_rehashes_only_changed_files_and_regroups_them() {
    let dir = tempdir().unwrap();
    write(dir.path(), "a", b"same");
    write(dir.path(), "b", b"same");
    write(dir.path(), "c", b"same");
    let report = search(&options(dir.path()));
    // b now differs (same length), c was rewritten with the same content.
    write(dir.path(), "b", b"diff");
    later(&dir.path().join("b"));
    later(&dir.path().join("c"));
    let again = refreshed(&report, Criteria::SameContent, &CancelToken::default()).unwrap();
    assert_eq!(names(&again, dir.path()), strings(&[&["a", "c"]]));

    // Two changed files that now equal each other form a group of their own
    // when no file of the old group is left to match.
    let dir = tempdir().unwrap();
    write(dir.path(), "a", b"same");
    write(dir.path(), "b", b"same");
    let report = search(&options(dir.path()));
    write(dir.path(), "a", b"new content");
    write(dir.path(), "b", b"new content");
    later(&dir.path().join("a"));
    later(&dir.path().join("b"));
    let again = refreshed(&report, Criteria::SameContent, &CancelToken::default()).unwrap();
    assert_eq!(names(&again, dir.path()), strings(&[&["a", "b"]]));
    assert_eq!(again.groups[0].size, 11);
}

#[test]
fn refresh_by_name_and_size_follows_a_changed_size_without_reading() {
    let dir = tempdir().unwrap();
    write(dir.path(), "one/f", b"1234");
    write(dir.path(), "two/f", b"abcd");
    write(dir.path(), "three/f", b"wxyz");
    let mut opts = options(dir.path());
    opts.criteria = Criteria::NameAndSize;
    let report = search(&opts);
    assert_eq!(report.groups[0].files.len(), 3);
    write(dir.path(), "three/f", b"longer");
    later(&dir.path().join("three/f"));
    let again = refreshed(&report, Criteria::NameAndSize, &CancelToken::default()).unwrap();
    assert_eq!(names(&again, dir.path()), strings(&[&["one/f", "two/f"]]));
}

#[test]
fn refresh_can_be_cancelled() {
    let dir = tempdir().unwrap();
    write(dir.path(), "a", b"same");
    write(dir.path(), "b", b"same");
    let report = search(&options(dir.path()));
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        refreshed(&report, Criteria::SameContent, &cancel),
        Err(VfsError::Cancelled)
    ));
}

#[test]
fn only_groups_without_an_unmarked_copy_are_fully_marked() {
    let row = |name: &str, group: u64| mark_entry(&format!("/d/{name}"), group, 0);
    // Group 1 entirely deleted, group 2 with one kept, group 3 with a hidden
    // marked copy, group 4 only hidden marks (nothing of it is deleted).
    let rows = [
        row("b1", 1),
        row("a1", 1),
        row("a2", 2),
        row("b2", 2),
        row("a3", 3),
        row("b3", 3),
        row("a4", 4),
        row("b4", 4),
    ];
    let key = |name: &str| rows.iter().find(|r| r.name == name).unwrap().key();
    let deleted = [key("a1"), key("b1"), key("a2"), key("b3")];
    let hidden = [key("a3"), key("a4"), key("b4")];
    let found = fully_marked(
        &rows,
        |candidate| deleted.contains(candidate),
        |candidate| hidden.contains(candidate),
    );
    assert_eq!(
        found,
        FullyMarked {
            keepers: vec![key("a1"), key("a3")],
            lost: 1,
            hidden: 1,
        }
    );
}
