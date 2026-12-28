//! The diagnostic log files: names, rotation, the size cap.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// How big one log file may grow before the next one is started.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// How many log files are kept; the oldest ones are deleted.
pub const KEEP_FILES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: u64,
    pub keep: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_FILE_BYTES,
            keep: KEEP_FILES,
        }
    }
}

/// The name of file number `sequence` of `date` (`YYYY-MM-DD`): the first one
/// of a day is `diagnostic-<date>.log`, then `diagnostic-<date>-2.log`, ...
pub fn file_name(date: &str, sequence: u32) -> String {
    if sequence <= 1 {
        format!("diagnostic-{date}.log")
    } else {
        format!("diagnostic-{date}-{sequence}.log")
    }
}

/// The date and the sequence number of a log file name, or `None` for any
/// other name.
pub fn parse_name(name: &str) -> Option<(&str, u32)> {
    let stem = name.strip_prefix("diagnostic-")?.strip_suffix(".log")?;
    let (date, sequence) = match stem.get(10..) {
        Some("") => (stem, 1),
        Some(rest) => (
            stem.get(..10)?,
            rest.strip_prefix('-')?
                .parse::<u32>()
                .ok()
                .filter(|n| *n >= 2)?,
        ),
        None => return None,
    };
    let valid = date.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    valid.then_some((date, sequence))
}

/// The log files in `dir`, oldest first (by date, then sequence number).
pub fn list(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (date, sequence) = parse_name(&name)?;
            Some(((date.to_owned(), sequence), entry.path()))
        })
        .collect();
    files.sort();
    files.into_iter().map(|(_, path)| path).collect()
}

/// Deletes the oldest log files in `dir` so that at most `keep` remain.
pub fn prune(dir: &Path, keep: usize) {
    let files = list(dir);
    let surplus = files.len().saturating_sub(keep.max(1));
    for path in files.into_iter().take(surplus) {
        let _ = fs::remove_file(path);
    }
}

/// An open diagnostic log: appends lines to today's file, flushing each one
/// (the log has to survive a crash), and starts a new file when the cap is
/// reached.
#[derive(Debug)]
pub struct RotatingLog {
    dir: PathBuf,
    date: String,
    limits: Limits,
    file: File,
    sequence: u32,
    written: u64,
}

