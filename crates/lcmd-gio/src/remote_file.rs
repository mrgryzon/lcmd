//! The one place that makes [`gio::File`]s from URIs, and why.
//!
//! `GVfs` (seen with 1.62.0, unchanged in its master in December 2026) frees memory
//! that is still in use when two threads handle files of the same server. All
//! `GFile`s of a server share one reference-counted `GMountSpec`, found
//! through a global table. `g_mount_spec_unref` first drops the count to zero and
//! only then takes the table's lock to remove the entry; in between,
//! `g_mount_spec_get_unique_for` on another thread still finds it and hands it to a
//! new `GFile`. The first thread frees it all the same, and the other one crashes
//! with a segmentation fault or a damaged heap. Creating and dropping files is
//! enough, mounted or not, for every scheme (SMB, SFTP, FTP, `WebDAV`, `admin`, …);
//! a listing thread next to the main thread does just that.
//!
//! The count must therefore never reach zero: [`file_for_uri`] keeps one `GFile`
//! per mount spec for the life of the process. They cost a few hundred bytes for
//! each server or share used.
//!
//! Not covered are the specs of `http` (`GVfs` makes one per address; lcmd does not
//! browse them) and files that do not come from here and whose spec no file from
//! here shares: the root of a mount below a path prefix, or a path below the FUSE
//! mount, at the moment it is unmounted.

use std::sync::{Mutex, PoisonError};

use gio::prelude::*;

/// The root of every mount spec used so far, never dropped (see the module).
static PINNED: Mutex<Vec<gio::File>> = Mutex::new(Vec::new());

/// `gio::File::for_uri`, safe to use from several threads (see the module). Use it
/// for every URI that is not known to be local; `clippy.toml` forbids the other.
/// It does no input or output for them, so it may be called on the main thread.
#[must_use]
#[expect(clippy::disallowed_methods, reason = "this is the guarded call")]
pub fn file_for_uri(uri: &str) -> gio::File {
    // Local files have no mount spec, and for a path below the FUSE mount GVfs
    // may ask its daemon: not while the lock is held.
    if uri
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
    {
        return gio::File::for_uri(uri);
    }
    // The file is made under the lock: otherwise two threads could race for a
    // spec that is not pinned yet.
    let mut pinned = PINNED.lock().unwrap_or_else(PoisonError::into_inner);
    let file = gio::File::for_uri(uri);
    // Without GVfs (or for a scheme it does not know) there is no spec to keep.
    if file.type_().name() == "GDaemonFile" {
        let root = file.resolve_relative_path("/");
        // Equal roots have the same spec: `GVfs` compares the specs.
        if !pinned.iter().any(|kept| kept.equal(&root)) {
            pinned.push(root);
        }
    }
    file
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

    use super::*;

    fn pins_of(host: &str) -> usize {
        PINNED
            .lock()
            .unwrap()
            .iter()
            .filter(|file| file.uri().contains(host))
            .count()
    }

    #[test]
    fn one_file_is_kept_for_each_mount() {
        let file = file_for_uri("sftp://pins.invalid/a/b");
        assert_eq!(file.uri(), "sftp://pins.invalid/a/b");
        if file.type_().name() != "GDaemonFile" {
            eprintln!("GVfs is not available: nothing to keep");
            return;
        }
        drop(file);
        drop(file_for_uri("sftp://pins.invalid/c"));
        assert_eq!(pins_of("pins.invalid"), 1);
        // Another user, and another share, is another mount.
        drop(file_for_uri("sftp://alice@pins.invalid/c"));
        assert_eq!(pins_of("pins.invalid"), 2);
        for uri in [
            "smb://shares.invalid/one/a",
            "smb://shares.invalid/one/b/c",
            "smb://shares.invalid/two/a",
            "smb://shares.invalid/",
            // The URI of its root does not show the user, but the spec has it.
            "smb://alice@shares.invalid/",
        ] {
            drop(file_for_uri(uri));
        }
        assert_eq!(pins_of("shares.invalid"), 4);
    }

    #[test]
    fn local_files_are_not_kept() {
        let file = file_for_uri("FILE:///tmp/lcmd-not-pinned");
        assert_eq!(
            file.path().as_deref(),
            Some(std::path::Path::new("/tmp/lcmd-not-pinned"))
        );
        assert_eq!(pins_of("lcmd-not-pinned"), 0);
    }

    /// With `gio::File::for_uri` this ends the test process with a segmentation
    /// fault or an abort of `malloc`.
    #[test]
    fn threads_may_make_and_drop_files_of_one_server() {
        const THREADS: usize = 2;
        // Many servers: the first use of each is a race of its own.
        for server in 0..50 {
            let barrier = Barrier::new(THREADS);
            thread::scope(|scope| {
                for _ in 0..THREADS {
                    scope.spawn(|| {
                        barrier.wait();
                        for _ in 0..2_000 {
                            let uri = format!("sftp://race{server}.invalid/folder");
                            assert_eq!(file_for_uri(&uri).uri(), uri);
                        }
                    });
                }
            });
        }
    }
}
