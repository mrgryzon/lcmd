#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::entry::{Attrs, Entry, EntryKind};
use crate::property::{Properties, PropertyKey, PropertyValue, keys};
use crate::vfs::{CancelToken, LocalVfs, ReadSeek, Vfs, VfsCaps, WriteOpts};
use crate::{Location, VfsError};

// ---------------------------------------------------------------------------
// A generated file system.

type Hook = Box<dyn Fn(&Path) + Send + Sync>;

#[derive(Default)]
struct Fake {
    root: PathBuf,
    dirs: HashMap<PathBuf, Vec<Entry>>,
    unreadable: Vec<PathBuf>,
    reads: AtomicUsize,
    hook: Option<Hook>,
}

fn extras(dev: Option<u64>, inode: Option<u64>, nlink: Option<u64>) -> Properties {
    let mut pairs = Vec::new();
    for (key, value) in [
        (keys::UNIX_DEV, dev),
        (keys::UNIX_INODE, inode),
        (keys::UNIX_NLINK, nlink),
    ] {
        if let Some(value) = value {
            pairs.push((PropertyKey::from_static(key), PropertyValue::UInt(value)));
        }
    }
    pairs.into_iter().collect()
}

fn fake_entry(parent: &Path, name: &str, kind: EntryKind, size: u64, extra: Properties) -> Entry {
    Entry {
        name: name.into(),
        location: Location::local(parent.join(name)),
        size: matches!(kind, EntryKind::File).then_some(size),
        kind,
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra,
    }
}

impl Fake {
    fn new(root: &str) -> Self {
        Self {
            root: root.into(),
            dirs: HashMap::from([(root.into(), Vec::new())]),
            ..Self::default()
        }
    }

    fn dir(&mut self, parent: &str, name: &str, dev: Option<u64>) -> String {
        let path = Path::new(parent).join(name);
        self.dirs.entry(path.clone()).or_default();
        self.dirs.entry(parent.into()).or_default().push(fake_entry(
            Path::new(parent),
            name,
            EntryKind::Dir,
            0,
            extras(dev, None, None),
        ));
        path.to_string_lossy().into_owned()
    }

    fn file(&mut self, parent: &str, name: &str, size: u64) {
        self.dirs.entry(parent.into()).or_default().push(fake_entry(
            Path::new(parent),
            name,
            EntryKind::File,
            size,
            Properties::empty(),
        ));
    }
}

impl Vfs for Fake {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let Location::Local(path) = location else {
            return Err(VfsError::Unsupported);
        };
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(hook) = &self.hook {
            hook(path);
        }
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if self.unreadable.contains(path) {
            return Err(VfsError::PermissionDenied(path.display().to_string()));
        }
        let entries = self
            .dirs
            .get(path)
            .ok_or_else(|| VfsError::NotFound(path.display().to_string()))?;
        for chunk in entries.chunks(500) {
            sink(chunk.to_vec());
        }
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let Location::Local(path) = location else {
            return Err(VfsError::Unsupported);
        };
        if *path == self.root {
            let parent = path.parent().unwrap_or(Path::new("/"));
            let name = path.file_name().unwrap().to_str().unwrap();
            return Ok(fake_entry(
                parent,
                name,
                EntryKind::Dir,
                0,
                extras(Some(1), None, None),
            ));
        }
        Err(VfsError::NotFound(path.display().to_string()))
    }

    fn open_read(&self, _: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn open_write(
        &self,
        _: &Location,
        _: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn create_dir(&self, _: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn remove(&self, _: &Location, _: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn rename(&self, _: &Location, _: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

fn run(vfs: &dyn Vfs, options: &UsageOptions) -> UsageTree {
    scan(vfs, options, &CancelToken::default(), &mut |_| {}).unwrap()
}

fn options(root: &str) -> UsageOptions {
    UsageOptions::new(Location::local(root))
}

fn view(top: usize, mode: UsageMode) -> UsageView {
    UsageView {
        top,
        mode,
        measure: SizeMeasure::Apparent,
    }
}

/// `/r`: big 100, small 5, d1/{f 50, g 30}, d2/{h 10}.
fn sample() -> Fake {
    let mut fake = Fake::new("/r");
    fake.file("/r", "big", 100);
    fake.file("/r", "small", 5);
    let d1 = fake.dir("/r", "d1", Some(1));
    fake.file(&d1, "f", 50);
    fake.file(&d1, "g", 30);
    let d2 = fake.dir("/r", "d2", Some(1));
    fake.file(&d2, "h", 10);
    fake
}

fn names(tree: &UsageTree, top: &UsageTop) -> Vec<String> {
    top.items
        .iter()
        .map(|item| tree.name(item.node).to_string_lossy().into_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// Scanner

#[test]
fn totals_match_a_known_tree() {
    let tree = run(&sample(), &options("/r"));
    let root = tree.root();
    assert_eq!(tree.size(root, SizeMeasure::Apparent), 195);
    assert_eq!(tree.files(root), 5);
    assert_eq!(tree.directories(root), 3);
    let d1 = tree.find(&Location::local("/r/d1")).unwrap();
    assert_eq!(tree.size(d1, SizeMeasure::Apparent), 80);
    assert_eq!(tree.files(d1), 2);
    assert_eq!(tree.errors(root), 0);
    let summary = tree.summary();
    assert_eq!(
        (summary.files, summary.directories, summary.apparent),
        (5, 3, 195)
    );
    assert_eq!(tree.location(d1), Some(Location::local("/r/d1")));
    assert_eq!(tree.find(&Location::local("/r/d1/zzz")), None);
    assert_eq!(tree.find(&Location::local("/elsewhere")), None);
}

#[cfg(unix)]
#[test]
fn allocated_differs_from_apparent_for_sparse_files() {
    let dir = tempfile::tempdir().unwrap();
    let sparse = fs::File::create(dir.path().join("sparse")).unwrap();
    sparse.set_len(8 << 20).unwrap();
    fs::write(dir.path().join("small"), b"hello").unwrap();
    let tree = run(&LocalVfs, &UsageOptions::new(Location::local(dir.path())));
    let root = tree.root();
    let apparent = tree.size(root, SizeMeasure::Apparent);
    let allocated = tree.size(root, SizeMeasure::Allocated);
    assert_eq!(apparent, (8 << 20) + 5);
    assert!(allocated < apparent, "{allocated} vs {apparent}");
    assert!(allocated > 0);
}

#[test]
fn allocated_falls_back_to_apparent_without_the_property() {
    let tree = run(&sample(), &options("/r"));
    assert_eq!(
        tree.size(tree.root(), SizeMeasure::Allocated),
        tree.size(tree.root(), SizeMeasure::Apparent)
    );
}

#[cfg(unix)]
fn local_tree_with_link_cycle() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("data"), vec![1; 1000]).unwrap();
    std::os::unix::fs::symlink("real", dir.path().join("alias")).unwrap();
    std::os::unix::fs::symlink("..", real.join("up")).unwrap();
    dir
}

#[cfg(unix)]
#[test]
fn dont_follow_counts_links_as_links() {
    let dir = local_tree_with_link_cycle();
    let tree = run(&LocalVfs, &UsageOptions::new(Location::local(dir.path())));
    // "data" plus the two links' own lengths ("real" = 4, ".." = 2).
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 1006);
    let alias = tree
        .find(&Location::Local(dir.path().join("alias")))
        .unwrap();
    assert!(tree.is_link(alias));
    assert!(!tree.is_dir(alias));
}

#[cfg(unix)]
#[test]
fn following_links_terminates_and_counts_once() {
    let dir = local_tree_with_link_cycle();
    let mut options = UsageOptions::new(Location::local(dir.path()));
    options.links = LinkPolicy::Follow;
    let tree = run(&LocalVfs, &options);
    // The directory is reachable as `real`, `alias` and `real/up/real`; only one counts.
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 1000);
    assert_eq!(tree.files(tree.root()), 1);
    let duplicates = tree.summary().duplicates;
    assert!(duplicates >= 2, "{duplicates}");
}

#[cfg(unix)]
#[test]
fn following_a_link_to_a_file_counts_the_target() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("target"), vec![1; 700]).unwrap();
    std::os::unix::fs::symlink("target", dir.path().join("link")).unwrap();
    let mut options = UsageOptions::new(Location::local(dir.path()));
    options.links = LinkPolicy::Follow;
    // The target is a regular file with one name, so both entries count it.
    let tree = run(&LocalVfs, &options);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 1400);
}

