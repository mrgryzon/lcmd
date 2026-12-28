#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod support;

support::vfs_conformance_tests!(lcmd_gio::GioVfs);
