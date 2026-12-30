//! `tools/test-windows.ps1`, asked to list the GUI tests of each part
//! (`-Part K/N -List`) of made-up test programs: the parts are the whole list
//! together and share nothing. Needs PowerShell; on other systems than Windows
//! that is `pwsh`, and without it the test is skipped.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, process};

const SHELL: &str = if cfg!(windows) { "powershell" } else { "pwsh" };

/// A folder that is removed at the end.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A program that answers `--ignored --list --format terse` as a test program
/// with these tests would.
fn program(folder: &Path, name: &str, tests: &[&str], status: u8) -> String {
    let lines: Vec<String> = tests
        .iter()
        .map(|test| format!("echo {test}: test"))
        .collect();
    let (file, text) = if cfg!(windows) {
        let text = format!("@echo off\r\n{}\r\nexit {status}\r\n", lines.join("\r\n"));
        (folder.join(format!("{name}.cmd")), text)
    } else {
        let text = format!("#!/bin/sh\n{}\nexit {status}\n", lines.join("\n"));
        (folder.join(name), text)
    };
    fs::write(&file, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!("{}|{}", folder.display(), file.display())
}

/// The names the script lists, or what it says when it fails.
fn list(programs: &Path, arguments: &[&str]) -> Result<Vec<String>, String> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test-windows.ps1");
    let output = Command::new(SHELL)
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .args(["-NoBuild", "-List", "-TestList"])
        .arg(programs)
        .args(arguments)
        // Windows PowerShell started by PowerShell 7 finds the wrong modules.
        .env_remove("PSModulePath")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    if !output.status.success() {
        // PowerShell wraps its errors at the width of a console that is not
        // there, in the middle of words too.
        return Err(String::from_utf8_lossy(&output.stderr)
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '|')
            .collect());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty() && !line.starts_with(">>"))
        .map(str::to_owned)
        .collect())
}

#[test]
fn the_parts_of_the_windows_gui_tests_are_the_whole_list() {
    if Command::new(SHELL)
        .args(["-NoProfile", "-Command", "exit 0"])
        .output()
        .is_err()
    {
        println!("SKIPPED: PowerShell ({SHELL}) is not installed");
        return;
    }
    let folder = Temporary(env::temp_dir().join(format!("lcmd-test-parts-{}", process::id())));
    let folder = &folder.0;
    fs::create_dir_all(folder).unwrap();
    let programs = folder.join("programs.txt");
    let first = program(folder, "first", &["window::b", "window::a", "tools::a"], 0);
    let second = program(folder, "second", &["window::C", "a_test", "window::a_2"], 0);
    let third = program(folder, "third", &["window::a10"], 0);
    fs::write(&programs, format!("{first}\n{second}\n{third}\n")).unwrap();

    // By code points, whatever the language of the computer.
    let all = [
        "a_test",
        "tools::a",
        "window::C",
        "window::a",
        "window::a10",
        "window::a_2",
        "window::b",
    ];
    assert_eq!(list(&programs, &["-Ignored"]).unwrap(), all);
    for count in 1..=all.len() {
        for part in 1..=count {
            let expected: Vec<&str> = all.iter().skip(part - 1).step_by(count).copied().collect();
            let argument = format!("{part}/{count}");
            assert_eq!(
                list(&programs, &["-Ignored", "-Part", &argument]).unwrap(),
                expected,
                "part {argument}"
            );
        }
    }
    assert_eq!(
        list(
            &programs,
            &["-Ignored", "-Filter", "window::", "-Part", "2/2"]
        )
        .unwrap(),
        ["window::a", "window::a_2"]
    );

    for wrong in ["0/2", "3/2", "2", "1/0", "a/b", "1/2/3"] {
        let error = list(&programs, &["-Ignored", "-Part", wrong]).unwrap_err();
        assert!(error.contains("-Part"), "{wrong:?}: {error}");
    }
    let error = list(&programs, &["-Ignored", "-Part", "8/8"]).unwrap_err();
    assert!(error.contains("isempty"), "{error}");
    let error = list(&programs, &["-Part", "1/2"]).unwrap_err();
    assert!(error.contains("-Ignored"), "{error}");

    // A program that cannot list its tests is not one without tests.
    let broken = program(folder, "broken", &[], 3);
    fs::write(&programs, format!("{first}\n{broken}\n")).unwrap();
    let error = list(&programs, &["-Ignored"]).unwrap_err();
    assert!(error.contains("cannotlist"), "{error}");
}
