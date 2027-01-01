use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, mpsc::sync_channel};
use std::time::SystemTime;

#[cfg(target_os = "linux")]
use super::content::open_regular_file;
use super::content::{ContentMatcher, ContentMatcherMode, is_literal_word_boundary, scan_content};
#[cfg(unix)]
use super::file_system_id;
use super::walk::{
    ArchiveBackend, WalkWork, WalkWorker, archive_root, walk_path, walk_tree, worker_result,
};
use super::{
    ContentQuery, FsProbe, MAX_TEXT_BYTES, READ_CHUNK, SearchDiagnostic, SearchDiagnosticKind,
    SearchEncoding, SearchError, SearchEvent, SearchHit, SearchKind, SearchQuery, SearchRange,
    SearchStats, Searcher, WALK_QUEUE_CAPACITY, validate_content,
};
use crate::vfs::archive::ArchiveVfs;
use crate::{CancelToken, Location, Mask, VfsRegistry};

use std::process::Command;
use tempfile::tempdir;

/// A path with `/` separators, comparable with what GNU tools print.
fn unified(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// GNU `find` (Windows has an unrelated `find.exe` that fails on `--version`).
fn gnu_find_installed() -> bool {
    Command::new("find")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn root_query(root: &Path) -> SearchQuery {
    SearchQuery {
        roots: vec![Location::local(root)],
        ..SearchQuery::default()
    }
}

fn collect(query: &SearchQuery, cancel: &CancelToken) -> (SearchStats, Vec<SearchEvent>) {
    let mut events = Vec::new();
    let stats = Searcher
        .search(query, cancel, |event| events.push(event))
        .unwrap();
    (stats, events)
}

fn hit_names(events: &[SearchEvent]) -> Vec<String> {
    let mut names: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SearchEvent::Hit(hit) => Some(hit.name.to_string_lossy().into_owned()),
            SearchEvent::Diagnostic(_) | SearchEvent::Progress(_) => None,
        })
        .collect();
    names.sort();
    names
}

fn text_query(needle: &str, encoding: SearchEncoding) -> ContentQuery {
    ContentQuery::Text {
        needle: needle.to_owned(),
        case_sensitive: true,
        whole_word: false,
        encoding,
    }
}

fn tar_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(1_700_000_000);
        header.set_cksum();
        builder.append_data(&mut header, name, *bytes).unwrap();
    }
    builder.into_inner().unwrap()
}

#[test]
fn comment_contains_matches_comments_in_every_folder_ignoring_case() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    for name in ["a.txt", "b.txt", "sub/c.txt", "sub/d.txt"] {
        fs::write(dir.path().join(name), b"").unwrap();
    }
    fs::write(
        dir.path().join("descript.ion"),
        "a.txt Quarterly REPORT\r\nb.txt something else\r\nsub for the report folder\r\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("sub/descript.ion"),
        "c.txt the report draft\r\n",
    )
    .unwrap();
    let mut query = root_query(dir.path());
    query.comment = crate::comments::CommentFilter::new(
        " report ",
        crate::CommentStorage::DescriptIon,
        crate::code_page::CodePage::Cp1252,
    );
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["a.txt", "c.txt", "sub"]);
    // A plain search without the criterion still lists everything.
    query.comment = None;
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(hit_names(&events).len() >= 8);
}

#[test]
fn comment_contains_reads_extended_attributes_in_that_mode() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.txt"), b"").unwrap();
    fs::write(dir.path().join("b.txt"), b"").unwrap();
    if !crate::comments::xattr::supported()
        || crate::comments::xattr::write(&dir.path().join("a.txt"), Some("Mentions Needle"))
            .is_err()
    {
        return;
    }
    let mut query = root_query(dir.path());
    query.comment = crate::comments::CommentFilter::new(
        "needle",
        crate::CommentStorage::Xattr,
        crate::code_page::CodePage::Cp1252,
    );
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["a.txt"]);
}

#[test]
fn a_blank_comment_text_is_no_criterion() {
    assert!(
        crate::comments::CommentFilter::new(
            "  ",
            crate::CommentStorage::DescriptIon,
            crate::code_page::CodePage::Cp1252
        )
        .is_none()
    );
}

/// A probe that puts everything below `other` on a second file system.
#[allow(clippy::unnecessary_wraps)]
fn probe_with_mount(other: PathBuf) -> Option<FsProbe> {
    Some(FsProbe(Arc::new(move |path: &Path| {
        Some(u64::from(path.starts_with(&other)))
    })))
}

#[test]
fn one_file_system_skips_content_of_other_mounts_but_lists_the_mount_point() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("a/mnt/deep")).unwrap();
    fs::write(dir.path().join("a/here.txt"), b"").unwrap();
    fs::write(dir.path().join("a/mnt/there.txt"), b"").unwrap();
    fs::write(dir.path().join("a/mnt/deep/deeper.txt"), b"").unwrap();
    let mut query = root_query(dir.path());
    query.fs_probe = probe_with_mount(dir.path().join("a/mnt"));
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(hit_names(&events).contains(&"there.txt".to_owned()));

    query.one_file_system = true;
    let (_, events) = collect(&query, &CancelToken::default());
    let names = hit_names(&events);
    assert!(names.contains(&"here.txt".to_owned()));
    assert!(names.contains(&"mnt".to_owned()), "{names:?}");
    assert!(!names.contains(&"there.txt".to_owned()), "{names:?}");
    assert!(!names.contains(&"deeper.txt".to_owned()), "{names:?}");
}

#[test]
fn one_file_system_counts_each_root_by_its_own_file_system() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("one/sub")).unwrap();
    fs::create_dir_all(dir.path().join("two/sub")).unwrap();
    fs::write(dir.path().join("one/sub/x1.txt"), b"").unwrap();
    fs::write(dir.path().join("two/sub/x2.txt"), b"").unwrap();
    // "two" is on another file system than "one/sub", but the second root
    // is on that file system itself, so its content is searched.
    let other = dir.path().join("two");
    let query = SearchQuery {
        roots: vec![
            Location::local(dir.path().join("one")),
            Location::local(dir.path().join("two")),
        ],
        one_file_system: true,
        fs_probe: probe_with_mount(other),
        ..SearchQuery::default()
    };
    let (_, events) = collect(&query, &CancelToken::default());
    let names = hit_names(&events);
    assert!(names.contains(&"x1.txt".to_owned()), "{names:?}");
    assert!(names.contains(&"x2.txt".to_owned()), "{names:?}");
}

#[cfg(unix)]
#[test]
fn one_file_system_with_real_devices_skips_dev_shm_below_a_root() {
    // Needs /dev/shm on another device than the temporary directory.
    let (Some(shm), Some(tmp)) = (
        file_system_id(Path::new("/dev/shm")),
        file_system_id(&std::env::temp_dir()),
    ) else {
        return;
    };
    if shm == tmp {
        return;
    }
    let shm_dir = tempfile::Builder::new().tempdir_in("/dev/shm");
    let Ok(shm_dir) = shm_dir else { return };
    fs::write(shm_dir.path().join("on-shm.txt"), b"").unwrap();
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("on-tmp.txt"), b"").unwrap();
    // A symlink to the other file system, followed, plays the mount point.
    std::os::unix::fs::symlink(shm_dir.path(), dir.path().join("link")).unwrap();
    let mut query = root_query(dir.path());
    query.follow_symlinks = true;
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(hit_names(&events).contains(&"on-shm.txt".to_owned()));
    query.one_file_system = true;
    let (_, events) = collect(&query, &CancelToken::default());
    let names = hit_names(&events);
    assert!(names.contains(&"on-tmp.txt".to_owned()));
    assert!(names.contains(&"link".to_owned()));
    assert!(!names.contains(&"on-shm.txt".to_owned()), "{names:?}");
}

