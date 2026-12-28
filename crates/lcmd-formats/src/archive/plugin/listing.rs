//! `archive.list`: the members a plugin names, checked and added to the index.

use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use lcmd_plugin_host::Event;
use lcmd_plugin_host::protocol::archive::{
    LIST, ListParams, MAX_MEMBER_ID, Member as Listed, Members,
};

use super::Plugin;
use super::source::Served;
use crate::VfsError;
use crate::archive::member_names::{display_raw, normalize};
use crate::archive::{IndexBuilder, Member};

/// The most bytes of text (names, ids, comments, …) of one listing.
const MAX_TEXT: usize = 256 * 1024 * 1024;
const MAX_METHOD: usize = 100;
const MAX_COMMENT: usize = 32 * 1024;

pub(super) enum Error {
    /// Of the index: a limit, or cancelled.
    Index(VfsError),
    /// Of the plugin.
    Plugin(io::Error),
}

impl From<VfsError> for Error {
    fn from(error: VfsError) -> Self {
        Self::Index(error)
    }
}

/// Lists the archive, or the deferred folder `folder`, into `builder`. Returns the
/// ids of the deferred folders found, by key.
pub(super) fn list(
    plugin: &Plugin,
    served: &Arc<Served>,
    folder: Option<&str>,
    builder: &mut IndexBuilder<'_>,
) -> Result<Vec<String>, Error> {
    let params = ListParams {
        kind: plugin.spec.name.clone(),
        source: served.source(),
        folder: folder.map(str::to_owned),
    };
    let failed = |error| Error::Plugin(served.failure(plugin, error));
    let broken = |reason: &str| Error::Plugin(plugin.broken(reason));
    let cancel = builder.cancel().clone();
    let mut call = plugin
        .open(LIST, &params, served, &cancel)
        .map_err(failed)?;
    let mut lister = Lister {
        prefix: prefix(builder),
        ids: HashSet::new(),
        folders: Vec::new(),
        text: 0,
        order: 0,
    };
    // Members seen: also those the index skips or merges. An empty message
    // counts too, or a plugin could send them for ever.
    let mut seen = 0_usize;
    while let Some(event) = call.next_event().map_err(failed)? {
        match event {
            Event::Partial(value) => {
                let members: Members = serde_json::from_value(value)
                    .map_err(|error| broken(&format!("a list of members: {error}")))?;
                seen = seen.saturating_add(members.members.len().max(1));
                if seen > builder.config().max_entries {
                    return Err(builder
                        .invalid(crate::n_!("archive tree limit exceeded"))
                        .into());
                }
                for member in members.members {
                    lister.add(plugin, member, builder)?;
                }
            }
            Event::Data(_) | Event::DataEnd => {
                return Err(broken("data in the answer to archive.list"));
            }
            Event::Progress(_) | Event::Done(_) => {}
        }
    }
    Ok(lister.folders)
}

/// The path of the folder a subtree builder fills, as the start of raw names.
fn prefix(builder: &IndexBuilder<'_>) -> Vec<u8> {
    let path = builder.prefix();
    if path.as_os_str().is_empty() {
        return Vec::new();
    }
    let mut prefix = path_bytes(path);
    prefix.push(b'/');
    prefix
}

fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    path.to_string_lossy().replace('\\', "/").into_bytes()
}

struct Lister {
    prefix: Vec<u8>,
    ids: HashSet<Arc<[u8]>>,
    folders: Vec<String>,
    text: usize,
    /// The number of the next file.
    order: u64,
}