#[cfg(unix)]
#[test]
fn hard_links_count_once() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a"), vec![1; 500]).unwrap();
    fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::hard_link(dir.path().join("a"), dir.path().join("sub/c")).unwrap();
    let tree = run(&LocalVfs, &UsageOptions::new(Location::local(dir.path())));
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 500);
    assert_eq!(tree.files(tree.root()), 3);
    assert_eq!(tree.summary().duplicates, 2);
    let counted = ["a", "b", "sub/c"]
        .iter()
        .filter(|name| {
            let id = tree.find(&Location::Local(dir.path().join(name))).unwrap();
            !tree.is_duplicate(id)
        })
        .count();
    assert_eq!(counted, 1);
}

fn mounted() -> Fake {
    let mut fake = Fake::new("/r");
    fake.file("/r", "here", 10);
    let mount = fake.dir("/r", "mnt", Some(2));
    fake.file(&mount, "there", 1000);
    fake
}

#[test]
fn mount_points_follow_the_policy() {
    let mnt = Location::local("/r/mnt");
    let tree = run(&mounted(), &options("/r"));
    let node = tree.find(&mnt).unwrap();
    assert!(tree.is_mount_point(node) && tree.is_dir(node));
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 10);
    assert_eq!(tree.summary().other_file_systems, 1);

    let mut cross = options("/r");
    cross.mounts = MountPolicy::Cross;
    let tree = run(&mounted(), &cross);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 1010);
    assert!(!tree.is_mount_point(tree.find(&mnt).unwrap()));

    let mut skip = options("/r");
    skip.mounts = MountPolicy::Skip;
    let tree = run(&mounted(), &skip);
    assert_eq!(tree.find(&mnt), None);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 10);
}

#[test]
fn unreadable_directories_are_counted_not_fatal() {
    let mut fake = sample();
    fake.unreadable.push("/r/d2".into());
    let tree = run(&fake, &options("/r"));
    let d2 = tree.find(&Location::local("/r/d2")).unwrap();
    assert!(tree.is_unreadable(d2));
    assert_eq!(tree.errors(tree.root()), 1);
    assert_eq!(tree.unreadable(10), vec![d2]);
    assert_eq!(tree.summary().unreadable_directories, 1);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 185);
    // The root itself failing is an error.
    let mut broken = sample();
    broken.unreadable.push("/r".into());
    assert!(
        scan(
            &broken,
            &options("/r"),
            &CancelToken::default(),
            &mut |_| {}
        )
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn a_directory_without_permission_is_counted() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ok"), b"12345").unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("hidden"), b"x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let tree = run(&LocalVfs, &UsageOptions::new(Location::local(dir.path())));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(tree.errors(tree.root()), 1);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 5);
}

#[test]
fn cancellation_stops_a_scan() {
    let mut fake = Fake::new("/r");
    for index in 0..50 {
        let dir = fake.dir("/r", &format!("d{index}"), Some(1));
        fake.file(&dir, "f", 1);
    }
    let cancel = CancelToken::default();
    let token = cancel.clone();
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    fake.hook = Some(Box::new(move |_| {
        if counter.fetch_add(1, Ordering::SeqCst) == 5 {
            token.cancel();
        }
    }));
    let result = scan(&fake, &options("/r"), &cancel, &mut |_| {});
    assert!(matches!(result, Err(VfsError::Cancelled)));
    assert!(fake.reads.load(Ordering::SeqCst) < 20);
}

