//! Waiting for other processes, which may never end by themselves.

use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

pub const POLL: Duration = Duration::from_millis(20);

/// The status of `child` when it ends within `limit`.
pub fn wait(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let begin = Instant::now();
    loop {
        match child.try_wait() {
            Ok(None) if begin.elapsed() < limit => thread::sleep(POLL),
            Ok(status) => return status,
            Err(_) => return None,
        }
    }
}

/// Ends `child` now.
pub fn end(child: &mut Child) {
    // Fails when it has ended.
    let _ = child.kill();
    let _ = child.wait();
}
