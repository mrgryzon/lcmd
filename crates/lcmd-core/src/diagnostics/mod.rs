//! Diagnostics: a short list of the latest events (breadcrumbs) that is always
//! kept in memory, and an optional log file the events are also written to.
//!
//! The point is evidence for a crash that cannot be reproduced: a log that
//! survives it, with the program's own last steps and the warnings of `GLib`
//! and GTK around it. Nothing here leaves the computer, and nothing personal
//! goes in: breadcrumbs name commands, windows and dialogs by their ids and
//! types, never files, paths or typed text; the home directory is replaced
//! by `~` in everything that is written (see [`redact`]).
//!
//! The recorder is global, because the places that report (a log handler of
//! `GLib`, a panic hook) have no other way to reach it. The pieces that can be
//! tested without a display are separate: [`ring`], [`logfile`], [`redact`].

mod logfile;
mod redact;
mod ring;
pub mod run;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Instant;

pub use logfile::{
    KEEP_FILES, Limits, MAX_FILE_BYTES, RotatingLog, file_name, list as log_files, parse_name,
    prune,
};
pub use redact::{MAX_LINE_CHARS, hide_credentials, hide_quoted_text, one_line, redact};
pub use ring::{Crumb, Kind, RING_CAPACITY, Ring, format_line};

/// What the recorder keeps: the ring, the open log and the settings for them.
struct Recorder {
    start: Option<Instant>,
    home: String,
    ring: Ring,
    log: Option<RotatingLog>,
    /// Where the log goes (also while it is off, for the panic hook and the
    /// "open log folder" command).
    dir: Option<PathBuf>,
    /// The id of this run, named in the header of the log.
    run: String,
}

static RECORDER: Mutex<Recorder> = Mutex::new(Recorder {
    start: None,
    home: String::new(),
    ring: Ring::new_const(),
    log: None,
    dir: None,
    run: String::new(),
});

fn recorder() -> MutexGuard<'static, Recorder> {
    RECORDER.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Recorder {
    fn millis(&mut self) -> u64 {
        let start = *self.start.get_or_insert_with(Instant::now);
        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn record(&mut self, kind: Kind, text: &str) {
        let crumb = Crumb {
            millis: self.millis(),
            kind,
            text: redact(text, &self.home),
        };
        let line = crumb.line();
        self.ring.push(crumb);
        self.write(&line);
    }

    fn write(&mut self, line: &str) {
        if let Some(log) = &mut self.log
            && log.write_line(line).is_err()
        {
            // A full disk or a removed folder: stop trying rather than fail
            // on every event.
            self.log = None;
        }
    }

    fn open_log(&mut self, header: &[String]) -> io::Result<PathBuf> {
        let Some(dir) = self.dir.clone() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no folder for the diagnostic log",
            ));
        };
        if let Some(log) = &self.log
            && log.dir() == dir
        {
            return Ok(log.path());
        }
        let log = RotatingLog::open(&dir, &today(), Limits::default())?;
        let path = log.path();
        self.log = Some(log);
        self.write("");
        let run = if self.run.is_empty() {
            String::new()
        } else {
            format!(", run {}", self.run)
        };
        self.write(&format!(
            "==== lcmd diagnostic log, {}{run} ====",
            timestamp()
        ));
        for line in header {
            let line = redact(line, &self.home);
            self.write(&line);
        }
        self.write("---- events before the log was turned on, oldest first ----");
        let earlier: Vec<String> = self.ring.iter().map(Crumb::line).collect();
        for line in earlier {
            self.write(&line);
        }
        self.write("---- events from now on ----");
        Ok(path)
    }
}

/// Today's date in the local time zone, `YYYY-MM-DD`.
fn today() -> String {
    let (seconds, offset) = unix_now();
    let (year, month, day) =
        lcmd_formats::time::civil_from_days((seconds + offset).div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

/// The local date and time, `YYYY-MM-DD HH:MM:SS`, with the offset from UTC.
fn timestamp() -> String {
    timestamp_of(unix_now().0)
}

/// The local date and time of `seconds` since the Unix epoch.
pub fn timestamp_of(seconds: i64) -> String {
    let offset = lcmd_formats::time::local_utc_offset(seconds);
    let local = seconds + offset;
    let (year, month, day) = lcmd_formats::time::civil_from_days(local.div_euclid(86_400));
    let in_day = local.rem_euclid(86_400);
    let (sign, shift) = if offset < 0 {
        ('-', -offset)
    } else {
        ('+', offset)
    };
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC{sign}{:02}:{:02}",
        in_day / 3600,
        in_day % 3600 / 60,
        in_day % 60,
        shift / 3600,
        shift % 3600 / 60,
    )
}

/// Seconds since the Unix epoch and the local offset from UTC at that time.
fn unix_now() -> (i64, i64) {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(0));
    (seconds, lcmd_formats::time::local_utc_offset(seconds))
}

