//! Fixtures stored compressed in `tests/fixtures/` (see
//! `tests/fixtures/vdisk/README.md`), decompressed in memory for the tests.
#![allow(dead_code)]

use std::io::Read;
use std::path::{Path, PathBuf};

/// Most bytes a fixture may decompress to.
pub const MAX_FIXTURE_BYTES: u64 = 64 << 20;

/// The path of the stored fixture `name` in `tests/fixtures/<group>/`.
///
/// The fixtures belong to `lcmd-formats`: its own tests find them in its crate
/// directory, tests of the crates that include this file (`lcmd-core`,
/// `lcmd-app`) next to it.
pub fn path(group: &str, name: &str) -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let own = manifest.join("tests/fixtures");
    let fixtures = if own.is_dir() {
        own
    } else {
        manifest.join("../lcmd-formats/tests/fixtures")
    };
    fixtures.join(group).join(name)
}

/// The zstd-compressed fixture `name` (without `.zst`) of
/// `tests/fixtures/<group>/`, decompressed.
pub fn decompressed(group: &str, name: &str) -> Vec<u8> {
    let path = path(group, &format!("{name}.zst"));
    let file = std::fs::File::open(&path)
        .unwrap_or_else(|error| panic!("fixture {}: {error}", path.display()));
    let mut bytes = Vec::new();
    zstd::stream::read::Decoder::new(file)
        .and_then(|decoder| decoder.take(MAX_FIXTURE_BYTES + 1).read_to_end(&mut bytes))
        .unwrap_or_else(|error| panic!("fixture {}: {error}", path.display()));
    assert!(
        bytes.len() as u64 <= MAX_FIXTURE_BYTES,
        "fixture {} is too large",
        path.display()
    );
    bytes
}

/// The disk image fixture `name` (without `.zst`) of `tests/fixtures/vdisk/`.
pub fn vdisk(name: &str) -> Vec<u8> {
    decompressed("vdisk", name)
}
