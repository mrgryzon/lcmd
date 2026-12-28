//! The shared VFS conformance suite against `HelperVfs` talking to the helper's
//! request loop in a thread of this process (the spawned `lcmd-helper` program
//! runs the same suite in `crates/lcmd-helper/tests`).

#[path = "support/vfs_conformance.rs"]
mod support;

use std::sync::Arc;

use lcmd_core::elevate::helper::{HelperConnection, HelperVfs, serve};

fn in_process() -> (Box<dyn lcmd_core::Vfs>, Box<dyn support::Root>) {
    let (server_in, client_out) = std::io::pipe().unwrap();
    let (client_in, server_out) = std::io::pipe().unwrap();
    std::thread::spawn(move || serve(server_in, server_out));
    let connection = HelperConnection::connect(client_in, client_out).unwrap();
    (
        Box::new(HelperVfs::new(Arc::new(connection))),
        Box::new(support::TestDir::new()),
    )
}

support::vfs_conformance_tests!(make: in_process);
