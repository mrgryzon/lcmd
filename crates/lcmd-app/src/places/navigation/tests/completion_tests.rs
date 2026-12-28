use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::completion::{MAX_COMPLETIONS, completion_query, directory_completions};
use super::*;

/// A scratch directory, removed (after restoring permissions) on drop.
pub(super) struct Fixture(pub(super) PathBuf);

impl Fixture {
    pub(super) fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("lcmd-completion-{name}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn dirs(&self, names: &[&str]) -> &Self {
        for name in names {
            std::fs::create_dir(self.0.join(name)).unwrap();
        }
        self
    }

    fn names(&self, prefix: &str, show_hidden: bool) -> Vec<String> {
        directory_completions(&self.0, prefix, show_hidden)
            .unwrap()
            .into_iter()
            .map(|path| {
                assert_eq!(path.parent(), Some(self.0.as_path()));
                path.file_name().unwrap().to_string_lossy().into_owned()
            })
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for entry in std::fs::read_dir(&self.0).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                let _ =
                    std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(0o755));
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn odd_entries_are_skipped_without_errors() {
    let fixture = Fixture::new("odd");
    fixture.dirs(&["Beta", "alpha", "locked"]);
    let base = &fixture.0;
    std::fs::write(base.join("file.txt"), "").unwrap();
    std::os::unix::fs::symlink(base.join("missing"), base.join("dangling")).unwrap();
    std::os::unix::fs::symlink(base.join("loop"), base.join("loop")).unwrap();
    std::os::unix::fs::symlink(base.join("alpha"), base.join("to-alpha")).unwrap();
    std::os::unix::fs::symlink(base.join("file.txt"), base.join("to-file")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(base.join("pipe"))
            .status()
            .unwrap()
            .success()
    );
    std::fs::set_permissions(base.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    // Directories (including unreadable ones) and symlinks to them only,
    // sorted case-insensitively.
    assert_eq!(
        fixture.names("", true),
        ["alpha", "Beta", "locked", "to-alpha"]
    );
}

#[test]
fn prefixes_filter_case_insensitively() {
    let fixture = Fixture::new("prefix");
    fixture.dirs(&["alpha", "Alpine", "beta", "al-dir"]);
    std::fs::write(fixture.0.join("al-file"), "").unwrap();
    assert_eq!(fixture.names("al", true), ["al-dir", "alpha", "Alpine"]);
    assert_eq!(fixture.names("ALP", true), ["alpha", "Alpine"]);
    assert_eq!(fixture.names("gamma", true), Vec::<String>::new());
}

#[test]
fn hidden_names_follow_the_panel_filter_or_a_typed_dot() {
    let fixture = Fixture::new("hidden");
    fixture.dirs(&[".config", ".cache", "docs", "Music"]);
    assert_eq!(
        fixture.names("", true),
        ["docs", "Music", ".cache", ".config"]
    );
    assert_eq!(fixture.names("", false), ["docs", "Music"]);
    assert_eq!(fixture.names(".", false), [".cache", ".config"]);
    assert_eq!(fixture.names(".co", false), [".config"]);
}

#[test]
fn large_directories_are_capped() {
    let fixture = Fixture::new("large");
    for index in 0..MAX_COMPLETIONS + 50 {
        std::fs::create_dir(fixture.0.join(format!("d{index:04}"))).unwrap();
    }
    let names = fixture.names("", true);
    assert_eq!(names.len(), MAX_COMPLETIONS);
    assert_eq!(names.first().map(String::as_str), Some("d0000"));
    assert_eq!(fixture.names("d0249", true), ["d0249"]);
}

#[test]
fn only_a_missing_directory_is_an_error() {
    let fixture = Fixture::new("missing");
    fixture.dirs(&["locked"]);
    std::fs::write(fixture.0.join("file"), "").unwrap();
    let missing = fixture.0.join("missing");
    let error = directory_completions(&missing, "", true).unwrap_err();
    assert!(error.contains("Could not read folder"), "{error}");
    assert!(error.contains(&missing.display().to_string()), "{error}");
    assert!(directory_completions(&fixture.0.join("file"), "", true).is_err());
    let locked = fixture.0.join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can read it anyway; otherwise it simply offers nothing.
    if std::fs::read_dir(&locked).is_err() {
        assert_eq!(directory_completions(&locked, "", true), Ok(Vec::new()));
    }
}

#[test]
fn the_root_directory_completes() {
    let paths = directory_completions(Path::new("/"), "", false).unwrap();
    assert!(
        paths.iter().any(|path| path == Path::new("/usr")),
        "{paths:?}"
    );
    assert!(
        paths
            .iter()
            .all(|path| path.parent() == Some(Path::new("/")))
    );
}

#[test]
fn queries_split_at_the_last_slash() {
    let current = Location::local("/work/project");
    let home = glib::home_dir();
    let query = |text: &str| completion_query(text, &current);
    assert_eq!(query("/"), (PathBuf::from("/"), String::new()));
    assert_eq!(query("/home/gr"), (PathBuf::from("/home"), "gr".into()));
    assert_eq!(
        query("/home/user/"),
        (PathBuf::from("/home/user"), String::new())
    );
    // A trailing dot asks for hidden names instead of naming the directory.
    assert_eq!(
        query("/home/user/."),
        (PathBuf::from("/home/user"), ".".into())
    );
    assert_eq!(query("~/"), (home.clone(), String::new()));
    assert_eq!(query("~/Doc"), (home.clone(), "Doc".into()));
    assert_eq!(
        query("~"),
        (
            home.parent().unwrap().to_path_buf(),
            home.file_name().unwrap().to_string_lossy().into_owned()
        )
    );
    assert_eq!(query("src"), (PathBuf::from("/work/project"), "src".into()));
    assert_eq!(
        query("crates/lc"),
        (PathBuf::from("/work/project/crates"), "lc".into())
    );
}
