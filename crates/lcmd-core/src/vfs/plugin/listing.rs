//! Folders of a plugin: what it lists, checked, as [`Entry`]s.

use std::collections::HashSet;
use std::ffi::OsString;
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use lcmd_plugin_host::Event;
use lcmd_plugin_host::protocol::filesystem::{
    self as protocol, Entries, LIST, ListReply, STAT, abilities, is_valid_entry_name,
};

use super::place::encode;
use super::request::Target;
use crate::property::{Properties, win_attr};
use crate::vfs::CancelToken;
use crate::{Attrs, Entry, EntryKind, Location, VfsError};

/// The most entries of a folder. An empty message counts as one, or a plugin
/// could send them for ever.
pub(super) const MAX_ENTRIES: usize = 1_000_000;
/// The most bytes of all names and link targets of a folder.
const MAX_TEXT: usize = 256 * 1024 * 1024;
/// Read-only, hidden, system, archive.
const ATTRIBUTES: u32 = 0x27;

/// Lists a folder; `sink` gets the entries as they come.
pub(super) fn list(
    target: &Target,
    cancel: &CancelToken,
    sink: &mut dyn FnMut(Vec<Entry>),
) -> Result<(), VfsError> {
    let mut show = |batch: Vec<Entry>| {
        cancel.add_progress(batch.len() as u64);
        sink(batch);
    };
    if !target.takes_turns() {
        return receive(target, cancel, &mut show);
    }
    // `sink` may list a folder in this one (scans do), which has to wait until this
    // request is over. So it must end without `sink`: another thread receives it. How
    // much can pile up is limited there.
    std::thread::scope(|scope| {
        let (sender, batches) = mpsc::channel();
        let receiver = std::thread::Builder::new()
            .name("lcmd-plugin-list".to_owned())
            .spawn_scoped(scope, move || {
                receive(target, cancel, &mut |batch| {
                    // Nobody listens after a cancel, which this thread sees as well.
                    let _ = sender.send(batch);
                })
            })
            .map_err(|error| target.io(error))?;
        for batch in batches {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            show(batch);
        }
        receiver
            .join()
            .unwrap_or_else(|_| Err(target.io(std::io::Error::other("a listing thread failed"))))
    })
}

/// Sends the request and checks what comes.
fn receive(
    target: &Target,
    cancel: &CancelToken,
    sink: &mut dyn FnMut(Vec<Entry>),
) -> Result<(), VfsError> {
    let mut request = target.open(LIST, &target.path_params(), cancel)?;
    let mut folder = target.place.to_uri();
    if !target.is_root() {
        folder.push('/');
    }
    let mut names = HashSet::new();
    let (mut seen, mut text) = (0_usize, 0_usize);
    while let Some(event) = request.next_event()? {
        match event {
            Event::Partial(value) => {
                let found: Entries = target.parse(LIST, value)?;
                seen = seen.saturating_add(found.entries.len().max(1));
                let mut batch = Vec::with_capacity(found.entries.len());
                for listed in found.entries {
                    text = text
                        .saturating_add(listed.name.len())
                        .saturating_add(listed.link.as_ref().map_or(0, String::len));
                    if !is_valid_entry_name(&listed.name) {
                        return Err(target.broken("an entry with a name that is not allowed"));
                    }
                    if !names.insert(listed.name.clone()) {
                        continue;
                    }
                    let mut uri = folder.clone();
                    encode(&listed.name, &mut uri);
                    batch.push(entry(listed, Location::Remote { uri }));
                }
                if seen > MAX_ENTRIES || text > MAX_TEXT {
                    return Err(target.broken("a folder with too many entries"));
                }
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                if !batch.is_empty() {
                    sink(batch);
                }
            }
            Event::Data(_) | Event::DataEnd => {
                return Err(target.broken("data in the answer to filesystem.list"));
            }
            Event::Progress(_) => {}
            Event::Done(value) => {
                let reply: Option<ListReply> = target.parse(LIST, value)?;
                let can = reply.and_then(|reply| reply.can);
                target
                    .shared
                    .set_limit(&target.place, can.map(|words| abilities(&words)));
            }
        }
    }
    Ok(())
}

/// Asks about one entry, which is not the root.
pub(super) fn stat(target: &Target, cancel: &CancelToken) -> Result<protocol::Entry, VfsError> {
    let result = target.call(STAT, &target.path_params(), cancel)?;
    let mut found: protocol::Entry = target.parse(STAT, result)?;
    found.name = target.place.path.last().cloned().unwrap_or_default();
    Ok(found)
}

/// The root, about which no plugin is asked.
pub(super) fn root(location: &Location) -> Entry {
    let mut root = entry(protocol::Entry::folder("/"), location.clone());
    root.name = OsString::from("/");
    root
}

pub(super) fn entry(listed: protocol::Entry, location: Location) -> Entry {
    let flags = listed.attributes.unwrap_or(0) & ATTRIBUTES;
    let kind = match listed.link {
        Some(target) => EntryKind::Symlink {
            target: target.into(),
            broken: listed.broken,
            to_dir: listed.folder && !listed.broken,
        },
        None if listed.folder => EntryKind::Dir,
        None => EntryKind::File,
    };
    Entry {
        size: listed.size.filter(|_| !listed.folder),
        modified: listed.modified.and_then(time),
        created: listed.created.and_then(time),
        attrs: Attrs {
            unix_mode: listed.mode.map(|mode| mode & 0o7777),
            readonly: flags & win_attr::READONLY != 0,
            hidden: listed.name.starts_with('.') || flags & win_attr::HIDDEN != 0,
            windows_flags: flags,
            ..Attrs::default()
        },
        name: listed.name.into(),
        location,
        kind,
        content_type: None,
        extra: Properties::default(),
    }
}

/// Seconds since 1970 of a plugin; `None` for what is no time.
fn time(seconds: f64) -> Option<SystemTime> {
    let distance = Duration::try_from_secs_f64(seconds.abs()).ok()?;
    if seconds < 0.0 {
        SystemTime::UNIX_EPOCH.checked_sub(distance)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(distance)
    }
}

/// [`time`] the other way.
pub(super) fn seconds(time: SystemTime) -> f64 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => after.as_secs_f64(),
        Err(before) => -before.duration().as_secs_f64(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_need_not_be_sensible() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300] {
            assert_eq!(time(bad), None, "{bad}");
        }
        for good in [0.0, 1_766_570_400.5, -86_400.0] {
            assert!((seconds(time(good).unwrap()) - good).abs() < 1e-6);
        }
    }
}
