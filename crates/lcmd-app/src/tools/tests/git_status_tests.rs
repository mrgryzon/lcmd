//! GUI tests of the Git column and the branch in the status bar. They need the `git`
//! command line and skip (with a message) without it.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side, SortKey, SortSpec};

use crate::window::{LcmdWindow, WindowOptions};

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(20));
    }
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository with a modified, a staged, an untracked and an ignored file, an
/// untracked folder and a folder with a modified file in it.
fn make_repository(root: &Path) {
    std::fs::create_dir_all(root.join("sub")).unwrap();
    git(root, &["init", "-q"]);
    std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
    std::fs::write(root.join("modified.txt"), "one\n").unwrap();
    std::fs::write(root.join("clean.txt"), "clean\n").unwrap();
    std::fs::write(root.join("sub/inner.txt"), "inner\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "first"]);
    std::fs::write(root.join("modified.txt"), "two\n").unwrap();
    std::fs::write(root.join("sub/inner.txt"), "changed\n").unwrap();
    std::fs::write(root.join("staged.txt"), "new\n").unwrap();
    git(root, &["add", "staged.txt"]);
    std::fs::write(root.join("untracked.txt"), "u\n").unwrap();
    std::fs::write(root.join("debug.log"), "log\n").unwrap();
    std::fs::create_dir(root.join("newdir")).unwrap();
    std::fs::write(root.join("newdir/file.txt"), "n\n").unwrap();
}

struct Harness {
    window: LcmdWindow,
    repository: PathBuf,
    plain: PathBuf,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let repository = root.join("repo");
        let plain = root.join("plain");
        make_repository(&repository);
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("note.txt"), "x").unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let mut store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let mut modes = store.config().view_modes.clone();
        for column in &mut modes[0].columns {
            if column.id == lcmd_core::git::COLUMN_ID {
                column.visible = true;
            }
        }
        store.set("view_modes", &modes).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&repository), Location::local(&plain)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_view_modes(modes);
        window.set_default_size(1200, 700);
        window.present();
        Self {
            window,
            repository,
            plain,
            root,
            _app: app,
        }
    }

    fn panel(&self, side: Side) -> &crate::panel::PanelView {
        self.window.panel(side)
    }

    /// `(name, Git cell text)` of every row of the left panel.
    fn cells(&self) -> Vec<(String, String)> {
        let model = self.panel(Side::Left).selection().model().unwrap();
        (0..model.n_items())
            .filter_map(|index| {
                model
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
            })
            .map(|object| (object.name(), object.git()))
            .collect()
    }

    fn cell(&self, name: &str) -> String {
        let cells = self.cells();
        let Some((_, git)) = cells.into_iter().find(|(candidate, _)| candidate == name) else {
            panic!("no row {name}: {:?}", self.cells());
        };
        git
    }

    fn cell_tooltip(&self, name: &str) -> String {
        let model = self.panel(Side::Left).selection().model().unwrap();
        (0..model.n_items())
            .filter_map(|index| {
                model
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
            })
            .find(|object| object.name() == name)
            .map(|object| object.git_tip())
            .unwrap_or_default()
    }

    fn status(&self, side: Side) -> String {
        self.panel(side).status_text().to_string()
    }

    fn titles(&self) -> Vec<String> {
        let columns = self.panel(Side::Left).view().columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .filter(gtk::ColumnViewColumn::is_visible)
            .filter_map(|column| column.title().map(|title| title.to_string()))
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn wait_for_status(&self) {
        wait("the Git status", &|| {
            self.cells()
                .contains(&("modified.txt".to_owned(), "M".to_owned()))
                && self.status(Side::Left).contains("branch main")
        });
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn git_column_and_branch_follow_the_repository_and_the_setting() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let harness = Harness::new("gitstatus");
    harness.wait_for_status();
    pump(Duration::from_millis(300));

    // The Git column is listed and filled.
    assert!(
        harness.titles().contains(&"Git".to_owned()),
        "{:?}",
        harness.titles()
    );
    assert_eq!(harness.cell("modified.txt"), "M");
    assert_eq!(harness.cell("staged.txt"), "A");
    assert_eq!(harness.cell("untracked.txt"), "?");
    assert_eq!(harness.cell("debug.log"), "!");
    assert_eq!(harness.cell("newdir"), "?");
    assert_eq!(harness.cell("sub"), "M", "a folder with a change below it");
    assert_eq!(harness.cell("clean.txt"), "");

    // The status bar says where we are and that the tree is dirty.
    let status = harness.status(Side::Left);
    assert!(
        status.contains("branch main") && status.contains("changes"),
        "{status}"
    );

    // A folder outside any repository shows nothing.
    assert!(!harness.status(Side::Right).contains("branch"));
    let plain = harness.panel(Side::Right).selection().model().unwrap();
    assert!(
        (0..plain.n_items())
            .filter_map(|index| plain
                .item(index)
                .and_downcast::<crate::panel::EntryObject>())
            .all(|object| object.git().is_empty())
    );

    // Sorting by the Git column puts the changed entries first.
    let column = {
        let columns = harness.panel(Side::Left).view().columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .find(|column| column.title().as_deref() == Some("Git"))
            .unwrap()
    };
    harness
        .panel(Side::Left)
        .view()
        .sort_by_column(Some(&column), gtk::SortType::Ascending);
    wait("sort by the Git column", &|| {
        harness.window.tab_settings(Side::Left).0.key == SortKey::Git
    });
    let names = harness.names();
    // Folders first; then conflicts, modified, added, deleted, renamed, untracked,
    // ignored, clean.
    let position = |name: &str| {
        names
            .iter()
            .position(|candidate| candidate == name)
            .unwrap()
    };
    assert!(position("sub") < position("newdir"), "{names:?}");
    assert!(
        position("modified.txt") < position("staged.txt"),
        "{names:?}"
    );
    assert!(
        position("staged.txt") < position("untracked.txt"),
        "{names:?}"
    );
    assert!(
        position("untracked.txt") < position("debug.log"),
        "{names:?}"
    );
    assert!(position("debug.log") < position("clean.txt"), "{names:?}");
    harness
        .window
        .dispatch(lcmd_core::Msg::SetSort(SortSpec::default()));

    // A refresh sees a new change.
    std::fs::write(harness.repository.join("clean.txt"), "dirty now\n").unwrap();
    harness.window.dispatch(lcmd_core::Msg::Refresh);
    wait("the refreshed status", &|| {
        harness
            .cells()
            .contains(&("clean.txt".to_owned(), "M".to_owned()))
    });

    // Switching the setting off hides the column and the branch; on brings both back.
    harness
        .window
        .save_config_setting("panels.git_status", &false)
        .unwrap();
    wait("the setting to apply", &|| {
        harness.cells().iter().all(|(_, git)| git.is_empty())
            && !harness.status(Side::Left).contains("branch")
    });
    assert!(
        !harness.titles().contains(&"Git".to_owned()),
        "{:?}",
        harness.titles()
    );
    harness.window.dispatch(lcmd_core::Msg::Refresh);
    pump(Duration::from_millis(600));
    assert!(harness.cell("modified.txt").is_empty(), "off stays off");

    harness
        .window
        .save_config_setting("panels.git_status", &true)
        .unwrap();
    harness.wait_for_status();
    assert!(harness.titles().contains(&"Git".to_owned()));

    // Leaving the repository clears the column; coming back fills it again.
    harness
        .window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(&harness.plain)));
    wait("the plain folder", &|| harness.names() == ["note.txt"]);
    assert!(!harness.status(Side::Left).contains("branch"));
    assert_eq!(harness.cell("note.txt"), "");
    harness
        .window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(
            &harness.repository,
        )));
    harness.wait_for_status();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_hanging_git_neither_blocks_the_panel_nor_shows_anything() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    // A `git` that never answers, in place of the real one.
    let fake_dir = std::env::temp_dir().join(format!("lcmd-fakegit-{}", std::process::id()));
    std::fs::create_dir_all(&fake_dir).unwrap();
    let fake = fake_dir.join("git");
    std::fs::write(&fake, "#!/bin/sh\nsleep 60\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let probe = (0..100).any(|_| {
        let started = Command::new(&fake).arg("--version").spawn();
        if let Ok(mut child) = started {
            let _ = child.kill();
            let _ = child.wait();
            true
        } else {
            std::thread::sleep(Duration::from_millis(20));
            false
        }
    });
    assert!(probe, "the fake git does not start");
    crate::tools::git_view::set_service(lcmd_core::git::GitService::with_program(
        fake,
        Duration::from_millis(800),
        Duration::ZERO,
    ));

    let harness = Harness::new("gitstatushang");
    let started = Instant::now();
    wait("the listing", &|| {
        harness.names().contains(&"modified.txt".to_owned())
    });
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the listing does not wait for git"
    );
    // The window stays usable while git hangs, and after the timeout still shows nothing.
    pump(Duration::from_millis(1500));
    assert!(harness.cells().iter().all(|(_, git)| git.is_empty()));
    assert!(!harness.status(Side::Left).contains("branch"));
    harness.window.dispatch(lcmd_core::Msg::MoveCursor(1));
    pump(Duration::from_millis(200));
    assert!(harness.names().contains(&"modified.txt".to_owned()));
    let _ = std::fs::remove_dir_all(&fake_dir);
}

