//! The `lcmd-helper` program, started as a child process with the user's own
//! rights: the shared VFS conformance suite through it, and what happens when it
//! is killed.

#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;

use lcmd_core::elevate::helper::{HelperConnection, HelperVfs, spawn_helper};
use lcmd_core::{CancelToken, Location, Vfs};

fn helper_program() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_lcmd-helper"))
}

fn connect() -> HelperConnection {
    spawn_helper(helper_program(), &[] as &[&str]).unwrap()
}

fn spawned() -> (Box<dyn Vfs>, Box<dyn support::Root>) {
    (
        Box::new(HelperVfs::new(Arc::new(connect()))),
        Box::new(support::TestDir::new()),
    )
}

support::vfs_conformance_tests!(make: spawned);

#[test]
fn copies_run_in_the_helper_process() {
    let vfs = HelperVfs::new(Arc::new(connect()));
    let root = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..2_000_000u32)
        .map(|value| value.to_le_bytes()[0])
        .collect();
    std::fs::write(root.path().join("a"), &data).unwrap();
    let source = Location::local(root.path().join("a"));
    let target = Location::local(root.path().join("b"));
    vfs.copy_file(&source, &target, &CancelToken::default())
        .unwrap();
    assert_eq!(std::fs::read(root.path().join("b")).unwrap(), data);
    assert!(
        vfs.info(&Location::local(root.path()))
            .allows(lcmd_core::VfsCaps::SERVER_SIDE_COPY)
    );
}

#[test]
fn arguments_are_refused() {
    let status = std::process::Command::new(helper_program())
        .arg("--anything")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn a_killed_helper_gives_an_error_instead_of_a_hang() {
    use lcmd_core::VfsError;
    use lcmd_core::elevate::helper::HelperError;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut child = Command::new(helper_program())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let connection =
        HelperConnection::connect(child.stdout.take().unwrap(), child.stdin.take().unwrap())
            .unwrap();
    let vfs = HelperVfs::new(Arc::new(connection));
    let root = tempfile::tempdir().unwrap();
    assert!(vfs.stat(&Location::local(root.path())).is_ok());

    // Only the process this test started.
    child.kill().unwrap();
    child.wait().unwrap();
    let started = Instant::now();
    let error = vfs.stat(&Location::local(root.path())).unwrap_err();
    assert!(
        matches!(error, VfsError::Helper(HelperError::Exited)),
        "{error:?} (helper {pid})"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!vfs.connection().is_alive());
}

#[test]
fn dropping_the_connection_ends_the_helper() {
    let connection = connect();
    assert!(connection.is_alive());
    drop(connection);
    // Nothing to assert on the process (the connection reaps it); a second
    // helper starts as usual.
    assert!(connect().is_alive());
}
