//! Ctrl+B branch view: a streamed, bounded recursive listing of the active directory.
//!
//! The walk itself lives in `lcmd_core::BranchVfs`; this module registers one per branch
//! view under a virtual location and navigates to it, so the ordinary listing worker
//! streams its chunks (generation-scoped and cancelled on navigation like any listing).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lcmd_core::{BranchLimits, BranchVfs, Location, Msg, Side, VfsRegistry};

use crate::i18n::gettext;
use crate::window::LcmdWindow;

static NEXT_BRANCH: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static BRANCHES: RefCell<HashMap<Location, Arc<BranchVfs>>> = RefCell::new(HashMap::new());
}

fn branch(location: &Location) -> Option<Arc<BranchVfs>> {
    if !matches!(location, Location::Virtual { .. }) {
        return None;
    }
    BRANCHES.with(|branches| branches.borrow().get(location).cloned())
}

/// The directory a branch view lists, or `None` for any other location.
pub fn root(location: &Location) -> Option<Location> {
    branch(location).map(|branch| branch.root().clone())
}

pub fn is_branch(location: &Location) -> bool {
    branch(location).is_some()
}

/// Progress or skipped/truncated information for a branch listing's status line.
///
/// The scan runs ahead of the listing shown, so its totals are reported once loaded.
pub fn status_note(location: &Location, loading: bool) -> Option<String> {
    let branch = branch(location)?;
    if loading {
        return Some(gettext("scanning…"));
    }
    branch.summary().note()
}

fn register(registry: &VfsRegistry, root: Location, limits: BranchLimits) -> Location {
    let location = Location::Virtual {
        id: format!(
            "{}{}",
            lcmd_core::BRANCH_ID_PREFIX,
            NEXT_BRANCH.fetch_add(1, Ordering::Relaxed)
        ),
    };
    let vfs = Arc::new(BranchVfs::new(registry.resolve(&root), root, limits));
    registry.register(location.clone(), vfs.clone());
    BRANCHES.with(|branches| branches.borrow_mut().insert(location.clone(), vfs));
    location
}

/// Forgets the branch views `used` says no to and returns their locations.
pub(crate) fn forget(used: &dyn Fn(&Location) -> bool) -> Vec<Location> {
    BRANCHES.with_borrow_mut(|branches| {
        let unused: Vec<Location> = branches
            .keys()
            .filter(|location| !used(location))
            .cloned()
            .collect();
        for location in &unused {
            branches.remove(location);
        }
        unused
    })
}

fn navigate(window: &LcmdWindow, side: Side, location: Location) {
    let active = window.active();
    window.dispatch(Msg::SwitchActiveTo(side));
    window.dispatch(Msg::Navigate(location));
    if active != side {
        window.dispatch(Msg::SwitchActiveTo(active));
    }
}

