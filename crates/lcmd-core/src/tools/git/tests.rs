use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{
    BranchInfo, CellKind, GitMark, GitService, GitStatus, GitView, GitWatchPlan, Head, Staging,
    parse_status,
};

fn records(records: &[&str]) -> Vec<u8> {
    let mut output = Vec::new();
    for record in records {
        output.extend_from_slice(record.as_bytes());
        output.push(0);
    }
    output
}

fn parse(records_list: &[&str]) -> GitStatus {
    parse_status(PathBuf::from("/repo"), &records(records_list))
}

fn mark_of(status: &GitStatus, path: &str) -> Option<GitMark> {
    let is_dir = path.ends_with('/');
    status
        .lookup(Path::new(path.trim_end_matches('/')), is_dir)
        .map(|cell| cell.mark)
}

const H: &str = "1111111111111111111111111111111111111111";

fn ordinary(xy: &str, sub: &str, path: &str) -> String {
    format!("1 {xy} {sub} 100644 100644 100644 {H} {H} {path}")
}

#[test]
fn ordinary_records_map_the_xy_codes() {
    // (XY, expected mark, expected staging)
    let table = [
        (".M", GitMark::Modified, Staging::Unstaged),
        ("M.", GitMark::Modified, Staging::Staged),
        ("MM", GitMark::Modified, Staging::Both),
        ("TM", GitMark::Modified, Staging::Both),
        ("A.", GitMark::Added, Staging::Staged),
        ("AM", GitMark::Added, Staging::Both),
        (".A", GitMark::Added, Staging::Unstaged),
        (".D", GitMark::Deleted, Staging::Unstaged),
        ("D.", GitMark::Deleted, Staging::Staged),
        ("AD", GitMark::Deleted, Staging::Both),
        ("R.", GitMark::Renamed, Staging::Staged),
    ];
    for (xy, mark, staging) in table {
        let status = parse(&[&ordinary(xy, "N...", "file.txt")]);
        let file = status.file(Path::new("file.txt")).unwrap();
        assert_eq!((file.mark, file.staging), (mark, staging), "{xy}");
        assert!(status.is_dirty());
    }
}

#[test]
fn paths_keep_spaces_newlines_and_non_utf8_bytes() {
    let status = parse(&[
        &ordinary(".M", "N...", "with space.txt"),
        &ordinary(".M", "N...", "two\nlines"),
        "? dir with space/",
    ]);
    assert_eq!(mark_of(&status, "with space.txt"), Some(GitMark::Modified));
    assert_eq!(mark_of(&status, "two\nlines"), Some(GitMark::Modified));
    assert_eq!(
        mark_of(&status, "dir with space/"),
        Some(GitMark::Untracked)
    );
    assert_eq!(
        mark_of(&status, "dir with space/inside"),
        Some(GitMark::Untracked)
    );

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut output = "? ".to_owned().into_bytes();
        output.extend_from_slice(b"caf\xe9.txt");
        output.push(0);
        let status = parse_status(PathBuf::from("/repo"), &output);
        let name = OsStr::from_bytes(b"caf\xe9.txt");
        assert_eq!(
            status.lookup(Path::new(name), false).map(|cell| cell.mark),
            Some(GitMark::Untracked)
        );
    }
}

#[test]
fn renamed_and_copied_records_carry_the_original_path() {
    let renamed = format!("2 R. N... 100644 100644 100644 {H} {H} R100 new name.txt");
    let status = parse(&[&renamed, "old name.txt"]);
    let file = status.file(Path::new("new name.txt")).unwrap();
    assert_eq!(file.mark, GitMark::Renamed);
    assert_eq!(file.original.as_deref(), Some(Path::new("old name.txt")));
    assert!(
        status.file(Path::new("old name.txt")).is_none(),
        "the original is not a record of its own"
    );

    let copied = format!("2 C. N... 100644 100644 100644 {H} {H} C75 copy.txt");
    let status = parse(&[&copied, "source.txt", &ordinary(".M", "N...", "after.txt")]);
    assert_eq!(mark_of(&status, "copy.txt"), Some(GitMark::Added));
    assert_eq!(
        status
            .file(Path::new("copy.txt"))
            .unwrap()
            .original
            .as_deref(),
        Some(Path::new("source.txt"))
    );
    assert_eq!(
        mark_of(&status, "after.txt"),
        Some(GitMark::Modified),
        "the record after a rename is read as a record"
    );
}

