//! `--no-native-input` with `GTK_IM_MODULE` set: the running binary leaves the
//! variable out (GTK would prefer it to the setting lcmd changes).

#![cfg(unix)]

use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// The log of a self-test run with `args` and `environment`.
fn log_of(args: &[&str], environment: &[(&str, &str)]) -> String {
    // Its own folder for each run, removed afterwards.
    static RUN: AtomicU32 = AtomicU32::new(0);
    let directory = std::env::temp_dir().join(format!(
        "lcmd-input-method-{}-{}",
        std::process::id(),
        RUN.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let mut command = Command::new(env!("CARGO_BIN_EXE_lcmd"));
    command
        .args(["--self-test", "--diagnostics", "--config-dir"])
        .arg(&directory)
        .args(args)
        .env("GTK_IM_MODULE", "lcmd-test-module")
        .env_remove("LCMD_NATIVE_INPUT")
        .envs(environment.iter().copied());
    let output = command.output().expect("run lcmd");
    assert!(
        output.status.success(),
        "lcmd failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let logs = lcmd_core::diagnostics::default_log_dir(Some(&directory)).expect("log folder");
    let log = std::fs::read_dir(logs)
        .expect("read the log folder")
        .map(|entry| std::fs::read_to_string(entry.expect("entry").path()).expect("read a log"))
        .collect();
    let _ = std::fs::remove_dir_all(&directory);
    log
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn turning_native_input_off_leaves_gtk_im_module_out() {
    for (args, environment, reason) in [
        (&["--no-native-input"][..], &[][..], "--no-native-input"),
        (
            &[][..],
            &[("LCMD_NATIVE_INPUT", "0")][..],
            "LCMD_NATIVE_INPUT",
        ),
    ] {
        let log = log_of(args, environment);
        let header = format!(
            "input method: module gtk-im-context-simple, system input method off \
             ({reason}, GTK_IM_MODULE=lcmd-test-module left out)"
        );
        assert!(log.contains(&header), "no {header:?} in:\n{log}");
    }
    let log = log_of(&[], &[]);
    assert!(log.contains("system input method on"), "{log}");
}
