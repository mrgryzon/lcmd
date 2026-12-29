//! The running program made to crash: the next start says so once, and only
//! then. Runs only where the program can keep itself out of the system's core
//! dumps while it is made to crash (the Linux build with its debug hook).

#![cfg(all(target_os = "linux", debug_assertions, feature = "terminal"))]

#[path = "../src/tests/patience.rs"]
mod patience;

use patience::PATIENCE;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const SAID: &str = "crash check: said that the last run crashed";
const NOTHING: &str = "crash check: nothing to report";

struct Fixture {
    root: PathBuf,
    config: PathBuf,
    coredumps: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("lcmd-crash-{name}-{}", std::process::id()));
        let config = root.join("config");
        let coredumps = root.join("coredumps");
        std::fs::create_dir_all(&config).unwrap();
        // Not there unless a test makes a dump up: then nothing is waited for.
        Self {
            root,
            config,
            coredumps,
        }
    }

    fn start(&self, crash: Option<&str>) -> Lcmd {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lcmd"));
        command
            .arg("--config-dir")
            .arg(&self.config)
            .arg("--diagnostics")
            .env("LCMD_TEST_COREDUMPS", &self.coredumps)
            .env_remove("LCMD_TEST_CRASH");
        if let Some(crash) = crash {
            command.env("LCMD_TEST_CRASH", crash);
        }
        Lcmd(command.spawn().expect("run lcmd"))
    }

    fn markers(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.config.join("running"))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().path())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    }

    /// The marker of a running program, once it is there.
    fn marker(&self) -> PathBuf {
        let found = || {
            self.markers()
                .into_iter()
                .find(|path| path.extension().is_some_and(|kind| kind == "run"))
        };
        wait_for("the marker", || found().is_some());
        found().unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_dir(self.config.join("logs"))
            .into_iter()
            .flatten()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap_or_default())
            .collect()
    }

    fn said(&self) -> usize {
        self.log().matches(SAID).count()
    }

    fn nothing(&self) -> usize {
        self.log().matches(NOTHING).count()
    }

    /// A start that is quit normally after it has looked at the earlier runs.
    fn start_and_quit(&self) {
        let mut lcmd = self.start(Some("quit"));
        assert!(lcmd.wait().success());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A started lcmd, stopped (killed) when dropped.
struct Lcmd(Child);

impl Lcmd {
    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "lcmd did not end");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn signal(&self, signal: &str) {
        let status = Command::new("kill")
            .arg(signal)
            .arg(self.0.id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
    }
}

impl Drop for Lcmd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Lets a started program get its window up (the signals are handled then).
fn settle(fixture: &Fixture) {
    fixture.marker();
    std::thread::sleep(Duration::from_secs(4));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_panic_is_said_once_at_the_next_start() {
    let fixture = Fixture::new("panic");
    assert!(!fixture.start(Some("panic")).wait().success());
    let record = fixture
        .markers()
        .into_iter()
        .find(|path| path.extension().is_some_and(|kind| kind == "panic"))
        .expect("the record");
    let mode = std::fs::metadata(&record).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let text = std::fs::read_to_string(&record).unwrap();
    for expected in ["test panic in /run/media/***/stick", "backtrace:", "lcmd "] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    // The diagnostic log, which the panic writes to, is the user's alone too.
    for entry in std::fs::read_dir(fixture.config.join("logs")).unwrap() {
        let mode = entry.unwrap().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    fixture.start_and_quit();
    assert_eq!(fixture.said(), 1, "{}", fixture.log());
    assert_eq!(fixture.markers(), [] as [PathBuf; 0]);
    fixture.start_and_quit();
    assert_eq!(fixture.said(), 1, "said again");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_abort_is_said_when_the_system_kept_a_dump() {
    let fixture = Fixture::new("abort");
    std::fs::create_dir_all(&fixture.coredumps).unwrap();
    let pid;
    {
        let mut lcmd = fixture.start(Some("abort"));
        pid = lcmd.0.id();
        assert!(!lcmd.wait().success());
    }
    // As systemd would name the dump of that process.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .unwrap()
        .trim()
        .replace('-', "");
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    std::fs::write(
        fixture
            .coredumps
            .join(format!("core.lcmd.{uid}.{boot}.{pid}.{now}000000.zst")),
        "",
    )
    .unwrap();
    fixture.start_and_quit();
    assert_eq!(fixture.said(), 1, "{}", fixture.log());
    fixture.start_and_quit();
    assert_eq!(fixture.said(), 1, "said again");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn nothing_is_said_after_a_quit_a_signal_or_a_kill() {
    let fixture = Fixture::new("quiet");
    fixture.start_and_quit();
    assert_eq!(fixture.markers(), [] as [PathBuf; 0], "after quit");

    for signal in ["-TERM", "-HUP"] {
        let mut lcmd = fixture.start(None);
        settle(&fixture);
        lcmd.signal(signal);
        lcmd.wait();
        assert_eq!(fixture.markers(), [] as [PathBuf; 0], "after {signal}");
    }

    let mut lcmd = fixture.start(None);
    settle(&fixture);
    lcmd.signal("-KILL");
    lcmd.wait();
    assert_ne!(fixture.markers(), [] as [PathBuf; 0]);
    fixture.start_and_quit();
    assert_eq!(fixture.markers(), [] as [PathBuf; 0], "looked at");
    assert_eq!(fixture.said(), 0, "{}", fixture.log());
    assert_eq!(fixture.nothing(), 1, "{}", fixture.log());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_panic_that_did_not_end_lcmd_is_not_a_crash() {
    let fixture = Fixture::new("survived");
    let mut lcmd = fixture.start(Some("thread-panic"));
    let record = fixture.marker().with_extension("panic");
    wait_for("the panic to be survived", || {
        std::fs::read_to_string(&record).is_ok_and(|text| text.contains("=== survived "))
    });
    lcmd.signal("-KILL");
    lcmd.wait();
    fixture.start_and_quit();
    assert_eq!(fixture.said(), 0, "{}", fixture.log());
    assert_eq!(fixture.nothing(), 1, "{}", fixture.log());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_second_instance_leaves_the_first_alone() {
    let fixture = Fixture::new("two");
    let first = fixture.start(None);
    let marker = fixture.marker();
    std::thread::sleep(Duration::from_secs(2));
    fixture.start_and_quit();
    assert_eq!(fixture.markers(), [marker]);
    assert_eq!(fixture.said() + fixture.nothing(), 0, "{}", fixture.log());
    drop(first);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn damaged_and_foreign_state_files_do_no_harm() {
    let fixture = Fixture::new("damaged");
    let running = fixture.config.join("running");
    std::fs::create_dir_all(&running).unwrap();
    std::fs::write(running.join("1-1-1.run"), vec![0xff; 100_000]).unwrap();
    std::fs::write(running.join("1-1-1.panic"), "=== error \u{0}\u{1b}").unwrap();
    std::fs::write(running.join("someone.txt"), "mine").unwrap();
    std::fs::write(running.join("2-2-2.panic"), "orphan").unwrap();
    fixture.start_and_quit();
    assert_eq!(fixture.markers(), [running.join("someone.txt")]);
    assert_eq!(fixture.said(), 0, "{}", fixture.log());
    assert!(Path::new(&running).is_dir());
}