#[test]
fn archive_search_flag_preserves_masks_excludes_and_depth() {
    let dir = tempdir().unwrap();
    let container = dir.path().join("bundle.tar");
    fs::write(
        &container,
        tar_fixture(&[
            ("inside.txt", b"needle"),
            ("nested/deep.txt", b"needle"),
            ("skip/hidden.txt", b"needle"),
            ("other.bin", b"needle"),
        ]),
    )
    .unwrap();
    let mut query = root_query(dir.path());
    query.name_mask = Mask::parse("*.txt").unwrap();
    query.attrs.kind = SearchKind::Files;
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), Vec::<String>::new());

    query.search_in_archives = true;
    query.exclude = vec![Mask::parse("skip").unwrap()];
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["deep.txt", "inside.txt"]);
    assert!(events.iter().all(|event| matches!(
        event,
        SearchEvent::Hit(SearchHit {
            location: Location::Archive { .. },
            ..
        })
    )));

    query.max_depth = Some(1);
    assert_eq!(
        hit_names(&collect(&query, &CancelToken::default()).1),
        Vec::<String>::new()
    );
    query.max_depth = Some(2);
    assert_eq!(
        hit_names(&collect(&query, &CancelToken::default()).1),
        ["inside.txt"]
    );
    query.max_depth = Some(3);
    assert_eq!(
        hit_names(&collect(&query, &CancelToken::default()).1),
        ["deep.txt", "inside.txt"]
    );

    query.max_depth = None;
    query.exclude.push(Mask::parse("*.tar").unwrap());
    assert_eq!(
        hit_names(&collect(&query, &CancelToken::default()).1),
        Vec::<String>::new()
    );
}

#[cfg(unix)]
#[test]
fn archive_search_includes_7z_archives() {
    let Some(tool) = crate::vfs::archive::SevenZipFormat::default()
        .tools()
        .into_iter()
        .next()
    else {
        eprintln!("skipped: 7-Zip is not installed");
        return;
    };
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("nested/deep.txt"), b"a needle inside").unwrap();
    fs::write(source.join("other.txt"), b"nothing").unwrap();
    let status = std::process::Command::new(&tool.path)
        .current_dir(&source)
        .args(["a", "-bd", "-y", "-t7z", "--", "../bundle.7z", "."])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    fs::remove_dir_all(&source).unwrap();
    let mut query = root_query(dir.path());
    query.name_mask = Mask::parse("*.txt").unwrap();
    query.content = Some(text_query("needle", SearchEncoding::Auto));
    query.search_in_archives = true;
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["deep.txt"]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, SearchEvent::Diagnostic(_))),
        "{events:?}"
    );
}

#[test]
fn archive_roots_and_nested_archives_keep_member_locations() {
    let dir = tempdir().unwrap();
    let container = dir.path().join("bundle.tar");
    let nested = tar_fixture(&[("deep.txt", b"needle")]);
    fs::write(
        &container,
        tar_fixture(&[("nested.tar", &nested), ("folder/inside.txt", b"needle")]),
    )
    .unwrap();
    let root = archive_root(Location::local(&container));
    let mut query = SearchQuery {
        roots: vec![root.clone()],
        name_mask: Mask::parse("*.txt").unwrap(),
        content: Some(text_query("needle", SearchEncoding::Auto)),
        ..SearchQuery::default()
    };
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["inside.txt"]);
    query.search_in_archives = true;
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["deep.txt", "inside.txt"]);
    assert!(events.iter().any(|event| matches!(
        event,
        SearchEvent::Hit(SearchHit {
            name,
            location: Location::Archive { container, .. },
            ..
        }) if name == "deep.txt" && matches!(container.as_ref(), Location::Archive { .. })
    )));

    query.roots = vec![Location::Archive {
        container: Box::new(Location::local(container)),
        inner: crate::location::ArchivePath("folder".into()),
    }];
    query.max_depth = Some(1);
    assert_eq!(
        hit_names(&collect(&query, &CancelToken::default()).1),
        ["inside.txt"]
    );
    query.max_depth = Some(0);
    assert_eq!(
        hit_names(&collect(&query, &CancelToken::default()).1),
        Vec::<String>::new()
    );
}

#[test]
fn archive_search_uses_registry_configuration_for_all_roots() {
    let dir = tempdir().unwrap();
    let container = dir.path().join("bundle.tar");
    fs::write(&container, tar_fixture(&[("inside.txt", b"needle")])).unwrap();
    let registry = VfsRegistry::with_archives_config(crate::ArchivesConfig {
        max_entries: 0,
        ..crate::ArchivesConfig::default()
    });
    for root in [
        Location::local(dir.path()),
        archive_root(Location::local(&container)),
    ] {
        let query = SearchQuery {
            roots: vec![root],
            name_mask: Mask::parse("*.txt").unwrap(),
            search_in_archives: true,
            content: Some(text_query("needle", SearchEncoding::Utf8)),
            ..SearchQuery::default()
        };
        assert_eq!(
            hit_names(&collect(&query, &CancelToken::default()).1),
            ["inside.txt"]
        );
        let mut events = Vec::new();
        Searcher
            .search_with_registry(&query, &CancelToken::default(), &registry, |event| {
                events.push(event);
            })
            .unwrap();
        assert_eq!(hit_names(&events), Vec::<String>::new());
        assert!(events.iter().any(|event| matches!(
            event,
            SearchEvent::Diagnostic(SearchDiagnostic {
                location: Location::Archive { .. },
                ..
            })
        )));
    }
}

#[test]
fn archive_content_uses_streaming_matchers_and_member_limit_diagnostics() {
    let dir = tempdir().unwrap();
    let mut large = vec![b'x'; MAX_TEXT_BYTES + READ_CHUNK];
    large.extend_from_slice(b"needle");
    let utf16: Vec<_> = [0xff, 0xfe]
        .into_iter()
        .chain("needle".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    fs::write(
        dir.path().join("bundle.tar"),
        tar_fixture(&[
            ("large.txt", &large),
            ("utf16.txt", &utf16),
            ("binary.dat", &[0xca, 0xfe, 0x00]),
        ]),
    )
    .unwrap();
    let mut query = root_query(dir.path());
    query.search_in_archives = true;
    query.name_mask = Mask::parse("*.txt").unwrap();
    query.content = Some(text_query("needle", SearchEncoding::Auto));
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["large.txt", "utf16.txt"]);

    query.content = Some(ContentQuery::Regex {
        pattern: "needle".into(),
        case_sensitive: true,
        whole_word: false,
        encoding: SearchEncoding::Auto,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["utf16.txt"]);
    assert!(events.iter().any(|event| matches!(event, SearchEvent::Diagnostic(
            SearchDiagnostic { location: Location::Archive { inner, .. }, kind: SearchDiagnosticKind::ContentLimit, .. }
        ) if inner.0 == Path::new("large.txt"))));

    query.name_mask = Mask::parse("*.dat").unwrap();
    query.content = Some(ContentQuery::Hex {
        pattern: "CA FE 00".into(),
    });
    assert_eq!(
        hit_names(&collect(&query, &CancelToken::default()).1),
        ["binary.dat"]
    );
}

#[test]
fn archive_search_cancels_from_member_results() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("bundle.tar"),
        tar_fixture(&[("first.txt", b"needle"), ("second.txt", b"needle")]),
    )
    .unwrap();
    let mut query = root_query(dir.path());
    query.search_in_archives = true;
    query.name_mask = Mask::parse("*.txt").unwrap();
    let cancel = CancelToken::default();
    let mut hits = 0;
    let result = Searcher.search(&query, &cancel, |event| {
        if matches!(event, SearchEvent::Hit(_)) {
            hits += 1;
            cancel.cancel();
        }
    });
    assert!(matches!(result, Err(SearchError::Cancelled)));
    assert_eq!(hits, 1);
}

