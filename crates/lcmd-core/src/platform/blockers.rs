//! Which processes keep a file, a folder or a mount point from being deleted,
//! moved, written or unmounted, so that an error can name them ("It is in use
//! by Word (process 4242)").
//!
//! Linux scans `/proc` (open files, working directory, root, executable and
//! mapped files of the processes the user may inspect); Windows asks the
//! Restart Manager (`blockers_windows.rs`). Both are bounded in time and in
//! the number of items, and best effort: an empty answer means "not found",
//! not "nobody". Nothing here runs on the UI thread: callers look blockers up
//! on a job's worker thread or in a blocking task.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use crate::i18n::{Fill, gettext, ngettext};
use crate::{Location, VfsError};

/// The most processes [`find`] reports.
pub const MAX_BLOCKERS: usize = 16;
/// The most processes [`describe`] names; the rest is "and N more".
const MAX_NAMED: usize = 3;
/// How long a lookup may take at most.
pub const LOOKUP_TIME: Duration = Duration::from_millis(400);

/// A process that holds a file or a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocker {
    pub pid: u32,
    /// The program's name (the process name on Linux, the application name
    /// the Restart Manager reports on Windows).
    pub name: String,
    /// The executable, or on Linux the path it holds, when known.
    pub path: Option<PathBuf>,
}

/// The blockers [`find`] returns instead of looking, set by tests.
static FAKE: Mutex<Option<Vec<Blocker>>> = Mutex::new(None);

/// Tests that look up blockers (real or fake) take turns: the fake list is global.
#[cfg(test)]
pub(crate) static TEST_SERIAL: Mutex<()> = Mutex::new(());

/// How long the fake lookup takes (zero: no wait), set by tests.
static FAKE_DELAY: Mutex<Duration> = Mutex::new(Duration::ZERO);

/// Makes each fake lookup ([`set_fake_blockers`]) take `delay`.
pub fn set_fake_delay(delay: Duration) {
    *FAKE_DELAY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = delay;
}

/// Makes [`find`] return `blockers` (`None`: look for real). For tests of code
/// that names blockers, which cannot hold a real file in a container.
pub fn set_fake_blockers(blockers: Option<Vec<Blocker>>) {
    *FAKE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = blockers;
}

/// The processes that use any of `paths` (a file, a folder with everything
/// under it, or a mount point), sorted by process id, at most
/// [`MAX_BLOCKERS`], within [`LOOKUP_TIME`]. Empty on other platforms.
#[must_use]
pub fn find(paths: &[PathBuf]) -> Vec<Blocker> {
    if let Some(fake) = FAKE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        let delay = *FAKE_DELAY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::thread::sleep(delay);
        return fake;
    }
    if paths.is_empty() {
        return Vec::new();
    }
    let mut found = scan(paths);
    found.sort_by_key(|blocker| blocker.pid);
    found.dedup_by_key(|blocker| blocker.pid);
    found.truncate(MAX_BLOCKERS);
    found
}

#[cfg(target_os = "linux")]
fn scan(paths: &[PathBuf]) -> Vec<Blocker> {
    linux::scan(paths, LOOKUP_TIME)
}