impl RotatingLog {
    /// Opens (or creates) the newest file of `date` in `dir`, creating the
    /// folder, and prunes old files.
    pub fn open(dir: &Path, date: &str, limits: Limits) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let newest = list(dir)
            .iter()
            .filter_map(|path| {
                let name = path.file_name()?.to_str()?;
                let (found, sequence) = parse_name(name)?;
                (found == date).then_some(sequence)
            })
            .max()
            .unwrap_or(1);
        let log = Self::open_file(dir, date, newest, limits)?;
        prune(dir, limits.keep);
        Ok(log)
    }

    fn open_file(dir: &Path, date: &str, sequence: u32, limits: Limits) -> io::Result<Self> {
        let path = dir.join(file_name(date, sequence));
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        // It may name files and servers: for the user alone.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path)?;
        let written = file.metadata()?.len();
        Ok(Self {
            dir: dir.to_path_buf(),
            date: date.to_owned(),
            limits,
            file,
            sequence,
            written,
        })
    }

    /// The file written now.
    pub fn path(&self) -> PathBuf {
        self.dir.join(file_name(&self.date, self.sequence))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Appends `line` and a line break, and flushes. When the file would pass
    /// the cap, the next file is started first.
    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let needed = line.len() as u64 + 1;
        if self.written > 0 && self.written + needed > self.limits.max_bytes {
            *self = Self::open_file(&self.dir, &self.date, self.sequence + 1, self.limits)?;
            prune(&self.dir, self.limits.keep);
        }
        let mut buffer = String::with_capacity(line.len() + 1);
        buffer.push_str(line);
        buffer.push('\n');
        // One `write` call per line, so that lines of threads and of a
        // crashing process are not torn.
        self.file.write_all(buffer.as_bytes())?;
        self.file.flush()?;
        self.written += needed;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        list(dir)
            .iter()
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn names_round_trip() {
        assert_eq!(file_name("2026-12-22", 1), "diagnostic-2026-12-22.log");
        assert_eq!(file_name("2026-12-22", 3), "diagnostic-2026-12-22-3.log");
        assert_eq!(
            parse_name("diagnostic-2026-12-22.log"),
            Some(("2026-12-22", 1))
        );
        assert_eq!(
            parse_name("diagnostic-2026-12-22-3.log"),
            Some(("2026-12-22", 3))
        );
        for bad in [
            "diagnostic-2026-12-22-1.log",
            "diagnostic-2026-12-22-x.log",
            "diagnostic-2026-1-22.log",
            "diagnostic-.log",
            "other.log",
            "diagnostic-2026-12-22.txt",
        ] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn lines_are_written_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RotatingLog::open(dir.path(), "2026-12-22", Limits::default()).unwrap();
        log.write_line("first").unwrap();
        // Read while the log is still open: nothing is buffered.
        assert_eq!(fs::read_to_string(log.path()).unwrap(), "first\n");
        log.write_line("second").unwrap();
        assert_eq!(fs::read_to_string(log.path()).unwrap(), "first\nsecond\n");
    }

    #[test]
    fn reopening_a_day_appends() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits::default();
        RotatingLog::open(dir.path(), "2026-12-22", limits)
            .unwrap()
            .write_line("a")
            .unwrap();
        let mut again = RotatingLog::open(dir.path(), "2026-12-22", limits).unwrap();
        again.write_line("b").unwrap();
        assert_eq!(fs::read_to_string(again.path()).unwrap(), "a\nb\n");
        assert_eq!(names(dir.path()).len(), 1);
    }

    #[test]
    fn a_full_file_starts_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_bytes: 25,
            keep: 10,
        };
        let mut log = RotatingLog::open(dir.path(), "2026-12-22", limits).unwrap();
        for _ in 0..6 {
            log.write_line("0123456789").unwrap();
        }
        assert_eq!(
            names(dir.path()),
            [
                "diagnostic-2026-12-22.log",
                "diagnostic-2026-12-22-2.log",
                "diagnostic-2026-12-22-3.log"
            ]
        );
        for path in list(dir.path()) {
            assert!(fs::metadata(path).unwrap().len() <= 22);
        }
        // A restart continues in the newest file.
        let again = RotatingLog::open(dir.path(), "2026-12-22", limits).unwrap();
        assert!(again.path().ends_with("diagnostic-2026-12-22-3.log"));
    }

    #[test]
    fn a_line_longer_than_the_cap_still_gets_written() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_bytes: 5,
            keep: 3,
        };
        let mut log = RotatingLog::open(dir.path(), "2026-12-22", limits).unwrap();
        log.write_line("a very long line").unwrap();
        assert_eq!(
            fs::read_to_string(log.path()).unwrap(),
            "a very long line\n"
        );
    }

    #[test]
    fn only_the_newest_files_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_bytes: 10,
            keep: 3,
        };
        for date in ["2026-12-01", "2026-12-02", "2026-12-03", "2026-12-04"] {
            let mut log = RotatingLog::open(dir.path(), date, limits).unwrap();
            log.write_line("0123456789").unwrap();
            log.write_line("0123456789").unwrap();
        }
        fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        let mut log = RotatingLog::open(dir.path(), "2026-12-05", limits).unwrap();
        log.write_line("x").unwrap();
        assert_eq!(
            names(dir.path()),
            [
                "diagnostic-2026-12-04.log",
                "diagnostic-2026-12-04-2.log",
                "diagnostic-2026-12-05.log",
            ]
        );
        assert!(dir.path().join("notes.txt").exists());
    }
}
