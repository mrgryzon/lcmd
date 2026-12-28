//! Kernel-assisted file data copy for local to local transfers.
//!
//! The chain is: reflink clone (`FICLONE`), then chunked `copy_file_range(2)`,
//! then (reported to the caller as `Ok(None)`) the userspace read/write loop.
//! Chunking keeps progress, pause and cancellation responsive between calls.
//! Holes in sparse sources are skipped with `SEEK_DATA`/`SEEK_HOLE` and the
//! destination is extended with `set_len`, so sparse files stay sparse where
//! the destination filesystem allows it.

use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::VfsError;

/// How a file's data was transferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Reflink,
    CopyFileRange,
    Userspace,
}

impl Method {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Reflink => "reflink",
            Self::CopyFileRange => "copy_file_range",
            Self::Userspace => "userspace",
        }
    }
}

/// Per-operation tally of the methods used, for debugging and tests.
#[derive(Debug, Default)]
pub struct MethodCounts {
    reflink: AtomicU64,
    copy_file_range: AtomicU64,
    userspace: AtomicU64,
}

impl MethodCounts {
    pub fn record(&self, method: Method) {
        let counter = match method {
            Method::Reflink => &self.reflink,
            Method::CopyFileRange => &self.copy_file_range,
            Method::Userspace => &self.userspace,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    #[must_use]
    pub fn get(&self, method: Method) -> u64 {
        match method {
            Method::Reflink => &self.reflink,
            Method::CopyFileRange => &self.copy_file_range,
            Method::Userspace => &self.userspace,
        }
        .load(Ordering::Relaxed)
    }
}

/// Which native steps may be tried. Tests use it to force a fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strategy {
    pub reflink: bool,
    pub copy_file_range: bool,
    pub chunk: usize,
}

impl Default for Strategy {
    fn default() -> Self {
        Self {
            reflink: true,
            copy_file_range: true,
            chunk: 32 * 1024 * 1024,
        }
    }
}

/// Callbacks into the owning job.
pub struct Hooks<'a> {
    /// Waits while paused; returns `Err(Cancelled)` once cancelled.
    pub check: &'a dyn Fn() -> Result<(), VfsError>,
    /// Adds (or, when negative, rolls back) completed bytes.
    pub advance: &'a dyn Fn(i64),
}

