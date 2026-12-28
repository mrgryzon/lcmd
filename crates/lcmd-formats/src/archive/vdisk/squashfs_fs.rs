//! The `SquashFS` driver: volumes read by [`crate::archive::squashfs`], which
//! also reads whole `SquashFS` files. Read-only by design: a `SquashFS` image is
//! made as a whole and never changed.
use std::io;
use std::sync::Arc;
use std::time::Duration;

use crate::archive::squashfs::{self, SquashFs};
use crate::archive::{archive_traits, keys};
use crate::property::keys as standard_keys;
use crate::vfs::ReadSeek;
use crate::vfs::info::{FsTraits, NameRules, PermissionModel};

use super::DiskError;
use super::diagnosis::Fact;
use super::filesystem::{FsDriver, VolumeFs, VolumeProbe};

/// Why the files of a `SquashFS` image are read-only.
pub const SQUASHFS_WRITE_MESSAGE: &str =
    // Translators: shown for the files of a SquashFS image, a file system that
    // is only ever made as a whole.
    crate::n_!("SquashFS is a read-only file system: its files cannot be changed");

/// The `SquashFS` driver.
pub(super) struct SquashFsDriver;

/// The traits of `SquashFS`: POSIX names and permissions, times in seconds.
pub fn squashfs_traits() -> FsTraits {
    let mut traits = archive_traits(PermissionModel::Posix, Duration::from_secs(1));
    traits.names = NameRules::posix();
    traits
}

/// The keys of the properties the entries of a `SquashFS` image carry.
pub fn squashfs_properties() -> &'static [&'static str] {
    &[
        standard_keys::UNIX_MODE,
        standard_keys::UNIX_UID,
        standard_keys::UNIX_GID,
        keys::SPECIAL,
    ]
}

impl FsDriver for SquashFsDriver {
    fn id(&self) -> &'static str {
        "squashfs"
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        Ok(squashfs::has_magic(probe.head()).then_some("SquashFS"))
    }

    fn bare_volume(&self, head: &[u8], _len: u64) -> bool {
        // Also an image that is cut short or of a refused version: opening it
        // says so.
        squashfs::is_squashfs(head)
    }

    fn check(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<(), DiskError> {
        squashfs::check(volume, len)
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        Ok(squashfs::facts(probe.head()))
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        Ok(Arc::new(SquashFs::open(volume, len)?))
    }

    fn traits(&self) -> FsTraits {
        squashfs_traits()
    }

    fn properties(&self) -> &'static [&'static str] {
        squashfs_properties()
    }

    fn read_only_message(&self) -> &'static str {
        SQUASHFS_WRITE_MESSAGE
    }
}