#[test]
fn ordinary_exclude_masks_remove_names_and_prune_directories() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("skip")).unwrap();
    for name in ["keep.txt", "skip.tmp", "skip.log", "skip/inside.txt"] {
        fs::write(dir.path().join(name), b"needle").unwrap();
    }
    let mut query = root_query(dir.path());
    query.exclude = ["*.tmp", "*.log", "skip"]
        .map(|mask| Mask::parse(mask).unwrap())
        .to_vec();
    query.attrs.kind = SearchKind::Files;
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["keep.txt"]);
    query.content = Some(text_query("needle", SearchEncoding::Utf8));
    let (stats, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["keep.txt"]);
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.entries_scanned, 5);
}

#[test]
fn archive_bytes_are_searched_independently_of_internal_traversal_flag() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("bundle.zip"), b"raw needle bytes").unwrap();
    for search_in_archives in [false, true] {
        let mut query = root_query(dir.path());
        query.search_in_archives = search_in_archives;
        query.content = Some(text_query("needle", SearchEncoding::Utf8));
        let (_, events) = collect(&query, &CancelToken::default());
        assert_eq!(hit_names(&events), ["bundle.zip"]);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    SearchEvent::Diagnostic(SearchDiagnostic {
                        kind: SearchDiagnosticKind::Io,
                        ..
                    })
                ))
                .count(),
            usize::from(search_in_archives)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn skips_fifo_socket_and_unfollowed_symlinks_with_content() {
    use rustix::fs::{CWD, FileType, Mode, makedev, mknodat};
    use std::os::unix::{fs::symlink, net::UnixListener};

    let dir = tempdir().unwrap();
    let fifo = dir.path().join("fifo");
    mknodat(
        CWD,
        &fifo,
        FileType::Fifo,
        Mode::RUSR | Mode::WUSR,
        makedev(0, 0),
    )
    .unwrap();
    let _socket = UnixListener::bind(dir.path().join("socket")).unwrap();
    fs::write(dir.path().join("file"), b"needle").unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    symlink("file", dir.path().join("link")).unwrap();
    symlink("nested", dir.path().join("directory-link")).unwrap();
    symlink("missing", dir.path().join("broken")).unwrap();
    symlink("fifo", dir.path().join("fifo-link")).unwrap();

    let mut query = root_query(dir.path());
    query.content = Some(text_query("needle", SearchEncoding::Utf8));
    let started = std::time::Instant::now();
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(hit_names(&events), ["file"]);
    assert!(
        events
            .iter()
            .all(|event| matches!(event, SearchEvent::Hit(_)))
    );

    query.follow_symlinks = true;
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["file", "link"]);

    assert!(open_regular_file(&fifo, false).is_err());
    assert!(open_regular_file(&dir.path().join("link"), false).is_err());
    assert!(open_regular_file(&dir.path().join("fifo-link"), true).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn content_search_accepts_symlinks_in_root_ancestors() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("actual")).unwrap();
    fs::write(dir.path().join("actual/file.txt"), b"needle").unwrap();
    symlink("actual", dir.path().join("alias")).unwrap();
    let mut query = root_query(&dir.path().join("alias"));
    query.content = Some(text_query("needle", SearchEncoding::Utf8));
    let (_, events) = collect(&query, &CancelToken::default());
    // The root itself is a symlink, so explicitly search its child to
    // exercise an ancestor symlink without following a discovered link.
    assert_eq!(hit_names(&events), Vec::<String>::new());
    query.roots = vec![Location::local(dir.path().join("alias/file.txt"))];
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["file.txt"]);
}

#[test]
fn bounded_text_is_exact_at_limit_and_diagnoses_oversized_input() {
    let dir = tempdir().unwrap();
    let mut bytes = vec![b'x'; MAX_TEXT_BYTES];
    bytes[MAX_TEXT_BYTES - 6..].copy_from_slice(b"needle");
    fs::write(dir.path().join("exact"), &bytes).unwrap();
    bytes.push(b'x');
    fs::write(dir.path().join("too-large"), &bytes).unwrap();
    let mut query = root_query(dir.path());
    query.content = Some(ContentQuery::Regex {
        pattern: r"\A[x]+needle\z".to_owned(),
        case_sensitive: true,
        whole_word: false,
        encoding: SearchEncoding::Utf8,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["exact"]);
    assert!(events.iter().any(|event| matches!(
        event,
        SearchEvent::Diagnostic(SearchDiagnostic {
            location: Location::Local(path),
            kind: SearchDiagnosticKind::ContentLimit,
            ..
        }) if path.ends_with("too-large")
    )));
    query.content = Some(text_query("needle", SearchEncoding::Utf8));
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["exact", "too-large"]);
}

#[test]
fn utf16_multiline_unicode_and_whole_words_survive_read_boundaries() {
    let dir = tempdir().unwrap();
    let text = format!("{} Cat\n\u{1f98a} CAT_cat cat ", " ".repeat(READ_CHUNK - 2));
    for (name, encoding, bom, little_endian) in [
        ("le", SearchEncoding::Utf16Le, [0xFF, 0xFE], true),
        ("be", SearchEncoding::Utf16Be, [0xFE, 0xFF], false),
    ] {
        let mut bytes = bom.to_vec();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&if little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            });
        }
        fs::write(dir.path().join(name), bytes).unwrap();
        for policy in [encoding, SearchEncoding::Auto] {
            let mut query = root_query(&dir.path().join(name));
            query.content = Some(ContentQuery::Regex {
                pattern: "cat\\n\u{1f98a}".to_owned(),
                case_sensitive: false,
                whole_word: true,
                encoding: policy,
            });
            let (_, events) = collect(&query, &CancelToken::default());
            assert_eq!(hit_names(&events), [name]);
            query.content = Some(ContentQuery::Text {
                needle: "CAT_cat".to_owned(),
                case_sensitive: false,
                whole_word: true,
                encoding: policy,
            });
            let (_, events) = collect(&query, &CancelToken::default());
            assert_eq!(hit_names(&events), [name]);
        }
    }
}

#[test]
fn literal_streams_large_utf8_and_utf16_across_boundaries() {
    let dir = tempdir().unwrap();
    let mut utf8 = " ".repeat(1024 * 1024 + READ_CHUNK - 2);
    utf8.push_str("🦊\u{212a}elvin café\u{301} CAſE ");
    utf8.push_str(&"x".repeat(READ_CHUNK * 3));
    fs::write(dir.path().join("utf8"), utf8).unwrap();
    for (name, little_endian) in [("le", true), ("be", false)] {
        let mut bytes = if little_endian {
            vec![0xFF, 0xFE]
        } else {
            vec![0xFE, 0xFF]
        };
        let text = format!(
            "{}🦊\u{212a}elvin café\u{301} CAſE {}",
            " ".repeat((1024 * 1024 + READ_CHUNK - 4) / 2),
            "x".repeat(READ_CHUNK * 3)
        );
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&if little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            });
        }
        assert!(bytes.len() > 1024 * 1024);
        fs::write(dir.path().join(name), bytes).unwrap();
    }
    for (name, explicit) in [
        ("utf8", SearchEncoding::Utf8),
        ("le", SearchEncoding::Utf16Le),
        ("be", SearchEncoding::Utf16Be),
    ] {
        for encoding in [explicit, SearchEncoding::Auto] {
            let mut query = root_query(&dir.path().join(name));
            for (needle, whole_word, expected) in [
                ("🦊kelvin", true, true),
                ("case", true, true),
                ("café", true, false),
                ("missing", false, false),
                ("xxxy", false, false),
            ] {
                query.content = Some(ContentQuery::Text {
                    needle: needle.to_owned(),
                    case_sensitive: false,
                    whole_word,
                    encoding,
                });
                let (_, events) = collect(&query, &CancelToken::default());
                assert_eq!(
                    !hit_names(&events).is_empty(),
                    expected,
                    "{name} {encoding:?} {needle}"
                );
                assert!(
                    !events
                        .iter()
                        .any(|e| matches!(e, SearchEvent::Diagnostic(_)))
                );
            }
            query.content = Some(text_query(&"x".repeat(8_000), encoding));
            let (_, events) = collect(&query, &CancelToken::default());
            assert_eq!(hit_names(&events), [name]);
        }
    }
}