/// Copies the whole data of `src` into the empty, writable `dst`.
///
/// Returns the method used, or `Ok(None)` when the caller must copy in
/// userspace; in that case `dst` is empty again and progress was rolled back.
#[cfg(target_os = "linux")]
pub fn copy_data(
    src: &File,
    dst: &File,
    strategy: &Strategy,
    hooks: &Hooks<'_>,
) -> Result<Option<Method>, VfsError> {
    use rustix::fs::{SeekFrom, copy_file_range, ioctl_ficlone, seek};
    use rustix::io::Errno;

    enum Stop {
        Fallback,
        Fail(VfsError),
    }
    let io_error = |error: std::io::Error| VfsError::from_io(&"native copy", error);
    let len = src.metadata().map_err(io_error)?.len();
    if strategy.reflink {
        (hooks.check)()?;
        if ioctl_ficlone(dst, src).is_ok() {
            (hooks.advance)(i64::try_from(len).unwrap_or(i64::MAX));
            return Ok(Some(Method::Reflink));
        }
    }
    if !strategy.copy_file_range {
        return Ok(None);
    }
    let mut reported: i64 = 0;
    let advance = |bytes: u64, reported: &mut i64| {
        let delta = i64::try_from(bytes).unwrap_or(i64::MAX);
        *reported = reported.saturating_add(delta);
        (hooks.advance)(delta);
    };
    let result = (|| -> Result<(), Stop> {
        let mut pos = 0u64;
        'extents: loop {
            (hooks.check)().map_err(Stop::Fail)?;
            let (data, end) = match seek(src, SeekFrom::Data(pos)) {
                Ok(data) => {
                    let end = seek(src, SeekFrom::Hole(data)).unwrap_or(len.max(data));
                    (data, end)
                }
                Err(Errno::NXIO) => break,
                Err(_) => (pos, len.max(pos)),
            };
            if data > pos {
                advance(data - pos, &mut reported);
            }
            let mut offset = data;
            while offset < end {
                (hooks.check)().map_err(Stop::Fail)?;
                let want =
                    usize::try_from(end - offset).map_or(strategy.chunk, |n| n.min(strategy.chunk));
                let mut off_in = offset;
                let mut off_out = offset;
                match copy_file_range(src, Some(&mut off_in), dst, Some(&mut off_out), want) {
                    Ok(0) => {
                        pos = offset;
                        break 'extents;
                    }
                    Ok(count) => {
                        offset += count as u64;
                        advance(count as u64, &mut reported);
                    }
                    Err(Errno::INTR) => {}
                    Err(
                        Errno::XDEV
                        | Errno::NOSYS
                        | Errno::INVAL
                        | Errno::OPNOTSUPP
                        | Errno::PERM
                        | Errno::BADF
                        | Errno::NODEV
                        | Errno::ISDIR
                        // Which side failed? Reading and writing apart tells.
                        | Errno::IO,
                    ) => return Err(Stop::Fallback),
                    Err(error) => {
                        return Err(Stop::Fail(VfsError::from_io(
                            &"native copy",
                            std::io::Error::from_raw_os_error(error.raw_os_error()),
                        )));
                    }
                }
            }
            pos = end;
        }
        (hooks.check)().map_err(Stop::Fail)?;
        // Not longer than the source was, should it have grown: nothing was
        // read there, and the copy would end in zeros.
        let final_len = src.metadata().map_or(len, |m| m.len()).min(len).max(pos);
        if final_len > pos {
            advance(final_len - pos, &mut reported);
        }
        dst.set_len(final_len)
            .map_err(|error| Stop::Fail(io_error(error)))
    })();
    match result {
        Ok(()) => Ok(Some(Method::CopyFileRange)),
        Err(Stop::Fail(error)) => Err(error),
        Err(Stop::Fallback) => {
            (hooks.advance)(-reported);
            dst.set_len(0).map_err(io_error)?;
            Ok(None)
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn copy_data(
    _src: &File,
    _dst: &File,
    _strategy: &Strategy,
    _hooks: &Hooks<'_>,
) -> Result<Option<Method>, VfsError> {
    Ok(None)
}

#[cfg(all(test, target_os = "linux"))]
#[allow(
    clippy::cast_possible_wrap,
    clippy::needless_pass_by_value,
    clippy::duration_suboptimal_units,
    clippy::cast_possible_truncation
)]
mod tests {
    use super::*;
    use crate::Location;
    use crate::jobs::{JobEvent, JobManager, JobProgress, JobState, Outcome};
    use crate::ops::{Copy, CopyOptions, Move};
    use std::cell::Cell;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::tempdir;