/// Opens a branch view of the active panel's directory, or leaves it when already in one.
///
/// Leaving (or any other navigation) cancels a scan that is still running.
pub fn open(window: &LcmdWindow) {
    let side = window.active();
    let current = window.location(side);
    if let Some(branch) = branch(&current) {
        navigate(window, side, branch.root().clone());
        return;
    }
    if matches!(current, Location::Virtual { .. }) {
        window.show_setting_error(&gettext("Branch view is not available in search results"));
        return;
    }
    crate::panel::results_view::forget_unreachable(window);
    let location = register(&window.registry(), current, BranchLimits::default());
    navigate(window, side, location);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::tests::patience::PATIENCE;
    use lcmd_core::{CancelToken, Entry};

    fn read(registry: &VfsRegistry, location: &Location) -> Vec<Entry> {
        let mut entries = Vec::new();
        registry
            .resolve(location)
            .read_dir(location, &CancelToken::default(), &mut |batch| {
                entries.extend(batch);
            })
            .unwrap();
        entries
    }

    #[test]
    fn branch_view_flattens_descendants_and_keeps_source_locations() {
        let base = tempfile_dir("flatten");
        let nested = base.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let direct = base.join("direct.txt");
        let child = nested.join("child.txt");
        std::fs::write(&direct, b"direct").unwrap();
        std::fs::write(&child, b"nested").unwrap();

        let registry = VfsRegistry::default();
        let root = Location::local(&base);
        let location = register(&registry, root.clone(), BranchLimits::default());
        assert!(is_branch(&location));
        assert!(!is_branch(&root));
        assert_eq!(branch(&location).unwrap().root(), &root);
        let entries = read(&registry, &location);
        let locations: Vec<_> = entries.iter().map(|entry| entry.location.clone()).collect();
        assert_eq!(entries.len(), 3);
        assert!(locations.contains(&Location::local(&direct)));
        assert!(locations.contains(&Location::local(&nested)));
        assert!(locations.contains(&Location::local(&child)));
        assert_eq!(status_note(&location, false), None);

        // Reading again rescans, so the listing follows the file system.
        std::fs::remove_file(&child).unwrap();
        assert_eq!(read(&registry, &location).len(), 2);

        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn branch_view_reports_truncation_in_the_status_note() {
        let base = tempfile_dir("cap");
        for index in 0..10 {
            std::fs::write(base.join(format!("f{index}")), b"").unwrap();
        }
        let registry = VfsRegistry::default();
        let location = register(
            &registry,
            Location::local(&base),
            BranchLimits {
                max_entries: 4,
                ..BranchLimits::default()
            },
        );
        assert_eq!(read(&registry, &location).len(), 4);
        assert_eq!(
            status_note(&location, false).as_deref(),
            Some("truncated at 4 items")
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn branch_view_fails_for_non_directories() {
        let base = tempfile_dir("file");
        let file = base.join("file");
        std::fs::write(&file, b"file").unwrap();
        let registry = VfsRegistry::default();
        let location = register(&registry, Location::local(&file), BranchLimits::default());
        let result =
            registry
                .resolve(&location)
                .read_dir(&location, &CancelToken::default(), &mut |_| {});
        assert!(result.unwrap_err().to_string().contains("not a folder"));
        std::fs::remove_dir_all(base).unwrap();
    }

    /// An endless remote-like tree: every directory holds a file and a subdirectory, and
    /// each read takes a while, so a branch scan is still running when it is left.
    struct SlowVfs {
        reads: std::sync::atomic::AtomicUsize,
        /// What cancels the scan, from its last read of a subfolder. A read that
        /// notices it is not enough: it can come between two reads.
        scan: std::sync::Mutex<Option<CancelToken>>,
    }

    impl SlowVfs {
        fn entry(location: &Location, name: &str, kind: lcmd_core::EntryKind) -> Entry {
            let Location::Remote { uri } = location else {
                unreachable!()
            };
            Entry {
                name: name.into(),
                location: Location::Remote {
                    uri: format!("{uri}{name}/"),
                },
                kind,
                size: Some(0),
                modified: None,
                created: None,
                attrs: lcmd_core::Attrs::default(),
                content_type: None,
                extra: lcmd_core::Properties::default(),
            }
        }
    }

    impl lcmd_core::Vfs for SlowVfs {
        fn capabilities(&self) -> lcmd_core::VfsCaps {
            lcmd_core::VfsCaps::READ
        }
        fn read_dir(
            &self,
            location: &Location,
            cancel: &CancelToken,
            sink: &mut dyn FnMut(Vec<Entry>),
        ) -> Result<(), lcmd_core::VfsError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            if matches!(location, Location::Remote { uri } if uri.ends_with("/d/")) {
                *self.scan.lock().unwrap() = Some(cancel.clone());
            }
            for _ in 0..30 {
                if cancel.is_cancelled() {
                    return Err(lcmd_core::VfsError::Cancelled);
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            sink(vec![
                Self::entry(location, "d", lcmd_core::EntryKind::Dir),
                Self::entry(location, "f", lcmd_core::EntryKind::File),
            ]);
            Ok(())
        }
        fn stat(&self, location: &Location) -> Result<Entry, lcmd_core::VfsError> {
            let mut entry = Self::entry(location, "", lcmd_core::EntryKind::Dir);
            entry.location = location.clone();
            Ok(entry)
        }
        fn open_read(
            &self,
            _: &Location,
        ) -> Result<Box<dyn lcmd_core::ReadSeek + Send>, lcmd_core::VfsError> {
            Err(lcmd_core::VfsError::Unsupported)
        }
        fn open_write(
            &self,
            _: &Location,
            _: lcmd_core::WriteOpts,
        ) -> Result<Box<dyn std::io::Write + Send>, lcmd_core::VfsError> {
            Err(lcmd_core::VfsError::Unsupported)
        }
        fn create_dir(&self, _: &Location) -> Result<(), lcmd_core::VfsError> {
            Err(lcmd_core::VfsError::Unsupported)
        }
        fn remove(&self, _: &Location, _: bool) -> Result<(), lcmd_core::VfsError> {
            Err(lcmd_core::VfsError::Unsupported)
        }
        fn rename(&self, _: &Location, _: &Location) -> Result<(), lcmd_core::VfsError> {
            Err(lcmd_core::VfsError::Unsupported)
        }
    }

    fn has_toast(widget: &gtk::Widget) -> bool {
        use gtk::prelude::*;
        if widget.css_name() == "toast" {
            return true;
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            if has_toast(&widget) {
                return true;
            }
            child = widget.next_sibling();
        }
        false
    }

    // Run alone under an isolated display:
    // env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a cargo test -p lcmd-app --bin lcmd \
    //   ctrl_b_lists_readable_files_and_skips_unreadable_ones -- --ignored --test-threads=1
    #[cfg(unix)]
    #[test]
    #[ignore = "requires a graphical display and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn ctrl_b_lists_readable_files_and_skips_unreadable_ones() {
        use gtk::prelude::*;
        use lcmd_core::{AppState, LoadState};
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::time::{Duration, Instant};

        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();

        let base = tempfile_dir("gui");
        let root = base.join("tree");
        let outside = base.join("outside");
        std::fs::create_dir_all(root.join("readable/deep")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("outside.txt"), b"o").unwrap();
        std::fs::write(root.join("top.txt"), b"t").unwrap();
        std::fs::write(root.join("readable/deep/nested.txt"), b"n").unwrap();
        for (name, mode) in [("locked", 0o000), ("noexec", 0o644)] {
            std::fs::create_dir(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("secret.txt"), b"s").unwrap();
            std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(mode))
                .unwrap();
        }
        let enforced = std::fs::read_dir(root.join("locked")).is_err();
        symlink("/nonexistent", root.join("broken")).unwrap();
        symlink("loop_b", root.join("loop_a")).unwrap();
        symlink("loop_a", root.join("loop_b")).unwrap();
        symlink(&outside, root.join("outside_link")).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(root.join("pipe.fifo"))
                .status()
                .unwrap()
                .success()
        );

        let application = libadwaita::Application::builder()
            .application_id("io.github.mrgryzon.lcmd.branchviewtest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let start = Location::local(&root);
        let window = LcmdWindow::new(
            &application,
            AppState::new(start.clone(), start.clone()),
            crate::window::WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: lcmd_core::Config::default(),
                config_store: std::rc::Rc::new(std::cell::RefCell::new(None)),
            },
        );
        window.set_default_size(1100, 700);
        window.present();
        let wait = |what: &str, condition: &dyn Fn() -> bool| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + PATIENCE;
            while !condition() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let ctrl_b = || {
            let expected = gtk::ShortcutTrigger::parse_string("<Control>b")
                .unwrap()
                .to_string();
            let controllers = window.observe_controllers();
            for index in 0..controllers.n_items() {
                let Some(controller) = controllers
                    .item(index)
                    .and_downcast::<gtk::ShortcutController>()
                else {
                    continue;
                };
                for index in 0..controller.n_items() {
                    let shortcut = controller
                        .item(index)
                        .and_downcast::<gtk::Shortcut>()
                        .unwrap();
                    if shortcut
                        .trigger()
                        .is_some_and(|trigger| trigger.to_string() == expected)
                    {
                        return shortcut.action().unwrap().activate(
                            gtk::ShortcutActionFlags::empty(),
                            &window,
                            None,
                        );
                    }
                }
            }
            false
        };
        let tab = || {
            window
                .state_snapshot()
                .panel(Side::Left)
                .active_tab()
                .clone()
        };
        wait("window", &|| window.is_mapped());
        wait("initial listing", &|| {
            matches!(tab().load, LoadState::Loaded { .. }) && tab().location == start
        });

        // The fixture: readable files appear, nothing fails and no error toast pops up.
        assert!(ctrl_b());
        let branch_location = window.location(Side::Left);
        assert!(is_branch(&branch_location));
        wait("branch listing", &|| {
            matches!(
                tab().load,
                LoadState::Loaded { .. } | LoadState::Failed { .. }
            )
        });
        assert!(
            matches!(tab().load, LoadState::Loaded { .. }),
            "{:?}",
            tab().load
        );
        let listed: Vec<_> = tab()
            .listing
            .entries
            .iter()
            .map(|entry| entry.location.clone())
            .collect();
        for expected in [
            "top.txt",
            "readable",
            "readable/deep",
            "readable/deep/nested.txt",
            "locked",
            "noexec",
            "broken",
            "loop_a",
            "outside_link",
            "pipe.fifo",
        ] {
            assert!(
                listed.contains(&Location::local(root.join(expected))),
                "missing {expected}"
            );
        }
        assert!(
            !listed
                .iter()
                .any(|location| location.to_string().contains("outside.txt"))
        );
        let status = window.panel(Side::Left).status_text();
        if enforced {
            assert_eq!(listed.len(), 11, "{listed:?}");
            assert!(status.ends_with("· 2 folders skipped"), "{status}");
        }
        assert!(!has_toast(window.upcast_ref()));

        // Ctrl+B again leaves the branch view.
        assert!(ctrl_b());
        assert_eq!(window.location(Side::Left), start);
        wait("source listing", &|| {
            matches!(tab().load, LoadState::Loaded { .. })
        });
        assert!(!window.panel(Side::Left).status_text().contains("skipped"));

        // A scan still in progress streams results and stops promptly when left.
        let slow = Arc::new(SlowVfs {
            reads: std::sync::atomic::AtomicUsize::new(0),
            scan: std::sync::Mutex::new(None),
        });
        window.registry().set_remote(slow.clone());
        let remote = Location::Remote {
            uri: "slow://branch/".into(),
        };
        window.dispatch(Msg::Navigate(remote.clone()));
        wait("remote listing", &|| {
            matches!(tab().load, LoadState::Loaded { .. })
        });
        assert!(ctrl_b());
        let slow_branch = window.location(Side::Left);
        wait("first streamed chunk", &|| {
            !tab().listing.entries.is_empty()
        });
        assert!(matches!(tab().load, LoadState::Loading { .. }));
        let status = window.panel(Side::Left).status_text();
        assert!(status.ends_with("· scanning…"), "{status}");
        assert!(ctrl_b());
        assert_eq!(window.location(Side::Left), remote);
        let left_at = Instant::now();
        wait("scan cancellation", &|| {
            let scan = slow.scan.lock().unwrap();
            scan.as_ref().is_some_and(CancelToken::is_cancelled)
        });
        assert!(left_at.elapsed() < Duration::from_secs(1));
        // A read that had begun may end, and the folder itself is listed again.
        std::thread::sleep(Duration::from_millis(200));
        let reads = slow.reads.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            slow.reads.load(Ordering::Relaxed),
            reads,
            "scan kept running"
        );
        assert!(!branch(&slow_branch).unwrap().summary().complete);
        assert!(!has_toast(window.upcast_ref()));

        // Search results cannot be branched.
        let search = Location::Virtual {
            id: "search-branch-test".into(),
        };
        window.registry().register(
            search.clone(),
            Arc::new(lcmd_core::MemoryVfs::new(Vec::new())),
        );
        window.dispatch(Msg::Navigate(search.clone()));
        assert!(ctrl_b());
        assert_eq!(window.location(Side::Left), search);
        assert!(has_toast(window.upcast_ref()));

        window.close();
        for name in ["locked", "noexec"] {
            let _ =
                std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o755));
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    fn tempfile_dir(name: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "lcmd-branch-view-{name}-{}-{}",
            std::process::id(),
            NEXT_BRANCH.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }
}