#[test]
fn literal_cancellation_during_detection_and_matching() {
    struct CancellingReader {
        inner: io::Cursor<Vec<u8>>,
        reads: usize,
        cancel_at: usize,
        cancel: CancelToken,
    }
    impl Read for CancellingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let result = self.inner.read(buffer)?;
            self.reads += 1;
            if self.reads == self.cancel_at {
                self.cancel.cancel();
            }
            Ok(result)
        }
    }
    impl Seek for CancellingReader {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.inner.seek(position)
        }
    }
    for (encoding, cancel_at) in [
        (SearchEncoding::Auto, 4),
        (SearchEncoding::Auto, 70),
        (SearchEncoding::Utf8, 4),
    ] {
        let cancel = CancelToken::default();
        let mut reader = CancellingReader {
            inner: io::Cursor::new(vec![b'x'; 1024 * 1024 + READ_CHUNK]),
            reads: 0,
            cancel_at,
            cancel: cancel.clone(),
        };
        let matcher = ContentMatcher::new(Some(&text_query("missing", encoding)))
            .unwrap()
            .unwrap();
        assert!(matches!(
            scan_content(
                &Location::local("large"),
                &mut reader,
                &matcher,
                &cancel,
                &mut |_| panic!("unexpected diagnostic")
            ),
            Err(SearchError::Cancelled)
        ));
        assert_eq!(reader.reads, cancel_at);
    }
}

#[test]
fn literal_matches_reference_with_short_reads() {
    struct ShortReads(io::Cursor<Vec<u8>>);
    impl Read for ShortReads {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let length = buffer.len().min(3);
            self.0.read(&mut buffer[..length])
        }
    }
    impl Seek for ShortReads {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.0.seek(position)
        }
    }
    for text in [
        "abc ABC abc_ abc\u{301} abc",
        "xx🦊\u{212a} y🦊k 🦊k!",
        "\u{feff}hey hello",
        "aaaabaaaa",
        "xa-a-a ",
        "",
    ] {
        for needle in ["", "abc", "🦊k", "aa", "a-a", "hello", "absent"] {
            for whole_word in [false, true] {
                let query = ContentQuery::Text {
                    needle: needle.to_owned(),
                    case_sensitive: false,
                    whole_word,
                    encoding: SearchEncoding::Auto,
                };
                let matcher = ContentMatcher::new(Some(&query)).unwrap().unwrap();
                let ContentMatcherMode::Literal { regex, .. } = &matcher.mode else {
                    unreachable!();
                };
                let expected = text
                    .char_indices()
                    .map(|(index, _)| index)
                    .chain(std::iter::once(text.len()))
                    .filter_map(|index| {
                        regex
                            .find_at(text, index)
                            .filter(|found| found.start() == index)
                    })
                    .any(|found| {
                        !whole_word || is_literal_word_boundary(text, found.start(), found.end())
                    });
                let mut reader = ShortReads(io::Cursor::new(text.as_bytes().to_vec()));
                let actual = scan_content(
                    &Location::local("reference"),
                    &mut reader,
                    &matcher,
                    &CancelToken::default(),
                    &mut |_| panic!("unexpected diagnostic"),
                )
                .unwrap();
                assert_eq!(actual, expected, "{text:?} {needle:?} {whole_word}");
            }
        }
    }
}

#[test]
fn hex_streams_large_files_and_matches_across_reads() {
    let dir = tempdir().unwrap();
    let mut bytes = vec![0; MAX_TEXT_BYTES * 4 + READ_CHUNK - 1];
    bytes.extend_from_slice(&[0xAA, 0xAA, 0xAA, 0xAB]);
    fs::write(dir.path().join("large"), &bytes).unwrap();
    let mut query = root_query(dir.path());
    for pattern in ["AA AA AA AB", "AA AA AB"] {
        query.content = Some(ContentQuery::Hex {
            pattern: pattern.to_owned(),
        });
        let (_, events) = collect(&query, &CancelToken::default());
        assert_eq!(hit_names(&events), ["large"]);
        assert_eq!(events.len(), 1);
    }
    query.content = Some(ContentQuery::Hex {
        pattern: "FF 00".to_owned(),
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(events.len(), 0);
}

#[test]
fn content_reads_stop_at_budget_and_observe_cancellation() {
    struct EndlessReader {
        bytes_read: usize,
        cancel_after: Option<CancelToken>,
    }
    impl Read for EndlessReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            buffer.fill(b'x');
            self.bytes_read += buffer.len();
            if let Some(cancel) = &self.cancel_after {
                cancel.cancel();
            }
            Ok(buffer.len())
        }
    }
    impl Seek for EndlessReader {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }
    let matcher = ContentMatcher::new(Some(&ContentQuery::Regex {
        pattern: "x".to_owned(),
        case_sensitive: true,
        whole_word: false,
        encoding: SearchEncoding::Auto,
    }))
    .unwrap()
    .unwrap();
    let mut reader = EndlessReader {
        bytes_read: 0,
        cancel_after: None,
    };
    let mut events = Vec::new();
    assert!(
        !scan_content(
            &Location::local("growing-file"),
            &mut reader,
            &matcher,
            &CancelToken::default(),
            &mut |event| events.push(event)
        )
        .unwrap()
    );
    assert_eq!(reader.bytes_read, MAX_TEXT_BYTES + 1);
    assert!(matches!(
        &events[..],
        [SearchEvent::Diagnostic(SearchDiagnostic {
            kind: SearchDiagnosticKind::ContentLimit,
            ..
        })]
    ));

    for query in [
        text_query("x", SearchEncoding::Auto),
        ContentQuery::Hex {
            pattern: "78".to_owned(),
        },
    ] {
        let cancel = CancelToken::default();
        let mut reader = EndlessReader {
            bytes_read: 0,
            cancel_after: Some(cancel.clone()),
        };
        let matcher = ContentMatcher::new(Some(&query)).unwrap().unwrap();
        let result = scan_content(
            &Location::local("cancelled"),
            &mut reader,
            &matcher,
            &cancel,
            &mut |_| panic!("cancelled reads must not emit events"),
        );
        assert!(matches!(result, Err(SearchError::Cancelled)));
        assert_eq!(reader.bytes_read, READ_CHUNK);
    }
}

