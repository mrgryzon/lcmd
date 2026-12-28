//! The per-process folder of temporary copies: naming and clean-up rules.
//!
//! Enter on a file inside an archive extracts that member into a fresh folder
//! below a per-process root (`lcmd-open-<pid>`) and opens the copy. In portable
//! mode every temporary file of lcmd goes into such a root too, in
//! `lcmd-data/temp/open` (see [`portable_root`] and `lcmd_vfs::temp`). The app
//! opens and cleans up; the decisions (names, which roots left behind by
//! earlier runs are stale, which folders are private) are here so they can be
//! tested without a display.
//!
//! A FAT or exFAT stick has no permissions on Linux: every folder looks the
//! same (usually `0755`), so none can be made private. In portable mode, and
//! only there, such a folder is used all the same, when a folder lcmd has just
//! made shows that modes are ignored and when only this user can write to it
//! ([`FolderCheck`]): other users of the computer may read the files while the
//! stick is mounted, but nobody can swap one before it is opened.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Prefix of every per-process root folder.
pub const ROOT_PREFIX: &str = "lcmd-open-";

/// Roots of processes that cannot be probed are removed after this long.
pub const STALE_AFTER: Duration = Duration::from_hours(24);

/// The folder name of the root of process `pid`.
pub fn root_name(pid: u32) -> String {
    format!("{ROOT_PREFIX}{pid}")
}

/// The process id in the name of a root folder (`None` for other names).
pub fn parse_root_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix(ROOT_PREFIX)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The name of the `n`th per-open folder inside a root.
pub fn open_dir_name(n: u64) -> String {
    format!("{n:06}")
}

/// What the app learned about an existing folder, for [`trusted_dir`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirFacts {
    /// A real directory (not a symlink to one).
    pub real_dir: bool,
    /// Owner user id (`None` where the platform has none).
    pub owner: Option<u32>,
    /// Permission bits (`None` where the platform has none).
    pub mode: Option<u32>,
}

/// The effective user id of this process (`None` where there is none).
pub fn current_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(nix::unistd::geteuid().as_raw())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Whether an existing folder may be used (or deleted) as ours: a real
/// directory owned by `my_uid` that nobody else can enter. Where the platform
/// has no owner or mode (Windows: the temporary folder is per user) only
/// "real directory" counts.
pub fn trusted_dir(facts: DirFacts, my_uid: Option<u32>) -> bool {
    if !facts.real_dir {
        return false;
    }
    if let (Some(owner), Some(me)) = (facts.owner, my_uid)
        && owner != me
    {
        return false;
    }
    facts.mode.is_none_or(|mode| mode.trailing_zeros() >= 6)
}

/// What the file system says about `path`, without following a symlink.
fn facts(path: &Path) -> io::Result<DirFacts> {
    let metadata = std::fs::symlink_metadata(path)?;
    #[cfg(unix)]
    let (owner, mode) = {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        (Some(metadata.uid()), Some(metadata.permissions().mode()))
    };
    #[cfg(not(unix))]
    let (owner, mode) = (None, None);
    Ok(DirFacts {
        real_dir: metadata.is_dir(),
        owner,
        mode,
    })
}

/// Whether `path` exists as a folder that is ours and private.
pub fn is_private(path: &Path) -> bool {
    facts(path).is_ok_and(|facts| trusted_dir(facts, current_uid()))
}

/// A builder of folders that only their owner can enter (0700 on Unix).
fn private_builder() -> std::fs::DirBuilder {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    }
    #[cfg(not(unix))]
    std::fs::DirBuilder::new()
}

/// Makes `path` a private (0700 on Unix) folder; an existing one must be a real
/// folder of this user that nobody else can enter.
///
/// # Errors
///
/// The folder cannot be created, or what exists there is not private.
pub fn create_private(path: &Path) -> io::Result<()> {
    match private_builder().create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && is_private(path) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Makes the new folder `path`, asking for 0700 on Unix.
///
/// # Errors
///
/// The folder cannot be created, or something exists there already.
pub fn create_new(path: &Path) -> io::Result<()> {
    private_builder().create(path)
}

/// What a folder and a file that lcmd has just made with the modes 0700 and
/// 0600 look like, for [`FolderCheck`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreshFacts {
    pub dir: DirFacts,
    /// Permission bits of the file.
    pub file_mode: Option<u32>,
}

