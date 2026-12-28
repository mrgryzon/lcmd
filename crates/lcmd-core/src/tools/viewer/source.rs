//! The file a viewer reads.
//!
//! Windows lets no folder above an open file be renamed, whatever the open
//! file shares. There the file is open only while it is being read, so that a
//! viewer on screen holds nothing: it is opened by its name again for the next
//! read. Elsewhere it stays open, and can still be read after it was renamed or
//! deleted.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::lock_io;

const NAME: &str = "viewer file";

pub(super) struct Source {
    path: PathBuf,
    /// Whether the file is closed while nothing reads it.
    closes: bool,
    state: Mutex<State>,
}

struct State {
    file: Option<File>,
    /// The number of [`Held`] guards.
    held: usize,
}

/// Keeps the file open for an operation of several reads.
#[must_use]
pub(super) struct Held<'a>(&'a Source);

impl Source {
    /// Opens the file at `path`.
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        Self::with_closing(path, cfg!(windows))
    }

    fn with_closing(path: &Path, closes: bool) -> io::Result<Self> {
        let file = File::open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            closes,
            state: Mutex::new(State {
                file: (!closes).then_some(file),
                held: 0,
            }),
        })
    }

    pub(super) fn hold(&self) -> Held<'_> {
        // A poisoned lock fails the reads, which say so.
        if let Ok(mut state) = self.state.lock() {
            state.held += 1;
        }
        Held(self)
    }

    /// Exactly `length` bytes from `offset`.
    pub(super) fn read_at(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let mut state = lock_io(&self.state, NAME)?;
        let mut file = match state.file.take() {
            Some(file) => file,
            None => File::open(&self.path)?,
        };
        let mut buffer = vec![0; length];
        let read = file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| file.read_exact(&mut buffer));
        if !self.closes || state.held > 0 {
            state.file = Some(file);
        }
        read.map(|()| buffer)
    }

    #[cfg(test)]
    fn is_open(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.file.is_some())
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.held = state.held.saturating_sub(1);
            if state.held == 0 && self.0.closes {
                state.file = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_closes_is_open_only_while_it_is_held() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.txt");
        std::fs::write(&path, b"0123456789").unwrap();
        let source = Source::with_closing(&path, true).unwrap();
        assert!(!source.is_open());
        assert_eq!(source.read_at(2, 3).unwrap(), b"234");
        assert!(!source.is_open());
        {
            let _outer = source.hold();
            let inner = source.hold();
            source.read_at(0, 1).unwrap();
            drop(inner);
            assert!(source.is_open());
        }
        assert!(!source.is_open());
        // Read by name again: what is gone cannot be read.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            source.read_at(0, 1).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_kept_open_is_read_after_it_was_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.txt");
        std::fs::write(&path, b"abc").unwrap();
        let source = Source::with_closing(&path, false).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(source.read_at(0, 3).unwrap(), b"abc");
    }

    #[cfg(windows)]
    #[test]
    fn the_folders_above_a_viewed_file_can_be_renamed() {
        let folder = tempfile::tempdir().unwrap();
        let above = folder.path().join("above");
        std::fs::create_dir_all(above.join("sub")).unwrap();
        std::fs::write(above.join("sub/a.txt"), "one\ntwo\n").unwrap();
        let viewer = super::super::ViewerFile::open(above.join("sub/a.txt"), None).unwrap();
        while !viewer.progress().complete {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        viewer
            .read_lines(0, 2, &crate::CancelToken::default())
            .unwrap();
        // The indexing thread lets go a moment after it says it is done.
        let renamed = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            std::fs::rename(&above, folder.path().join("moved")).is_ok()
        });
        assert!(renamed);
    }
}