#[test]
fn background_scan_reports_and_finishes() {
    let fake = Arc::new(sample());
    let running = start_scan(fake, options("/r"));
    let mut finished = None;
    while let Ok(event) = running.events.recv_timeout(Duration::from_secs(60)) {
        if let UsageEvent::Finished(result) = event {
            finished = Some(*result);
            break;
        }
    }
    assert_eq!(
        finished
            .unwrap()
            .unwrap()
            .size(NodeId(0), SizeMeasure::Apparent),
        195
    );

    let mut slow = Fake::new("/r");
    for index in 0..20 {
        slow.dir("/r", &format!("d{index}"), Some(1));
    }
    slow.hook = Some(Box::new(|_| std::thread::sleep(Duration::from_millis(20))));
    let running = start_scan(Arc::new(slow), options("/r"));
    running.cancel();
    let result = loop {
        match running
            .events
            .recv_timeout(Duration::from_secs(60))
            .unwrap()
        {
            UsageEvent::Finished(result) => break *result,
            UsageEvent::Progress(_) => {}
        }
    };
    assert!(matches!(result, Err(VfsError::Cancelled)));
}

#[test]
fn entry_limit_truncates() {
    let mut options = options("/r");
    options.entry_limit = 3;
    let tree = run(&sample(), &options);
    assert!(tree.summary().truncated);
    assert!(tree.node_count() <= 3);
}

fn big_fake(dirs: usize, files: usize) -> Fake {
    let mut fake = Fake::new("/r");
    for index in 0..dirs {
        let dir = fake.dir("/r", &format!("d{index:03}"), Some(1));
        for file in 0..files {
            fake.file(&dir, &format!("f{file}"), (file % 97) as u64 + 1);
        }
    }
    fake
}