#[test]
fn content_handles_empty_input_unicode_words_and_decoded_size_limit() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("empty"), []).unwrap();
    fs::write(dir.path().join("word"), "CAF\u{c9} caf\u{e9}ine _caf\u{e9}").unwrap();
    let mut query = root_query(dir.path());
    query.content = Some(ContentQuery::Regex {
        pattern: r"\A\z".to_owned(),
        case_sensitive: true,
        whole_word: true,
        encoding: SearchEncoding::Utf8,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["empty"]);
    query.content = Some(ContentQuery::Regex {
        pattern: r"\w+".to_owned(),
        case_sensitive: true,
        whole_word: true,
        encoding: SearchEncoding::Utf8,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["word"]);
    query.content = Some(ContentQuery::Text {
        needle: "caf\u{e9}".to_owned(),
        case_sensitive: false,
        whole_word: true,
        encoding: SearchEncoding::Utf8,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["word"]);
    query.content = Some(ContentQuery::Text {
        needle: "caf".to_owned(),
        case_sensitive: false,
        whole_word: true,
        encoding: SearchEncoding::Utf8,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), Vec::<String>::new());

    fs::write(dir.path().join("expands"), vec![0xFF; MAX_TEXT_BYTES]).unwrap();
    query.roots = vec![Location::local(dir.path().join("expands"))];
    query.content = Some(text_query("x", SearchEncoding::Utf8));
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(events.is_empty());
}

#[test]
fn read_errors_are_diagnostic_and_interrupted_reads_are_retried() {
    struct ErrorReader(bool);
    impl Read for ErrorReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            if std::mem::take(&mut self.0) {
                Err(io::Error::from(io::ErrorKind::Interrupted))
            } else {
                Err(io::Error::other("test read error"))
            }
        }
    }
    impl Seek for ErrorReader {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }
    for content in [
        text_query("needle", SearchEncoding::Auto),
        ContentQuery::Hex {
            pattern: "00".to_owned(),
        },
    ] {
        let matcher = ContentMatcher::new(Some(&content)).unwrap().unwrap();
        let mut events = Vec::new();
        assert!(
            !scan_content(
                &Location::local("unreadable"),
                &mut ErrorReader(true),
                &matcher,
                &CancelToken::default(),
                &mut |event| events.push(event),
            )
            .unwrap()
        );
        assert!(matches!(
            &events[..],
            [SearchEvent::Diagnostic(SearchDiagnostic {
                kind: SearchDiagnosticKind::Io,
                message,
                ..
            })] if message == "test read error"
        ));
    }
}

#[test]
fn cancellation_interrupts_an_active_hex_scan() {
    struct BusyReader(std::sync::mpsc::SyncSender<()>);
    impl Read for BusyReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let _ = self.0.try_send(());
            buffer.fill(0);
            Ok(buffer.len())
        }
    }
    impl Seek for BusyReader {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }
    let cancel = CancelToken::default();
    let (sender, receiver) = sync_channel(1);
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            let matcher = ContentMatcher::new(Some(&ContentQuery::Hex {
                pattern: "00 00 01".to_owned(),
            }))
            .unwrap()
            .unwrap();
            scan_content(
                &Location::local("endless"),
                &mut BusyReader(sender),
                &matcher,
                &cancel,
                &mut |_| panic!("no hits or errors expected"),
            )
        });
        receiver.recv().unwrap();
        let started = std::time::Instant::now();
        cancel.cancel();
        assert!(matches!(task.join().unwrap(), Err(SearchError::Cancelled)));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    });
}

#[test]
fn cancellation_interrupts_expensive_whole_word_regex_scans() {
    let text = vec![b'a'; MAX_TEXT_BYTES];
    let matcher = ContentMatcher::new(Some(&ContentQuery::Regex {
        pattern: "a{1,100}b|a".to_owned(),
        case_sensitive: true,
        whole_word: true,
        encoding: SearchEncoding::Utf8,
    }))
    .unwrap()
    .unwrap();
    let cancel = CancelToken::default();
    let (sender, receiver) = sync_channel(1);
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            sender.send(()).unwrap();
            scan_content(
                &Location::local("expensive"),
                &mut io::Cursor::new(&text),
                &matcher,
                &cancel,
                &mut |_| panic!("no hits or errors expected"),
            )
        });
        receiver.recv().unwrap();
        // Let the bounded read finish and the repeated-match scan begin.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let started = std::time::Instant::now();
        cancel.cancel();
        let result = task.join().unwrap();
        // A fast machine may finish the bounded scan before cancellation.
        assert!(matches!(result, Err(SearchError::Cancelled) | Ok(false)));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    });
}

#[test]
fn filters_names_excludes_size_date_attributes_and_depth() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    fs::write(dir.path().join("one.txt"), b"one").unwrap();
    fs::write(dir.path().join("two.log"), b"longer").unwrap();
    fs::write(dir.path().join(".hidden.txt"), b"x").unwrap();
    fs::write(dir.path().join("nested/three.txt"), b"x").unwrap();

    let mut query = root_query(dir.path());
    query.name_mask = Mask::parse("*.txt").unwrap();
    query.exclude = vec![Mask::parse("*.hidden.txt").unwrap()];
    query.size = SearchRange {
        min: Some(1),
        max: Some(3),
    };
    query.attrs.hidden = Some(false);
    query.attrs.kind = SearchKind::Files;
    query.max_depth = Some(2);
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["one.txt", "three.txt"]);

    let mut date_query = root_query(dir.path());
    date_query.modified.min = Some(SystemTime::now() + std::time::Duration::from_secs(60));
    let (_, events) = collect(&date_query, &CancelToken::default());
    assert_eq!(hit_names(&events), Vec::<String>::new());
}

#[test]
fn supports_text_regex_encoding_whole_word_and_hex_content() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("utf8.txt"), b"the fox and foxtrot").unwrap();
    fs::write(
        dir.path().join("utf16.txt"),
        [0xFF, 0xFE, b'f', 0, b'o', 0, b'x', 0],
    )
    .unwrap();
    fs::write(dir.path().join("binary.dat"), [0, 0xCA, 0xFE, 0x00, 0xFF]).unwrap();

    let mut query = root_query(dir.path());
    query.content = Some(ContentQuery::Text {
        needle: "fox".to_owned(),
        case_sensitive: true,
        whole_word: true,
        encoding: SearchEncoding::Auto,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["utf16.txt", "utf8.txt"]);

    query.content = Some(ContentQuery::Regex {
        pattern: r"fo[x]{1}".to_owned(),
        case_sensitive: false,
        whole_word: false,
        encoding: SearchEncoding::Utf8,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["utf16.txt", "utf8.txt"]);

    query.content = Some(ContentQuery::Hex {
        pattern: "CA FE 00".to_owned(),
    });
    let (_, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["binary.dat"]);
}

#[test]
fn reports_archive_and_io_diagnostics_without_failing_the_search() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("bundle.zip"), b"not searched").unwrap();
    let mut query = root_query(dir.path());
    query.search_in_archives = true;
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(events.iter().any(|event| matches!(
        event,
        SearchEvent::Diagnostic(SearchDiagnostic {
            kind: SearchDiagnosticKind::Io,
            ..
        })
    )));

    query.roots = vec![Location::Archive {
        container: Box::new(Location::local(dir.path().join("bundle.zip"))),
        inner: crate::location::ArchivePath(PathBuf::from("")),
    }];
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(events.iter().any(|event| matches!(
        event,
        SearchEvent::Diagnostic(SearchDiagnostic {
            kind: SearchDiagnosticKind::Io,
            ..
        })
    )));
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_is_reported_with_the_reason_once() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let locked = dir.path().join("Locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let (_, events) = collect(&root_query(dir.path()), &CancelToken::default());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    let diagnostics: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SearchEvent::Diagnostic(diagnostic) => Some(diagnostic),
            _ => None,
        })
        .collect();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].location, Location::local(&locked));
    assert_eq!(diagnostics[0].message, "Permission denied");
}

#[cfg(unix)]
#[test]
fn following_symlink_loops_terminates_and_deduplicates_directories() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    fs::write(dir.path().join("nested/file.txt"), b"ok").unwrap();
    symlink(dir.path(), dir.path().join("nested/loop")).unwrap();

    let mut query = root_query(dir.path());
    query.follow_symlinks = true;
    query.attrs.kind = SearchKind::Files;
    let (stats, events) = collect(&query, &CancelToken::default());
    assert_eq!(hit_names(&events), ["file.txt"]);
    assert!(stats.entries_scanned < 10);
}