#[test]
fn unmerged_untracked_and_ignored_records() {
    let unmerged = format!("u UU N... 100644 100644 100644 100644 {H} {H} {H} both.txt");
    let status = parse(&[
        &unmerged,
        "? new.txt",
        "! build.log",
        "? untracked-dir/",
        "! target/",
    ]);
    assert_eq!(mark_of(&status, "both.txt"), Some(GitMark::Conflicted));
    assert_eq!(mark_of(&status, "new.txt"), Some(GitMark::Untracked));
    assert_eq!(mark_of(&status, "build.log"), Some(GitMark::Ignored));
    assert_eq!(mark_of(&status, "untracked-dir/"), Some(GitMark::Untracked));
    assert_eq!(mark_of(&status, "target/"), Some(GitMark::Ignored));
    assert_eq!(
        status
            .lookup(Path::new("target/debug/app"), false)
            .map(|cell| (cell.mark, cell.kind)),
        Some((GitMark::Ignored, CellKind::Inherited))
    );
    assert!(status.is_dirty());

    // Ignored files alone leave the tree clean.
    let ignored_only = parse(&["! build.log", "! target/"]);
    assert!(!ignored_only.is_dirty());
}

#[test]
fn submodules_show_their_own_status() {
    let status = parse(&[
        &ordinary(".M", "SC.U", "vendor/lib"),
        &ordinary(".M", "N...", "a"),
    ]);
    let file = status.file(Path::new("vendor/lib")).unwrap();
    assert_eq!(file.mark, GitMark::Modified);
    assert!(file.submodule);
    assert!(!status.file(Path::new("a")).unwrap().submodule);
    assert_eq!(
        status
            .lookup(Path::new("vendor"), true)
            .map(|cell| (cell.mark, cell.kind)),
        Some((GitMark::Modified, CellKind::Contains))
    );
}

#[test]
fn folders_aggregate_what_is_below_them() {
    let unmerged =
        format!("u UU N... 100644 100644 100644 100644 {H} {H} {H} deep/er/conflict.txt");
    let status = parse(&[
        &ordinary(".M", "N...", "src/a.rs"),
        "? src/new/",
        "! src/target/",
        &unmerged,
        "! only-ignored/cache.bin",
    ]);
    let cell = |path: &str| {
        status
            .lookup(Path::new(path), true)
            .map(|cell| (cell.mark, cell.kind))
    };
    assert_eq!(cell("src"), Some((GitMark::Modified, CellKind::Contains)));
    assert_eq!(
        cell("deep"),
        Some((GitMark::Conflicted, CellKind::Contains))
    );
    assert_eq!(
        cell("deep/er"),
        Some((GitMark::Conflicted, CellKind::Contains))
    );
    assert_eq!(cell("src/new"), Some((GitMark::Untracked, CellKind::Own)));
    assert_eq!(cell("only-ignored"), None, "ignored files are not changes");
    assert_eq!(cell("clean"), None);
    // A file is never an aggregate.
    assert_eq!(status.lookup(Path::new("src"), false), None);
}

#[test]
fn a_conflict_outranks_a_change_in_the_same_folder() {
    let unmerged = format!("u UU N... 100644 100644 100644 100644 {H} {H} {H} dir/c.txt");
    for order in [
        [ordinary(".M", "N...", "dir/m.txt"), unmerged.clone()],
        [unmerged.clone(), ordinary(".M", "N...", "dir/m.txt")],
    ] {
        let status = parse(&[&order[0], &order[1]]);
        assert_eq!(mark_of(&status, "dir/"), Some(GitMark::Conflicted));
    }
}

