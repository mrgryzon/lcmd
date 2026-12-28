//! The links of an archive an unpack does not make, as they lead outside the
//! destination or nowhere usable: [`link_target`] decides it for every format,
//! [`LinksLeftOut`] collects them for the end of the job.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::Location;
use crate::fileops::left_out_links::{MAX_LISTED_LINKS, leads_outside, target_unusable};
use crate::jobs::{JobError, LeftOutLinks};
use crate::location::ArchivePath;
use crate::vfs::archive::MAX_LINK_TARGET_BYTES;

use super::extract::{symlink_target_safe, written_target};

/// The target of the symbolic link `member`, stored as `bytes`, when the link
/// can be made; else why it is left out. A target that is no text, is empty or
/// is longer than any system's paths leads nowhere.
pub(super) fn link_target(member: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    // The longest path of Linux, with the zero at its end.
    if bytes.is_empty() || bytes.len() >= MAX_LINK_TARGET_BYTES || bytes.contains(&0) {
        return Err(target_unusable());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| target_unusable())?;
    let target = PathBuf::from(text);
    if symlink_target_safe(member, &target) && symlink_target_safe(member, &written_target(&target))
    {
        Ok(target)
    } else {
        Err(leads_outside(text))
    }
}

/// Whether the member name `target` a hard link names is no place in the
/// archive: absolute, or climbing out.
pub(super) fn leaves_archive(target: &[u8]) -> bool {
    // A name in an archive starts at its root, as a link stored there would.
    let target = String::from_utf8_lossy(target);
    !symlink_target_safe(Path::new("link"), Path::new(&*target))
}

/// A link reported in [`LinksLeftOut`], to take the report back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket(u64);

/// The links left out so far, by their place in the archive. Only the first
/// ones are kept, the others are counted.
#[derive(Debug, Default)]
pub(super) struct LinksLeftOut {
    kept: BTreeMap<u64, (PathBuf, String)>,
    next: u64,
    count: u64,
}

impl LinksLeftOut {
    pub(super) fn add(&mut self, member: &Path, reason: String) -> Ticket {
        let ticket = self.next;
        self.next += 1;
        self.count += 1;
        if self.kept.len() < MAX_LISTED_LINKS {
            self.kept.insert(ticket, (member.to_path_buf(), reason));
        }
        Ticket(ticket)
    }

    /// Adds what an earlier step of the same unpack left out.
    pub(super) fn append(&mut self, other: Self) {
        for (member, reason) in other.kept.into_values() {
            if self.kept.len() < MAX_LISTED_LINKS {
                self.kept.insert(self.next, (member, reason));
            }
            self.next += 1;
        }
        self.count += other.count;
    }

    pub(super) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Forgets a link: a later copy of the member replaces it.
    pub(super) fn retract(&mut self, ticket: Ticket) {
        self.kept.remove(&ticket.0);
        self.count = self.count.saturating_sub(1);
    }

    /// The report for the archive at `archive`.
    pub(super) fn finish(self, archive: &Path) -> LeftOutLinks {
        let listed = self
            .kept
            .into_values()
            .map(|(member, message)| JobError {
                location: Location::Archive {
                    container: Box::new(Location::local(archive)),
                    inner: ArchivePath(member),
                },
                message: message.into(),
            })
            .collect();
        LeftOutLinks::new(listed, self.count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_usable_targets_inside_are_taken() {
        let member = Path::new("a/link");
        for target in ["file", "../b/file", "./x", "b/c"] {
            assert_eq!(
                link_target(member, target.as_bytes()),
                Ok(PathBuf::from(target))
            );
        }
        for target in ["/etc/passwd", "../../x", "b/../../x", "\\x", "C:\\x", "c:x"] {
            assert_eq!(
                link_target(member, target.as_bytes()),
                Err(leads_outside(target))
            );
        }
        let long = vec![b'a'; MAX_LINK_TARGET_BYTES];
        for target in [&b""[..], b"a\0b", b"\xff", &long] {
            assert_eq!(link_target(member, target), Err(target_unusable()));
        }
        assert!(link_target(member, &long[1..]).is_ok());
    }

    #[test]
    fn a_million_links_keep_a_thousand() {
        let mut links = LinksLeftOut::default();
        let first = links.add(Path::new("first"), "no".to_owned());
        let mut last = first;
        for _ in 1..1_000_000 {
            last = links.add(Path::new("x"), "no".to_owned());
        }
        links.retract(last);
        links.retract(first);
        assert_eq!(links.kept.len(), MAX_LISTED_LINKS - 1);
        let report = links.finish(Path::new("/a.tar"));
        assert_eq!(report.count(), 999_998);
        assert_eq!(report.listed().len(), MAX_LISTED_LINKS - 1);
        assert_eq!(report.listed()[0].location.to_string(), "/a.tar!x");
    }
}