#[test]
fn directory_workers_visit_files_concurrently() {
    use std::time::Duration;

    let dir = tempdir().unwrap();
    for index in 0..8 {
        let child = dir.path().join(format!("dir{index}"));
        fs::create_dir(&child).unwrap();
        fs::write(child.join("file"), b"").unwrap();
    }
    let rendezvous = (Mutex::new(HashSet::new()), Condvar::new());
    let hook = |path: &Path| {
        if path.file_name().is_none_or(|name| name != "file") {
            return;
        }
        let (lock, ready) = &rendezvous;
        let mut threads = lock.lock().unwrap();
        threads.insert(std::thread::current().id());
        ready.notify_all();
        let _guard = ready
            .wait_timeout_while(threads, Duration::from_secs(60), |threads| {
                threads.len() < 2
            })
            .unwrap();
    };
    let (stats, _) = {
        let mut events = Vec::new();
        let stats = Searcher::search_with_hook(
            &root_query(dir.path()),
            &CancelToken::default(),
            |event| {
                events.push(event);
            },
            &hook,
        )
        .unwrap();
        (stats, events)
    };
    assert_eq!(stats.entries_scanned, 17);
    assert!(rendezvous.0.lock().unwrap().len() >= 2);
}

#[test]
fn worker_failure_wakes_waiters_and_reports_poison() {
    use std::sync::Arc;
    use std::time::Duration;

    for poison in [false, true] {
        let work = Arc::new(WalkWork::new());
        assert!(work.take().unwrap().is_some());
        let waiting_work = Arc::clone(&work);
        let (started_tx, started_rx) = sync_channel(0);
        let (result_tx, result_rx) = sync_channel(1);
        let waiter = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            result_tx.send(waiting_work.take()).unwrap();
        });
        started_rx.recv().unwrap();

        let failing_work = Arc::clone(&work);
        let failing_worker = std::thread::spawn(move || -> Result<(), SearchError> {
            let _worker = WalkWorker::new(&failing_work);
            if poison {
                let _state = failing_work.state.lock().unwrap();
                panic!("poison queue");
            }
            panic!("worker failed");
        });
        let joined = failing_worker.join();
        if poison {
            assert!(matches!(
                worker_result(joined, &work, &Mutex::new(HashSet::new())),
                Err(SearchError::PoisonedWorkerState("queue"))
            ));
        } else {
            assert!(joined.is_err());
        }
        let result = result_rx.recv_timeout(Duration::from_secs(60)).unwrap();
        if poison {
            assert!(matches!(
                result,
                Err(SearchError::PoisonedWorkerState("queue"))
            ));
            assert!(matches!(
                work.enqueue(Path::new("."), 0, None),
                Err(SearchError::PoisonedWorkerState("queue"))
            ));
            assert!(matches!(
                work.finish(),
                Err(SearchError::PoisonedWorkerState("queue"))
            ));
        } else {
            assert!(matches!(result, Ok(None)));
        }
        waiter.join().unwrap();
    }
}

#[test]
fn poisoned_visited_directories_are_reported() {
    let visited = Mutex::new(HashSet::new());
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| -> Result<(), SearchError> {
            let _guard = visited.lock().unwrap();
            panic!("poison visited folders");
        });
        assert!(matches!(
            worker_result(worker.join(), &WalkWork::new(), &visited),
            Err(SearchError::PoisonedWorkerState("visited folders"))
        ));
    });
    let dir = tempdir().unwrap();
    let result = walk_path(
        dir.path(),
        0,
        None,
        &root_query(dir.path()),
        None,
        &CancelToken::default(),
        &visited,
        &mut SearchStats::default(),
        &mut |_| {},
        &ArchiveBackend::Default(Arc::new(ArchiveVfs::default())),
    );
    assert!(matches!(
        result,
        Err(SearchError::PoisonedWorkerState("visited folders"))
    ));
}

#[test]
fn full_work_queue_handles_deep_trees_without_buffering_directories() {
    let dir = tempdir().unwrap();
    let mut path = dir.path().to_path_buf();
    for _ in 0..12 {
        fs::write(path.join("before"), b"").unwrap();
        fs::create_dir(path.join("child")).unwrap();
        fs::write(path.join("after"), b"").unwrap();
        path.push("child");
    }
    fs::write(path.join("bottom"), b"").unwrap();

    let work = WalkWork::new();
    for _ in 1..WALK_QUEUE_CAPACITY {
        assert!(work.enqueue(dir.path(), 0, None).unwrap());
    }
    assert!(!work.enqueue(dir.path(), 0, None).unwrap());
    let mut events = Vec::new();
    let mut stats = SearchStats::default();
    walk_tree(
        dir.path(),
        0,
        None,
        true,
        &root_query(dir.path()),
        None,
        &CancelToken::default(),
        &Mutex::new(HashSet::new()),
        &work,
        &mut stats,
        &mut |event| events.push(event),
        &|_| {},
        &ArchiveBackend::Default(Arc::new(ArchiveVfs::default())),
    )
    .unwrap();
    let paths: HashSet<_> = events
        .iter()
        .filter_map(|event| match event {
            SearchEvent::Hit(SearchHit {
                location: Location::Local(path),
                ..
            }) => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(stats.entries_scanned, 38);
    assert_eq!(events.len(), 38);
    assert_eq!(paths.len(), 38);
}

#[test]
fn cancellation_unblocks_parallel_walkers_under_backpressure() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let dir = tempdir().unwrap();
    for index in 0..100 {
        let child = dir.path().join(format!("dir{index:03}"));
        fs::create_dir(&child).unwrap();
        for file in 0..20 {
            fs::write(child.join(format!("file{file:02}")), b"needle").unwrap();
        }
    }
    let cancel = CancelToken::default();
    let worker_cancel = cancel.clone();
    let query = root_query(dir.path());
    let (started_tx, started_rx) = sync_channel(0);
    let (release_tx, release_rx) = sync_channel(0);
    let visits = Arc::new(AtomicUsize::new(0));
    let worker_visits = Arc::clone(&visits);
    let worker = std::thread::spawn(move || {
        let mut first = true;
        Searcher::search_with_hook(
            &query,
            &worker_cancel,
            |_| {
                if first {
                    first = false;
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                }
            },
            &|_| {
                worker_visits.fetch_add(1, Ordering::Relaxed);
            },
        )
    });
    started_rx.recv().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while visits.load(Ordering::Relaxed) < 33 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(visits.load(Ordering::Relaxed) >= 33);
    let started = Instant::now();
    cancel.cancel();
    release_tx.send(()).unwrap();
    assert!(matches!(
        worker.join().unwrap(),
        Err(SearchError::Cancelled)
    ));
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "cancellation took {:?}",
        started.elapsed()
    );
}

#[test]
fn cancellation_from_stream_callback_stops_promptly() {
    let dir = tempdir().unwrap();
    for index in 0..2000 {
        fs::write(dir.path().join(format!("{index:04}.txt")), b"needle").unwrap();
    }
    for content in [None, Some(text_query("needle", SearchEncoding::Utf8))] {
        let cancel = CancelToken::default();
        let mut query = root_query(dir.path());
        query.content = content;
        let mut hits = 0;
        let visits = std::sync::atomic::AtomicUsize::new(0);
        let started = std::time::Instant::now();
        let result = Searcher::search_with_hook(
            &query,
            &cancel,
            |event| {
                if matches!(event, SearchEvent::Hit(_)) {
                    hits += 1;
                    cancel.cancel();
                }
            },
            &|_| {
                visits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
        );
        let elapsed = started.elapsed();
        // "Promptly" is measured in work done, not in wall-clock time: a
        // loaded machine (a CI runner, a virus scanner on Windows) can
        // stall any thread for hundreds of milliseconds. The walker may
        // run ahead only by the bounded queue (32) plus the entries its
        // workers hold, far below the 2000 files. The time limit only
        // catches a hang.
        let visited = visits.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            visited < 500,
            "{visited} entries visited after cancelling at the first hit"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(30),
            "cancellation took {elapsed:?}"
        );
        assert!(matches!(result, Err(SearchError::Cancelled)));
        assert_eq!(hits, 1);
    }
}