#[test]
fn branch_headers() {
    type Case<'a> = (
        &'a [&'a str],
        Option<Head>,
        Option<&'a str>,
        Option<(u32, u32)>,
    );
    let table: &[Case] = &[
        (
            &[
                "# branch.oid 1111111111111111111111111111111111111111",
                "# branch.head main",
                "# branch.upstream origin/main",
                "# branch.ab +2 -1",
            ],
            Some(Head::Branch("main".into())),
            Some("origin/main"),
            Some((2, 1)),
        ),
        (
            &[
                "# branch.oid 1111111111111111111111111111111111111111",
                "# branch.head feature/x y",
            ],
            Some(Head::Branch("feature/x y".into())),
            None,
            None,
        ),
        (
            &[
                "# branch.oid abcdef0123456789abcdef0123456789abcdef01",
                "# branch.head (detached)",
            ],
            Some(Head::Detached("abcdef0".into())),
            None,
            None,
        ),
        (
            &["# branch.oid (initial)", "# branch.head main"],
            Some(Head::Unborn("main".into())),
            None,
            None,
        ),
        (&[], None, None, None),
        (
            &["# branch.head main", "# branch.ab +x -y"],
            Some(Head::Branch("main".into())),
            None,
            None,
        ),
    ];
    for (headers, head, upstream, counts) in table {
        let status = parse(headers);
        assert_eq!(
            status.branch,
            BranchInfo {
                head: head.clone(),
                upstream: upstream.map(str::to_owned),
                ahead_behind: *counts,
            },
            "{headers:?}"
        );
    }
}

#[test]
fn malformed_and_unknown_records_are_skipped() {
    let status = parse(&[
        "# unknown header",
        "1 .M",
        "x something",
        "u too short",
        "?",
        &ordinary(".M", "N...", "kept.txt"),
    ]);
    assert_eq!(status.len(), 1);
    assert_eq!(mark_of(&status, "kept.txt"), Some(GitMark::Modified));
    assert!(parse(&[]).is_empty());
}

#[test]
fn the_view_prefixes_names_and_ranks_marks() {
    let status = Arc::new(parse(&[
        &ordinary(".M", "N...", "src/a.rs"),
        "? src/b.rs",
        "! src/c.log",
    ]));
    let view = GitView {
        status,
        prefix: PathBuf::from("src"),
    };
    let cell = |name: &str| view.cell(OsStr::new(name), false).map(|cell| cell.mark);
    assert_eq!(cell("a.rs"), Some(GitMark::Modified));
    assert_eq!(cell("b.rs"), Some(GitMark::Untracked));
    assert_eq!(cell("c.log"), Some(GitMark::Ignored));
    assert_eq!(cell("d.rs"), None);
    assert!(view.rank(OsStr::new("a.rs"), false) < view.rank(OsStr::new("b.rs"), false));
    assert!(view.rank(OsStr::new("c.log"), false) < view.rank(OsStr::new("d.rs"), false));
    assert_eq!(GitMark::Conflicted.symbol(), "U");
}

#[test]
fn arrows_show_only_nonzero_counts() {
    assert_eq!(super::arrows(2, 1), "\u{2191}2 \u{2193}1");
    assert_eq!(super::arrows(0, 3), "\u{2193}3");
    assert_eq!(super::arrows(4, 0), "\u{2191}4");
    assert_eq!(super::arrows(0, 0), "");
}