#[cfg(windows)]
fn scan(paths: &[PathBuf]) -> Vec<Blocker> {
    super::blockers_windows::scan(paths, LOOKUP_TIME)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn scan(_paths: &[PathBuf]) -> Vec<Blocker> {
    Vec::new()
}

/// The sentence that names `blockers`, or `None` for none. One program: "It is
/// in use by Word (process 4242)."; several: "It is in use by 3 programs:
/// Word (4242), Excel (5120), Explorer (812)." (at most three named).
#[must_use]
pub fn describe(blockers: &[Blocker]) -> Option<String> {
    let first = blockers.first()?;
    let entry = |blocker: &Blocker| {
        if blocker.name.is_empty() {
            unnamed(blocker.pid)
        } else {
            format!("{} ({})", blocker.name, blocker.pid)
        }
    };
    let mut list = blockers
        .iter()
        .take(MAX_NAMED)
        .map(entry)
        .collect::<Vec<_>>()
        .join(", ");
    let more = blockers.len().saturating_sub(MAX_NAMED);
    if more > 0 {
        // Translators: {list} is a list of programs such as "Word (4242), Excel (5120)"; {n} is how many more there are.
        list = ngettext("{list} and 1 more", "{list} and {n} more", more as u64)
            .fill(&[("list", &list), ("n", &more)]);
    }
    if blockers.len() == 1 && first.name.is_empty() {
        // Translators: as "It is in use by Word (process 4242).", for a program whose name is not known; {pid} is its process id.
        return Some(gettext("It is in use by process {pid}.").fill(&[("pid", &first.pid)]));
    }
    // Translators: said of a file or folder that another program holds, after the error; {name} is the program's name, {pid} its process id. The plural form names {count} programs in {list}, each as "name (process id)".
    let text = ngettext(
        "It is in use by {name} (process {pid}).",
        "It is in use by {count} programs: {list}.",
        blockers.len() as u64,
    );
    Some(text.fill(&[
        ("name", &first.name),
        ("pid", &first.pid),
        ("count", &blockers.len()),
        ("list", &list),
    ]))
}

/// A program whose name is not known, in a list of programs.
fn unnamed(pid: u32) -> String {
    // Translators: a program in a list whose name is not known; {pid} is its process id.
    gettext("process {pid}").fill(&[("pid", &pid)])
}

/// The processes `pids` that the system says use something, with their names,
/// sorted by process id. The name is empty for a process of another user, one
/// without a name, and in a Flatpak sandbox (whose `/proc` shows other
/// processes than the ids mean). The ids are only looked up, never signalled.
#[must_use]
pub fn named(pids: &[u32]) -> Vec<Blocker> {
    let mut pids = pids.to_vec();
    pids.sort_unstable();
    pids.dedup();
    pids.into_iter()
        .map(|pid| Blocker {
            pid,
            name: program_name(pid),
            path: None,
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn program_name(pid: u32) -> String {
    if std::env::var_os("FLATPAK_ID").is_some() {
        return String::new();
    }
    linux::own_name(pid)
}

#[cfg(not(target_os = "linux"))]
fn program_name(_pid: u32) -> String {
    String::new()
}

/// The paths to look at when `error` of the item `location` may be a file or
/// folder held by another process: the error is "busy" on Linux (a mount
/// point, a running program being written), a sharing or lock violation (or
/// an access denied, or a folder that cannot be removed) on Windows. Empty for
/// every other error (an ordinary "permission denied" is not looked up on
/// Linux) and for places that are not local paths.
#[must_use]
pub fn paths_to_check(error: &VfsError, location: &Location) -> Vec<PathBuf> {
    let at = |text: &str| {
        let path = Path::new(text);
        if path.is_absolute() {
            Some(path.to_path_buf())
        } else if let Location::Local(path) = location {
            Some(path.clone())
        } else {
            None
        }
    };
    let path = match error {
        VfsError::Io {
            location: text,
            source,
        } if is_busy_code(source.raw_os_error()) => at(text),
        #[cfg(windows)]
        VfsError::PermissionDenied(text) => at(text),
        _ => None,
    };
    path.into_iter().collect()
}

/// Whether an operating system error code says "in use by another process".
fn is_busy_code(code: Option<i32>) -> bool {
    let Some(code) = code else { return false };
    #[cfg(target_os = "linux")]
    {
        // EBUSY, ETXTBSY
        matches!(code, 16 | 26)
    }
    #[cfg(windows)]
    {
        // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION,
        // ERROR_DIR_NOT_EMPTY
        matches!(code, 5 | 32 | 33 | 145)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = code;
        false
    }
}

/// The most process entries a Restart Manager list is ever grown to.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const MAX_LIST: u32 = 1024;

/// The size to ask a list of `needed` entries for after one that held
/// `capacity` was too small (`ERROR_MORE_DATA`): `needed`, at most
/// [`MAX_LIST`]; `None` when that is not larger than `capacity` (the list is
/// at its limit, or the system reports no growth): the caller gives up
/// instead of retrying forever.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn grown_capacity(capacity: u32, needed: u32) -> Option<u32> {
    let wanted = needed.min(MAX_LIST);
    (wanted > capacity).then_some(wanted)
}

/// `message` followed by the sentence naming the processes that use `paths`,
/// when there are any (blocking: run it off the UI thread), and by one that
/// names lcmd's terminal when its shell works there ([`TerminalFolder`]).
#[must_use]
pub fn with_blockers(message: &str, paths: &[PathBuf]) -> String {
    match users(paths) {
        Some(users) => format!("{message}\n{users}"),
        None => message.to_owned(),
    }
}

/// The sentences [`with_blockers`] adds; `None` when nobody is found to use
/// `paths`.
#[must_use]
pub fn users(paths: &[PathBuf]) -> Option<String> {
    let programs = describe(&find(paths));
    let terminal = terminal_works_in(paths).then(|| {
        // Translators: said after an error about renaming or deleting a folder that the shell of the terminal panel is in.
        gettext("The terminal in lcmd is working in this folder.")
    });
    let sentences: Vec<_> = programs.into_iter().chain(terminal).collect();
    (!sentences.is_empty()).then(|| sentences.join("\n"))
}

static TERMINAL_FOLDERS: Mutex<Vec<Weak<Mutex<Option<PathBuf>>>>> = Mutex::new(Vec::new());

/// The folder the shell of one of lcmd's terminals keeps from being renamed or
/// deleted, being its process's current folder. The lookup of other processes
/// ([`find`]) does not see it on Windows, so the terminal says it itself.
#[derive(Debug)]
pub struct TerminalFolder(Arc<Mutex<Option<PathBuf>>>);

impl Default for TerminalFolder {
    fn default() -> Self {
        let folder = Arc::default();
        let mut all = TERMINAL_FOLDERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.retain(|folder| folder.strong_count() > 0);
        all.push(Arc::downgrade(&folder));
        Self(folder)
    }
}

impl TerminalFolder {
    /// Sets the folder held, `None` for none.
    pub fn set(&self, folder: Option<&Path>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = folder.map(Path::to_owned);
    }
}

/// Whether a terminal works at or below one of `paths`.
fn terminal_works_in(paths: &[PathBuf]) -> bool {
    TERMINAL_FOLDERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .any(|folder| {
            let folder = folder.lock().unwrap_or_else(PoisonError::into_inner);
            folder.as_deref().is_some_and(|folder| {
                paths
                    .iter()
                    .any(|path| super::folder_watch::at_or_below(folder, path, cfg!(windows)))
            })
        })
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use super::Blocker;

    /// The most lines of `maps` read per process.
    const MAPS_LINES: usize = 20_000;

    /// The processes with an open file, working directory, root, executable or
    /// mapped file at or under one of `paths`; stops when `budget` is used up.
    pub(super) fn scan(paths: &[PathBuf], budget: Duration) -> Vec<Blocker> {
        let deadline = Instant::now() + budget;
        let mut roots = Vec::new();
        for path in paths {
            roots.push(path.clone());
            if let Ok(real) = fs::canonicalize(path)
                && real != *path
            {
                roots.push(real);
            }
        }
        let Ok(proc) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for entry in proc.flatten() {
            if Instant::now() >= deadline {
                break;
            }
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(held) = holds(&entry.path(), &roots, deadline) {
                found.push(Blocker {
                    pid,
                    name: name_of(&entry.path()),
                    path: Some(held),
                });
            }
        }
        found
    }

    fn under(target: &Path, roots: &[PathBuf]) -> bool {
        roots.iter().any(|root| target.starts_with(root))
    }

    /// The first thing process `dir` (`/proc/PID`) holds at or under `roots`.
    fn holds(dir: &Path, roots: &[PathBuf], deadline: Instant) -> Option<PathBuf> {
        for link in ["cwd", "root", "exe"] {
            if let Some(held) = linked(&dir.join(link), roots) {
                return Some(held);
            }
        }
        if let Ok(fds) = fs::read_dir(dir.join("fd")) {
            for fd in fds.flatten() {
                if let Some(held) = linked(&fd.path(), roots) {
                    return Some(held);
                }
                if Instant::now() >= deadline {
                    return None;
                }
            }
        }
        let maps = fs::File::open(dir.join("maps")).ok()?;
        for line in BufReader::new(maps)
            .lines()
            .take(MAPS_LINES)
            .map_while(Result::ok)
        {
            // address perms offset dev inode path
            let Some(path) = line.splitn(6, ' ').nth(5).map(str::trim_start) else {
                continue;
            };
            let path = Path::new(path.strip_suffix(" (deleted)").unwrap_or(path));
            if path.is_absolute() && under(path, roots) {
                return Some(path.to_path_buf());
            }
        }
        None
    }

    fn linked(link: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
        let target = fs::read_link(link).ok()?;
        let text = target.to_string_lossy();
        let target = match text.strip_suffix(" (deleted)") {
            Some(stripped) => PathBuf::from(stripped),
            None => target,
        };
        (target.is_absolute() && under(&target, roots)).then_some(target)
    }

    /// The name of process `pid` when it is one of the user's, else empty.
    pub(super) fn own_name(pid: u32) -> String {
        use std::os::unix::fs::MetadataExt;
        let owner = |dir: &str| fs::metadata(dir).map(|metadata| metadata.uid()).ok();
        let dir = format!("/proc/{pid}");
        let user = owner("/proc/self");
        if user.is_some() && owner(&dir) == user {
            name_of(Path::new(&dir))
        } else {
            String::new()
        }
    }

    /// The process name: `comm`, or the program of the command line when
    /// `comm` is its (15 characters long) truncation.
    fn name_of(dir: &Path) -> String {
        let comm = fs::read_to_string(dir.join("comm"))
            .map(|text| text.trim_end().to_owned())
            .unwrap_or_default();
        if let Ok(cmdline) = fs::read(dir.join("cmdline"))
            && let Some(first) = cmdline.split(|byte| *byte == 0).next()
            && let Some(program) = Path::new(&String::from_utf8_lossy(first).into_owned())
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            && !comm.is_empty()
            && program.len() > comm.len()
            && program.starts_with(&comm)
        {
            return printable(&program);
        }
        printable(&comm)
    }

    /// A process chooses its name: no line breaks or other control characters.
    fn printable(name: &str) -> String {
        name.chars().filter(|c| !c.is_control()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::TEST_SERIAL as SERIAL;

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn blocker(pid: u32, name: &str) -> Blocker {
        Blocker {
            pid,
            name: name.to_owned(),
            path: None,
        }
    }

    #[test]
    fn a_terminal_in_the_folder_is_named() {
        let folder = tempfile::tempdir().unwrap();
        let held = folder.path().join("held");
        let terminal = TerminalFolder::default();
        terminal.set(Some(&held.join("sub")));
        let named = |path: &Path| with_blockers("busy", &[path.to_path_buf()]).contains("terminal");
        assert!(named(&held));
        assert!(named(&held.join("sub")));
        assert!(!named(&held.join("sub/file")));
        assert!(!named(&folder.path().join("other")));
        terminal.set(None);
        assert!(!named(&held));
        terminal.set(Some(&held));
        drop(terminal);
        assert!(!named(&held));
    }

    #[test]
    fn a_too_small_list_grows_to_what_is_needed_up_to_the_limit() {
        assert_eq!(grown_capacity(8, 20), Some(20));
        assert_eq!(grown_capacity(8, 9), Some(9));
        // Equal to the capacity: no growth, so no retry.
        assert_eq!(grown_capacity(8, 8), None);
        assert_eq!(grown_capacity(8, 3), None);
        // Above the limit: grows to the limit once, then stops.
        assert_eq!(grown_capacity(64, 5000), Some(MAX_LIST));
        assert_eq!(grown_capacity(MAX_LIST, 5000), None);
        assert_eq!(grown_capacity(MAX_LIST, MAX_LIST + 1), None);
        // Repeated "more data" answers end after a bounded number of steps.
        let (mut capacity, mut steps) = (8, 0);
        while let Some(next) = grown_capacity(capacity, u32::MAX) {
            capacity = next;
            steps += 1;
            assert!(steps < 4);
        }
        assert_eq!(capacity, MAX_LIST);
    }

    #[test]
    fn describes_one_and_several_blockers() {
        assert_eq!(describe(&[]), None);
        assert_eq!(
            describe(&[blocker(4242, "Word")]).as_deref(),
            Some("It is in use by Word (process 4242).")
        );
        assert_eq!(
            describe(&[blocker(1, "a"), blocker(2, "b")]).as_deref(),
            Some("It is in use by 2 programs: a (1), b (2).")
        );
        let many: Vec<_> = (1..=5).map(|pid| blocker(pid, "p")).collect();
        assert_eq!(
            describe(&many).as_deref(),
            Some("It is in use by 5 programs: p (1), p (2), p (3) and 2 more.")
        );
        let four: Vec<_> = (1..=4).map(|pid| blocker(pid, "p")).collect();
        assert!(describe(&four).is_some_and(|text| text.ends_with("p (3) and 1 more.")));
    }

    #[test]
    fn a_program_without_a_name_is_its_process_id() {
        assert_eq!(
            describe(&[blocker(5, "")]).as_deref(),
            Some("It is in use by process 5.")
        );
        assert_eq!(
            describe(&[blocker(4, "bash"), blocker(5, "")]).as_deref(),
            Some("It is in use by 2 programs: bash (4), process 5.")
        );
    }

    /// A `cat` working in `folder`, waiting for input. `spawn` can return
    /// while the child still has this process's name: a byte it sends back
    /// shows that it runs as itself.
    #[cfg(target_os = "linux")]
    fn running_cat(folder: &Path) -> std::process::Child {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        let mut child = Command::new("cat")
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn cat");
        let input = child.stdin.as_mut().expect("piped stdin");
        input.write_all(b"x").expect("write to cat");
        let output = child.stdout.as_mut().expect("piped stdout");
        output.read_exact(&mut [0]).expect("read from cat");
        child
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn given_process_ids_get_their_names() {
        let mut child = running_cat(Path::new("."));
        // No process has an id this high.
        let gone = u32::MAX - 1;
        let found = named(&[gone, child.id(), child.id()]);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(found, [blocker(child.id(), "cat"), blocker(gone, "")]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_errors_are_looked_up_and_others_are_not() {
        let location = Location::Local(PathBuf::from("/mnt/stick"));
        let busy = VfsError::Io {
            location: "/mnt/stick".to_owned(),
            source: std::io::Error::from_raw_os_error(16),
        };
        assert_eq!(
            paths_to_check(&busy, &location),
            vec![PathBuf::from("/mnt/stick")]
        );
        let text_busy = VfsError::Io {
            location: "/mnt/other/app".to_owned(),
            source: std::io::Error::from_raw_os_error(26),
        };
        assert_eq!(
            paths_to_check(&text_busy, &location),
            vec![PathBuf::from("/mnt/other/app")]
        );
        let denied = VfsError::PermissionDenied("/mnt/stick".to_owned());
        assert_eq!(paths_to_check(&denied, &location), Vec::<PathBuf>::new());
        let other = VfsError::Io {
            location: "/mnt/stick".to_owned(),
            source: std::io::Error::from_raw_os_error(13),
        };
        assert_eq!(paths_to_check(&other, &location), Vec::<PathBuf>::new());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_a_child_with_its_working_directory_in_a_folder() {
        let _turn = serial();
        let folder = tempfile::tempdir().expect("temp dir");
        let mut child = running_cat(folder.path());
        let found = find(&[folder.path().to_path_buf()]);
        let _ = child.kill();
        let _ = child.wait();
        let hit = found
            .iter()
            .find(|blocker| blocker.pid == child.id())
            .expect("the child is found");
        assert_eq!(hit.name, "cat");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_this_process_by_an_open_file() {
        let _turn = serial();
        let folder = tempfile::tempdir().expect("temp dir");
        let file = folder.path().join("held.txt");
        let _open = std::fs::File::create(&file).expect("create");
        let found = find(&[file]);
        assert!(
            found
                .iter()
                .any(|blocker| blocker.pid == std::process::id())
        );
        // Nothing holds a folder that nobody uses.
        let idle = tempfile::tempdir().expect("temp dir");
        assert_eq!(find(&[idle.path().to_path_buf()]), Vec::<Blocker>::new());
    }

    #[test]
    fn a_fake_list_replaces_the_lookup() {
        let _turn = serial();
        set_fake_blockers(Some(vec![blocker(7, "fake")]));
        let text = with_blockers("busy", &[PathBuf::from("/nowhere")]);
        set_fake_blockers(None);
        assert_eq!(text, "busy\nIt is in use by fake (process 7).");
    }
}