    /// A directory on the same Btrfs as the repository's `target/`, if any.
    fn btrfs_dir() -> Option<tempfile::TempDir> {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        fs::create_dir_all(&base).ok()?;
        let dir = tempfile::Builder::new()
            .prefix("native-copy-test-")
            .tempdir_in(&base)
            .ok()?;
        let kind = rustix::fs::statfs(dir.path()).ok()?.f_type;
        (kind == 0x9123_683E).then_some(dir)
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn copy(
        src: &File,
        dst: &File,
        strategy: Strategy,
        cancel_after: Option<usize>,
    ) -> (Result<Option<Method>, VfsError>, i64) {
        let done = Cell::new(0i64);
        let checks = Cell::new(0usize);
        let check = || {
            checks.set(checks.get() + 1);
            if cancel_after.is_some_and(|limit| checks.get() > limit) {
                Err(VfsError::Cancelled)
            } else {
                Ok(())
            }
        };
        let advance = |delta: i64| done.set(done.get() + delta);
        let result = copy_data(
            src,
            dst,
            &strategy,
            &Hooks {
                check: &check,
                advance: &advance,
            },
        );
        (result, done.get())
    }

    #[test]
    fn a_source_that_grows_while_copied_gives_no_zeros() {
        // Whenever it grows, the copy is what the source began with.
        for when in 1..=8 {
            let dir = tempdir().unwrap();
            let (src, data) = fixture(dir.path(), 3 * 1024 * 1024);
            let dst = dir.path().join("dst.bin");
            let calls = Cell::new(0);
            let check = || {
                calls.set(calls.get() + 1);
                if calls.get() == when {
                    let mut file = fs::OpenOptions::new().append(true).open(&src).unwrap();
                    file.write_all(&pattern(1024 * 1024)).unwrap();
                }
                Ok(())
            };
            let strategy = Strategy {
                reflink: false,
                chunk: 1024 * 1024,
                ..Strategy::default()
            };
            copy_data(
                &File::open(&src).unwrap(),
                &File::create(&dst).unwrap(),
                &strategy,
                &Hooks {
                    check: &check,
                    advance: &|_| {},
                },
            )
            .unwrap();
            let copied = fs::read(&dst).unwrap();
            assert!(copied.len() >= data.len(), "grown at {when}");
            assert!(
                fs::read(&src).unwrap().starts_with(&copied),
                "grown at {when}: {} bytes differ from the source",
                copied.len()
            );
        }
    }

    fn fixture(dir: &Path, len: usize) -> (PathBuf, Vec<u8>) {
        let path = dir.join("src.bin");
        let data = pattern(len);
        fs::write(&path, &data).unwrap();
        (path, data)
    }

    #[test]
    fn copy_file_range_copies_content_and_reports_full_progress() {
        let dir = tempdir().unwrap();
        let (src, data) = fixture(dir.path(), 5 * 1024 * 1024 + 123);
        let dst = dir.path().join("dst.bin");
        let strategy = Strategy {
            reflink: false,
            chunk: 1024 * 1024,
            ..Strategy::default()
        };
        let (result, done) = copy(
            &File::open(&src).unwrap(),
            &File::create(&dst).unwrap(),
            strategy,
            None,
        );
        assert_eq!(result.unwrap(), Some(Method::CopyFileRange));
        assert_eq!(done, data.len() as i64);
        assert_eq!(fs::read(&dst).unwrap(), data);
    }

    #[test]
    fn disabled_strategies_defer_to_userspace_without_touching_destination() {
        let dir = tempdir().unwrap();
        let (src, data) = fixture(dir.path(), 4096);
        let dst = dir.path().join("dst.bin");
        let strategy = Strategy {
            reflink: false,
            copy_file_range: false,
            ..Strategy::default()
        };
        let (result, done) = copy(
            &File::open(&src).unwrap(),
            &File::create(&dst).unwrap(),
            strategy,
            None,
        );
        assert_eq!(result.unwrap(), None);
        assert_eq!(done, 0);
        assert_eq!(fs::metadata(&dst).unwrap().len(), 0);
        assert_eq!(data.len(), 4096);
    }

    #[test]
    fn default_chain_picks_reflink_or_copy_file_range_and_matches_source() {
        let dir = tempdir().unwrap();
        let (src, data) = fixture(dir.path(), 3 * 1024 * 1024);
        let dst = dir.path().join("dst.bin");
        let (result, done) = copy(
            &File::open(&src).unwrap(),
            &File::create(&dst).unwrap(),
            Strategy::default(),
            None,
        );
        // tmpfs has no reflink, so the chain falls through to copy_file_range.
        assert!(matches!(
            result.unwrap(),
            Some(Method::Reflink | Method::CopyFileRange)
        ));
        assert_eq!(done, data.len() as i64);
        assert_eq!(fs::read(&dst).unwrap(), data);
    }

    #[test]
    fn reflink_clones_on_btrfs_when_available() {
        let Some(dir) = btrfs_dir() else {
            eprintln!("skipping: no Btrfs available under target/");
            return;
        };
        let (src, data) = fixture(dir.path(), 2 * 1024 * 1024);
        let dst = dir.path().join("dst.bin");
        let (result, done) = copy(
            &File::open(&src).unwrap(),
            &File::create(&dst).unwrap(),
            Strategy::default(),
            None,
        );
        assert_eq!(result.unwrap(), Some(Method::Reflink));
        assert_eq!(done, data.len() as i64);
        assert_eq!(fs::read(&dst).unwrap(), data);
    }

    #[test]
    fn cancellation_stops_between_chunks_of_a_large_file() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("big.bin");
        let mut file = File::create(&src).unwrap();
        let block = pattern(1024 * 1024);
        for _ in 0..64 {
            file.write_all(&block).unwrap();
        }
        drop(file);
        let dst = dir.path().join("dst.bin");
        let strategy = Strategy {
            reflink: false,
            chunk: 1024 * 1024,
            ..Strategy::default()
        };
        let (result, done) = copy(
            &File::open(&src).unwrap(),
            &File::create(&dst).unwrap(),
            strategy,
            Some(6),
        );
        assert!(matches!(result, Err(VfsError::Cancelled)));
        assert!(done > 0 && done < 64 * 1024 * 1024, "copied {done}");
        assert!(fs::metadata(&dst).unwrap().len() < 64 * 1024 * 1024);
    }