// --- Real repositories ---------------------------------------------------------

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// A `git` for preparing test repositories that reads none of the developer's
/// configuration.
fn test_git(dir: &Path) -> Command {
    let home = std::env::temp_dir().join("lcmd-git-tests-no-home");
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

fn git(dir: &Path, args: &[&str]) {
    let output = test_git(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository with one commit holding `tracked.txt`, `staged-base.txt`,
/// `sub/inner.txt` and `.gitignore` (`*.log`, `build/`), then changes: a modified,
/// a staged new, an untracked and an ignored file, an untracked and an ignored
/// folder, and a change below `sub`.
fn sample_repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    std::fs::write(root.join(".gitignore"), "*.log\nbuild/\n").unwrap();
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/inner.txt"), "inner\n").unwrap();
    std::fs::write(root.join("clean.txt"), "clean\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "first"]);

    std::fs::write(root.join("tracked.txt"), "two\n").unwrap();
    std::fs::write(root.join("staged.txt"), "new\n").unwrap();
    git(root, &["add", "staged.txt"]);
    std::fs::write(root.join("untracked.txt"), "u\n").unwrap();
    std::fs::write(root.join("debug.log"), "log\n").unwrap();
    std::fs::create_dir(root.join("build")).unwrap();
    std::fs::write(root.join("build/out.o"), "o\n").unwrap();
    std::fs::create_dir(root.join("newdir")).unwrap();
    std::fs::write(root.join("newdir/file.txt"), "n\n").unwrap();
    std::fs::write(root.join("sub/inner.txt"), "changed\n").unwrap();
    dir
}

#[test]
fn a_real_repository_reports_each_kind_of_status() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let dir = sample_repository();
    let root = dir.path();
    let service = GitService::new();
    let view = service.query(root).unwrap().expect("a repository");
    assert_eq!(view.prefix, PathBuf::new());
    let mark = |name: &str, is_dir: bool| {
        view.cell(OsStr::new(name), is_dir)
            .map(|cell| (cell.mark, cell.kind))
    };
    assert_eq!(
        mark("tracked.txt", false),
        Some((GitMark::Modified, CellKind::Own))
    );
    assert_eq!(
        mark("staged.txt", false),
        Some((GitMark::Added, CellKind::Own))
    );
    assert_eq!(
        mark("untracked.txt", false),
        Some((GitMark::Untracked, CellKind::Own))
    );
    assert_eq!(
        mark("debug.log", false),
        Some((GitMark::Ignored, CellKind::Own))
    );
    assert_eq!(mark("build", true), Some((GitMark::Ignored, CellKind::Own)));
    assert_eq!(
        mark("newdir", true),
        Some((GitMark::Untracked, CellKind::Own))
    );
    assert_eq!(
        mark("sub", true),
        Some((GitMark::Modified, CellKind::Contains))
    );
    assert_eq!(mark("clean.txt", false), None);
    assert!(view.status.is_dirty());
    assert_eq!(
        view.status.branch.head,
        Some(Head::Branch("main".to_owned()))
    );
    assert_eq!(view.status.branch.ahead_behind, None, "no upstream");

    // A folder inside the repository: the prefix locates its entries.
    let inner = service.query(&root.join("sub")).unwrap().unwrap();
    assert_eq!(inner.prefix, PathBuf::from("sub/"));
    assert_eq!(
        inner
            .cell(OsStr::new("inner.txt"), false)
            .map(|cell| cell.mark),
        Some(GitMark::Modified)
    );
    // An untracked folder: its content inherits the mark.
    let untracked = service.query(&root.join("newdir")).unwrap().unwrap();
    assert_eq!(
        untracked
            .cell(OsStr::new("file.txt"), false)
            .map(|cell| (cell.mark, cell.kind)),
        Some((GitMark::Untracked, CellKind::Inherited))
    );
}

#[test]
fn a_clean_repository_and_a_folder_outside_one() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let service = GitService::new();
    assert!(
        service.query(dir.path()).unwrap().is_none(),
        "no repository"
    );
    git(dir.path(), &["init", "-q"]);
    let view = service.query(dir.path()).unwrap().unwrap();
    assert!(!view.status.is_dirty());
    assert_eq!(
        view.status.branch.head,
        Some(Head::Unborn("main".to_owned())),
        "no commits yet"
    );
}

#[test]
fn a_request_answers_from_a_worker_thread() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let dir = sample_repository();
    let service = GitService::new();
    let (sender, receiver) = std::sync::mpsc::channel();
    let started = std::thread::current().id();
    service.request(dir.path().to_path_buf(), move |outcome| {
        let _ = sender.send((std::thread::current().id(), outcome));
    });
    let (thread, outcome) = receiver.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_ne!(thread, started, "the callback runs on the worker");
    assert!(outcome.unwrap().status.is_dirty());

    // The second request is answered from the cache first, then freshly.
    let (sender, receiver) = std::sync::mpsc::channel();
    service.request(dir.path().to_path_buf(), move |outcome| {
        let _ = sender.send(outcome.is_some());
    });
    assert!(receiver.recv_timeout(Duration::from_secs(60)).unwrap());
    assert!(receiver.recv_timeout(Duration::from_secs(60)).unwrap());
}