#[test]
fn scans_100k_entries_with_bounded_progress() {
    let fake = big_fake(100, 1000);
    let events = AtomicUsize::new(0);
    let started = Instant::now();
    let tree = scan(&fake, &options("/r"), &CancelToken::default(), &mut |_| {
        events.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
    assert_eq!(tree.files(tree.root()), 100_000);
    assert_eq!(tree.node_count(), 100_000 + 100 + 1);
    let allowed = (elapsed.as_millis() / PROGRESS_INTERVAL.as_millis()) as usize + 2;
    assert!(events.load(Ordering::SeqCst) <= allowed);
    // Listing the biggest files of 100k entries is quick.
    let started = Instant::now();
    let top = tree.top(tree.root(), &view(20, UsageMode::AnyLevel));
    assert_eq!(top.items.len(), 20);
    assert!(started.elapsed() < Duration::from_secs(5));
}

// ---------------------------------------------------------------------------
// Top-N

fn total_permille(top: &UsageTop) -> u32 {
    top.items
        .iter()
        .map(|item| u32::from(item.permille))
        .sum::<u32>()
        + top
            .others
            .as_ref()
            .map_or(0, |others| u32::from(others.permille))
}

// ---------------------------------------------------------------------------
// Pages ("Others" opens the next batch)

fn page_names(tree: &UsageTree, node: NodeId, view: &UsageView, page: usize) -> Vec<String> {
    names(tree, &tree.top_page(node, view, page))
}

/// `/r`: 7 files a..g of 70, 60, 50, 40, 30, 20, 10 bytes (ties: see `ties_page`).
fn seven() -> Fake {
    let mut fake = Fake::new("/r");
    for (name, size) in [
        ("a", 70),
        ("b", 60),
        ("c", 50),
        ("d", 40),
        ("e", 30),
        ("f", 20),
    ] {
        fake.file("/r", name, size);
    }
    fake.file("/r", "g", 10);
    fake
}

#[test]
fn pages_continue_the_ranking_in_both_modes() {
    for mode in [UsageMode::Children, UsageMode::AnyLevel] {
        let tree = run(&seven(), &options("/r"));
        let view = view(3, mode);
        let root = tree.root();
        assert_eq!(page_names(&tree, root, &view, 0), ["a", "b", "c"]);
        assert_eq!(page_names(&tree, root, &view, 1), ["d", "e", "f"]);
        assert_eq!(page_names(&tree, root, &view, 2), ["g"]);
        let first = tree.top_page(root, &view, 0);
        assert_eq!((first.page, first.offset, first.count), (0, 0, 7));
        assert_eq!(first.others.as_ref().unwrap().count, 4);
        let second = tree.top_page(root, &view, 1);
        assert_eq!((second.page, second.offset), (1, 3));
        let others = second.others.unwrap();
        assert_eq!((others.count, others.size, others.files), (1, 10, 1));
        // The last page has no Others; a page past the end is the last page.
        let last = tree.top_page(root, &view, 2);
        assert!(last.others.is_none());
        let beyond = tree.top_page(root, &view, 9);
        assert_eq!((beyond.page, beyond.offset), (2, 6));
        assert_eq!(names(&tree, &beyond), ["g"]);
        // `top` is page 0.
        assert_eq!(tree.top(root, &view), first);
    }
}

#[test]
fn pages_with_exact_multiples_and_large_counts() {
    let tree = run(&seven(), &options("/r"));
    let root = tree.root();
    for mode in [UsageMode::Children, UsageMode::AnyLevel] {
        // 7 items, 7 per page: one page, no Others; the next page is the same.
        let one = view(7, mode);
        assert!(tree.top_page(root, &one, 0).others.is_none());
        assert_eq!(tree.top_page(root, &one, 1).page, 0);
        let bigger = view(50, mode);
        let top = tree.top_page(root, &bigger, 3);
        assert_eq!(
            (top.page, top.items.len(), top.others.is_none()),
            (0, 7, true)
        );
    }
    // 6 items, 3 per page: two pages, no empty third and no Others on the second.
    let mut fake = Fake::new("/r");
    for (name, size) in [("a", 6), ("b", 5), ("c", 4), ("d", 3), ("e", 2), ("f", 1)] {
        fake.file("/r", name, size);
    }
    let tree = run(&fake, &options("/r"));
    for mode in [UsageMode::Children, UsageMode::AnyLevel] {
        let view = view(3, mode);
        let second = tree.top_page(tree.root(), &view, 5);
        assert_eq!(
            (second.page, names(&tree, &second)),
            (1, ["d", "e", "f"].map(String::from).to_vec())
        );
        assert!(second.others.is_none());
    }
    // An empty folder has one empty page.
    let empty = run(&Fake::new("/r"), &options("/r"));
    let top = empty.top_page(empty.root(), &view(3, UsageMode::Children), 4);
    assert!(top.items.is_empty() && top.others.is_none() && top.page == 0);
}

#[test]
fn pages_keep_the_tie_break_across_page_borders() {
    let mut fake = Fake::new("/r");
    for name in ["a", "b", "c", "d", "e"] {
        fake.file("/r", name, 7);
    }
    let tree = run(&fake, &options("/r"));
    for mode in [UsageMode::Children, UsageMode::AnyLevel] {
        let view = view(2, mode);
        let all: Vec<String> = (0..3)
            .flat_map(|page| page_names(&tree, tree.root(), &view, page))
            .collect();
        let one_page = page_names(&tree, tree.root(), &self::view(5, mode), 0);
        assert_eq!(all, one_page);
        assert_eq!(all.len(), 5);
    }
}

#[test]
fn pages_cover_every_item_once_in_any_level_mode() {
    let tree = run(&sample(), &options("/r"));
    let view = view(2, UsageMode::AnyLevel);
    let everything = page_names(&tree, tree.root(), &self::view(50, UsageMode::AnyLevel), 0);
    let paged: Vec<String> = (0..4)
        .flat_map(|page| page_names(&tree, tree.root(), &view, page))
        .collect();
    assert_eq!(paged, everything);
    // Others of a page is what no item of that or an earlier page contains.
    let second = tree.top_page(tree.root(), &view, 1);
    assert_eq!(names(&tree, &second), ["f", "g"]);
    let others = second.others.unwrap();
    // big, d1 (with f and g inside) are covered: d2/h 10 and small 5 remain.
    assert_eq!((others.count, others.size, others.files), (3, 15, 2));
}

#[test]
fn page_shares_are_relative_to_the_whole_folder() {
    let tree = run(&seven(), &options("/r"));
    let root = tree.root();
    let view = view(3, UsageMode::Children);
    // Total 280: every page shows per-mille of it, Others the rest.
    let page = tree.top_page(root, &view, 1);
    assert_eq!(page.total, 280);
    let shares: Vec<u16> = page.items.iter().map(|item| item.permille).collect();
    assert_eq!(shares, [143, 107, 71]);
    assert_eq!(page.others.as_ref().unwrap().permille, 36);
    // All pages together add up to exactly 1000 (Others of the last page excluded).
    let sum: u32 = (0..3)
        .flat_map(|n| tree.top_page(root, &view, n).items)
        .map(|item| u32::from(item.permille))
        .sum();
    assert_eq!(sum, 1000);
    // Page 0 is unchanged: the listed items and Others add up to 1000.
    assert_eq!(total_permille(&tree.top(root, &view)), 1000);
    // Any level: per-mille of the folder's total, Others is what remains.
    let any = self::view(3, UsageMode::AnyLevel);
    let page = tree.top_page(root, &any, 1);
    assert_eq!(page.items[0].permille, 143);
    assert_eq!(page.others.unwrap().permille, 36);
}

#[test]
fn pages_follow_a_deleted_item_and_clamp() {
    let mut tree = run(&seven(), &options("/r"));
    let view = view(3, UsageMode::Children);
    assert!(tree.apply_removed(&Location::local("/r/g")));
    // 6 items now: page 2 no longer exists and shows the last page, 1.
    let top = tree.top_page(tree.root(), &view, 2);
    assert_eq!((top.page, top.others.is_none()), (1, true));
    assert_eq!(names(&tree, &top), ["d", "e", "f"]);
}

#[test]
fn page_locations_resolve_drill_down_and_go_up() {
    let mut fake = Fake::new("/r");
    fake.file("/r", "a", 90);
    fake.file("/r", "b", 80);
    let d = fake.dir("/r", "d", Some(1));
    fake.file(&d, "x", 70);
    fake.file("/r", "z", 1);
    let mut opts = options("/r");
    opts.top = 2;
    let tree = run(&fake, &opts);
    let cache = UsageCache::default();
    let root = cache.insert(&opts, tree);

    let page_of = |location: &Location| cache.resolve(location).unwrap();
    assert_eq!(page_of(&root).page, 0);
    let mut path = parse_usage_location(&root).unwrap();
    path.segments.push(OTHERS_SEGMENT.into());
    let one = usage_location(&path);
    let resolved = page_of(&one);
    assert_eq!((resolved.page, resolved.node), (1, resolved.tree.root()));
    // Going up from page 1 is page 0 (and from page 0 of the root: nowhere).
    assert_eq!(parent_usage_location(&one), Some(root.clone()));
    assert_eq!(parent_usage_location(&root), None);

    // Drill into the folder on page 1: the page stays in the path.
    let dir = Location::local("/r/d");
    let drilled = cache.usage_location_of(&one, &dir).unwrap();
    let path = parse_usage_location(&drilled).unwrap();
    assert_eq!(
        path.segments,
        [OsString::from(OTHERS_SEGMENT), OsString::from("d")]
    );
    let inside = page_of(&drilled);
    assert_eq!(inside.page, 0);
    assert_eq!(inside.tree.name(inside.node), "d");
    assert_eq!(cache.real_location(&drilled), Some(dir));
    // Going up returns to page 1, and from there to page 0.
    assert_eq!(parent_usage_location(&drilled), Some(one.clone()));
    // Two pages deep and the same way back.
    let mut deeper = parse_usage_location(&one).unwrap();
    deeper.segments.push(OTHERS_SEGMENT.into());
    let two = usage_location(&deeper);
    assert_eq!(page_of(&two).page, 2);
    assert_eq!(parent_usage_location(&two), Some(one));
    // A view change keeps the page number.
    let view = UsageView {
        top: 1,
        mode: UsageMode::Children,
        measure: SizeMeasure::Apparent,
    };
    let other = cache.with_view(&two, view).unwrap();
    assert_eq!(page_of(&other).page, 2);
}

#[test]
fn page_locations_survive_tree_updates() {
    let (dir, cache, vfs, location) = local_usage();
    let others = list(&vfs, &location).pop().unwrap();
    // Delete both items of page 1: the location still lists (the last page).
    for name in ["small", "tiny"] {
        let gone = Location::Local(dir.path().join(name));
        assert_eq!(cache.apply_removed(&gone), 1);
    }
    let listed = list(&vfs, &others.location);
    assert_eq!(
        listed.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
        ["big", "dir", "mid"]
    );
    assert!(
        listed
            .iter()
            .all(|e| e.property(APP_USAGE_OTHERS).is_none())
    );
}

#[test]
fn top_children_with_others() {
    let tree = run(&sample(), &options("/r"));
    let top = tree.top(tree.root(), &view(2, UsageMode::Children));
    assert_eq!(names(&tree, &top), ["big", "d1"]);
    let others = top.others.clone().unwrap();
    assert_eq!((others.count, others.size, others.files), (2, 15, 2));
    assert_eq!(top.total, 195);
    assert_eq!(total_permille(&top), 1000);
    assert_eq!(top.items[0].permille, 513);
    assert!(top.items[1].is_dir && top.items[1].files == 2);

    let all = tree.top(tree.root(), &view(10, UsageMode::Children));
    assert!(all.others.is_none());
    assert_eq!(all.items.len(), 4);
    assert_eq!(total_permille(&all), 1000);
    let none = tree.top(tree.root(), &view(0, UsageMode::Children));
    assert_eq!(none.items.len(), 0);
    assert_eq!(none.others.unwrap().permille, 1000);
}

#[test]
fn top_any_level_lists_files_and_folders_with_overlap() {
    let tree = run(&sample(), &options("/r"));
    let top = tree.top(tree.root(), &view(3, UsageMode::AnyLevel));
    // d1 (80) and its child f (50) are both listed; the root itself never is.
    assert_eq!(names(&tree, &top), ["big", "d1", "f"]);
    assert_eq!(
        top.items.iter().map(|item| item.is_dir).collect::<Vec<_>>(),
        [false, true, false]
    );
    assert_eq!(top.total, 195);
    // Shares are relative to the total and overlap: they are not normalised to 1000.
    assert_eq!(
        top.items
            .iter()
            .map(|item| item.permille)
            .collect::<Vec<_>>(),
        [513, 410, 256]
    );
    // Others: 7 items below the root, 3 listed. Its size and files are what no listed
    // item contains: small and d2/h.
    let others = top.others.unwrap();
    assert_eq!(others.count, 4);
    assert_eq!((others.size, others.files), (15, 2));
    assert_eq!(others.permille, 77);

    let all = tree.top(tree.root(), &view(50, UsageMode::AnyLevel));
    assert_eq!(all.items.len(), 7);
    assert!(all.others.is_none());
    // Below a subdirectory.
    let d1 = tree.find(&Location::local("/r/d1")).unwrap();
    let top = tree.top(d1, &view(1, UsageMode::AnyLevel));
    assert_eq!(names(&tree, &top), ["f"]);
    let others = top.others.unwrap();
    assert_eq!((others.count, others.size), (1, 30));
    assert_eq!(top.total, 80);
}

#[test]
fn top_any_level_ranks_deep_folders_above_small_files() {
    let mut fake = Fake::new("/r");
    fake.file("/r", "small", 5);
    let a = fake.dir("/r", "a", Some(1));
    let b = fake.dir(&a, "b", Some(1));
    let c = fake.dir(&b, "c", Some(1));
    fake.file(&c, "x", 70);
    fake.file(&c, "y", 60);
    let tree = run(&fake, &options("/r"));
    let top = tree.top(tree.root(), &view(4, UsageMode::AnyLevel));
    // a, b and c all hold 130; ties go to the earlier node (the shallower folder).
    assert_eq!(names(&tree, &top), ["a", "b", "c", "x"]);
    assert_eq!(top.items[0].permille, 963);
    let others = top.others.unwrap();
    assert_eq!(others.count, 2);
    // Only `small` is outside every listed item.
    assert_eq!((others.size, others.files), (5, 1));
    // The same cached tree answers the children mode without a rescan.
    let children = tree.top(tree.root(), &view(4, UsageMode::Children));
    assert_eq!(names(&tree, &children), ["a", "small"]);
}

#[test]
fn shares_sum_to_1000_for_many_items() {
    let mut fake = Fake::new("/r");
    for index in 0..37 {
        fake.file("/r", &format!("f{index}"), index * 7 + 1);
    }
    let tree = run(&fake, &options("/r"));
    for top_n in [1, 5, 36, 37, 50] {
        let top = tree.top(tree.root(), &view(top_n, UsageMode::Children));
        assert_eq!(total_permille(&top), 1000, "{top_n}");
    }
}

// ---------------------------------------------------------------------------
// Cache

fn cached(fake: &Fake) -> (UsageCache, UsageOptions, Location) {
    let cache = UsageCache::default();
    let options = options("/r");
    let tree = run(fake, &options);
    let location = cache.insert(&options, tree);
    (cache, options, location)
}

#[test]
fn cache_browses_subdirectories_without_scanning() {
    let fake = sample();
    let (cache, options, root_location) = cached(&fake);
    let reads = fake.reads.load(Ordering::SeqCst);
    let mut sub = options.clone();
    sub.root = Location::local("/r/d1");
    let location = cache.open(&sub).expect("served from the cache");
    assert_eq!(fake.reads.load(Ordering::SeqCst), reads);
    let resolved = cache.resolve(&location).unwrap();
    assert_eq!(resolved.tree.name(resolved.node), "d1");
    assert_eq!(cache.real_location(&location), Some(sub.root.clone()));
    assert_eq!(
        parent_usage_location(&location),
        Some(root_location.clone())
    );
    assert_eq!(parent_usage_location(&root_location), None);
    assert_eq!(
        cache.usage_location_of(&root_location, &sub.root),
        Some(location)
    );
    assert_eq!(
        cache.usage_location_of(&root_location, &Location::local("/r/big")),
        None
    );
    // Another link policy, or a root outside the tree, is a miss.
    let mut other = sub.clone();
    other.links = LinkPolicy::Follow;
    assert_eq!(cache.open(&other), None);
    other.links = LinkPolicy::DontFollow;
    other.root = Location::local("/elsewhere");
    assert_eq!(cache.open(&other), None);
    // The same options give the same location; a new view a new one.
    assert_eq!(cache.open(&options), Some(root_location.clone()));
    let mut wider = options.clone();
    wider.top = 5;
    let other_view = cache.open(&wider).unwrap();
    assert_ne!(other_view, root_location);
    assert_eq!(cache.len(), 1);
    assert_eq!(
        cache.with_view(&root_location, wider.view()),
        Some(other_view)
    );
}

#[test]
fn cache_invalidates_and_evicts() {
    let fake = sample();
    let (cache, options, location) = cached(&fake);
    cache.invalidate(&Location::local("/r/d1"));
    assert!(cache.is_empty());
    assert!(cache.resolve(&location).is_none());
    assert_eq!(cache.open(&options), None);

    let cache = UsageCache::new(2);
    for root in ["/r", "/r/d1", "/r/d2"] {
        let mut options = options.clone();
        options.root = Location::local(root);
        let mut fake = Fake::new(root);
        fake.file(root, "x", 1);
        cache.insert(&options, run(&fake, &options));
    }
    assert_eq!(cache.len(), 2);
}

#[test]
fn removal_updates_totals_without_rescan() {
    let fake = sample();
    let (cache, _, location) = cached(&fake);
    assert_eq!(cache.apply_removed(&Location::local("/r/d1/f")), 1);
    let resolved = cache.resolve(&location).unwrap();
    let tree = &resolved.tree;
    let d1 = tree.find(&Location::local("/r/d1")).unwrap();
    assert_eq!(tree.size(d1, SizeMeasure::Apparent), 30);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 145);
    assert_eq!(tree.files(tree.root()), 4);
    assert_eq!(tree.find(&Location::local("/r/d1/f")), None);
    let top = tree.top(d1, &view(5, UsageMode::AnyLevel));
    assert_eq!(names(tree, &top), ["g"]);
    // A whole directory, then things that are not there or the root.
    assert_eq!(cache.apply_removed(&Location::local("/r/d1")), 1);
    let tree = cache.resolve(&location).unwrap().tree;
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 115);
    assert_eq!(tree.directories(tree.root()), 2);
    assert_eq!(cache.apply_removed(&Location::local("/r/d1")), 0);
    assert_eq!(cache.apply_removed(&Location::local("/r")), 0);
    assert_eq!(cache.apply_removed(&Location::local("/elsewhere")), 0);
}

