//! A `Vfs` for GUI tests that does not answer until the test lets it.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lcmd_core::{CancelToken, Entry, FsInfo, LocalVfs, Location, Vfs, VfsCaps, VfsError};

/// The longest it holds something up, so that a failed test ends.
const LIMIT: Duration = Duration::from_secs(60);

/// The local files, where each rename waits for [`GateVfs::allow`].
#[derive(Default)]
pub(crate) struct GateVfs {
    asked: AtomicUsize,
    allowed: AtomicUsize,
    info_held: AtomicBool,
    stat_held: AtomicBool,
}

fn wait_until(open: impl Fn() -> bool) {
    let start = Instant::now();
    while !open() && start.elapsed() < LIMIT {
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl GateVfs {
    /// Puts it before the item at `path` (a folder: what is asked of the folder).
    pub(crate) fn install(registry: &lcmd_core::VfsRegistry, path: &Path) -> Arc<Self> {
        let gate = Arc::new(Self::default());
        registry.register(Location::local(path), gate.clone());
        gate
    }

    /// Lets `count` more renames through.
    pub(crate) fn allow(&self, count: usize) {
        self.allowed.fetch_add(count, Ordering::SeqCst);
    }

    /// How many renames were asked for.
    pub(crate) fn waiting(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    pub(crate) fn hold_info(&self, held: bool) {
        self.info_held.store(held, Ordering::SeqCst);
    }

    pub(crate) fn hold_stat(&self, held: bool) {
        self.stat_held.store(held, Ordering::SeqCst);
    }
}

impl Vfs for GateVfs {
    fn capabilities(&self) -> VfsCaps {
        LocalVfs.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        // The window asks as well; only the preview worker is held up.
        if !glib::MainContext::default().is_owner() {
            wait_until(|| !self.info_held.load(Ordering::SeqCst));
        }
        LocalVfs.info(location)
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        LocalVfs.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        wait_until(|| !self.stat_held.load(Ordering::SeqCst));
        LocalVfs.stat(location)
    }
    fn open_read(
        &self,
        location: &Location,
    ) -> Result<Box<dyn lcmd_core::ReadSeek + Send>, VfsError> {
        LocalVfs.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: lcmd_core::WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        LocalVfs.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        LocalVfs.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        LocalVfs.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let turn = self.asked.fetch_add(1, Ordering::SeqCst);
        wait_until(|| self.allowed.load(Ordering::SeqCst) > turn);
        LocalVfs.rename(from, to)
    }
}