/// Starts the clock the breadcrumbs are timed by (the first call of any
/// function here does it too) and names the home directory to hide.
pub fn init(home: &str) {
    let mut recorder = recorder();
    recorder.millis();
    home.clone_into(&mut recorder.home);
}

/// Records an event: kept in the ring and, when the log is on, written to it.
/// `text` must not hold file names, paths, typed text or addresses.
pub fn breadcrumb(kind: Kind, text: &str) {
    recorder().record(kind, text);
}

/// Names this run in the header of the log (see [`run`]).
pub fn set_run_id(id: &str) {
    id.clone_into(&mut recorder().run);
}

/// Where the log goes, whether it is on or not.
pub fn set_log_dir(dir: PathBuf) {
    let mut recorder = recorder();
    if recorder.dir.as_ref() != Some(&dir) {
        // A log open in another folder is closed; `start_log` opens the new one.
        recorder.log = None;
        recorder.dir = Some(dir);
    }
}

/// The folder of the log files, once [`set_log_dir`] has named it.
pub fn log_dir() -> Option<PathBuf> {
    recorder().dir.clone()
}

/// Turns the log on: opens today's file in the folder given to
/// [`set_log_dir`], writes `header` (the facts about this run) and the events
/// the ring holds, and returns the file. Does nothing when it is on already.
pub fn start_log(header: &[String]) -> io::Result<PathBuf> {
    recorder().open_log(header)
}

/// Turns the log off (the files stay).
pub fn stop_log() {
    let mut recorder = recorder();
    if recorder.log.is_some() {
        recorder.record(Kind::Info, "diagnostic log turned off");
        recorder.log = None;
    }
}

/// Whether events are written to a file now.
pub fn log_active() -> bool {
    recorder().log.is_some()
}

/// The latest events as log lines, oldest first.
pub fn ring_lines() -> Vec<String> {
    recorder().ring.iter().map(Crumb::line).collect()
}

/// The text of a panic report: what panicked, where, the backtrace and the
/// latest events. It is written to the log (opened for the purpose when it is
/// off: a panic is rare, and the report is what the maintainer needs) and
/// returned for the standard error output.
pub fn panic_report(what: &str, backtrace: &str, header: &[String]) -> String {
    let what = &hide_quoted_text(what);
    // A panic inside the recorder itself would find it locked by its own
    // thread: report without it rather than wait for ever.
    let mut recorder = match RECORDER.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            return format!("lcmd panicked: {what}\nbacktrace:\n{backtrace}\n");
        }
    };
    // The events up to the panic first, then the panic itself.
    let events: Vec<String> = recorder.ring.iter().map(Crumb::line).collect();
    let was_open = recorder.log.is_some();
    recorder.record(Kind::Panic, what);
    if !was_open {
        // Opening the log writes the ring, the panic included.
        let _ = recorder.open_log(header);
    }
    let backtrace: Vec<String> = backtrace
        .lines()
        .map(|line| redact(line, &recorder.home))
        .collect();
    if recorder.log.is_some() {
        recorder.write("backtrace:");
        for line in &backtrace {
            recorder.write(line);
        }
    }
    format!(
        "lcmd panicked: {}\nbacktrace:\n{}\nlatest events:\n{}\n",
        redact(what, &recorder.home),
        backtrace.join("\n"),
        events.join("\n"),
    )
}

/// The folder a log goes to: `logs` in the configuration folder given on the
/// command line (or `LCMD_CONFIG_DIR`), otherwise `lcmd/logs` in the platform's
/// state folder (`$XDG_STATE_HOME`; `%LOCALAPPDATA%` on Windows); in portable
/// mode `logs` in the data folder.
pub fn default_log_dir(config_override: Option<&Path>) -> Option<PathBuf> {
    if let Ok(dir) = crate::resolve_state_dir(config_override)
        && (config_override.is_some()
            || std::env::var_os("LCMD_CONFIG_DIR").is_some_and(|value| !value.is_empty()))
    {
        return Some(dir.join("logs"));
    }
    if let Some(dir) = crate::config::portable::subdir("logs") {
        return Some(dir);
    }
    directories::BaseDirs::new().map(|dirs| {
        let base = dirs
            .state_dir()
            .unwrap_or_else(|| dirs.data_local_dir())
            .to_path_buf();
        base.join("lcmd").join("logs")
    })
}