/// How often `status` was asked of the `git` that logs to `log`.
fn status_runs(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(" status "))
        .count()
}

/// A service whose `git` notes its arguments in the returned file.
fn logging_git(directory: &Path) -> PathBuf {
    std::fs::create_dir_all(directory).unwrap();
    let log = directory.join("log");
    let program = directory.join("git");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$@ \" >>'{}'\nexec git \"$@\"\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A script just written may still be busy for a moment.
    wait("the logging git", &|| {
        Command::new(&program)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    });
    crate::tools::git_view::set_service(lcmd_core::git::GitService::with_program(
        program,
        Duration::from_secs(20),
        Duration::from_millis(100),
    ));
    log
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_commit_or_checkout_done_elsewhere_shows_by_itself() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let tools = std::env::temp_dir().join(format!("lcmd-loggit-{}", std::process::id()));
    let log = logging_git(&tools);
    let harness = Harness::new("gitwatch");
    let repository = harness.repository.clone();
    harness.wait_for_status();
    wait("the watch", &|| {
        harness.window.watched_repositories() == [repository.clone()]
    });

    // Staging and committing change no file the panel lists.
    git(&repository, &["add", "modified.txt"]);
    wait("the staged file", &|| {
        harness.cell_tooltip("modified.txt").contains("staged")
            && !harness.cell_tooltip("modified.txt").contains("not staged")
    });
    git(&repository, &["commit", "-q", "-m", "second"]);
    wait("the commit", &|| harness.cell("modified.txt").is_empty());

    git(&repository, &["checkout", "-q", "-b", "topic/one"]);
    wait("the new branch", &|| {
        harness.status(Side::Left).contains("branch topic/one")
    });
    git(
        &repository,
        &["commit", "-q", "--allow-empty", "-m", "third"],
    );
    git(&repository, &["checkout", "-q", "main"]);
    wait("the branch before", &|| {
        harness.status(Side::Left).contains("branch main")
    });

    // Nothing sets itself off: with nothing happening, git is not run.
    pump(Duration::from_millis(1500));
    let runs = status_runs(&log);
    // Reading the repository from outside is no change either.
    git(&repository, &["log", "-1"]);
    std::fs::write(repository.join(".git/index.lock"), "").unwrap();
    std::fs::remove_file(repository.join(".git/index.lock")).unwrap();
    pump(Duration::from_millis(2000));
    assert_eq!(
        status_runs(&log),
        runs,
        "git was run although nothing changed"
    );

    // The watch ends when no panel shows the repository.
    harness
        .window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(&harness.plain)));
    wait("the end of the watch", &|| {
        harness.window.watched_repositories().is_empty()
    });
    let runs = status_runs(&log);
    git(
        &repository,
        &["commit", "-q", "--allow-empty", "-m", "unseen"],
    );
    pump(Duration::from_millis(1500));
    assert_eq!(status_runs(&log), runs);

    // A linked worktree, whose `.git` is a file.
    let tree = harness.root.join("tree");
    git(
        &repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            tree.to_str().unwrap(),
        ],
    );
    std::fs::write(tree.join("clean.txt"), "changed\n").unwrap();
    harness
        .window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(&tree)));
    wait("the worktree", &|| {
        harness.status(Side::Left).contains("branch linked")
            && harness.cells().contains(&("clean.txt".into(), "M".into()))
            && harness.window.watched_repositories().len() == 1
    });
    git(&tree, &["commit", "-q", "-a", "-m", "in the worktree"]);
    wait("the commit in the worktree", &|| {
        harness.cell("clean.txt").is_empty()
    });
    let _ = std::fs::remove_dir_all(&tools);
}