/// Makes a new folder with a unique name in `folder`, and a file in it, and
/// reports how they came out; both are removed again. `None` when that fails
/// (a read-only stick), and on Windows, which has no modes to ignore.
fn fresh_facts(folder: &Path) -> Option<FreshFacts> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("lcmd-probe-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(folder)
            .ok()?;
        // `tempfile` asks for 0600.
        let file = tempfile::NamedTempFile::new_in(dir.path()).ok()?;
        let file_mode = file.as_file().metadata().ok()?.permissions().mode();
        Some(FreshFacts {
            dir: facts(dir.path()).ok()?,
            file_mode: Some(file_mode),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = folder;
        None
    }
}

/// Whether a mode lets the group or others write (yes when it is unknown).
fn others_can_write(mode: Option<u32>) -> bool {
    mode.is_none_or(|mode| mode & 0o022 != 0)
}

/// Whether a folder is a real one of `my_uid` that nobody else can write to.
/// Others may be able to read it: enough only where modes are ignored.
fn only_ours_to_write(facts: DirFacts, my_uid: Option<u32>) -> bool {
    facts.real_dir
        && facts.owner.is_some()
        && facts.owner == my_uid
        && !others_can_write(facts.mode)
}

/// Whether `fresh` proves that the file system ignores modes, harmlessly: the
/// folder made with 0700 came out with bits for the group or others (a umask
/// or an ACL can only take bits away), and neither it nor the file can be
/// written by them.
fn modes_are_ignored(fresh: FreshFacts, my_uid: Option<u32>) -> bool {
    fresh.dir.mode.is_some_and(|mode| mode & 0o077 != 0)
        && only_ours_to_write(fresh.dir, my_uid)
        && !others_can_write(fresh.file_mode)
}

/// Which folders are accepted as lcmd's: the strict rule ([`trusted_dir`]), or
/// in portable mode, on a file system that was seen to ignore modes, also
/// those that others can read but not write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderCheck {
    modes_ignored: bool,
}

impl FolderCheck {
    /// The rule everywhere but on a portable stick without permissions.
    pub const STRICT: Self = Self {
        modes_ignored: false,
    };

    /// The rule for the folders in the portable folder with the facts `base`;
    /// `None` when that folder itself must not be used. `fresh` makes a folder
    /// and a file in it; it is called only for a folder that is not private
    /// but would do on a file system without modes.
    pub fn decide(
        base: DirFacts,
        my_uid: Option<u32>,
        fresh: impl FnOnce() -> Option<FreshFacts>,
    ) -> Option<Self> {
        if trusted_dir(base, my_uid) {
            return Some(Self::STRICT);
        }
        (only_ours_to_write(base, my_uid)
            && fresh().is_some_and(|fresh| modes_are_ignored(fresh, my_uid)))
        .then_some(Self {
            modes_ignored: true,
        })
    }

    /// [`Self::decide`] for the existing folder `base` of portable mode.
    pub fn portable(base: &Path) -> Option<Self> {
        Self::decide(facts(base).ok()?, current_uid(), || fresh_facts(base))
    }

    /// Whether a folder with these facts, below the one that was checked, may
    /// be used (or deleted) as ours.
    pub fn accepts_facts(self, facts: DirFacts, my_uid: Option<u32>) -> bool {
        trusted_dir(facts, my_uid) || (self.modes_ignored && only_ours_to_write(facts, my_uid))
    }

    /// [`Self::accepts_facts`] for the folder `path`.
    pub fn accepts(self, path: &Path) -> bool {
        facts(path).is_ok_and(|facts| self.accepts_facts(facts, current_uid()))
    }
}

/// This process's root in `lcmd-data/temp/open`, created when missing; `None`
/// outside portable mode and when it must not be used (a read-only stick, a
/// folder others can enter on a file system with permissions, or can write to
/// on one without, see [`FolderCheck`]): the temporary files then go where they
/// go without portable mode.
pub fn portable_root() -> Option<PathBuf> {
    let base = crate::config::portable::subdir("temp/open")?;
    root_in(&base, std::process::id(), FolderCheck::portable)
}

