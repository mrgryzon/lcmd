//! The unsafe links of archives that a job left out: links that lead outside
//! the archive or the destination folder. They are never made, everything else
//! is, and the job reports them at its end instead of asking about each one.
//!
//! An archive can hold a million of them, so only the first
//! [`MAX_LISTED_LINKS`] are kept with their target; the others are counted.
use crate::Location;
use crate::i18n::{Fill, gettext};
use crate::jobs::JobError;

/// How many left out links a job lists.
pub const MAX_LISTED_LINKS: usize = 1000;

/// The longest link target a reason quotes, in characters.
const SHOWN_TARGET_CHARS: usize = 200;

/// The links a job left out, see the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftOutLinks {
    listed: Vec<JobError>,
    count: u64,
}

impl LeftOutLinks {
    /// Links of which the first ones are `listed` (no more than
    /// [`MAX_LISTED_LINKS`] are kept) and which are `count` in all.
    pub fn new(mut listed: Vec<JobError>, count: u64) -> Self {
        let count = count.max(listed.len() as u64);
        listed.truncate(MAX_LISTED_LINKS);
        Self { listed, count }
    }

    /// The first links, each with its place in the archive and its target as
    /// the reason.
    pub fn listed(&self) -> &[JobError] {
        &self.listed
    }

    /// How many links were left out, the ones not listed too.
    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub(crate) fn push(&mut self, location: &Location, message: impl FnOnce() -> String) {
        self.count = self.count.saturating_add(1);
        if self.listed.len() < MAX_LISTED_LINKS {
            self.listed.push(JobError {
                location: location.clone(),
                message: message().into(),
            });
        }
    }

    pub(crate) fn append(&mut self, other: Self) {
        self.count = self.count.saturating_add(other.count);
        let room = MAX_LISTED_LINKS.saturating_sub(self.listed.len());
        self.listed.extend(other.listed.into_iter().take(room));
    }

    /// Forgets the links added since the count was `count`.
    pub(crate) fn rewind(&mut self, count: u64) {
        self.count = self.count.min(count);
        self.listed
            .truncate(usize::try_from(count).unwrap_or(usize::MAX));
    }

    /// The links of the archive `from`, a copy, as links of `to`.
    pub(crate) fn of_archive(mut self, from: &Location, to: &Location) -> Self {
        for link in &mut self.listed {
            if let Location::Archive { container, .. } = &mut link.location
                && **container == *from
            {
                **container = to.clone();
            }
        }
        self
    }
}

/// `target`, which whoever made the archive chose, as a reason quotes it: on
/// one line and not too long.
fn shown_target(target: &str) -> String {
    let mut shown: String = target
        .chars()
        .take(SHOWN_TARGET_CHARS)
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect();
    if target.chars().nth(SHOWN_TARGET_CHARS).is_some() {
        shown.push('…');
    }
    shown
}

/// Why a link that leads to `target` was not unpacked.
pub(crate) fn leads_outside(target: &str) -> String {
    // Translators: why a link in an archive was not unpacked; {target} is the path it leads to.
    gettext("the link leads outside the destination folder: {target}")
        .fill(&[("target", &shown_target(target))])
}

/// Why a hard link to the member `target` was not unpacked.
pub(crate) fn target_not_unpacked(target: &str) -> String {
    // Translators: why a hard link in an archive was not unpacked; {target} is the path of the file it stands for.
    gettext("the file this hard link stands for was not unpacked: {target}")
        .fill(&[("target", &shown_target(target))])
}

/// Why a link without a usable target was not unpacked.
pub(crate) fn target_unusable() -> String {
    // Translators: why a link in an archive was not unpacked.
    gettext("where the link leads cannot be read, or is no usable path")
}

/// Why a link of an archive that leads to `target` was not copied.
pub(crate) fn leads_out_of_archive(target: &str) -> String {
    // Translators: why a link in an archive was not copied out of it; {target} is the path it leads to.
    gettext("the link leads to nothing inside the archive: {target}")
        .fill(&[("target", &shown_target(target))])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(name: &str) -> Location {
        Location::local(format!("/{name}"))
    }

    #[test]
    fn many_links_are_counted_and_few_are_kept() {
        let mut links = LeftOutLinks::default();
        assert!(links.is_empty());
        for index in 0..100_000 {
            links.push(&at(&index.to_string()), || "no".to_owned());
        }
        assert_eq!(links.count(), 100_000);
        assert_eq!(links.listed().len(), MAX_LISTED_LINKS);
        let mut all = LeftOutLinks::default();
        all.push(&at("first"), || "no".to_owned());
        all.append(links);
        assert_eq!(all.count(), 100_001);
        assert_eq!(all.listed().len(), MAX_LISTED_LINKS);
        assert_eq!(all.listed()[0].location, at("first"));
        all.rewind(100_000);
        assert_eq!(all.listed().len(), MAX_LISTED_LINKS);
        all.rewind(1);
        assert_eq!((all.count(), all.listed().len()), (1, 1));
        all.rewind(0);
        assert!(all.is_empty() && all.listed().is_empty());
    }

    #[test]
    fn a_quoted_target_is_one_short_line() {
        assert_eq!(shown_target("../a b"), "../a b");
        assert_eq!(shown_target("a\nb\u{1b}[0m"), "a\u{FFFD}b\u{FFFD}[0m");
        let long = shown_target(&"ż".repeat(5000));
        assert_eq!(long.chars().count(), SHOWN_TARGET_CHARS + 1);
        assert!(long.ends_with('…'));
    }
}