#[test]
#[ignore = "large filesystem cancellation benchmark"]
fn cancellation_on_500k_files_under_200ms() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let dir = tempdir().unwrap();
    for directory in 0..100 {
        let child = dir.path().join(format!("dir{directory:03}"));
        fs::create_dir(&child).unwrap();
        for index in 0..5_000 {
            fs::File::create(child.join(format!("{index:05}"))).unwrap();
        }
    }
    let mut query = root_query(dir.path());
    query.attrs.kind = SearchKind::Files;
    let cancel = CancelToken::default();
    let worker_cancel = cancel.clone();
    let (sender, receiver) = sync_channel(0);
    let (release_tx, release_rx) = sync_channel(0);
    let visits = Arc::new(AtomicUsize::new(0));
    let worker_visits = Arc::clone(&visits);
    let worker = std::thread::spawn(move || {
        let mut first = true;
        Searcher::search_with_hook(
            &query,
            &worker_cancel,
            |event| {
                if first && matches!(event, SearchEvent::Hit(_)) {
                    first = false;
                    sender.send(()).unwrap();
                    release_rx.recv().unwrap();
                }
            },
            &|path: &Path| {
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.len() == 5 && name.bytes().all(|byte| byte.is_ascii_digit())
                    })
                {
                    worker_visits.fetch_add(1, Ordering::Relaxed);
                }
            },
        )
    });
    receiver.recv().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while visits.load(Ordering::Relaxed) < 34 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(visits.load(Ordering::Relaxed) >= 34);
    let started = Instant::now();
    cancel.cancel();
    release_tx.send(()).unwrap();
    assert!(matches!(
        worker.join().unwrap(),
        Err(SearchError::Cancelled)
    ));
    eprintln!("500k-file cancellation took {:?}", started.elapsed());
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "cancellation took {:?}",
        started.elapsed()
    );
}

#[test]
fn results_agree_with_find_and_grep_when_installed() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    fs::write(dir.path().join("a.txt"), b"needle").unwrap();
    fs::write(dir.path().join("nested/b.txt"), b"needle").unwrap();
    fs::write(dir.path().join("nested/c.txt"), b"other").unwrap();

    if gnu_find_installed() {
        let output = Command::new("find")
            .arg(dir.path())
            .args(["-type", "f", "-name", "*.txt"])
            .output()
            .unwrap();
        let find_results: HashSet<_> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| unified(Path::new(line)))
            .collect();
        let mut query = root_query(dir.path());
        query.attrs.kind = SearchKind::Files;
        query.name_mask = Mask::parse("*.txt").unwrap();
        let (_, events) = collect(&query, &CancelToken::default());
        let actual: HashSet<_> = events
            .iter()
            .filter_map(|event| match event {
                SearchEvent::Hit(hit) => match &hit.location {
                    Location::Local(path) => Some(unified(path)),
                    _ => None,
                },
                SearchEvent::Diagnostic(_) | SearchEvent::Progress(_) => None,
            })
            .collect();
        assert_eq!(actual, find_results);
    }
}

#[test]
fn parallel_walk_matches_find_with_depth_and_pruning() {
    let dir = tempdir().unwrap();
    for index in 0..100 {
        let child = dir.path().join(format!("dir{index:03}"));
        fs::create_dir(&child).unwrap();
        fs::create_dir(child.join("skip")).unwrap();
        fs::create_dir(child.join("nested")).unwrap();
        fs::write(child.join("one.txt"), b"one").unwrap();
        fs::write(child.join("skip/hidden.txt"), b"hidden").unwrap();
        fs::write(child.join("nested/deep.txt"), b"deep").unwrap();
    }
    if !gnu_find_installed() {
        return;
    }
    for max_depth in [2, 3] {
        let output = Command::new("find")
            .arg(dir.path())
            .args([
                "-maxdepth",
                &max_depth.to_string(),
                "(",
                "-name",
                "skip",
                "-prune",
                ")",
                "-o",
                "(",
                "-type",
                "f",
                "-name",
                "*.txt",
                "-print",
                ")",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let expected: HashSet<_> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| unified(Path::new(line)))
            .collect();
        let mut query = root_query(dir.path());
        query.max_depth = Some(max_depth);
        query.name_mask = Mask::parse("*.txt").unwrap();
        query.exclude = vec![Mask::parse("skip").unwrap()];
        query.attrs.kind = SearchKind::Files;
        let (_, events) = collect(&query, &CancelToken::default());
        let actual: HashSet<_> = events
            .into_iter()
            .filter_map(|event| match event {
                SearchEvent::Hit(SearchHit {
                    location: Location::Local(path),
                    ..
                }) => Some(unified(&path)),
                _ => None,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn content_results_agree_with_grep_when_installed() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    fs::write(dir.path().join("a.txt"), b"needle").unwrap();
    fs::write(dir.path().join("nested/b.txt"), b"needle").unwrap();
    fs::write(dir.path().join("nested/c.txt"), b"other").unwrap();
    if Command::new("grep")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        let output = Command::new("grep")
            .args(["-rl", "needle"])
            .arg(dir.path())
            .output()
            .unwrap();
        let grep_results: HashSet<_> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| unified(Path::new(line)))
            .collect();
        let mut query = root_query(dir.path());
        query.content = Some(ContentQuery::Text {
            needle: "needle".to_owned(),
            case_sensitive: true,
            whole_word: false,
            encoding: SearchEncoding::Utf8,
        });
        let (_, events) = collect(&query, &CancelToken::default());
        let actual: HashSet<_> = events
            .iter()
            .filter_map(|event| match event {
                SearchEvent::Hit(hit) => match &hit.location {
                    Location::Local(path) => Some(unified(path)),
                    _ => None,
                },
                SearchEvent::Diagnostic(_) | SearchEvent::Progress(_) => None,
            })
            .collect();
        assert_eq!(actual, grep_results);
    }
}

#[test]
#[cfg(unix)]
fn type_filter_files_directories_and_both() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("folder")).unwrap();
    fs::write(dir.path().join("folder/inner.txt"), "x").unwrap();
    fs::write(dir.path().join("plain.txt"), "x").unwrap();
    symlink("plain.txt", dir.path().join("link-to-file")).unwrap();
    symlink("folder", dir.path().join("link-to-dir")).unwrap();
    let names = |kind: SearchKind, follow: bool| {
        let mut query = root_query(dir.path());
        query.attrs.kind = kind;
        query.follow_symlinks = follow;
        // The root folder is itself a candidate (depth 0); leave it out.
        let root = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let mut names = hit_names(&collect(&query, &CancelToken::default()).1);
        names.retain(|name| *name != root);
        names
    };
    // A link is classified by itself unless links are followed.
    assert_eq!(
        names(SearchKind::Files, false),
        ["inner.txt", "link-to-dir", "link-to-file", "plain.txt"]
    );
    assert_eq!(names(SearchKind::Directories, false), ["folder"]);
    assert_eq!(
        names(SearchKind::Any, false),
        [
            "folder",
            "inner.txt",
            "link-to-dir",
            "link-to-file",
            "plain.txt"
        ]
    );
    // Followed, a link is classified by its target.
    assert_eq!(
        names(SearchKind::Files, true),
        ["inner.txt", "link-to-file", "plain.txt"]
    );
    assert_eq!(
        names(SearchKind::Directories, true),
        ["folder", "link-to-dir"]
    );
}

