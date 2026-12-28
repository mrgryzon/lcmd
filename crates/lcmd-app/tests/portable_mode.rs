//! Portable mode with the real program: a copy of the binary with a
//! `lcmd-data` folder beside it keeps everything there and writes nothing to
//! the user's XDG folders; the same copy without the folder does.
//!
//! The copy runs `--self-test` headless (the test script provides the display
//! and a private D-Bus session).

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn unique_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lcmd-portable-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Paths below `root` whose name says lcmd wrote them (`lcmd…`, the
/// thumbnail cache), relative to `root`.
fn lcmd_files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains("lcmd") || name == "thumbnails" {
                found.push(
                    entry
                        .path()
                        .strip_prefix(root)
                        .unwrap()
                        .display()
                        .to_string(),
                );
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(entry.path());
            }
        }
    }
    found
}

/// Runs a copy of `lcmd` placed in `program` with fresh XDG folders below
/// `home`; returns the output on success.
fn run_copy(program: &Path, home: &Path) -> String {
    let copy = program.join("lcmd");
    std::fs::copy(env!("CARGO_BIN_EXE_lcmd"), &copy).unwrap();
    let mut command = Command::new(&copy);
    command
        .arg("--self-test")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env_remove("LCMD_CONFIG_DIR")
        .env_remove("APPIMAGE")
        .env_remove("FLATPAK_ID");
    // Another test thread may be forking while this copy is still open for
    // writing; the child then holds the descriptor until it execs and the
    // kernel refuses to run the file ("text file busy"). Retry briefly.
    let mut attempts = 0;
    let output = loop {
        match command.output() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 50 =>
            {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            result => break result.unwrap(),
        }
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "self-test failed:\n{text}");
    text
}

#[test]
fn a_copy_with_the_marker_writes_only_beside_itself() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("Skipping: no display; run with xvfb-run");
        return;
    }
    let root = unique_dir("on");
    let program = root.join("program");
    let home = root.join("home");
    for folder in ["config", "cache", "data", "state"] {
        std::fs::create_dir_all(home.join(folder)).unwrap();
    }
    std::fs::create_dir_all(program.join("lcmd-data")).unwrap();
    run_copy(&program, &home);
    assert_eq!(
        lcmd_files(&home),
        Vec::<String>::new(),
        "lcmd wrote into the user's folders"
    );
    let data = program.join("lcmd-data");
    assert!(
        data.join("settings.toml").is_file(),
        "the settings are in the data folder: {:?}",
        std::fs::read_dir(&data)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_same_copy_without_the_marker_uses_the_user_folders() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("Skipping: no display; run with xvfb-run");
        return;
    }
    let root = unique_dir("off");
    let program = root.join("program");
    let home = root.join("home");
    std::fs::create_dir_all(&program).unwrap();
    std::fs::create_dir_all(home.join("config")).unwrap();
    run_copy(&program, &home);
    assert!(
        home.join("config/lcmd/settings.toml").is_file(),
        "control: without the marker the settings go to XDG_CONFIG_HOME"
    );
    assert!(!program.join("lcmd-data").exists());
    let _ = std::fs::remove_dir_all(&root);
}
