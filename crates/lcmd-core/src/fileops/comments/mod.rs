//! File comments: a short text for a file or folder, as Norton Commander and
//! Total Commander have them.
//!
//! Two stores keep them ([`crate::CommentStorage`]):
//!
//! * a `descript.ion` file in each folder ([`descript`]), read and written
//!   through the folder's [`Vfs`](crate::Vfs), so it works on local folders,
//!   `GVfs` mounts and any writable location;
//! * the extended attribute `user.xdg.comment` of each local file
//!   ([`xattr`], Linux only).
//!
//! [`FolderComments`] is what a panel shows: the comments of one folder by
//! name. [`DescriptStore`] reads and changes a folder's `descript.ion`, one
//! read-modify-write per folder however many names change; [`transfer`] moves
//! the comments of many names between folders in one batch, which the copy and
//! move jobs use to keep comments with their files.

/// The id of the Comment column in a view mode.
pub const COLUMN_ID: &str = "comment";

pub mod descript;
mod filter;
mod store;
mod sync;
pub mod xattr;

use std::collections::HashMap;
use std::ffi::OsStr;

pub use descript::{
    DescriptIon, FILE_NAME, MAX_COMMENT_CHARS, MAX_FILE_BYTES, NameError, is_file_name,
    name_supported, normalize,
};
pub use filter::CommentFilter;
pub use store::{
    CommentChange, CommentError, CommentMove, DescriptStore, hide_on_windows, transfer,
    transfer_between,
};
pub use sync::{CommentBatch, CommentSync, with_warning};

/// The comments of the entries of one folder, by name.
///
/// A name matches exactly first, then in other case (a `descript.ion` from
/// DOS or Windows writes names in any case). Cheap to share (`Arc`) between
/// the panel, the sort and the status line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderComments {
    exact: HashMap<String, String>,
    folded: HashMap<String, String>,
}

impl FolderComments {
    /// The comments of `(name, comment)` pairs; empty comments are dropped and
    /// the first of equal names wins.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let (exact, folded) =
            descript::index(pairs.into_iter().filter(|(_, comment)| !comment.is_empty()));
        Self { exact, folded }
    }

    /// The comment of `name`, `None` for a name without one.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.exact
            .get(name)
            .or_else(|| self.folded.get(&descript::fold(name)))
            .map(String::as_str)
    }

    /// These comments for a folder whose files are known: a name matches an
    /// entry of other case only when the entry's own name is not a file of
    /// the folder (`taken`), so `a.txt` does not show the comment of `A.txt`
    /// on a file system that has both.
    #[must_use]
    pub fn among_files(&self, taken: &dyn Fn(&str) -> bool) -> Self {
        let mut names: Vec<&String> = self.exact.keys().filter(|name| !taken(name)).collect();
        names.sort();
        let mut folded = HashMap::new();
        for name in names {
            folded
                .entry(descript::fold(name))
                .or_insert_with(|| self.exact[name].clone());
        }
        Self {
            exact: self.exact.clone(),
            folded,
        }
    }

    /// [`FolderComments::get`] for a file name (`None` for one that is not
    /// UTF-8: the stores cannot hold it).
    #[must_use]
    pub fn get_os(&self, name: &OsStr) -> Option<&str> {
        name.to_str().and_then(|name| self.get(name))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.exact.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.exact.len()
    }

    /// These comments with `found` replacing what they say about `covered`:
    /// the names `found` was read for (a name of `covered` without a comment
    /// in `found` loses its comment). Used when comments are read file by
    /// file.
    #[must_use]
    pub fn updated(&self, covered: &[String], found: &Self) -> Self {
        let pairs = self
            .exact
            .iter()
            .filter(|(name, _)| !covered.contains(name))
            .chain(found.exact.iter())
            .map(|(name, comment)| (name.clone(), comment.clone()));
        Self::from_pairs(pairs)
    }
}

/// A comment as one line for a column: its line breaks shown as `⏎`.
#[must_use]
pub fn one_line(comment: &str) -> String {
    let mut text = String::with_capacity(comment.len());
    for (at, line) in comment.lines().enumerate() {
        if at > 0 {
            text.push_str(" ⏎ ");
        }
        text.push_str(line.trim());
    }
    text
}

#[cfg(all(test, target_os = "linux"))]
mod failure_tests;
#[cfg(test)]
mod tests;
