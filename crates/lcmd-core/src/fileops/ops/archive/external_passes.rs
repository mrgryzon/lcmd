//! Members whose names differ only in case, unpacked by an external tool into
//! a staging folder that ignores case.
//!
//! The tool would write `A.txt` over `a.txt` there, or fail at a folder `A`
//! next to a file `a`, before lcmd's own checks see the files. The listing is
//! known before the tool runs, so such members are extracted in further passes,
//! each into a folder of its own ([`assign`]); an archive without them (nearly
//! all) is extracted in one pass, by the same command as ever.
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use super::conflicts::fold_path;
use super::external::ExternalEntry;
use super::names::{invalid, io_error};
use crate::VfsError;

/// The most passes over one archive: that many spellings of one name are no
/// accident.
const MAX_PASSES: usize = 16;

/// The pass each of `entries` is extracted in, and the number of passes.
/// Within a pass no two names meet when case is ignored, except folders, which
/// merge. Every folder is in the first pass.
pub(super) fn assign(
    entries: &[&ExternalEntry],
    archive: &Path,
) -> Result<(Vec<usize>, usize), VfsError> {
    // What is at each folded path of a pass: a folder?
    let mut passes: Vec<HashMap<Vec<u8>, bool>> = vec![HashMap::new()];
    for entry in entries {
        let folder = if entry.dir {
            Some(entry.path.as_path())
        } else {
            entry.path.parent()
        };
        add_folders(&mut passes[0], folder);
    }
    let mut assigned = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.dir {
            assigned.push(0);
            continue;
        }
        let key = fold_path(&entry.path);
        let free = |pass: &HashMap<Vec<u8>, bool>| {
            !pass.contains_key(&key)
                && folders_of(entry.path.parent())
                    .all(|folder| pass.get(&fold_path(folder)) != Some(&false))
        };
        let index = passes.iter().position(free).unwrap_or(passes.len());
        if index == MAX_PASSES {
            return Err(invalid(
                archive,
                crate::n_!("too many archive members have names that differ only in case"),
            ));
        }
        if index == passes.len() {
            passes.push(HashMap::new());
        }
        if index > 0 {
            add_folders(&mut passes[index], entry.path.parent());
        }
        passes[index].insert(key, false);
        assigned.push(index);
    }
    Ok((assigned, passes.len()))
}

/// `folder` and the folders above it (not the empty root).
fn folders_of(folder: Option<&Path>) -> impl Iterator<Item = &Path> {
    folder
        .into_iter()
        .flat_map(Path::ancestors)
        .filter(|folder| !folder.as_os_str().is_empty())
}

fn add_folders(pass: &mut HashMap<Vec<u8>, bool>, folder: Option<&Path>) {
    for folder in folders_of(folder) {
        if pass.insert(fold_path(folder), true).is_some() {
            break;
        }
    }
}

/// The switches that make 7-Zip extract only (`only`) or all but these
/// members, named by the list file `list`, which is written: names are exact
/// (`-ssc`: 7-Zip for Windows ignores case otherwise), without wildcards, and
/// quoted so that spaces at their ends count. A name also stands for what is
/// beneath it.
pub(super) fn selection_switches<'a>(
    members: impl Iterator<Item = &'a ExternalEntry>,
    only: bool,
    list: &Path,
    archive: &Path,
) -> Result<Vec<OsString>, VfsError> {
    let mut lines = String::new();
    for member in members {
        member_line(&mut lines, member, "", archive)?;
    }
    Ok(vec![
        "-ssc".into(),
        "-spd".into(),
        "-scsUTF-8".into(),
        list_switch(if only { "-i@" } else { "-x@" }, list, &lines)?,
    ])
}

/// Adds the line for `member`, its name followed by `end`, to the list `lines`.
pub(super) fn member_line(
    lines: &mut String,
    member: &ExternalEntry,
    end: &str,
    archive: &Path,
) -> Result<(), VfsError> {
    // Stored bytes of a DOS code page cannot be in a UTF-8 list, and a line
    // break would be another member.
    let name = member
        .path
        .to_str()
        .filter(|name| member.stored.is_none() && !name.contains(['\n', '\r']))
        .ok_or_else(|| invalid(archive, "unsafe archive member name"))?;
    lines.push('"');
    lines.push_str(name);
    lines.push_str(end);
    lines.push_str("\"\n");
    Ok(())
}

/// The switch `switch` (`-i@`, `-x@`) with the list `lines`, written to `list`.
pub(super) fn list_switch(switch: &str, list: &Path, lines: &str) -> Result<OsString, VfsError> {
    fs::write(list, lines).map_err(|error| io_error(list, error))?;
    let mut switch = OsString::from(switch);
    switch.push(list);
    Ok(switch)
}

/// The members one pass was to write into its staging folder, found again by
/// what is there: where case is ignored (`folding`) the file system may have
/// kept another spelling (two folders `Dir` and `dir` are one there).
pub(super) struct Staged<'a> {
    members: HashMap<Vec<u8>, &'a ExternalEntry>,
    folding: bool,
}

impl<'a> Staged<'a> {
    pub(super) fn new(members: impl Iterator<Item = &'a ExternalEntry>, folding: bool) -> Self {
        Self {
            members: members
                .map(|entry| (Self::key(&entry.path, folding), entry))
                .collect(),
            folding,
        }
    }

    fn key(path: &Path, folding: bool) -> Vec<u8> {
        if folding {
            fold_path(path)
        } else {
            path.as_os_str().as_encoded_bytes().to_vec()
        }
    }

    /// The listed path of what is staged at `relative`; for a folder that was
    /// not listed (or not for this pass) `None`.
    pub(super) fn listed(&self, relative: &Path) -> Option<&'a ExternalEntry> {
        self.members
            .get(&Self::key(relative, self.folding))
            .copied()
    }

    /// The files and links that are not in the staging folder `folder`, whose
    /// contents are `found` (relative paths). Refuses the archive when one of
    /// them is there under a name that is not equal to its own when case is
    /// folded: the file system folds more than [`fold_path`], so the tool wrote
    /// two members into one file.
    pub(super) fn missing(
        &self,
        folder: &Path,
        found: &[PathBuf],
        archive: &Path,
    ) -> Result<Vec<&'a ExternalEntry>, VfsError> {
        let found: HashSet<_> = found
            .iter()
            .map(|path| Self::key(path, self.folding))
            .collect();
        let mut missing: Vec<_> = self
            .members
            .iter()
            .filter(|(key, entry)| !entry.dir && !found.contains(*key))
            .map(|(_, entry)| *entry)
            .collect();
        missing.sort_by(|a, b| a.path.cmp(&b.path));
        if self.folding
            && missing
                .iter()
                .any(|entry| fs::symlink_metadata(folder.join(&entry.path)).is_ok())
        {
            return Err(invalid(
                archive,
                crate::n_!(
                    "the temporary folder does not tell the names of some archive members apart"
                ),
            ));
        }
        Ok(missing)
    }
}

/// Everything below `folder`, relative to it.
pub(super) fn contents(folder: &Path) -> Vec<PathBuf> {
    walkdir::WalkDir::new(folder)
        .follow_links(false)
        .min_depth(1)
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path().strip_prefix(folder).ok()?;
            path.components()
                .all(|component| matches!(component, Component::Normal(_)))
                .then(|| path.to_path_buf())
        })
        .collect()
}
