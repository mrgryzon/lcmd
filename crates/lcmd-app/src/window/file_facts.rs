//! What the right-click menu and "Open as administrator" need to know about a
//! local item that only reading it tells. The item may be on a computer that is
//! off, so it is never read on the main thread.

use std::sync::Arc;

use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::{Entry, Location};

use super::{LcmdWindow, archive_by_name, opens_as_archive};
use crate::places::navigation::{LOCAL_ANSWER, wait_for};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct FileFacts {
    /// A folder, or a link to one.
    pub(crate) is_dir: bool,
    /// Browsed like a folder (archive support is on).
    pub(crate) browses: bool,
    /// An archive that "Unpack…" takes.
    pub(crate) unpacks: bool,
    /// A program, which Enter runs.
    pub(crate) program: bool,
}

/// Reads the facts of one entry; made on the main thread, run off it.
pub(crate) struct Look {
    entry: Arc<Entry>,
    archives: Arc<ArchiveVfs>,
    browsing: bool,
}

impl Look {
    pub(crate) fn new(window: &LcmdWindow, entry: &Entry) -> Self {
        Self {
            entry: Arc::new(entry.clone()),
            archives: window.registry().archives(),
            browsing: window.config_snapshot().archives.enabled,
        }
    }

    /// What the name and the listing tell, without reading anything.
    pub(crate) fn guess(&self) -> FileFacts {
        let entry = &self.entry;
        let is_dir = entry.is_dir_like();
        let name = entry.name.to_string_lossy();
        let archive_name = self.archives.is_plugin_name(&name)
            || lcmd_core::vfs::archive::is_archive_name(&name)
            || lcmd_core::vfs::archive::volumes::is_volume_name(&name);
        FileFacts {
            is_dir,
            browses: self.browsing && !is_dir && archive_by_name(&self.archives, entry),
            unpacks: matches!(entry.location, Location::Local(_)) && !is_dir && archive_name,
            program: false,
        }
    }

    /// The facts as the file itself tells them. Blocks for as long as its
    /// disk does.
    pub(crate) fn read(&self) -> FileFacts {
        crate::operations::destination::held();
        let entry = &self.entry;
        let local = match &entry.location {
            Location::Local(path) => Some(path),
            _ => None,
        };
        let is_dir = entry.is_dir_like() || local.is_some_and(|path| path.is_dir());
        FileFacts {
            is_dir,
            browses: self.browsing && opens_as_archive(&self.archives, entry),
            unpacks: !crate::operations::archives_to_unpack(
                &self.archives,
                std::slice::from_ref(entry),
            )
            .0
            .is_empty(),
            program: !is_dir && local.is_some_and(|path| lcmd_core::launch::detect(path).is_some()),
        }
    }

    /// [`Self::read`] for what has to show at once: [`Self::guess`] when the
    /// disk does not answer in the time Enter waits for it.
    pub(crate) fn soon(self) -> FileFacts {
        if !matches!(self.entry.location, Location::Local(_)) {
            return self.guess();
        }
        let guess = self.guess();
        wait_for(LOCAL_ANSWER, move || self.read()).unwrap_or(guess)
    }
}
