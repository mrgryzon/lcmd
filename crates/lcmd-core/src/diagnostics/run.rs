//! Knowing at the next start that a run of lcmd ended in a crash.
//!
//! While lcmd runs, a small marker file in the `running` folder of the state
//! folder is held with an exclusive lock, and every orderly end removes it. A
//! marker that can be locked belongs to a run that ended without saying so:
//! the lock goes with the process, however it ended, so neither a reused
//! process id nor a restart of the computer nor a second running lcmd can
//! mislead.
//!
//! Such an end alone is no proof of a crash (a forced stop and a power cut
//! look the same). Only [`Evidence`] is: an error lcmd recorded itself and did
//! not get over, a core dump systemd keeps of that process, or a dump Windows
//! wrote of it.
//!
//! Everything read here is untrusted: sizes are limited and anything that
//! does not parse is dropped.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{hide_credentials, redact};

/// The folder of the markers, below the state folder.
pub const DIR_NAME: &str = "running";
const MARKER: &str = "run";
const CLAIMED: &str = "claimed";
/// The ending of a file of [`create_locked`] that is not complete yet.
pub(crate) const NEW: &str = "new";
const PANIC: &str = "panic";

const MARKER_LIMIT: u64 = 4 * 1024;
const PANIC_LIMIT: u64 = 256 * 1024;
const DIR_LIMIT: usize = 512;

/// The line that starts a recorded error, followed by its number.
const RECORD_START: &str = "=== error ";
/// The line that says the program went on after error number n.
const RECORD_SURVIVED: &str = "=== survived ";

/// What a marker says about its run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunInfo {
    pub id: String,
    pub pid: u32,
    /// Seconds since the Unix epoch.
    pub started: u64,
    pub version: String,
    /// The Linux boot id without dashes; empty elsewhere.
    pub boot: String,
}

impl RunInfo {
    /// The facts of this process.
    #[must_use]
    pub fn current() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let pid = std::process::id();
        Self {
            id: format!("{}-{pid}-{}", now.as_secs(), now.subsec_nanos()),
            pid,
            started: now.as_secs(),
            version: crate::VERSION.to_owned(),
            boot: boot_id(),
        }
    }

    pub(crate) fn to_text(&self) -> String {
        format!(
            "pid={}\nstarted={}\nversion={}\nboot={}\n",
            self.pid, self.started, self.version, self.boot
        )
    }

    pub(crate) fn parse(id: &str, text: &str) -> Option<Self> {
        let field = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        let plain = |value: &str| {
            value.len() <= 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
        };
        let version = field("version").filter(|v| plain(v))?;
        let boot = field("boot").filter(|v| plain(v))?;
        Some(Self {
            id: id.to_owned(),
            pid: field("pid")?.parse().ok().filter(|pid| *pid > 0)?,
            started: field("started")?.parse().ok()?,
            version: version.to_owned(),
            boot: boot.to_owned(),
        })
    }
}

fn boot_id() -> String {
    if !cfg!(target_os = "linux") {
        return String::new();
    }
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|text| text.chars().filter(char::is_ascii_hexdigit).collect())
        .unwrap_or_default()
}

/// The path of the panic record of run `id`.
#[must_use]
pub fn panic_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.{PANIC}"))
}

fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Makes the file `id.kind` in `dir` with `text` in it, private and locked while
/// the handle lives: whoever can lock it knows that the run `id` is over.
pub(crate) fn create_locked(
    dir: &Path,
    id: &str,
    kind: &str,
    text: &str,
) -> io::Result<(PathBuf, File)> {
    create_dir(dir)?;
    let new = dir.join(format!("{id}.{NEW}"));
    let path = dir.join(format!("{id}.{kind}"));
    let mut file =
        private(OpenOptions::new().read(true).write(true).create_new(true)).open(&new)?;
    let written = file
        .try_lock()
        .map_err(io::Error::from)
        .and_then(|()| file.write_all(text.as_bytes()))
        // Under its name only once it is locked and complete.
        .and_then(|()| fs::rename(&new, &path));
    if let Err(error) = written {
        let _ = fs::remove_file(&new);
        return Err(error);
    }
    Ok((path, file))
}

