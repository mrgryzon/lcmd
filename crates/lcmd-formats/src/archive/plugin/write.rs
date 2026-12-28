//! `archive.write`: the changes go to the plugin, one in a line of the input
//! stream, and it writes a new file.

use std::io;
use std::path::Path;
use std::time::Duration;

use lcmd_plugin_host::protocol::archive_write::{Ability, WRITE, WriteParams, Writing};
use lcmd_plugin_host::{Call, Event, PluginError};

use super::super::rewritable::{ArchiveRewriter, RewriteJob};
use super::source::Served;
use super::{Plugin, PluginFormat};
use crate::vfs::{ReadSeek, VfsCaps};

/// The lines are sent when they are about this long.
const BATCH: usize = 64 * 1024;
/// How often lcmd looks whether a plugin is done with a request it gave up.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// What the panel offers in archives of a type.
pub(super) fn caps(writing: &Writing) -> VfsCaps {
    let mut caps = VfsCaps::empty();
    if writing.can(Ability::Add) {
        caps |= VfsCaps::WRITE | VfsCaps::CREATE_DIR | VfsCaps::ATOMIC_REPLACE;
    }
    if writing.can(Ability::Delete) {
        caps |= VfsCaps::REMOVE;
    }
    if writing.can(Ability::Rename) {
        caps |= VfsCaps::RENAME | VfsCaps::MOVE;
    }
    caps
}

/// A request that is given up when it is dropped, and then waited for: what it
/// writes is cleaned up afterwards. The host bounds the wait.
struct Settled(Option<Call>);

impl Drop for Settled {
    fn drop(&mut self) {
        if let Some(call) = self.0.take() {
            let left = call.abandon();
            while !left.is_over() {
                std::thread::sleep(CANCEL_POLL);
            }
        }
    }
}

impl ArchiveRewriter for PluginFormat {
    fn writing(&self) -> &Writing {
        &self.0.spec.writing
    }

    fn free_space(&self, folder: &Path) -> Option<u64> {
        self.0.shared.options.free_space.as_ref()?(folder)
    }

    fn rewrite(&self, job: &RewriteJob<'_>) -> io::Result<()> {
        let plugin = &self.0;
        let text = |path: &Path| {
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidFilename))
        };
        let (reader, path): (Box<dyn ReadSeek + Send>, _) = match job.original {
            Some(path) => (Box::new(std::fs::File::open(path)?), Some(text(path)?)),
            // Only for its password.
            None => (Box::new(io::empty()), None),
        };
        let served = Served::new(
            reader,
            job.name.to_owned(),
            path,
            None,
            job.password.cloned(),
        )?;
        let params = WriteParams {
            kind: plugin.spec.name.clone(),
            source: job.original.map(|_| served.source()),
            output: text(job.output)?,
            changes: job.changes.len() as u64,
            size: job.size,
            level: job.level,
            encrypt: job.encrypt,
        };
        let failed = |error: PluginError| served.failure(plugin, error);
        let mut open = Settled(Some(
            plugin
                .open(WRITE, &params, &served, job.cancel)
                .map_err(failed)?,
        ));
        let call = open.0.as_mut().ok_or(io::ErrorKind::Other)?;
        send(plugin, call, job)?.map_err(failed)?;
        while let Some(event) = call.next_event().map_err(failed)? {
            match event {
                Event::Progress(progress) => {
                    if let Some(done) = progress.done {
                        // Whatever the number is, the result is one to show.
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        (job.progress)((done as u64).min(job.size));
                    }
                }
                Event::Partial(_) | Event::Data(_) | Event::DataEnd => {
                    return Err(plugin.broken("more than a result in the answer to archive.write"));
                }
                Event::Done(_) => {}
            }
        }
        // Answered: there is nothing to wait for.
        open.0 = None;
        if job.encrypt && !served.gave_password() {
            return Err(plugin.broken("files were to be encrypted, but no password was asked for"));
        }
        Ok(())
    }
}

/// Sends the changes, unless the plugin answers before it has them all: that is
/// an error, or shows in what it wrote.
fn send(
    plugin: &Plugin,
    call: &mut Call,
    job: &RewriteJob<'_>,
) -> io::Result<Result<(), PluginError>> {
    let mut lines = Vec::new();
    for (number, change) in job.changes.iter().enumerate() {
        serde_json::to_writer(&mut lines, change)
            .map_err(|error| plugin.broken(&error.to_string()))?;
        lines.push(b'\n');
        if lines.len() >= BATCH || number + 1 == job.changes.len() {
            if call.is_answered() {
                return Ok(Ok(()));
            }
            if let Err(error) = call.send(&lines) {
                return Ok(Err(error));
            }
            lines.clear();
        }
    }
    if call.is_answered() {
        return Ok(Ok(()));
    }
    Ok(call.finish_input())
}
