//! Whether the user can add files to a local folder.

use std::path::Path;

/// Whether the current user can add to `folder`, as far as can be told: the
/// kernel is asked with the effective user, so owner, groups, access lists and
/// read-only mounts count, not only the permission bits. `true` when it cannot
/// be told. Asks the file system, so not for the main thread.
#[must_use]
pub fn may_add_to(folder: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{Access, AtFlags, CWD, accessat};
        use rustix::io::Errno;
        !matches!(
            accessat(
                CWD,
                folder,
                Access::WRITE_OK | Access::EXEC_OK,
                AtFlags::EACCESS
            ),
            Err(Errno::ACCESS | Errno::PERM | Errno::ROFS)
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = folder;
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn write_bits_for_others_do_not_let_this_user_add() {
        let root = std::env::temp_dir().join(format!("lcmd-may-add-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mode = |mode| {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        assert!(may_add_to(&root));
        // The group may write, the owner (this user) may not.
        mode(0o575);
        assert!(!std::fs::metadata(&root).unwrap().permissions().readonly());
        // (Tests do not run as root, which may add anyway.)
        assert!(!may_add_to(&root));
        mode(0o755);
        // Nothing to tell about a folder that is not there.
        assert!(may_add_to(&root.join("missing")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