impl Lister {
    fn add(
        &mut self,
        plugin: &Plugin,
        listed: Listed,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), Error> {
        let broken = |reason: &str| Error::Plugin(plugin.broken(reason));
        for text in [
            &listed.name,
            &listed.name_base64,
            &listed.id,
            &listed.link,
            &listed.method,
            &listed.comment,
        ] {
            self.text = self
                .text
                .saturating_add(text.as_ref().map_or(0, String::len));
        }
        if self.text > MAX_TEXT {
            return Err(builder
                .invalid(crate::n_!("archive tree limit exceeded"))
                .into());
        }
        let name = match (listed.name, listed.name_base64) {
            (Some(name), None) => name.into_bytes(),
            (None, Some(name)) => BASE64
                .decode(name)
                .map_err(|_| broken("a name that is not Base64"))?,
            _ => return Err(broken("a member needs either \"name\" or \"name_base64\"")),
        };
        let id = listed.id;
        if id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > MAX_MEMBER_ID)
        {
            return Err(broken("the id of a member is empty or too long"));
        }
        let is_link = listed.link.is_some();
        if (is_link && listed.folder) || (listed.deferred && !listed.folder) {
            return Err(broken("a member is two things at once"));
        }
        let mut member = if listed.folder {
            Member {
                // For the changes of the archive.
                raw_name: id.as_deref().map(|id| Arc::from(id.as_bytes())),
                ..Member::directory()
            }
        } else if let Some(target) = &listed.link {
            Member {
                raw_name: id.as_deref().map(|id| Arc::from(id.as_bytes())),
                link_target: Some(builder.link_target(target.as_bytes())),
                ..Member::file(0)
            }
        } else {
            let size = listed.size.ok_or_else(|| broken("a file without a size"))?;
            let id = id.as_ref().ok_or_else(|| broken("a file without an id"))?;
            let raw_name = self.unique(id).ok_or_else(|| broken("an id used twice"))?;
            self.order += 1;
            Member {
                raw_name: Some(raw_name),
                // Where it comes in a pass over the archive.
                offset: self.order,
                crc32: listed.crc32,
                stored_size: listed.packed,
                ..Member::file(size)
            }
        };
        let kind = if listed.folder {
            0o040_000
        } else if is_link {
            0o120_000
        } else {
            0o100_000
        };
        member.mode = listed.mode.map(|mode| mode & 0o7777 | kind);
        member.attributes = listed.attributes.map(|bits| bits & 0x27);
        member.encrypted = listed.encrypted;
        member.modified = listed.modified.and_then(time);
        member.created = listed.created.and_then(time);
        member.accessed = listed.accessed.and_then(time);
        member.method = listed
            .method
            .map(|text| builder.intern(cut(&text, MAX_METHOD)));
        member.comment = listed
            .comment
            .map(|text| Arc::from(cut(&text, MAX_COMMENT)));

        let name = if self.prefix.is_empty() {
            name
        } else {
            self.inside(name, &mut member)
        };
        if listed.deferred {
            if plugin.spec.ordered {
                return Err(broken("a deferred folder in an ordered type"));
            }
            let id = id.ok_or_else(|| broken("a deferred folder without an id"))?;
            self.unique(&id).ok_or_else(|| broken("an id used twice"))?;
            // `add_deferred` refuses the root: a bug of a format, else.
            if normalize(&name, cfg!(windows)).is_ok_and(|name| name.path.as_os_str().is_empty()) {
                return Err(broken("a deferred folder without a name"));
            }
            let key = self.folders.len() as u64;
            self.folders.push(id);
            builder.add_deferred(&name, member, key)?;
        } else {
            let size = builder.archive_size();
            builder.add(&name, member, size)?;
        }
        Ok(())
    }

    fn unique(&mut self, id: &str) -> Option<Arc<[u8]>> {
        let id: Arc<[u8]> = Arc::from(id.as_bytes());
        self.ids.insert(Arc::clone(&id)).then_some(id)
    }

    /// The whole raw name of a member of the deferred folder being listed. A
    /// name that would leave the folder is made safe before it is joined to the
    /// folder's path, so that it stays inside.
    fn inside(&self, name: Vec<u8>, member: &mut Member) -> Vec<u8> {
        let inner = match normalize(&name, cfg!(windows)) {
            Ok(safe) if safe.changed => {
                member.stored_name = Some(Arc::from(display_raw(&name)));
                path_bytes(&safe.path)
            }
            // Refused by the index, which reports it.
            _ => name,
        };
        let mut whole = self.prefix.clone();
        whole.extend(inner);
        whole
    }
}

/// `text`, cut to at most `limit` bytes.
fn cut(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

/// Seconds since 1970; `None` for what is no time.
fn time(seconds: f64) -> Option<SystemTime> {
    let distance = Duration::try_from_secs_f64(seconds.abs()).ok()?;
    if seconds < 0.0 {
        SystemTime::UNIX_EPOCH.checked_sub(distance)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_outside_the_range_are_none() {
        let epoch = SystemTime::UNIX_EPOCH;
        assert_eq!(time(1.5), Some(epoch + Duration::from_millis(1500)));
        assert_eq!(time(-1.0), Some(epoch - Duration::from_secs(1)));
        for bad in [f64::NAN, f64::INFINITY, f64::MAX, -f64::MAX] {
            assert_eq!(time(bad), None);
        }
    }

    #[test]
    fn long_texts_are_cut_between_characters() {
        assert_eq!(cut("żż", 3), "ż");
        assert_eq!(cut("ab", 3), "ab");
    }
}