#[test]
fn restoring_counts_a_removed_entry_again() {
    let fake = sample();
    let (cache, _, location) = cached(&fake);
    let gone = Location::local("/r/d1");
    let before = cache.resolve(&location).unwrap().tree;
    let totals = |tree: &UsageTree| {
        (
            tree.size(tree.root(), SizeMeasure::Apparent),
            tree.files(tree.root()),
            tree.directories(tree.root()),
        )
    };
    assert_eq!(cache.apply_removed(&gone), 1);
    assert_eq!(cache.apply_restored(&gone), 1);
    let tree = cache.resolve(&location).unwrap().tree;
    assert_eq!(totals(&tree), totals(&before));
    assert!(tree.find(&Location::local("/r/d1/f")).is_some());
    // What is listed, or was never there, is not added.
    assert_eq!(cache.apply_restored(&gone), 0);
    assert_eq!(cache.apply_restored(&Location::local("/r/new")), 0);
}

#[test]
fn moves_update_totals_without_rescan() {
    let fake = sample();
    let (cache, _, location) = cached(&fake);
    // File to another directory, renamed.
    assert_eq!(
        cache.apply_moved(&Location::local("/r/d1/f"), &Location::local("/r/d2/f2")),
        1
    );
    let tree = cache.resolve(&location).unwrap().tree;
    let size = |path: &str| {
        tree.size(
            tree.find(&Location::local(path)).unwrap(),
            SizeMeasure::Apparent,
        )
    };
    assert_eq!((size("/r/d1"), size("/r/d2"), size("/r")), (30, 60, 195));
    assert_eq!(tree.find(&Location::local("/r/d1/f")), None);
    assert!(tree.find(&Location::local("/r/d2/f2")).is_some());
    drop(tree);

    // A directory with children, and a path inside what was moved.
    cache.apply_moved(&Location::local("/r/d2"), &Location::local("/r/d1/inner"));
    let tree = cache.resolve(&location).unwrap().tree;
    assert_eq!(tree.find(&Location::local("/r/d2")), None);
    let f2 = tree.find(&Location::local("/r/d1/inner/f2")).unwrap();
    assert_eq!(tree.size(f2, SizeMeasure::Apparent), 50);
    assert_eq!(tree.location(f2), Some(Location::local("/r/d1/inner/f2")));
    assert_eq!(size_of(&tree, "/r/d1"), 90);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 195);
    assert_eq!(tree.files(tree.root()), 5);
    let top = tree.top(tree.root(), &view(1, UsageMode::AnyLevel));
    assert_eq!(names(&tree, &top), ["big"]);
    let d1_top = tree.top(
        tree.find(&Location::local("/r/d1")).unwrap(),
        &view(5, UsageMode::Children),
    );
    assert_eq!(names(&tree, &d1_top), ["inner", "g"]);
    drop(tree);

    // Into itself is refused; out of the tree it is a removal.
    assert_eq!(
        cache.apply_moved(
            &Location::local("/r/d1"),
            &Location::local("/r/d1/inner/d1")
        ),
        0
    );
    let tree = cache.resolve(&location).unwrap().tree;
    assert!(tree.find(&Location::local("/r/d1")).is_some());
    drop(tree);
    cache.apply_moved(&Location::local("/r/d1"), &Location::local("/outside/d1"));
    let tree = cache.resolve(&location).unwrap().tree;
    assert_eq!(tree.find(&Location::local("/r/d1")), None);
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 105);
}

