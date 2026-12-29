//! The time limit of the waits in the tests. The library's tests and the
//! integration tests include this file by path.

use std::time::Duration;

/// How long a test waits for something that must come, before it fails. Waits of
/// a few seconds can run out on a busy computer or disk. A wait ends as soon as
/// what it waits for is there, so passing tests take no longer. Well below the
/// 300 seconds that the test scripts give one GUI test.
///
/// Not for waits that are meant to run out, pauses, or limits that are what a
/// test checks ("stays responsive").
pub(crate) const PATIENCE: Duration = Duration::from_secs(PATIENCE_SECS);

/// [`PATIENCE`] for the helpers that count in seconds.
pub(crate) const PATIENCE_SECS: u64 = 60;