/// The root of process `pid` in `base`, both created when missing.
fn root_in(
    base: &Path,
    pid: u32,
    check: impl FnOnce(&Path) -> Option<FolderCheck>,
) -> Option<PathBuf> {
    // What exists already is not trusted for that: the check looks at it.
    let create = |path: &Path| match create_new(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => None,
        _ => Some(()),
    };
    std::fs::create_dir_all(base.parent()?).ok()?;
    create(base)?;
    let check = check(base)?;
    let root = base.join(root_name(pid));
    create(&root)?;
    check.accepts(&root).then_some(root)
}

/// Whether a process still runs, as far as the platform can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    Running,
    NotRunning,
    /// The platform cannot say; the age of the root decides.
    Unknown,
}

/// Whether the process `pid` still runs. Whatever is not certain is
/// [`Liveness::Running`], or [`Liveness::Unknown`] where nothing can be asked.
#[must_use]
pub fn liveness(pid: u32) -> Liveness {
    #[cfg(target_os = "linux")]
    {
        if !Path::new("/proc/self").exists() {
            Liveness::Unknown
        } else if Path::new(&format!("/proc/{pid}")).exists() {
            Liveness::Running
        } else {
            Liveness::NotRunning
        }
    }
    #[cfg(windows)]
    {
        use winsafe::{HPROCESS, co};
        /// The exit code of a process that has not ended.
        const STILL_ACTIVE: u32 = 259;
        // Only Windows saying that there is none, or that it has ended, counts.
        let ended = match HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, pid)
        {
            Ok(process) => process
                .GetExitCodeProcess()
                .is_ok_and(|code| code != STILL_ACTIVE),
            Err(error) => error == co::ERROR::INVALID_PARAMETER,
        };
        if ended {
            Liveness::NotRunning
        } else {
            Liveness::Running
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = pid;
        Liveness::Unknown
    }
}

/// A root folder found in the temporary location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundRoot {
    pub name: String,
    /// Time since it was last modified (`None` when unknown).
    pub age: Option<Duration>,
}