#[test]
fn runs_in_one_repository_are_spaced_by_the_minimum_interval() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let dir = sample_repository();
    let interval = Duration::from_millis(400);
    let service = GitService::with_program("git", Duration::from_secs(60), interval);
    let (sender, receiver) = std::sync::mpsc::channel();
    let start = Instant::now();
    // Three requests at once: a first run, then one more run for the other two.
    for _ in 0..3 {
        let sender = sender.clone();
        service.request(dir.path().to_path_buf(), move |outcome| {
            let _ = sender.send((Instant::now(), outcome.is_some()));
        });
    }
    drop(sender);
    let replies: Vec<_> = receiver.iter().collect();
    assert!(replies.iter().all(|(_, some)| *some));
    let last = replies.iter().map(|(at, _)| *at).max().unwrap();
    assert!(
        last.duration_since(start) >= interval,
        "a second run waited for the interval"
    );
}

/// Sets the modification time of `path` back a year without changing its content:
/// `git status` has to hash the file again (through any clean filter).
fn make_stat_dirty(path: &Path) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    let past = std::time::SystemTime::now() - Duration::from_hours(365 * 24);
    file.set_modified(past).unwrap();
}

#[test]
fn repository_filter_drivers_never_run() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let markers = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    for name in ["clean.txt", "process.txt", "required.txt"] {
        std::fs::write(root.join(name), "content\n").unwrap();
    }
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "first"]);
    // Drivers added after the commit, so that preparing the repository runs none.
    let marker = |name: &str| markers.path().join(name);
    let touch = |name: &str| format!("touch '{}'; cat", marker(name).display());
    git(
        root,
        &["config", "filter.dotted.name.clean", &touch("clean")],
    );
    git(
        root,
        &["config", "filter.dotted.name.smudge", &touch("smudge")],
    );
    git(
        root,
        &[
            "config",
            "filter.proc.process",
            &format!("touch '{}'", marker("process").display()),
        ],
    );
    git(root, &["config", "filter.proc.required", "true"]);
    git(root, &["config", "filter.req.clean", &touch("required")]);
    git(root, &["config", "filter.req.required", "true"]);
    std::fs::write(
        root.join(".gitattributes"),
        "clean.txt filter=dotted.name\nprocess.txt filter=proc\nrequired.txt filter=req\n",
    )
    .unwrap();
    for name in ["clean.txt", "process.txt", "required.txt"] {
        make_stat_dirty(&root.join(name));
    }

    let view = GitService::new()
        .query(root)
        .unwrap()
        .expect("the status is read");
    let mark = |name: &str| view.cell(OsStr::new(name), false).map(|cell| cell.mark);
    assert_eq!(mark(".gitattributes"), Some(GitMark::Untracked));
    for name in ["clean.txt", "process.txt", "required.txt"] {
        assert_eq!(mark(name), None, "{name} is unchanged without its filter");
    }
    for name in ["clean", "smudge", "process", "required"] {
        assert!(!marker(name).exists(), "the {name} driver was started");
    }
}