fn size_of(tree: &UsageTree, path: &str) -> u64 {
    tree.size(
        tree.find(&Location::local(path)).unwrap(),
        SizeMeasure::Apparent,
    )
}

#[test]
fn a_moved_file_replaces_one_of_the_same_name() {
    let mut fake = Fake::new("/r");
    fake.file("/r", "a", 10);
    fake.file("/r", "b", 7);
    let (cache, _, location) = cached(&fake);
    cache.apply_moved(&Location::local("/r/a"), &Location::local("/r/b"));
    let tree = cache.resolve(&location).unwrap().tree;
    assert_eq!(tree.size(tree.root(), SizeMeasure::Apparent), 10);
    assert_eq!(tree.files(tree.root()), 1);
    assert_eq!(size_of(&tree, "/r/b"), 10);
}

// ---------------------------------------------------------------------------
// Locations

#[test]
fn usage_locations_round_trip() {
    let segments: Vec<OsString> = vec![
        "plain".into(),
        "with space/slash?and#%".into(),
        "ünï".into(),
    ];
    let path = UsagePath {
        id: UsageId(7),
        segments,
    };
    let location = usage_location(&path);
    assert_eq!(parse_usage_location(&location), Some(path.clone()));
    let Location::Virtual { id } = &location else {
        panic!()
    };
    assert!(id.starts_with("usage:7/plain/"));
    let mut parent = path.clone();
    parent.segments.pop();
    assert_eq!(
        parent_usage_location(&usage_location(&path)),
        Some(usage_location(&parent))
    );
}

