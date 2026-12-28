use super::*;
use crate::vfs::NameRules;
use proptest::prelude::*;

/// The name rules to test on this host. `windows: false` builds `PathBuf`s
/// with `/`-only separators in mind and is meaningless on a Windows host
/// (where `\` separates `PathBuf` components), so there only `true` is run.
fn hosts() -> Vec<bool> {
    if cfg!(windows) {
        vec![true]
    } else {
        vec![false, true]
    }
}

/// A path with its components joined by `/`, whatever the host separator.
fn slashed(path: &std::path::Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn shown(raw: &[u8], windows: bool) -> (String, bool) {
    let normalized = normalize(raw, windows).unwrap();
    (slashed(&normalized.path), normalized.changed)
}

#[test]
fn ordinary_and_unix_names_are_kept() {
    for windows in hosts() {
        assert_eq!(shown(b"a/b.txt", windows), ("a/b.txt".into(), false));
        // `./` prefixes, doubled and trailing slashes are no change.
        assert_eq!(shown(b"./a//b/./", windows), ("a/b".into(), false));
        assert_eq!(shown(b"./", windows), (String::new(), false));
    }
    // Maildir and host names: `:` is a name character on Unix (and `\` too:
    // on a Windows host the Unix rules cannot be shown with a `PathBuf`).
    if !cfg!(windows) {
        assert_eq!(
            shown(b"./mail/cur/1256386342.M1P2.host,S=1574,W=1623:2,ST", false),
            (
                "mail/cur/1256386342.M1P2.host,S=1574,W=1623:2,ST".into(),
                false
            )
        );
        assert_eq!(
            shown(b"fp/www.example:80.cnf", false),
            ("fp/www.example:80.cnf".into(), false)
        );
        assert_eq!(shown(b"a\\b", false), ("a\\b".into(), false));
    }
}

#[test]
fn roots_drives_and_parents_are_resolved_inside_the_archive() {
    let outside = outside_folder_name();
    for windows in hosts() {
        assert_eq!(shown(b"/var/www/x", windows), ("var/www/x".into(), true));
        assert_eq!(
            shown(b"//server/share/x", windows),
            ("server/share/x".into(), true)
        );
        assert_eq!(shown(b"C:/Users/x", windows), ("Users/x".into(), true));
        assert_eq!(shown(b"a/../b", windows), ("b".into(), true));
        assert_eq!(shown(b"a/b/../../c", windows), ("c".into(), true));
        assert_eq!(
            shown(b"../../etc/passwd", windows),
            (format!("{outside}/etc/passwd"), true)
        );
        assert_eq!(
            shown(b"a/../../x/../y", windows),
            (format!("{outside}/y"), true)
        );
        assert_eq!(shown(b"..", windows), (outside.clone(), true));
    }
}

#[test]
fn unrepresentable_names_are_refused() {
    assert_eq!(normalize(b"a\0b", cfg!(windows)), Err(NameRefusal::Nul));
    assert_eq!(
        normalize(&vec![b'a'; MAX_NAME_BYTES + 1], cfg!(windows)),
        Err(NameRefusal::TooLong)
    );
    // The longest name kept: 4096 bytes in components of 255.
    let long = vec!["x".repeat(255); 16].join("/");
    assert!(long.len() <= MAX_NAME_BYTES);
    assert_eq!(
        normalize(long.as_bytes(), cfg!(windows))
            .unwrap()
            .path
            .components()
            .count(),
        16
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_names_keep_their_bytes_on_unix() {
    use std::os::unix::ffi::OsStrExt;
    let normalized = normalize(b"dir/caf\xe9.txt", false).unwrap();
    assert!(!normalized.changed);
    assert_eq!(normalized.path.as_os_str().as_bytes(), b"dir/caf\xe9.txt");
    assert_eq!(display_raw(b"dir/caf\xe9.txt"), "dir/caf\\xE9.txt");
}

#[test]
fn non_utf8_names_are_escaped_on_windows() {
    assert_eq!(
        shown(b"caf\xe9 100%.txt", true),
        ("caf%E9 100%25.txt".into(), true)
    );
    // UTF-8 names keep their `%`.
    assert_eq!(shown(b"100%.txt", true), ("100%.txt".into(), false));
}

#[test]
fn windows_mapping_makes_valid_windows_names() {
    let cases = [
        ("www.example:80.cnf", "www.example\u{FF1A}80.cnf"),
        ("1623:2,ST", "1623\u{FF1A}2,ST"),
        (
            "a<b>c\"d|e?f*g\\h",
            "a\u{FF1C}b\u{FF1E}c\u{FF02}d\u{FF5C}e\u{FF1F}f\u{FF0A}g\u{FF3C}h",
        ),
        ("bell\u{7}", "bell\u{2407}"),
        ("dots...", "dots..\u{FF0E}"),
        ("space ", "space\u{2420}"),
        ("CON", "CON_"),
        ("con.txt", "con_.txt"),
        ("NUL .txt", "NUL_ .txt"),
        ("Com1.tar.gz", "Com1_.tar.gz"),
        ("LPT9", "LPT9_"),
        ("CON.", "CON_\u{FF0E}"),
    ];
    for (name, expected) in cases {
        let mapped = windows_component(name);
        assert_eq!(mapped, expected, "{name}");
        assert_eq!(NameRules::windows().validate(&mapped), Ok(()), "{name}");
    }
    for name in ["console", "CONSOLE.txt", "COM10", "a.CON", "nul-x", "x"] {
        assert!(
            matches!(windows_component(name), Cow::Borrowed(_)),
            "{name}"
        );
    }
    let (path, changed) = shown(b"fp/www.example:80.cnf", true);
    assert_eq!(path, "fp/www.example\u{FF1A}80.cnf");
    assert!(changed);
}

fn placed(names: &mut MemberNames, raw: &str, is_dir: bool) -> (String, bool, bool) {
    let placement = names.place_tracked(raw.as_bytes(), is_dir).unwrap();
    (
        slashed(&placement.path),
        placement.changed,
        placement.replaces,
    )
}

#[test]
fn collisions_keep_both_members() {
    let mut names = MemberNames::new(cfg!(windows));
    assert_eq!(
        placed(&mut names, "a.txt", false),
        ("a.txt".into(), false, false)
    );
    assert_eq!(
        placed(&mut names, "/a.txt", false),
        ("a (2).txt".into(), true, false)
    );
    assert_eq!(
        placed(&mut names, "x/../a.txt", false),
        ("a (3).txt".into(), true, false)
    );
    // A file where a folder is, and a folder where a file is.
    assert_eq!(
        placed(&mut names, "d/f", false),
        ("d/f".into(), false, false)
    );
    assert_eq!(
        placed(&mut names, "d", false),
        ("d (2)".into(), true, false)
    );
    assert_eq!(placed(&mut names, "e", false), ("e".into(), false, false));
    assert_eq!(
        placed(&mut names, "e/f", false),
        ("e (2)/f".into(), true, false)
    );
    assert_eq!(
        placed(&mut names, "e/g", false),
        ("e (2)/g".into(), true, false)
    );
    assert_eq!(
        placed(&mut names, "e/", true),
        ("e (2)".into(), true, false)
    );
    // Folders merge.
    assert_eq!(placed(&mut names, "d/", true), ("d".into(), false, false));
    // Equal names without `replacing`: kept apart.
    assert_eq!(
        placed(&mut names, "same", false),
        ("same".into(), false, false)
    );
    assert_eq!(
        placed(&mut names, "same", false),
        ("same (2)".into(), true, false)
    );
    assert_eq!(names.lookup(b"e/f"), Some(PathBuf::from("e (2)/f")));
    assert_eq!(names.lookup(b"same"), Some(PathBuf::from("same (2)")));
    assert_eq!(names.lookup(b"./a.txt"), Some(PathBuf::from("a.txt")));
}

#[test]
fn tar_replaces_members_stored_again_under_their_name() {
    let mut names = MemberNames::new(cfg!(windows)).replacing();
    assert_eq!(placed(&mut names, "a", false), ("a".into(), false, false));
    assert_eq!(placed(&mut names, "./a", false), ("a".into(), false, true));
    // A changed name never replaces, nor is replaced.
    assert_eq!(
        placed(&mut names, "/a", false),
        ("a (2)".into(), true, false)
    );
    assert_eq!(placed(&mut names, "/b", false), ("b".into(), true, false));
    assert_eq!(
        placed(&mut names, "b", false),
        ("b (2)".into(), true, false)
    );
    // A folder never replaces a file.
    assert_eq!(
        placed(&mut names, "a/", true),
        ("a (3)".into(), true, false)
    );
}

#[test]
fn many_equal_names_stay_linear() {
    let mut names = MemberNames::new(cfg!(windows));
    for index in 1..=2000 {
        let path = names.place_tracked(b"x.log", false).unwrap().path;
        let expected = if index == 1 {
            "x.log".to_owned()
        } else {
            format!("x ({index}).log")
        };
        assert_eq!(path, PathBuf::from(expected));
    }
}

/// A hostile archive with many file/folder conflicts (`xN`, then `xN/y`)
/// and many equal names: placing is linear. Quadratic placement (scanning
/// every renamed folder for each candidate name) took minutes here; linear
/// placement takes well under a second even in a debug build, so the bound
/// is generous and not timing-sensitive.
#[test]
fn many_file_and_folder_conflicts_stay_linear() {
    const PAIRS: usize = 50_000;
    let started = std::time::Instant::now();
    let mut names = MemberNames::new(cfg!(windows));
    let mut paths = HashSet::new();
    for index in 0..PAIRS {
        let file = format!("x{index}");
        assert_eq!(
            names.place_tracked(file.as_bytes(), false).unwrap().path,
            PathBuf::from(&file)
        );
        let inner = names
            .place_tracked(format!("{file}/y").as_bytes(), false)
            .unwrap();
        assert_eq!(inner.path, PathBuf::from(format!("{file} (2)/y")));
        assert!(paths.insert(inner.path));
    }
    for _ in 0..PAIRS {
        let placement = names.place_tracked(b"same.txt", false).unwrap();
        assert!(paths.insert(placement.path));
    }
    assert_eq!(paths.len(), 2 * PAIRS);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(30),
        "placing took {elapsed:?}"
    );
}

#[test]
fn empty_file_names_are_refused_and_folders_are_the_root() {
    let mut names = MemberNames::new(cfg!(windows));
    for raw in ["", "/", ".", "./", "a/.."] {
        assert_eq!(
            names.place_tracked(raw.as_bytes(), false),
            Err(NameRefusal::Empty),
            "{raw}"
        );
        assert_eq!(
            names.place_tracked(raw.as_bytes(), true).unwrap().path,
            PathBuf::new(),
            "{raw}"
        );
    }
}

#[test]
fn reports_are_bounded() {
    let mut report = NameReport::default();
    for _ in 0..MAX_REPORTED_NAMES + 5 {
        report.renamed(b"/x", Path::new("x"));
        report.skipped(&[b'a'; 5000], NameRefusal::TooLong);
    }
    assert_eq!(report.renamed_count, MAX_REPORTED_NAMES + 5);
    assert_eq!(report.renamed.len(), MAX_REPORTED_NAMES);
    assert_eq!(report.skipped.len(), MAX_REPORTED_NAMES);
    assert!(report.skipped[0].stored.chars().count() <= 201);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Any bytes: the path has only plain components, joining it to a root
    /// never leaves the root, and on Windows every component is a valid
    /// Windows name.
    #[test]
    fn any_name_stays_inside_the_root(
        raw in proptest::collection::vec(
            prop_oneof![
                Just(b'/'), Just(b'.'), Just(b'\\'), Just(b':'), Just(b'a'), Just(b' '),
                any::<u8>(),
            ],
            0..64,
        ),
        windows in any::<bool>(),
    ) {
        // Names for Unix are only made where paths are Unix paths.
        let windows = windows || cfg!(windows);
        let Ok(normalized) = normalize(&raw, windows) else {
            prop_assert!(raw.contains(&0));
            return Ok(());
        };
        let root = Path::new("/root/dest");
        let joined = root.join(&normalized.path);
        prop_assert!(joined.starts_with(root));
        for component in normalized.path.components() {
            prop_assert!(matches!(component, Component::Normal(_)), "{:?}", normalized.path);
            if windows {
                let name = component.as_os_str().to_str().unwrap();
                prop_assert_eq!(NameRules::windows().validate(name), Ok(()), "{:?}", name);
            }
        }
        // Placing it keeps the same properties.
        let mut names = MemberNames::new(windows);
        if let Ok(placement) = names.place_tracked(&raw, false) {
            prop_assert!(root.join(&placement.path).starts_with(root));
            prop_assert!(placement
                .path
                .components()
                .all(|component| matches!(component, Component::Normal(_))));
        }
    }
}