/// The names of the roots to delete: those of processes that no longer run
/// (or, when that cannot be told, that are older than `max_age`). Never the
/// root of `own_pid` and never the root of a process that runs.
pub fn stale_roots(
    found: &[FoundRoot],
    own_pid: u32,
    liveness: impl Fn(u32) -> Liveness,
    max_age: Duration,
) -> Vec<String> {
    found
        .iter()
        .filter(|root| {
            let Some(pid) = parse_root_name(&root.name) else {
                return false;
            };
            if pid == own_pid {
                return false;
            }
            match liveness(pid) {
                Liveness::Running => false,
                Liveness::NotRunning => true,
                Liveness::Unknown => root.age.is_some_and(|age| age >= max_age),
            }
        })
        .map(|root| root.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str, hours: u64) -> FoundRoot {
        FoundRoot {
            name: name.to_owned(),
            age: Some(Duration::from_secs(hours * 3600)),
        }
    }

    #[test]
    fn root_names_round_trip_and_reject_foreign_names() {
        assert_eq!(root_name(42), "lcmd-open-42");
        assert_eq!(parse_root_name("lcmd-open-42"), Some(42));
        for name in [
            "lcmd-open-",
            "lcmd-open-4x",
            "lcmd-open--1",
            "other-42",
            "lcmd-open-99999999999999",
        ] {
            assert_eq!(parse_root_name(name), None, "{name}");
        }
        assert_eq!(open_dir_name(7), "000007");
    }

    #[test]
    fn only_private_real_folders_of_ours_are_trusted() {
        let facts = |real_dir, owner, mode| DirFacts {
            real_dir,
            owner,
            mode,
        };
        let me = Some(1000);
        assert!(trusted_dir(facts(true, Some(1000), Some(0o700)), me));
        assert!(trusted_dir(facts(true, None, None), None));
        assert!(
            !trusted_dir(facts(false, Some(1000), Some(0o700)), me),
            "symlink or file"
        );
        assert!(
            !trusted_dir(facts(true, Some(1001), Some(0o700)), me),
            "someone else's"
        );
        assert!(
            !trusted_dir(facts(true, Some(1000), Some(0o755)), me),
            "others can enter"
        );
        assert!(
            !trusted_dir(facts(true, Some(1000), Some(0o770)), me),
            "group can enter"
        );
    }

    const ME: Option<u32> = Some(1000);

    fn dir(real_dir: bool, owner: u32, mode: u32) -> DirFacts {
        DirFacts {
            real_dir,
            owner: Some(owner),
            mode: Some(mode),
        }
    }

    fn fresh(dir_mode: u32, file_mode: u32) -> FreshFacts {
        FreshFacts {
            dir: dir(true, 1000, dir_mode),
            file_mode: Some(file_mode),
        }
    }

    #[test]
    fn a_loose_folder_is_accepted_only_where_modes_are_ignored() {
        let fat = Some(fresh(0o40_755, 0o100_755));
        let ext4 = Some(fresh(0o40_700, 0o100_600));
        let loose = dir(true, 1000, 0o40_755);
        let relaxed = Some(FolderCheck {
            modes_ignored: true,
        });
        let strict = Some(FolderCheck::STRICT);
        for (what, base, fresh, expected) in [
            ("a FAT stick", loose, fat, relaxed),
            (
                "only searchable by others",
                dir(true, 1000, 0o711),
                fat,
                relaxed,
            ),
            ("a private folder", dir(true, 1000, 0o700), ext4, strict),
            (
                "a stick mounted with umask 077",
                dir(true, 1000, 0o700),
                None,
                strict,
            ),
            ("a loose folder where modes are kept", loose, ext4, None),
            ("a read-only stick", loose, None, None),
            ("a link", dir(false, 1000, 0o755), fat, None),
            ("another owner", dir(true, 1001, 0o755), fat, None),
            ("the group can write", dir(true, 1000, 0o775), fat, None),
            ("others can write", dir(true, 1000, 0o757), fat, None),
            (
                "umask 000",
                dir(true, 1000, 0o777),
                Some(self::fresh(0o777, 0o777)),
                None,
            ),
            (
                "new folders are writable",
                loose,
                Some(self::fresh(0o775, 0o755)),
                None,
            ),
            (
                "new files are writable",
                loose,
                Some(self::fresh(0o755, 0o777)),
                None,
            ),
            // Bits taken away (a umask) say nothing about the file system.
            (
                "a umask of 0277",
                loose,
                Some(self::fresh(0o500, 0o400)),
                None,
            ),
            (
                "new folders belong to someone else",
                loose,
                Some(FreshFacts {
                    dir: dir(true, 1001, 0o755),
                    file_mode: Some(0o755),
                }),
                None,
            ),
            (
                "no owner known",
                DirFacts {
                    owner: None,
                    ..loose
                },
                fat,
                None,
            ),
        ] {
            assert_eq!(FolderCheck::decide(base, ME, || fresh), expected, "{what}");
        }
    }

    #[test]
    fn nothing_is_tried_out_in_a_folder_that_is_refused_or_private() {
        for base in [
            dir(true, 1000, 0o700),
            dir(false, 1000, 0o755),
            dir(true, 1001, 0o755),
            dir(true, 1000, 0o777),
        ] {
            let _ = FolderCheck::decide(base, ME, || panic!("{base:?}"));
        }
    }

    #[test]
    fn folders_below_a_stick_without_modes_keep_the_other_rules() {
        let stick = FolderCheck {
            modes_ignored: true,
        };
        for (facts, strict, relaxed) in [
            (dir(true, 1000, 0o700), true, true),
            (dir(true, 1000, 0o755), false, true),
            (dir(true, 1000, 0o775), false, false),
            (dir(true, 1000, 0o757), false, false),
            (dir(true, 1001, 0o755), false, false),
            (dir(false, 1000, 0o755), false, false),
        ] {
            assert_eq!(
                FolderCheck::STRICT.accepts_facts(facts, ME),
                strict,
                "{facts:?}"
            );
            assert_eq!(stick.accepts_facts(facts, ME), relaxed, "{facts:?}");
        }
    }

    /// Folders with the modes a FAT stick shows, on a file system that keeps
    /// them; the answer of the check is given.
    #[cfg(unix)]
    #[test]
    fn the_root_is_made_and_checked_in_an_accepted_base_only() {
        use std::os::unix::fs::PermissionsExt;
        let set_mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let stick = tempfile::tempdir().unwrap();
        let base = stick.path().join("temp/open");
        let on_fat = |base: &Path| {
            FolderCheck::decide(facts(base).unwrap(), current_uid(), || {
                let mut dir = facts(base).unwrap();
                dir.mode = Some(0o755);
                Some(FreshFacts {
                    dir,
                    file_mode: Some(0o755),
                })
            })
        };
        let root = base.join(root_name(7));
        assert_eq!(root_in(&base, 7, FolderCheck::portable), Some(root.clone()));
        assert_eq!(
            std::fs::read_dir(&base).unwrap().count(),
            1,
            "no probe left"
        );

        // Loose folders where modes are kept: the real check refuses them, and
        // leaves nothing behind.
        set_mode(&base, 0o755);
        assert_eq!(root_in(&base, 7, FolderCheck::portable), None);
        assert_eq!(
            std::fs::read_dir(&base).unwrap().count(),
            1,
            "no probe left"
        );
        // The same folders on a stick.
        assert_eq!(root_in(&base, 7, on_fat), Some(root.clone()));
        set_mode(&root, 0o755);
        assert_eq!(root_in(&base, 7, on_fat), Some(root.clone()));
        // A loose root in a private base.
        set_mode(&base, 0o700);
        assert_eq!(root_in(&base, 7, on_fat), None);
        set_mode(&base, 0o755);

        // Others can write to the root, or to the base.
        set_mode(&root, 0o775);
        assert_eq!(root_in(&base, 7, on_fat), None);
        set_mode(&root, 0o755);
        set_mode(&base, 0o777);
        assert_eq!(root_in(&base, 7, on_fat), None);
        set_mode(&base, 0o755);

        // Links to folders that would do.
        let link = base.join(root_name(8));
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert_eq!(root_in(&base, 8, on_fat), None);
        let base_link = stick.path().join("temp/link");
        std::os::unix::fs::symlink(&base, &base_link).unwrap();
        assert_eq!(root_in(&base_link, 7, on_fat), None);
    }

    #[test]
    fn stale_roots_skip_own_running_and_foreign_entries() {
        let found = [
            root("lcmd-open-1", 0),
            root("lcmd-open-2", 0),
            root("lcmd-open-3", 0),
            root("not-ours", 100),
            root("lcmd-open-x", 100),
        ];
        let liveness = |pid| {
            if pid == 1 {
                Liveness::Running
            } else {
                Liveness::NotRunning
            }
        };
        // Own pid 3 stays even though it is not "running" for the probe.
        assert_eq!(
            stale_roots(&found, 3, liveness, STALE_AFTER),
            vec!["lcmd-open-2".to_owned()]
        );
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn a_running_process_is_told_from_an_ended_one() {
        assert_eq!(liveness(std::process::id()), Liveness::Running);
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            ("cmd", &["/c", "exit"])
        } else {
            ("true", &[])
        };
        let mut child = std::process::Command::new(program)
            .args(args)
            .spawn()
            .unwrap();
        child.wait().unwrap();
        // On Windows the handle in `child` keeps the number from being used
        // again; Linux goes round all the others first.
        assert_eq!(liveness(child.id()), Liveness::NotRunning);
    }

    #[test]
    fn unknown_liveness_falls_back_to_age() {
        let found = [root("lcmd-open-5", 25), root("lcmd-open-6", 1)];
        let mut unknown = found.to_vec();
        unknown.push(FoundRoot {
            name: "lcmd-open-7".to_owned(),
            age: None,
        });
        assert_eq!(
            stale_roots(&unknown, 1, |_| Liveness::Unknown, STALE_AFTER),
            vec!["lcmd-open-5".to_owned()]
        );
        // A running process is never touched, however old its root.
        let running = stale_roots(&found, 1, |_| Liveness::Running, STALE_AFTER);
        assert!(running.is_empty(), "{running:?}");
    }
}