#[cfg(unix)]
#[test]
fn usage_locations_keep_names_that_are_not_utf8() {
    use std::os::unix::ffi::OsStringExt;
    let odd = UsagePath {
        id: UsageId(1),
        segments: vec![OsString::from_vec(vec![b'a', 0xFF, b'/'])],
    };
    assert_eq!(parse_usage_location(&usage_location(&odd)), Some(odd));
}

#[test]
fn usage_locations_reject_foreign_ids() {
    for bad in ["search:1", "usage:x", "usage:1?foo=2", "usage:1?others=20"] {
        assert_eq!(
            parse_usage_location(&Location::Virtual { id: bad.into() }),
            None
        );
    }
    assert_eq!(parse_usage_location(&Location::local("/")), None);
}

// ---------------------------------------------------------------------------
// UsageVfs

fn list(vfs: &dyn Vfs, location: &Location) -> Vec<Entry> {
    let mut entries = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })
    .unwrap();
    entries
}

fn local_usage() -> (tempfile::TempDir, Arc<UsageCache>, UsageVfs, Location) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("big"), vec![1; 5000]).unwrap();
    fs::write(root.join("mid"), vec![1; 3000]).unwrap();
    fs::write(root.join("small"), vec![1; 10]).unwrap();
    fs::write(root.join("tiny"), vec![1; 5]).unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/inner"), vec![1; 4000]).unwrap();
    let mut options = UsageOptions::new(Location::local(root));
    options.top = 3;
    options.measure = SizeMeasure::Apparent;
    let tree = run(&LocalVfs, &options);
    let cache = Arc::new(UsageCache::default());
    let location = cache.insert(&options, tree);
    let vfs = UsageVfs::new(cache.clone(), Arc::new(|_| Arc::new(LocalVfs)));
    (dir, cache, vfs, location)
}

fn property(entry: &Entry, key: &str) -> PropertyValue {
    entry.property(key).unwrap_or_else(|| panic!("{key}"))
}

#[test]
fn usage_vfs_lists_real_entries_and_others() {
    let (dir, cache, vfs, location) = local_usage();
    let entries = list(&vfs, &location);
    assert_eq!(entries.len(), 4);
    let real: Vec<_> = entries[..3].iter().map(|e| e.location.clone()).collect();
    assert_eq!(
        real,
        ["big", "dir", "mid"].map(|name| Location::Local(dir.path().join(name)))
    );
    // Real entries keep their own metadata and gain the usage properties.
    assert!(entries[1].is_dir());
    assert_eq!(
        property(&entries[1], APP_USAGE_SIZE),
        PropertyValue::Size(4000)
    );
    assert_eq!(
        property(&entries[1], APP_USAGE_FILES),
        PropertyValue::UInt(1)
    );
    assert_eq!(
        property(&entries[0], APP_USAGE_PATH),
        PropertyValue::text("big")
    );
    // Real entries keep the platform's own properties.
    #[cfg(unix)]
    assert!(entries[0].property(keys::UNIX_INODE).is_some());
    #[cfg(windows)]
    assert!(entries[0].property(keys::WIN_ATTRIBUTES).is_some());
    assert!(entries[0].property(APP_USAGE_OTHERS).is_none());
    let shares: u64 = entries
        .iter()
        .map(|e| property(e, APP_USAGE_SHARE).as_number().unwrap() as u64)
        .sum();
    assert_eq!(shares, 1000);

    let others = &entries[3];
    assert!(others.is_dir() && others.attrs.readonly);
    assert_eq!(
        property(others, APP_USAGE_OTHERS),
        PropertyValue::Bool(true)
    );
    assert_eq!(property(others, APP_USAGE_SIZE), PropertyValue::Size(15));
    assert_eq!(property(others, APP_USAGE_COUNT), PropertyValue::UInt(2));
    // The Others row opens the next page: the two items it stands for, no Others.
    let page = list(&vfs, &others.location);
    assert_eq!(
        page.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
        ["small", "tiny"]
    );
    assert!(page.iter().all(|e| e.property(APP_USAGE_OTHERS).is_none()));
    assert_eq!(
        cache.real_location(&others.location),
        cache.real_location(&location)
    );
    assert_eq!(
        parent_usage_location(&others.location),
        Some(location.clone())
    );
    assert!(
        parse_usage_location(&others.location)
            .unwrap()
            .segments
            .last()
            .is_some_and(|name| name == OTHERS_SEGMENT)
    );

    // Drill down into the directory.
    let drilled = cache
        .usage_location_of(&location, &entries[1].location)
        .unwrap();
    let inside = list(&vfs, &drilled);
    assert_eq!(inside.len(), 1);
    assert_eq!(
        inside[0].location,
        Location::Local(dir.path().join("dir/inner"))
    );
}

