//! A `Vfs` for GUI tests whose directory reads take a chosen time.

use std::time::Duration;

use lcmd_core::{CancelToken, Entry, FsInfo, Location, Vfs, VfsCaps, VfsError};

/// Reads the real directory slowly, so a scan stays running long enough to watch and
/// cancel it.
pub(crate) struct SlowVfs(pub(crate) lcmd_core::LocalVfs, pub(crate) Duration);

impl Vfs for SlowVfs {
    fn capabilities(&self) -> VfsCaps {
        self.0.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        self.0.info(location)
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let step = Duration::from_millis(10);
        let mut waited = Duration::ZERO;
        while waited < self.1 {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            std::thread::sleep(step);
            waited += step;
        }
        self.0.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.0.stat(location)
    }
    fn open_read(
        &self,
        location: &Location,
    ) -> Result<Box<dyn lcmd_core::ReadSeek + Send>, VfsError> {
        self.0.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: lcmd_core::WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        self.0.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.0.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.0.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.0.rename(from, to)
    }
}