    #[test]
    fn sparse_source_stays_sparse_and_progress_covers_holes() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("sparse.bin");
        let file = File::create(&src).unwrap();
        file.set_len(64 * 1024 * 1024).unwrap();
        rustix::fs::seek(&file, rustix::fs::SeekFrom::Start(48 * 1024 * 1024)).unwrap();
        (&file).write_all(&pattern(1024 * 1024)).unwrap();
        file.set_len(80 * 1024 * 1024).unwrap();
        drop(file);
        let dst = dir.path().join("dst.bin");
        let strategy = Strategy {
            reflink: false,
            chunk: 4 * 1024 * 1024,
            ..Strategy::default()
        };
        let (result, done) = copy(
            &File::open(&src).unwrap(),
            &File::create(&dst).unwrap(),
            strategy,
            None,
        );
        assert_eq!(result.unwrap(), Some(Method::CopyFileRange));
        assert_eq!(done, 80 * 1024 * 1024);
        assert_eq!(fs::read(&src).unwrap(), fs::read(&dst).unwrap());
        let allocated = fs::metadata(&dst).unwrap().blocks() * 512;
        assert!(allocated < 16 * 1024 * 1024, "allocated {allocated} bytes");
    }

    fn run(
        manager: &JobManager,
        events: &std::sync::mpsc::Receiver<JobEvent>,
        id: crate::jobs::JobId,
    ) -> (Outcome, JobProgress) {
        let mut last = JobProgress::default();
        let _ = manager;
        loop {
            match events.recv_timeout(Duration::from_secs(20)).unwrap() {
                JobEvent::Progress {
                    id: event,
                    progress,
                    ..
                } if event == id => last = progress,
                JobEvent::State {
                    id: event,
                    state: JobState::Finished(outcome),
                } if event == id => return (outcome, last),
                _ => {}
            }
        }
    }

    fn run_copy(
        sources: Vec<PathBuf>,
        target: &Path,
        options: CopyOptions,
    ) -> (Outcome, JobProgress) {
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit(Copy::with_options(
            sources.iter().map(Location::local).collect(),
            Location::local(target),
            options,
        ));
        run(&manager, &events, id)
    }

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::write(root.join("a.bin"), pattern(300_000)).unwrap();
        fs::write(root.join("sub/b.bin"), pattern(70_000)).unwrap();
        fs::write(root.join("sub/deep/c.bin"), pattern(1)).unwrap();
        fs::write(root.join("sub/empty.bin"), b"").unwrap();
        fs::set_permissions(root.join("a.bin"), fs::Permissions::from_mode(0o751)).unwrap();
    }

    #[test]
    fn job_copy_uses_native_path_and_preserves_metadata() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("tree");
        tree(&src);
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400 * 30);
        File::open(src.join("a.bin"))
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let options = CopyOptions {
            preserve_permissions: true,
            verify: true,
            ..CopyOptions::default()
        };
        let counts = Arc::clone(&options.method_counts);
        let (outcome, progress) = run_copy(vec![src.clone()], &out, options);
        assert_eq!(outcome, Outcome::Ok);
        // Three non-empty files go through the kernel; the empty one does not.
        assert_eq!(
            counts.get(Method::Reflink) + counts.get(Method::CopyFileRange),
            3
        );
        assert_eq!(counts.get(Method::Userspace), 1);
        assert_eq!(progress.bytes_done, 300_000 + 70_000 + 1);
        let copied = out.join("tree");
        assert_eq!(fs::read(copied.join("a.bin")).unwrap(), pattern(300_000));
        assert_eq!(fs::read(copied.join("sub/deep/c.bin")).unwrap(), pattern(1));
        let meta = fs::metadata(copied.join("a.bin")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o751);
        assert_eq!(meta.modified().unwrap(), old);
    }

    #[test]
    fn job_copy_with_setting_off_or_strategies_disabled_uses_userspace() {
        for (native_copy, strategy) in [
            (false, Strategy::default()),
            (
                true,
                Strategy {
                    reflink: false,
                    copy_file_range: false,
                    ..Strategy::default()
                },
            ),
        ] {
            let dir = tempdir().unwrap();
            let src = dir.path().join("tree");
            tree(&src);
            let out = dir.path().join("out");
            fs::create_dir(&out).unwrap();
            let options = CopyOptions {
                native_copy,
                native_strategy: strategy,
                verify: true,
                ..CopyOptions::default()
            };
            let counts = Arc::clone(&options.method_counts);
            let (outcome, progress) = run_copy(vec![src.clone()], &out, options);
            assert_eq!(outcome, Outcome::Ok);
            assert_eq!(counts.get(Method::Userspace), 4);
            assert_eq!(counts.get(Method::Reflink), 0);
            assert_eq!(counts.get(Method::CopyFileRange), 0);
            assert_eq!(progress.bytes_done, 370_001);
            assert_eq!(
                fs::read(out.join("tree/sub/b.bin")).unwrap(),
                pattern(70_000)
            );
        }
    }

    #[test]
    fn same_filesystem_move_is_a_single_rename() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("tree");
        tree(&src);
        let inode = fs::metadata(&src).unwrap().ino();
        let file_inode = fs::metadata(src.join("a.bin")).unwrap().ino();
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let mut op = Move::new(vec![Location::local(&src)], Location::local(&out));
        let counts = Arc::clone(&op.options.copy_options.method_counts);
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit({
            op.options.copy_options.native_copy = true;
            op
        });
        let (outcome, _) = run(&manager, &events, id);
        assert_eq!(outcome, Outcome::Ok);
        assert!(!src.exists());
        assert_eq!(fs::metadata(out.join("tree")).unwrap().ino(), inode);
        assert_eq!(
            fs::metadata(out.join("tree/a.bin")).unwrap().ino(),
            file_inode
        );
        assert_eq!(counts.get(Method::Userspace), 0);
        assert_eq!(counts.get(Method::CopyFileRange), 0);
        assert_eq!(counts.get(Method::Reflink), 0);
    }

    #[test]
    fn cross_filesystem_move_falls_back_to_native_copy_then_delete() {
        let Some(other) = btrfs_dir() else {
            eprintln!("skipping: no second filesystem available");
            return;
        };
        let dir = tempdir().unwrap();
        if fs::metadata(dir.path()).unwrap().dev() == fs::metadata(other.path()).unwrap().dev() {
            eprintln!("skipping: temp dir is on the same filesystem");
            return;
        }
        let src = dir.path().join("tree");
        tree(&src);
        let out = other.path().join("out");
        fs::create_dir(&out).unwrap();
        let op = Move::new(vec![Location::local(&src)], Location::local(&out));
        let counts = Arc::clone(&op.options.copy_options.method_counts);
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit(op);
        let (outcome, progress) = run(&manager, &events, id);
        assert_eq!(outcome, Outcome::Ok);
        assert!(!src.exists());
        assert_eq!(
            fs::read(out.join("tree/sub/b.bin")).unwrap(),
            pattern(70_000)
        );
        assert_eq!(progress.bytes_done, 370_001);
        // Kernels differ on cross-filesystem copy_file_range (tmpfs to Btrfs
        // is refused), so only require that every file was copied once, with
        // the userspace loop as the fallback, and that nothing was cloned.
        let kernel = counts.get(Method::CopyFileRange);
        assert_eq!(kernel + counts.get(Method::Userspace), 4);
        assert!(kernel == 0 || kernel == 3);
        assert_eq!(counts.get(Method::Reflink), 0);
    }

    /// Manual timing: `cargo test -p lcmd-core --release bench_ -- --ignored --nocapture`
    #[test]
    #[ignore = "writes a large fixture on Btrfs; run manually"]
    fn bench_native_vs_userspace() {
        let Some(dir) = btrfs_dir() else { return };
        let size: u64 = 1 << 30;
        let real = dir.path().join("real.bin");
        let mut file = File::create(&real).unwrap();
        let block = pattern(1024 * 1024);
        for _ in 0..(size >> 20) {
            file.write_all(&block).unwrap();
        }
        file.sync_all().unwrap();
        drop(file);
        let sparse = dir.path().join("sparse.bin");
        let file = File::create(&sparse).unwrap();
        file.set_len(2 << 30).unwrap();
        drop(file);
        for (name, source) in [("1 GiB real", &real), ("2 GiB sparse", &sparse)] {
            for (label, native, strategy) in [
                ("userspace loop", false, Strategy::default()),
                (
                    "copy_file_range only",
                    true,
                    Strategy {
                        reflink: false,
                        ..Strategy::default()
                    },
                ),
                ("reflink (default chain)", true, Strategy::default()),
            ] {
                let out = dir.path().join("out");
                fs::create_dir_all(&out).unwrap();
                let options = CopyOptions {
                    native_copy: native,
                    native_strategy: strategy,
                    ..CopyOptions::default()
                };
                let started = std::time::Instant::now();
                let (outcome, _) = run_copy(vec![source.clone()], &out, options);
                let elapsed = started.elapsed();
                assert_eq!(outcome, Outcome::Ok);
                eprintln!("BENCH {name} {label}: {elapsed:?}");
                fs::remove_dir_all(&out).unwrap();
            }
        }
    }
}
