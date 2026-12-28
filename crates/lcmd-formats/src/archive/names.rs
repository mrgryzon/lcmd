//! How file systems in disk images that ignore case match names, for looking
//! up paths the way their writers compare names: "big.bin" finds `BIG.BIN` on
//! FAT and exFAT, so the copy jobs see the conflict and ask about it before
//! anything is written ([`super::ArchiveFormat::name_match`]).
use std::path::{Path, PathBuf};

use super::exfat::Upcase;
use super::index::{Index, Node};

/// The name comparison of a case-insensitive file system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameMatch {
    /// FAT ([`super::fat::same_name`]).
    Fat,
    /// exFAT, with the volume's up-case table ([`Upcase::same_name`]).
    Table(Upcase),
    /// XFS with `ascii-ci`: the letters A to Z alone.
    Ascii,
}

impl NameMatch {
    /// Whether `left` and `right` name the same entry.
    pub fn same_name(&self, left: &str, right: &str) -> bool {
        match self {
            Self::Fat => super::fat::same_name(left, right),
            Self::Table(table) => table.same_name(left, right),
            Self::Ascii => left.eq_ignore_ascii_case(right),
        }
    }
}

impl Index {
    /// The node at `path` and its path as stored: `path` itself when the
    /// index has it, else (with `names`) the stored path whose components
    /// match those of `path` that are missing, below the deepest ancestor the
    /// index has as given. Where several entries match a component (a damaged
    /// volume), the first one listed is taken.
    pub(super) fn find(&self, path: &Path, names: Option<&NameMatch>) -> Option<(PathBuf, &Node)> {
        if let Some(node) = self.nodes.get(path) {
            return Some((path.to_path_buf(), node));
        }
        let names = names?;
        let mut stored = path
            .ancestors()
            .skip(1)
            .find(|ancestor| self.nodes.contains_key(*ancestor))?
            .to_path_buf();
        let rest = path.strip_prefix(&stored).ok()?.to_path_buf();
        for component in rest.components() {
            let name = component.as_os_str().to_str()?;
            let node = self.nodes.get(&stored)?;
            let child = node.children.iter().find(|child| {
                child
                    .file_name()
                    .and_then(|child| child.to_str())
                    .is_some_and(|child| names.same_name(child, name))
            })?;
            stored.clone_from(child);
        }
        let node = self.nodes.get(&stored)?;
        Some((stored, node))
    }

    /// `path` with its parent as stored ([`Index::find`]) and its last
    /// component as given: where a new entry of that name goes, or what a
    /// case-only rename renames to. `path` itself when its parent is not
    /// found.
    pub(super) fn stored_parent(&self, path: &Path, names: Option<&NameMatch>) -> PathBuf {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return path.to_path_buf();
        };
        match self.find(parent, names) {
            Some((parent, _)) => parent.join(name),
            None => path.to_path_buf(),
        }
    }

    /// `path` as stored when the index has it ([`Index::find`]), else with
    /// its parent as stored ([`Index::stored_parent`]).
    pub(super) fn stored_path(&self, path: &Path, names: Option<&NameMatch>) -> PathBuf {
        match self.find(path, names) {
            Some((stored, _)) => stored,
            None => self.stored_parent(path, names),
        }
    }
}