/// Removes `path`, half a file of [`create_locked`], unless it may be in the
/// making this moment.
pub(crate) fn remove_half_made(path: &Path) {
    let old = fs::symlink_metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age > Duration::from_mins(1));
    if old {
        let _ = fs::remove_file(path);
    }
}

/// The marker of this run, locked while the value lives. Dropping it releases
/// the lock and leaves the files: only [`Run::end`] says the end was orderly.
#[derive(Debug)]
pub struct Run {
    path: PathBuf,
    panic: PathBuf,
    _lock: File,
}

impl Run {
    /// Writes and locks the marker. Fails where files cannot be locked: a
    /// marker without a lock would look ended while its run goes on.
    pub fn begin(dir: &Path, info: &RunInfo) -> io::Result<Self> {
        let (path, file) = create_locked(dir, &info.id, MARKER, &info.to_text())?;
        Ok(Self {
            panic: panic_path(dir, &info.id),
            path,
            _lock: file,
        })
    }

    /// An orderly end: nothing is left to find.
    pub fn end(self) {
        let _ = fs::remove_file(&self.panic);
        let _ = fs::remove_file(&self.path);
    }
}

/// A run that ended without removing its marker, claimed by this process (so
/// that no other one reports it too).
#[derive(Debug)]
pub struct Ended {
    pub info: RunInfo,
    path: PathBuf,
    panic: PathBuf,
    _lock: File,
}

impl Ended {
    /// What lcmd recorded of errors in that run.
    #[must_use]
    pub fn panic_record(&self) -> Option<PanicRecord> {
        read_limited(&self.panic, PANIC_LIMIT).map(|text| PanicRecord::parse(&text))
    }

    /// The run was looked at: its files are removed.
    pub fn discard(self) {
        let _ = fs::remove_file(&self.panic);
        let _ = fs::remove_file(&self.path);
    }
}

/// A regular file's text (lossy), at most `limit` bytes of it. Links are not
/// followed: these files are lcmd's own.
fn read_limited(path: &Path, limit: u64) -> Option<String> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(limit)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `name` split into the run id and the kind, for names lcmd gives.
fn parse_file_name(name: &str) -> Option<(&str, &str)> {
    let (id, kind) = name.split_once('.')?;
    let ours = !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        && [MARKER, CLAIMED, NEW, PANIC].contains(&kind);
    ours.then_some((id, kind))
}