#[test]
fn a_partial_clone_never_fetches_missing_objects() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let markers = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let clone = dir.path().join("clone");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "-q"]);
    let lines = (1..2000)
        .map(|line| line.to_string() + "\n")
        .collect::<String>();
    std::fs::write(source.join("big.txt"), &lines).unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-q", "-m", "first"]);
    git(&source, &["config", "uploadpack.allowFilter", "true"]);
    let url = format!("file://{}", source.display());
    let clone_arg = clone.display().to_string();
    git(
        dir.path(),
        &[
            "clone",
            "-q",
            "--no-local",
            "--no-checkout",
            "--filter=blob:none",
            &url,
            &clone_arg,
        ],
    );
    // A staged rename of the blob that was not fetched: rename detection needs it.
    git(&clone, &["read-tree", "HEAD"]);
    std::fs::write(clone.join("moved.txt"), &lines[..lines.len() - 20]).unwrap();
    git(&clone, &["update-index", "--add", "moved.txt"]);
    git(&clone, &["update-index", "--force-remove", "big.txt"]);
    let marker = markers.path().join("ssh");
    git(
        &clone,
        &["config", "remote.origin.url", "ssh://example.invalid/x"],
    );
    git(
        &clone,
        &[
            "config",
            "core.sshCommand",
            &format!("touch '{}'; false", marker.display()),
        ],
    );
    git(&clone, &["config", "protocol.ssh.allow", "always"]);

    // Fetching is refused, so git cannot answer: the folder shows no marks.
    let _ = GitService::new().query(&clone);
    assert!(!marker.exists(), "the repository's ssh command was started");
}

#[test]
fn a_broken_config_shows_nothing() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let config = dir.path().join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("[filter \"x\"\n");
    std::fs::write(&config, text).unwrap();
    let service = GitService::new();
    assert!(matches!(service.query(dir.path()), Ok(None)));
}

#[test]
fn override_args_switch_off_every_driver_and_protocol() {
    use super::service::override_args;
    let to_strings = |args: Vec<std::ffi::OsString>| -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect()
    };
    assert_eq!(override_args(b"").unwrap().len(), 0);
    let args = override_args(
        b"filter.a.b.clean\0filter.a.b.smudge\0filter.Lfs.process\0protocol.ssh.allow\0",
    )
    .unwrap();
    assert_eq!(
        to_strings(args),
        [
            "-c",
            "filter.Lfs.clean=",
            "-c",
            "filter.Lfs.smudge=",
            "-c",
            "filter.Lfs.process=",
            "-c",
            "filter.Lfs.required=false",
            "-c",
            "filter.a.b.clean=",
            "-c",
            "filter.a.b.smudge=",
            "-c",
            "filter.a.b.process=",
            "-c",
            "filter.a.b.required=false",
            "-c",
            "protocol.ssh.allow=never",
        ]
    );
    // `-c` splits at the first `=`: such a driver cannot be switched off.
    assert!(override_args(b"filter.a=b.clean\0").is_err());
    assert!(override_args(b"protocol.x=y.allow\0").is_err());
    let many: Vec<u8> = (0..=super::service::MAX_OVERRIDES)
        .flat_map(|index| format!("filter.f{index}.clean\0").into_bytes())
        .collect();
    assert!(override_args(&many).is_err());
}

#[cfg(unix)]
mod fake_git {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A script that stands in for `git`. Another test thread that forks while the
    /// file is open for writing makes the first `exec` fail with "text file
    /// busy": run it once (as a probe that does nothing) until it starts.
    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("fake-git");
        std::fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$FAKE_GIT_PROBE\" = 1 ] && exit 0\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < deadline {
            match Command::new(&path).env("FAKE_GIT_PROBE", "1").status() {
                Ok(_) => return path,
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        panic!("the fake git does not start");
    }

