//! The quick tour at the first start of the running program: a new user's
//! plain start shows it and notes that at once, so that it does not come back
//! even when the program is killed; a start with a folder to open, or with
//! settings of an earlier use, does not.

#![cfg(unix)]

#[path = "../src/tests/patience.rs"]
mod patience;

use patience::PATIENCE;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// A started lcmd, stopped (killed) when dropped.
struct Lcmd(Child);

impl Lcmd {
    fn start(config: &Path, args: &[&Path]) -> Self {
        Self(
            Command::new(env!("CARGO_BIN_EXE_lcmd"))
                .arg("--config-dir")
                .arg(config)
                .args(args)
                .spawn()
                .expect("run lcmd"),
        )
    }
}

impl Drop for Lcmd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn shown(config: &Path) -> bool {
    std::fs::read_to_string(config.join("state.toml"))
        .is_ok_and(|state| state.contains("tour_shown = true"))
}

fn folder(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("lcmd-tour-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temp dir");
    directory
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Lets a started program get past its first listing and what follows it.
fn settle(config: &Path) {
    wait_for("the program to start", || {
        config.join("state.toml").exists()
    });
    std::thread::sleep(Duration::from_secs(4));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_new_users_plain_start_shows_the_tour_once() {
    let new_user = folder("new");
    {
        let _lcmd = Lcmd::start(&new_user, &[]);
        wait_for("the tour", || shown(&new_user));
    }
    // Killed during the tour: the next start is no first one.
    {
        let _lcmd = Lcmd::start(&new_user, &[]);
        settle(&new_user);
        assert!(shown(&new_user));
    }

    let with_path = folder("path");
    let config = with_path.join("config");
    {
        let _lcmd = Lcmd::start(&config, &[&with_path]);
        settle(&config);
        assert!(!shown(&config), "a start with a folder to open");
    }
    // Nor after it: that was the first use.
    {
        let _lcmd = Lcmd::start(&config, &[]);
        settle(&config);
        assert!(!shown(&config), "settings of an earlier use");
    }
    let _ = std::fs::remove_dir_all(new_user);
    let _ = std::fs::remove_dir_all(with_path);
}