/// Where the Windows error reporting service writes crash dumps of lcmd (the
/// installer names this folder in the registry): `%LOCALAPPDATA%\lcmd\crashdumps`.
/// `None` elsewhere: on Linux the system's core dump handling
/// (`coredumpctl`) keeps them.
pub fn crash_dump_dir() -> Option<PathBuf> {
    // The service's setting is per program name for the whole machine, so
    // it cannot follow a portable copy; nothing is collected there.
    if !cfg!(windows) || crate::config::portable::is_active() {
        return None;
    }
    directories::BaseDirs::new().map(|dirs| dirs.data_local_dir().join("lcmd").join("crashdumps"))
}

/// `1`, `true`, `yes`, `on` and `0`, `false`, `no`, `off` (any case) of an
/// environment variable; anything else is no answer.
pub fn parse_switch(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Whether the system input method (IME) is used: the setting, overridden for
/// one run by `LCMD_NATIVE_INPUT` (`env`, its value) and by `--no-native-input`
/// (`flag_off`), which wins.
pub fn native_input_enabled(setting: bool, flag_off: bool, env: Option<&str>) -> bool {
    if flag_off {
        return false;
    }
    env.and_then(parse_switch).unwrap_or(setting)
}

/// Whether the diagnostic log is kept: the setting, overridden for one run by
/// `LCMD_DIAGNOSTICS` (`env`, its value) and by `--diagnostics` (`flag_on`).
pub fn log_enabled(setting: bool, flag_on: bool, env: Option<&str>) -> bool {
    flag_on || env.and_then(parse_switch).unwrap_or(setting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_parse_in_any_case() {
        for yes in ["1", "true", "Yes", " ON "] {
            assert_eq!(parse_switch(yes), Some(true), "{yes}");
        }
        for no in ["0", "False", "no", "OFF"] {
            assert_eq!(parse_switch(no), Some(false), "{no}");
        }
        for neither in ["", "2", "maybe"] {
            assert_eq!(parse_switch(neither), None, "{neither}");
        }
    }

    #[test]
    fn native_input_follows_setting_environment_and_flag() {
        assert!(native_input_enabled(true, false, None));
        assert!(!native_input_enabled(false, false, None));
        assert!(!native_input_enabled(true, false, Some("0")));
        assert!(native_input_enabled(false, false, Some("1")));
        assert!(native_input_enabled(true, false, Some("garbage")));
        assert!(!native_input_enabled(true, true, Some("1")));
    }

    #[test]
    fn the_log_follows_setting_environment_and_flag() {
        assert!(!log_enabled(false, false, None));
        assert!(log_enabled(true, false, None));
        assert!(log_enabled(false, false, Some("1")));
        assert!(!log_enabled(true, false, Some("0")));
        assert!(log_enabled(false, true, Some("0")));
    }

    #[test]
    fn a_config_folder_gets_a_logs_subfolder() {
        let dir = Path::new("/tmp/lcmd-config");
        assert_eq!(default_log_dir(Some(dir)), Some(dir.join("logs")));
    }

    #[test]
    fn the_recorder_hides_the_home_directory_and_writes_what_it_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = Recorder {
            start: None,
            home: "/home/ann".to_owned(),
            ring: Ring::with_capacity(4),
            log: None,
            dir: Some(dir.path().to_path_buf()),
            run: String::new(),
        };
        recorder.record(Kind::Command, "before the log");
        recorder
            .open_log(&["version 1".to_owned(), "home /home/ann/x".to_owned()])
            .unwrap();
        recorder.record(Kind::Library, "cannot read /home/ann/secret.txt");
        recorder.record(Kind::Dialog, "opened AdwAlertDialog");
        let text = std::fs::read_to_string(recorder.log.as_ref().unwrap().path()).unwrap();
        assert!(text.contains("version 1"), "{text}");
        assert!(text.contains("home ~/x"), "{text}");
        assert!(text.contains("[command] before the log"), "{text}");
        assert!(
            text.contains("[library] cannot read ~/secret.txt"),
            "{text}"
        );
        assert!(text.contains("[dialog] opened AdwAlertDialog"), "{text}");
        assert!(!text.contains("/home/ann"), "{text}");
        assert_eq!(recorder.ring.len(), 3);
    }
}