    #[test]
    fn a_hanging_git_times_out_without_blocking_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let fake = script(dir.path(), "sleep 30");
        let service = GitService::with_program(fake, Duration::from_millis(300), Duration::ZERO);
        let (sender, receiver) = std::sync::mpsc::channel();
        let started = Instant::now();
        service.request(dir.path().to_path_buf(), move |outcome| {
            let _ = sender.send(outcome.is_some());
        });
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "request returns at once"
        );
        let answer = receiver.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(!answer, "a timeout shows nothing");
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "the sleeping git was waited for until the timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the sleeping git was given up on"
        );
    }

    #[test]
    fn a_failing_git_shows_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        // What git says about a repository owned by another user.
        let fake = script(
            dir.path(),
            "echo 'fatal: detected dubious ownership' >&2; exit 128",
        );
        let service = GitService::with_program(fake, Duration::from_secs(60), Duration::ZERO);
        assert!(service.query(dir.path()).unwrap().is_none());
    }

    #[test]
    fn a_missing_git_is_an_error_and_a_plain_folder_needs_no_git() {
        let dir = tempfile::tempdir().unwrap();
        let service = GitService::with_program(
            dir.path().join("no-such-git"),
            Duration::from_secs(1),
            Duration::ZERO,
        );
        // Not in a working tree: git is never started.
        assert!(service.query(dir.path()).unwrap().is_none());
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        assert!(matches!(
            service.query(dir.path()),
            Err(super::super::service::GitError::Unavailable(_))
        ));
        let (sender, receiver) = std::sync::mpsc::channel();
        service.request(dir.path().to_path_buf(), move |outcome| {
            let _ = sender.send(outcome.is_none());
        });
        assert!(receiver.recv_timeout(Duration::from_secs(60)).unwrap());
    }

    #[test]
    fn git_is_started_with_a_safe_argument_list() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let log = dir.path().join("args.log");
        // Records the arguments and the environment, then fails.
        let fake = script(
            dir.path(),
            &format!(
                "printf '%s\\n' \"$@\" >> '{log}'; echo \"OPTIONAL_LOCKS=$GIT_OPTIONAL_LOCKS\" >> '{log}'; exit 1",
                log = log.display()
            ),
        );
        let service = GitService::with_program(fake, Duration::from_secs(60), Duration::ZERO);
        let _ = service.query(dir.path());
        let text = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "--no-optional-locks",
                "-C",
                &dir.path().display().to_string(),
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "protocol.allow=never",
                "-c",
                "status.submoduleSummary=false",
                "rev-parse",
                "--show-toplevel",
                "--show-prefix",
                "OPTIONAL_LOCKS=0",
            ]
        );
    }

    /// A fake that answers `rev-parse` for `root` and runs `config_body` for the
    /// configuration query; it records the arguments of `status` in `status.log`.
    fn repository_fake(root: &Path, config_body: &str) -> PathBuf {
        std::fs::create_dir(root.join(".git")).unwrap();
        script(
            root,
            &format!(
                "case \" $* \" in\n\
                 *' rev-parse '*) printf '%s\\n\\n' '{root}' ;;\n\
                 *' config '*) {config_body} ;;\n\
                 *' status '*) printf '%s\\n' \"$@\" > '{root}/status.log' ;;\n\
                 esac",
                root = root.display()
            ),
        )
    }

    #[test]
    fn a_failing_config_query_skips_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let fake = repository_fake(dir.path(), "exit 128");
        let service = GitService::with_program(fake, Duration::from_secs(60), Duration::ZERO);
        assert!(service.query(dir.path()).is_err());
        let (sender, receiver) = std::sync::mpsc::channel();
        service.request(dir.path().to_path_buf(), move |outcome| {
            let _ = sender.send(outcome.is_none());
        });
        assert!(receiver.recv_timeout(Duration::from_secs(60)).unwrap());
        assert!(!dir.path().join("status.log").exists(), "status never ran");
    }

    #[test]
    fn a_driver_that_cannot_be_switched_off_skips_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let fake = repository_fake(dir.path(), "printf 'filter.a=b.clean\\0'");
        let service = GitService::with_program(fake, Duration::from_secs(60), Duration::ZERO);
        assert!(matches!(
            service.query(dir.path()),
            Err(super::super::service::GitError::Unsafe(_))
        ));
        assert!(!dir.path().join("status.log").exists(), "status never ran");
    }

    #[test]
    fn listed_drivers_are_switched_off_for_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let fake = repository_fake(dir.path(), "printf 'filter.x.y.clean\\0'");
        let service = GitService::with_program(fake, Duration::from_secs(60), Duration::ZERO);
        assert!(service.query(dir.path()).unwrap().is_some());
        let log = std::fs::read_to_string(dir.path().join("status.log")).unwrap();
        let args: Vec<_> = log.lines().collect();
        let status = args.iter().position(|arg| *arg == "status").unwrap();
        assert_eq!(
            args[status - 8..status],
            [
                "-c",
                "filter.x.y.clean=",
                "-c",
                "filter.x.y.smudge=",
                "-c",
                "filter.x.y.process=",
                "-c",
                "filter.x.y.required=false",
            ]
        );
        assert!(args.contains(&"--ignore-submodules=dirty"));
    }
}