/// The runs that ended without saying so, newest first; `own` is the id of
/// this run. Also removes what was left half-made.
#[must_use]
pub fn claim_ended(dir: &Path, own: &str) -> Vec<Ended> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let names: Vec<String> = entries
        .filter_map(Result::ok)
        .take(DIR_LIMIT)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    let has_marker = |id: &str| {
        names.iter().any(|name| {
            parse_file_name(name).is_some_and(|(found, kind)| found == id && kind != PANIC)
        })
    };
    let mut ended = Vec::new();
    for name in &names {
        let Some((id, kind)) = parse_file_name(name) else {
            continue;
        };
        if id == own {
            continue;
        }
        let path = dir.join(name);
        match kind {
            MARKER | CLAIMED => {
                if let Some(run) = claim(dir, id, &path) {
                    ended.push(run);
                }
            }
            NEW => remove_half_made(&path),
            _ => {
                if !has_marker(id) {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
    ended.sort_by(|a, b| (b.info.started, &b.info.id).cmp(&(a.info.started, &a.info.id)));
    ended
}

fn claim(dir: &Path, id: &str, path: &Path) -> Option<Ended> {
    let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
    match file.try_lock() {
        Ok(()) => {}
        // Running, or a file system that cannot tell.
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => return None,
    }
    // Fails when another process got here first and is done with it.
    let claimed = dir.join(format!("{id}.{CLAIMED}"));
    fs::rename(path, &claimed).ok()?;
    let mut bytes = Vec::new();
    (&file).take(MARKER_LIMIT).read_to_end(&mut bytes).ok()?;
    let panic = panic_path(dir, id);
    let Some(info) = RunInfo::parse(id, &String::from_utf8_lossy(&bytes)) else {
        let _ = fs::remove_file(&panic);
        let _ = fs::remove_file(&claimed);
        return None;
    };
    Some(Ended {
        info,
        path: claimed,
        panic,
        _lock: file,
    })
}

/// Appends error number `number` to the record at `path` (private, and no
/// bigger than the limit).
pub fn append_panic(path: &Path, number: u32, report: &str) -> io::Result<()> {
    // Indented, so that no line of a message reads as one of the record's own.
    let mut text = format!("{RECORD_START}{number}\n");
    for line in report.lines() {
        text.push_str("  ");
        text.push_str(line);
        text.push('\n');
    }
    append(path, &text)
}

/// Error number `number` did not end the program.
pub fn mark_survived(path: &Path, number: u32) -> io::Result<()> {
    append(path, &format!("{RECORD_SURVIVED}{number}\n"))
}

fn append(path: &Path, text: &str) -> io::Result<()> {
    let mut file = private(OpenOptions::new().append(true).create(true)).open(path)?;
    let room = PANIC_LIMIT.saturating_sub(file.metadata()?.len());
    let fits = usize::try_from(room).unwrap_or(usize::MAX).min(text.len());
    file.write_all(&text.as_bytes()[..fits])
}

/// The errors recorded in one run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanicRecord {
    /// The recorded reports, as text.
    pub text: String,
    /// Whether one of them was not survived.
    pub fatal: bool,
}

impl PanicRecord {
    fn parse(text: &str) -> Self {
        let number = |line: &str, start: &str| line.strip_prefix(start)?.parse::<u32>().ok();
        let survived: Vec<u32> = text
            .lines()
            .filter_map(|line| number(line, RECORD_SURVIVED))
            .collect();
        let fatal = text
            .lines()
            .filter_map(|line| number(line, RECORD_START))
            .any(|found| !survived.contains(&found));
        let text = text
            .lines()
            .filter_map(|line| line.strip_prefix("  "))
            .map(|line| line.chars().filter(|c| !c.is_control()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        Self { text, fatal }
    }
}

/// Where the system keeps what it saw of a crash.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// systemd's core dumps (Linux).
    pub coredumps: Option<PathBuf>,
    /// The folder Windows writes dumps to, and the program's file name.
    pub dumps: Option<(PathBuf, String)>,
    /// The user the core dumps are of.
    pub uid: u32,
}

impl Sources {
    /// The places of this system.
    #[must_use]
    pub fn of_system() -> Self {
        let mut sources = Self::default();
        if cfg!(target_os = "linux") {
            sources.coredumps = Some(PathBuf::from("/var/lib/systemd/coredump"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            sources.uid = fs::metadata("/proc/self").map_or(u32::MAX, |meta| meta.uid());
        }
        sources.dumps = super::crash_dump_dir().zip(
            std::env::current_exe()
                .ok()
                .and_then(|exe| Some(exe.file_name()?.to_str()?.to_owned())),
        );
        sources
    }
}

/// What shows that a run ended in a crash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    /// lcmd recorded an error and did not get over it.
    pub panic: bool,
    /// The core dump systemd keeps.
    pub coredump: Option<PathBuf>,
    /// The dump Windows wrote.
    pub dump: Option<PathBuf>,
}

impl Evidence {
    /// The evidence for `info`, or `None` when there is none.
    #[must_use]
    pub fn find(info: &RunInfo, record: Option<&PanicRecord>, sources: &Sources) -> Option<Self> {
        let evidence = Self {
            panic: record.is_some_and(|record| record.fatal),
            coredump: sources
                .coredumps
                .as_deref()
                .and_then(|dir| find_coredump(dir, info, sources.uid)),
            dump: sources
                .dumps
                .as_ref()
                .and_then(|(dir, program)| find_dump(dir, program, info)),
        };
        (evidence != Self::default()).then_some(evidence)
    }
}

/// `core.lcmd.<uid>.<boot>.<pid>.<microseconds>[.zst]`, as systemd names them.
fn find_coredump(dir: &Path, info: &RunInfo, uid: u32) -> Option<PathBuf> {
    if info.boot.is_empty() {
        return None;
    }
    let start = format!("core.lcmd.{uid}.{}.{}.", info.boot, info.pid);
    fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let micros: u64 = name.strip_prefix(&start)?.split('.').next()?.parse().ok()?;
            (micros / 1_000_000 >= info.started).then(|| entry.path())
        })
}

/// `<program>.<pid>.dmp` written after the start, as Windows names them.
fn find_dump(dir: &Path, program: &str, info: &RunInfo) -> Option<PathBuf> {
    let path = dir.join(format!("{program}.{}.dmp", info.pid));
    let written = fs::metadata(&path).ok()?.modified().ok()?;
    let seconds = written.duration_since(UNIX_EPOCH).ok()?.as_secs();
    (seconds >= info.started).then_some(path)
}

/// Of the text `coredumpctl info` prints, the signal and the stacks: the rest
/// names the computer, the command line and the folder lcmd was started in.
#[must_use]
pub fn coredump_summary(info: &str) -> String {
    let mut lines = Vec::new();
    for line in info.lines().take(20_000) {
        let line = line.trim();
        let frame = line
            .strip_prefix('#')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        if frame {
            lines.push(demangled(line));
        } else if line.starts_with("Signal:") || line.starts_with("Stack trace of thread ") {
            lines.push(line.to_owned());
        }
        if lines.len() >= 600 {
            break;
        }
    }
    lines.join("\n")
}

/// `line` with the Rust symbol names in it readable (`coredumpctl` shows them
/// as the linker has them), without their hashes. Other words stay.
fn demangled(line: &str) -> String {
    line.split(' ')
        .map(|word| match rustc_demangle::try_demangle(word) {
            Ok(name) => format!("{name:#}"),
            Err(_) => word.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The last events run `id` wrote to the diagnostic log in `dir`, when the log
/// was on (the lines with a time, not the facts and backtraces around them).
#[must_use]
pub fn log_tail(dir: &Path, id: &str, keep: usize) -> Vec<String> {
    let header = format!(", run {id} ====");
    for path in super::log_files(dir).iter().rev() {
        let Some(text) = read_limited(path, super::MAX_FILE_BYTES) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let Some(start) = lines.iter().rposition(|line| line.ends_with(&header)) else {
            continue;
        };
        let own: Vec<&str> = lines[start + 1..]
            .iter()
            .take_while(|line| !line.starts_with("==== "))
            .filter(|line| line.starts_with('+'))
            .copied()
            .collect();
        return own[own.len().saturating_sub(keep)..]
            .iter()
            .map(|line| (*line).to_owned())
            .collect();
    }
    Vec::new()
}

/// One line of a report with what [`redact`] hides, and user names in
/// addresses without a scheme and in the folders of removable drives.
#[must_use]
pub fn report_line(line: &str, home: &str) -> String {
    let mut line = hide_credentials(&redact(line, home));
    for mounts in ["/run/media/", "/media/"] {
        let mut from = 0;
        while let Some(found) = line[from..].find(mounts) {
            let start = from + found + mounts.len();
            let end = line[start..]
                .find(['/', ' ', '"', '\''])
                .map_or(line.len(), |end| start + end);
            if end > start {
                line.replace_range(start..end, "***");
            }
            from = (start + 1).min(line.len());
            while !line.is_char_boundary(from) {
                from += 1;
            }
        }
    }
    hide_user_at_host(&line)
}

/// `ann@host` becomes `***@host`; the versions of symbols (`memcpy@GLIBC_2.14`)
/// stay.
fn hide_user_at_host(line: &str) -> String {
    let name = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+');
    let mut result = String::with_capacity(line.len());
    let mut copied = 0;
    for (at, _) in line.match_indices('@') {
        let start = line[copied..at].rfind(|c| !name(c)).map_or(copied, |i| {
            copied + i + line[copied + i..].chars().next().map_or(1, char::len_utf8)
        });
        let host = &line[at + 1..];
        let symbol = ["@", "GLIBC", "GCC_", "GLIBCXX", "CXXABI"]
            .iter()
            .any(|prefix| host.starts_with(prefix));
        if start < at && !symbol && host.starts_with(char::is_alphanumeric) {
            result.push_str(&line[copied..start]);
            result.push_str("***");
            copied = at;
        }
    }
    result.push_str(&line[copied..]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, pid: u32) -> RunInfo {
        RunInfo {
            id: id.to_owned(),
            pid,
            started: 1_000,
            version: "1.2.3".to_owned(),
            boot: "abc123".to_owned(),
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_running_marker_is_left_alone_and_an_orderly_end_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let run = Run::begin(dir.path(), &info("1-1-1", 1)).unwrap();
        append_panic(&panic_path(dir.path(), "1-1-1"), 1, "boom").unwrap();
        assert!(claim_ended(dir.path(), "2-2-2").is_empty());
        assert_eq!(names(dir.path()), ["1-1-1.panic", "1-1-1.run"]);
        run.end();
        assert_eq!(names(dir.path()), [] as [String; 0]);
    }

    #[test]
    fn an_ended_run_is_claimed_once() {
        let dir = tempfile::tempdir().unwrap();
        drop(Run::begin(dir.path(), &info("1-1-1", 1)).unwrap());
        drop(Run::begin(dir.path(), &info("3-3-3", 3)).unwrap());
        let ended = claim_ended(dir.path(), "3-3-3");
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].info, info("1-1-1", 1));
        assert!(claim_ended(dir.path(), "3-3-3").is_empty());
        for run in ended {
            run.discard();
        }
        assert_eq!(names(dir.path()), ["3-3-3.run"]);
    }

    #[test]
    fn a_claim_that_was_not_finished_is_taken_up_again() {
        let dir = tempfile::tempdir().unwrap();
        drop(Run::begin(dir.path(), &info("1-1-1", 1)).unwrap());
        drop(claim_ended(dir.path(), "2-2-2"));
        assert_eq!(claim_ended(dir.path(), "2-2-2").len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn the_marker_and_the_record_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(DIR_NAME);
        let _run = Run::begin(&folder, &info("1-1-1", 1)).unwrap();
        append_panic(&panic_path(&folder, "1-1-1"), 1, "boom").unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join("1-1-1.run")), 0o600);
        assert_eq!(mode(&folder.join("1-1-1.panic")), 0o600);
    }

    #[test]
    fn damaged_and_foreign_files_do_no_harm() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("1-1-1.run"), [0xff; 10]).unwrap();
        fs::write(dir.path().join("2-2-2.run"), "x".repeat(1 << 20)).unwrap();
        fs::write(
            dir.path().join("3-3-3.run"),
            "pid=0\nstarted=1\nversion=a\nboot=\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("4-4-4.run"),
            "pid=4\nstarted=1\nversion=a b;rm\nboot=\n",
        )
        .unwrap();
        fs::write(dir.path().join("5-5-5.panic"), "orphan").unwrap();
        fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        fs::create_dir(dir.path().join("6-6-6.run")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("notes.txt"), dir.path().join("7-7-7.run"))
            .unwrap();
        assert!(claim_ended(dir.path(), "9-9-9").is_empty());
        let mut expected = vec!["6-6-6.run", "notes.txt"];
        if cfg!(unix) {
            expected.insert(1, "7-7-7.run");
        }
        assert_eq!(names(dir.path()), expected);
    }

    #[test]
    fn a_survived_error_is_no_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        append_panic(&path, 1, "boom\n=== survived 2\nbacktrace").unwrap();
        mark_survived(&path, 1).unwrap();
        let read = || PanicRecord::parse(&fs::read_to_string(&path).unwrap());
        assert!(!read().fatal);
        append_panic(&path, 2, "again").unwrap();
        assert!(read().fatal);
        assert_eq!(read().text, "boom\n=== survived 2\nbacktrace\nagain");
    }

    #[test]
    fn the_record_stays_within_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        for number in 0..10 {
            append_panic(&path, number, &"é".repeat(50_000)).unwrap();
        }
        assert_eq!(fs::metadata(&path).unwrap().len(), PANIC_LIMIT);
    }

    #[test]
    fn a_core_dump_must_match_user_boot_process_and_time() {
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources {
            coredumps: Some(dir.path().to_path_buf()),
            dumps: None,
            uid: 1000,
        };
        let run = info("1-7-1", 7);
        for other in [
            "core.lcmd.1001.abc123.7.2000000000.zst",
            "core.lcmd.1000.fff.7.2000000000.zst",
            "core.lcmd.1000.abc123.77.2000000000.zst",
            "core.lcmd.1000.abc123.7.999000000.zst",
            "core.bash.1000.abc123.7.2000000000.zst",
            "core.lcmd.1000.abc123.7.x",
        ] {
            fs::write(dir.path().join(other), "").unwrap();
        }
        assert_eq!(Evidence::find(&run, None, &sources), None);
        let name = "core.lcmd.1000.abc123.7.1000000000.zst";
        fs::write(dir.path().join(name), "").unwrap();
        let found = Evidence::find(&run, None, &sources).unwrap();
        assert_eq!(found.coredump, Some(dir.path().join(name)));
    }

    #[test]
    fn a_dump_of_windows_must_be_newer_than_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources {
            coredumps: None,
            dumps: Some((dir.path().to_path_buf(), "lcmd.exe".to_owned())),
            uid: 0,
        };
        fs::write(dir.path().join("lcmd.exe.7.dmp"), "").unwrap();
        assert!(Evidence::find(&info("1-7-1", 7), None, &sources).is_some());
        assert_eq!(Evidence::find(&info("1-8-1", 8), None, &sources), None);
        let later = RunInfo {
            started: u64::MAX,
            ..info("1-7-1", 7)
        };
        assert_eq!(Evidence::find(&later, None, &sources), None);
    }

    #[test]
    fn the_summary_of_a_core_dump_keeps_only_signal_and_stacks() {
        let text = "           PID: 7 (lcmd)\n        Signal: 11 (SEGV)\n  Command Line: lcmd /home/ann/secret\n      Hostname: box\n       Message: Process 7 (lcmd) of user 1000 dumped core.\n                Module libx.so from rpm x\n                Stack trace of thread 7:\n                #0  0x00007f g_free (libglib-2.0.so.0 + 0x1)\n";
        assert_eq!(
            coredump_summary(text),
            "Signal: 11 (SEGV)\nStack trace of thread 7:\n#0  0x00007f g_free (libglib-2.0.so.0 + 0x1)"
        );
    }

    #[test]
    fn the_log_tail_is_that_of_the_run() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("diagnostic-2026-12-22.log"),
            "==== lcmd diagnostic log, now, run 1-1-1 ====\nfacts\n+a\n+b\n+c\n\n==== lcmd diagnostic log, now, run 2-2-2 ====\n+other\n",
        )
        .unwrap();
        assert_eq!(log_tail(dir.path(), "1-1-1", 2), ["+b", "+c"]);
        assert_eq!(log_tail(dir.path(), "3-3-3", 3), [] as [String; 0]);
    }

    #[test]
    fn frames_of_a_core_dump_have_readable_rust_names() {
        let info = concat!(
            "        Signal: 11 (SEGV)\n",
            "        Stack trace of thread 7:\n",
            "        #0  0x01 ppoll (libc.so.6 + 0x1)\n",
            "        #1  0x02 _ZN4lcmd11application3run17hb228c0c260308c1aE (lcmd + 0x2)\n",
            "        #2  0x03 _RNvNtCs1234_4lcmd11application3run (lcmd + 0x3)\n",
            "        #3  0x04 n/a (n/a + 0x0)\n",
        );
        assert_eq!(
            coredump_summary(info),
            "Signal: 11 (SEGV)\n\
             Stack trace of thread 7:\n\
             #0  0x01 ppoll (libc.so.6 + 0x1)\n\
             #1  0x02 lcmd::application::run (lcmd + 0x2)\n\
             #2  0x03 lcmd::application::run (lcmd + 0x3)\n\
             #3  0x04 n/a (n/a + 0x0)"
        );
    }

    #[test]
    fn report_lines_hide_names_and_passwords() {
        let line = |text: &str| report_line(text, "/home/ann");
        assert_eq!(
            line("sftp://ann:pw@host/x and /home/ann/y"),
            "sftp://***@host/x and ~/y"
        );
        assert_eq!(line("login bob.smith@nas failed"), "login ***@nas failed");
        assert_eq!(line("/run/media/ann/STICK/a"), "/run/media/***/STICK/a");
        assert_eq!(line("memcpy@@GLIBC_2.14"), "memcpy@@GLIBC_2.14");
        assert_eq!(line("é@é and @ alone"), "***@é and @ alone");
    }
}