#[test]
fn regex_name_search_through_pattern_masks() {
    let dir = tempdir().unwrap();
    for name in ["main.rs", "Main.RS", "lib.rs", "notes.txt", "a1.log"] {
        fs::write(dir.path().join(name), "x").unwrap();
    }
    let find = |pattern: crate::Pattern| {
        let mut query = root_query(dir.path());
        query.name_mask = pattern.compile().unwrap();
        hit_names(&collect(&query, &CancelToken::default()).1)
    };
    assert_eq!(find(crate::Pattern::regex(r"\.rs$")), ["lib.rs", "main.rs"]);
    let mut insensitive = crate::Pattern::regex("^main");
    insensitive.case_sensitive = false;
    // On a case-insensitive file system "Main.RS" and "main.rs" are one file.
    let case_sensitive = !dir.path().join("MAIN.rs").exists();
    if case_sensitive {
        assert_eq!(find(insensitive), ["Main.RS", "main.rs"]);
    } else {
        assert_eq!(find(insensitive), ["main.rs"]);
    }
    assert_eq!(find(crate::Pattern::regex(r"^[a-z]\d\.")), ["a1.log"]);
    assert!(crate::Pattern::regex("(").compile().is_err());
}

#[test]
fn content_validation_reports_one_line_errors() {
    let regex = |pattern: &str| ContentQuery::Regex {
        pattern: pattern.to_owned(),
        case_sensitive: true,
        whole_word: false,
        encoding: SearchEncoding::Auto,
    };
    assert!(validate_content(&regex("a+b")).is_ok());
    let error = validate_content(&regex("(")).unwrap_err();
    assert!(!error.is_empty() && !error.contains('\n'), "{error}");
    assert!(validate_content(&text_query("(", SearchEncoding::Auto)).is_ok());
    assert!(
        validate_content(&ContentQuery::Hex {
            pattern: "CA FE".into()
        })
        .is_ok()
    );
    assert!(
        validate_content(&ContentQuery::Hex {
            pattern: "zz".into()
        })
        .is_err()
    );
}

#[test]
fn rejects_invalid_patterns_and_hex() {
    let dir = tempdir().unwrap();
    let mut query = root_query(dir.path());
    query.name_regex = Some("[".to_owned());
    assert!(matches!(
        Searcher.search(&query, &CancelToken::default(), |_| {}),
        Err(SearchError::InvalidNameRegex(_))
    ));
    query.name_regex = None;
    query.content = Some(ContentQuery::Regex {
        pattern: "(".to_owned(),
        case_sensitive: true,
        whole_word: false,
        encoding: SearchEncoding::Auto,
    });
    assert!(matches!(
        Searcher.search(&query, &CancelToken::default(), |_| {}),
        Err(SearchError::InvalidContentRegex(_))
    ));
    for pattern in ["not-hex", "", "A", "000", "+A", "AA F", "GG"] {
        query.content = Some(ContentQuery::Hex {
            pattern: pattern.to_owned(),
        });
        assert!(
            matches!(
                Searcher.search(&query, &CancelToken::default(), |_| {}),
                Err(SearchError::InvalidHexPattern)
            ),
            "{pattern}"
        );
    }
}

#[test]
fn a_content_hit_carries_the_line_with_the_first_match() {
    let dir = tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.txt"),
        "one\n  two NEEDLE here\nthree needle\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("b.bin"), [0_u8, 1, 2, 0xCA, 0xFE, 0, 9]).unwrap();
    let mut query = root_query(dir.path());
    query.content = Some(text_query("NEEDLE", SearchEncoding::Auto));
    let (_, events) = collect(&query, &CancelToken::default());
    let snippets: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SearchEvent::Hit(hit) => hit.snippet.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0].text, "two NEEDLE here");
    let range = snippets[0].range.clone().unwrap();
    assert_eq!(&snippets[0].text[range], "NEEDLE");

    query.content = Some(ContentQuery::Regex {
        pattern: r"t\w+e".into(),
        case_sensitive: false,
        whole_word: false,
        encoding: SearchEncoding::Auto,
    });
    let (_, events) = collect(&query, &CancelToken::default());
    let found = events.iter().find_map(|event| match event {
        SearchEvent::Hit(hit) => hit.snippet.clone(),
        _ => None,
    });
    assert_eq!(found.unwrap().text, "three needle");

    query.content = Some(ContentQuery::Hex {
        pattern: "CA FE".into(),
    });
    let (_, events) = collect(&query, &CancelToken::default());
    let found = events.iter().find_map(|event| match event {
        SearchEvent::Hit(hit) => hit.snippet.clone(),
        _ => None,
    });
    let found = found.unwrap();
    assert_eq!((found.text.as_str(), found.range), ("0x3", None));
}

#[test]
fn progress_is_reported_only_when_asked_for() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
    std::fs::write(dir.path().join("a/b/f.txt"), "x").unwrap();
    let mut query = root_query(dir.path());
    let (_, events) = collect(&query, &CancelToken::default());
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, SearchEvent::Progress(_)))
    );
    query.report_progress = true;
    let (_, events) = collect(&query, &CancelToken::default());
    let progress: Vec<_> = events
        .iter()
        .filter(|event| matches!(event, SearchEvent::Progress(_)))
        .collect();
    assert!(!progress.is_empty(), "the first folder is reported");
    // Reports are throttled: this tiny tree takes far less than one interval
    // per folder, so not every folder gets one.
    assert!(progress.len() < 3, "{}", progress.len());
}

#[test]
fn a_folder_that_takes_long_is_reported_again() {
    let dir = tempdir().unwrap();
    for name in ["a", "b", "c"] {
        fs::write(dir.path().join(name), "").unwrap();
    }
    let query = SearchQuery {
        report_progress: true,
        ..root_query(dir.path())
    };
    let mut reported = 0;
    walk_tree(
        dir.path(),
        0,
        None,
        false,
        &query,
        None,
        &CancelToken::default(),
        &Mutex::new(HashSet::new()),
        &WalkWork::new(),
        &mut SearchStats::default(),
        &mut |event| {
            if matches!(event, SearchEvent::Progress(_)) {
                reported += 1;
            }
        },
        // Each entry takes longer than the interval between two reports.
        &|_| std::thread::sleep(std::time::Duration::from_millis(150)),
        &ArchiveBackend::Default(Arc::new(ArchiveVfs::default())),
    )
    .unwrap();
    assert!(reported > 1, "only the report on entering the folder");
}

/// Windows drops a trailing dot or space from a path without the `\\?\`
/// prefix: the search then read `twin` for `twin.` and failed on `dir.`.
#[cfg(windows)]
#[test]
fn names_ending_in_a_dot_keep_their_own_data_and_are_walked_into() {
    let temp = tempdir().unwrap();
    let verbatim = fs::canonicalize(temp.path()).unwrap();
    fs::write(verbatim.join("twin"), "short").unwrap();
    fs::write(verbatim.join("twin."), "a longer file").unwrap();
    fs::create_dir(verbatim.join("dir.")).unwrap();
    fs::write(verbatim.join("dir.").join("inside"), "x").unwrap();

    let (_, events) = collect(&root_query(temp.path()), &CancelToken::default());

    let size = |wanted: &str| {
        events.iter().find_map(|event| match event {
            SearchEvent::Hit(hit) if hit.name == wanted => Some(hit.size),
            _ => None,
        })
    };
    assert_eq!(size("twin"), Some(5));
    assert_eq!(size("twin."), Some(13));
    assert_eq!(size("inside"), Some(1), "{events:?}");
}