#[test]
fn a_watch_plan_changes_with_commit_staging_and_checkout_but_not_with_reading() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let repository = sample_repository();
    let root = repository.path().to_path_buf();
    let plan = || GitWatchPlan::read(&root, &[]).unwrap();

    let before = plan();
    assert!(before.folders().contains(&root.join(".git")));
    assert!(before.folders().contains(&root.join(".git/refs/heads")));
    // Lock files and a status that writes nothing change nothing.
    std::fs::write(root.join(".git/index.lock"), "").unwrap();
    git(&root, &["--no-optional-locks", "status"]);
    std::fs::remove_file(root.join(".git/index.lock")).unwrap();
    assert_eq!(plan(), before);

    git(&root, &["add", "tracked.txt"]);
    let staged = plan();
    assert_ne!(staged, before, "staging");
    git(&root, &["commit", "-q", "-m", "second"]);
    let committed = plan();
    assert_ne!(committed, staged, "commit");
    git(&root, &["checkout", "-q", "-b", "feature/x"]);
    let branched = plan();
    assert_ne!(branched, committed, "checkout");
    assert!(
        branched
            .folders()
            .contains(&root.join(".git/refs/heads/feature"))
    );
    // Only refs packed: the folder above tells when one appears.
    git(&root, &["pack-refs", "--all"]);
    let packed = plan();
    assert_ne!(packed, branched);
    assert!(
        packed
            .folders()
            .iter()
            .any(|folder| root.join(".git/refs").starts_with(folder)
                || folder.starts_with(root.join(".git/refs")))
    );
}

#[test]
fn a_watch_plan_follows_the_git_file_of_a_worktree_and_of_submodules() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let repository = sample_repository();
    let root = repository.path().to_path_buf();

    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            tree.to_str().unwrap(),
        ],
    );
    let plan = GitWatchPlan::read(&tree, &[]).unwrap();
    let ends = |plan: &GitWatchPlan, tail: &str| {
        plan.folders().iter().any(|folder| folder.ends_with(tail))
    };
    assert!(ends(&plan, ".git/worktrees/tree"), "{:?}", plan.folders());
    std::fs::write(tree.join("clean.txt"), "new\n").unwrap();
    git(&tree, &["commit", "-q", "-a", "-m", "in the worktree"]);
    assert_ne!(GitWatchPlan::read(&tree, &[]).unwrap(), plan);

    let source = sample_repository();
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            source.path().to_str().unwrap(),
            "module",
        ],
    );
    let module = root.join("module");
    let inside = GitWatchPlan::read(&module, &[]).unwrap();
    assert!(
        inside
            .folders()
            .iter()
            .any(|folder| folder.ends_with("modules/module")),
        "{:?}",
        inside.folders()
    );
    let outer = GitWatchPlan::read(&root, &[]).unwrap();
    std::fs::write(module.join("clean.txt"), "new\n").unwrap();
    git(&module, &["commit", "-q", "-a", "-m", "in the submodule"]);
    assert_ne!(GitWatchPlan::read(&module, &[]).unwrap(), inside);
    assert_ne!(GitWatchPlan::read(&root, &[]).unwrap(), outer);
}

#[test]
fn a_watch_plan_keeps_to_the_git_folder_and_needs_one() {
    let dir = tempfile::tempdir().unwrap();
    assert!(GitWatchPlan::read(dir.path(), &[]).is_none());
    let git_dir = dir.path().join(".git");
    std::fs::create_dir(&git_dir).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/../../../etc/passwd\n").unwrap();
    std::fs::write(dir.path().join(".gitmodules"), "path = ../../x\n").unwrap();
    let plan = GitWatchPlan::read(dir.path(), &["../../..".to_owned()]).unwrap();
    assert_eq!(plan.folders(), [git_dir]);
}
