#[path = "support/vfs_conformance.rs"]
mod support;

support::vfs_conformance_tests!(lcmd_core::LocalVfs);