#[test]
fn usage_vfs_stat_info_and_errors() {
    let (_dir, cache, vfs, location) = local_usage();
    let stat = vfs.stat(&location).unwrap();
    assert!(stat.is_dir());
    assert_eq!(stat.location, location);
    assert_eq!(property(&stat, APP_USAGE_FILES), PropertyValue::UInt(5));
    assert_eq!(property(&stat, APP_USAGE_SIZE), PropertyValue::Size(12_015));
    // A page of Others stats as the folder it pages.
    let others = list(&vfs, &location).pop().unwrap();
    assert_eq!(
        vfs.stat(&others.location).unwrap().location,
        others.location
    );

    let info = vfs.info(&location);
    assert_eq!(info.kind.as_str(), "app/usage");
    assert_eq!(info.label, "Disk usage");
    assert!(vfs.capabilities().contains(info.caps));
    assert_eq!(info.caps, VfsCaps::READ);
    assert!(info.read_only.is_some());

    // Every extra property is declared, with the declared type.
    for entry in list(&vfs, &location).iter().chain(&[stat]) {
        for (key, value) in entry.extra.iter() {
            if let Some(descriptor) = info.property(key) {
                assert_eq!(descriptor.ty, value.ty(), "{key}");
            } else {
                assert!(crate::property::is_standard(key), "{key} undeclared");
            }
        }
    }
    let declared: Vec<_> = info.properties.iter().map(|d| d.key.as_str()).collect();
    assert!(declared.contains(&APP_USAGE_SIZE) && declared.contains(&APP_USAGE_OTHERS));

    // Foreign locations, unknown sessions, mutations, cancellation.
    assert!(matches!(
        vfs.stat(&Location::local("/")),
        Err(VfsError::Unsupported)
    ));
    let gone = Location::Virtual {
        id: "usage:99".into(),
    };
    assert!(matches!(vfs.stat(&gone), Err(VfsError::NotFound(_))));
    assert!(matches!(
        vfs.remove(&location, true),
        Err(VfsError::Unsupported)
    ));
    assert!(matches!(
        vfs.rename(&location, &location),
        Err(VfsError::Unsupported)
    ));
    assert!(matches!(
        vfs.create_dir(&location),
        Err(VfsError::Unsupported)
    ));
    let cancelled = CancelToken::default();
    cancelled.cancel();
    assert!(matches!(
        vfs.read_dir(&location, &cancelled, &mut |_| {}),
        Err(VfsError::Cancelled)
    ));
    cache.clear();
    assert!(matches!(vfs.stat(&location), Err(VfsError::NotFound(_))));
}

#[test]
fn usage_vfs_registers_as_a_namespace() {
    let (dir, _cache, vfs, location) = local_usage();
    let registry = crate::VfsRegistry::default();
    registry.register_virtual_namespace(NAMESPACE, Arc::new(vfs));
    assert_eq!(registry.info(&location).kind.as_str(), "app/usage");
    let mut count = 0;
    registry
        .resolve(&location)
        .read_dir(&location, &CancelToken::default(), &mut |batch| {
            count += batch.len();
        })
        .unwrap();
    assert_eq!(count, 4);
    // The real files still resolve to the local back end.
    let real = Location::Local(dir.path().join("big"));
    assert!(
        registry
            .resolve(&real)
            .capabilities()
            .contains(VfsCaps::WRITE)
    );
}

#[test]
fn any_level_listing_keeps_real_locations_of_nested_files() {
    let (dir, cache, vfs, location) = local_usage();
    let mut options = UsageOptions::new(Location::local(dir.path()));
    options.mode = UsageMode::AnyLevel;
    options.top = 3;
    options.measure = SizeMeasure::Apparent;
    let any = cache.open(&options).unwrap();
    let entries = list(&vfs, &any);
    assert_eq!(entries[0].location, Location::Local(dir.path().join("big")));
    let nested = entries
        .iter()
        .find(|e| e.location == Location::Local(dir.path().join("dir/inner")))
        .expect("a nested item is listed with its real location");
    assert_eq!(
        property(nested, APP_USAGE_PATH),
        PropertyValue::text("dir/inner")
    );
    // Folders are listed too, with their real location.
    assert!(
        entries
            .iter()
            .any(|e| e.is_dir() && e.location == Location::Local(dir.path().join("dir")))
    );
    let _ = location;
}

#[test]
fn usage_listings_sort_biggest_first_with_others_last() {
    let entry = |name: &str, size: Option<u64>, others: bool| {
        let mut pairs = Vec::new();
        if let Some(size) = size {
            pairs.push((
                PropertyKey::from_static(APP_USAGE_SIZE),
                PropertyValue::Size(size),
            ));
        }
        if others {
            pairs.push((
                PropertyKey::from_static(APP_USAGE_OTHERS),
                PropertyValue::Bool(true),
            ));
        }
        Arc::new(Entry {
            name: name.into(),
            location: Location::local(format!("/x/{name}")),
            kind: EntryKind::File,
            size: None,
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: pairs.into_iter().collect(),
        })
    };
    let mut entries = vec![
        entry("Others", Some(9_000), true),
        entry("b", Some(10), false),
        entry("small", Some(5), false),
        entry("a", Some(10), false),
        entry("huge", Some(500), false),
        entry("unknown", None, false),
    ];
    sort_entries(&mut entries);
    let names: Vec<_> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["huge", "a", "b", "small", "unknown", "Others"]);
}
