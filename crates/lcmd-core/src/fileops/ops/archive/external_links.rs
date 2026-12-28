//! Links of an archive that 7-Zip or unrar unpacks: lcmd makes the symbolic
//! ones itself, and leaves out those that lead outside the destination.
//!
//! 7-Zip 25.01 and later refuse every link whose target has a `..`, also one
//! that stays inside the archive (`a/link` to `../b/file`): they leave an empty
//! file in its place and fail ("Dangerous link path was ignored"). Their switch
//! against that (`-snld`) would let the tool make any link before lcmd has seen
//! its target, so it is not used. The tool is told to leave out the links
//! instead ([`super::external_passes::selection_switches`], `-ol-` for unrar),
//! their targets are read from the listing or as data, and those
//! [`link_target`] accepts are created in the destination after all files, like
//! the links of the other formats. No symbolic link is in the staging folder
//! while the tool writes there. The switches are the same for all versions of
//! 7-Zip (tried with 16.02 to 26.06).
//!
//! Windows keeps links and junctions as "reparse points", which 7z archives
//! made there hold as such ([`StoredLink::Reparse`]): 7-Zip makes them on
//! other systems too, also with an absolute target, so they are links like the
//! others here.
//!
//! What lies beneath a link that is left out goes into an ordinary folder. As
//! the tool leaves out everything beneath a name it is told to leave out, those
//! members are extracted in a pass of their own ([`Fate::Rescued`]). An archive
//! with something beneath a link that *is* made is refused.
//!
//! A hard link is left to the tool when it names an earlier file of the
//! archive; any other one is left out.
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

use crate::fileops::left_out_links::{leads_outside, target_not_unpacked, target_unusable};
use crate::jobs::JobCtx;
use crate::vfs::archive::MAX_LINK_TARGET_BYTES;
use crate::{Password, VfsError};

use super::external::{
    ExternalEntry, code_page_switches, run_archive_tool, seven_zip_tool_command,
};
use super::external_passes::{list_switch, member_line, selection_switches};
use super::extract::PendingLink;
use super::left_out::{LinksLeftOut, leaves_archive, link_target};
use super::names::{external_member, invalid, io_error};
use super::tar_copies::Earlier;

/// The most bytes a reparse point holds (`MAXIMUM_REPARSE_DATA_BUFFER_SIZE`).
const MAX_REPARSE_BYTES: u64 = 16 * 1024;

/// How deep links beneath links are read; real archives have none.
const MAX_LINK_LEVELS: usize = 4;

/// Shown for an archive with members beneath a link that is made.
const BENEATH_LINK: &str = "archive contains entries beneath a symbolic link";

/// Where the target of a link is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StoredLink {
    /// A symbolic link with its target in the listing (RAR).
    Listed(String),
    /// A symbolic link whose target is the data of the member (7z, ZIP, RAR 4).
    Data,
    /// A member marked as a reparse point of Windows (7z): its data says
    /// whether it is a link ([`reparse_target`]).
    Reparse,
    /// A symbolic link without a target.
    Missing,
    /// A hard link (or a copy) of the named member.
    Hard(String),
}

impl StoredLink {
    /// The symbolic link with the listed target `listed`, or else with `size`
    /// bytes of data.
    pub(super) fn symbolic(listed: Option<&str>, size: u64) -> Self {
        match listed {
            Some(target) => Self::Listed(target.to_owned()),
            None if size > 0 => Self::Data,
            None => Self::Missing,
        }
    }

    /// Whether the data of the member has to be read to know its target.
    fn in_data(&self) -> bool {
        matches!(self, Self::Data | Self::Reparse)
    }
}

/// What becomes of a member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fate {
    /// The tool extracts it.
    Tool,
    /// The tool extracts it in a pass by name, as it is beneath a link that is
    /// left out (or is a hard link to such a member).
    Rescued,
    /// A symbolic link lcmd makes (when it is selected).
    Made,
    /// A link that is not made.
    LeftOut,
}

/// What [`decide`] found about the members of an archive.
pub(super) struct Decided {
    /// The fate of each entry.
    pub(super) fates: Vec<Fate>,
    /// For the hard links left to the tool: the entry each one stands for.
    pub(super) sources: HashMap<usize, usize>,
    /// The selected symbolic links to make.
    pub(super) links: Vec<PendingLink>,
    /// The selected links that are not made.
    pub(super) left_out: LinksLeftOut,
}

/// Reads the data of the given links, the ones paired with `true` having
/// members beneath them (or a folder of the same name).
pub(super) type ReadData<'a> =
    dyn FnMut(&[(&ExternalEntry, bool)]) -> Result<Box<dyn Read>, VfsError> + 'a;

/// Decides what happens to each of `entries`; `read` gives the data of links
/// one after the other, in the order of the listing.
pub(super) fn decide(
    entries: &[ExternalEntry],
    is_selected: &dyn Fn(&Path) -> bool,
    archive: &Path,
    read: &mut ReadData<'_>,
) -> Result<Decided, VfsError> {
    let mut decided = Decided {
        fates: vec![Fate::Tool; entries.len()],
        sources: HashMap::new(),
        links: Vec::new(),
        left_out: LinksLeftOut::default(),
    };
    let links: HashMap<&Path, usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.link.is_some())
        .map(|(index, entry)| (entry.path.as_path(), index))
        .collect();
    if links.is_empty() {
        return Ok(decided);
    }
    // The links whose place something else needs.
    let mut carrying = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        for path in entry.path.ancestors() {
            if let Some(&link) = links.get(path)
                && link != index
            {
                carrying.insert(link);
            }
        }
    }
    decide_symbolic(
        entries,
        &links,
        &carrying,
        is_selected,
        archive,
        read,
        &mut decided,
    )?;
    decide_hard(entries, &links, is_selected, archive, &mut decided);
    // Hard links can turn out to be members beneath a link, or to be left out,
    // whatever their order: looked at once all links are decided.
    for (index, entry) in entries.iter().enumerate() {
        let mut rescued = false;
        for path in entry.path.ancestors() {
            let Some(&link) = links.get(path) else {
                continue;
            };
            if link == index {
                continue;
            }
            if decided.fates[link] != Fate::LeftOut {
                return Err(invalid(
                    archive,
                    if path == entry.path {
                        "archive contains duplicate member paths"
                    } else {
                        BENEATH_LINK
                    },
                ));
            }
            rescued = true;
        }
        if rescued && decided.fates[index] == Fate::Tool {
            decided.fates[index] = Fate::Rescued;
        }
    }
    // A hard link needs its file in the same pass (it comes after it).
    for index in 0..entries.len() {
        if decided.fates[index] == Fate::Tool
            && let Some(&source) = decided.sources.get(&index)
            && decided.fates[source] == Fate::Rescued
        {
            decided.fates[index] = Fate::Rescued;
        }
    }
    Ok(decided)
}

/// What is known about the target of a link.
enum Target {
    /// Not looked at: the link is not selected and nothing is beneath it.
    Unread,
    /// The member is no link after all.
    NoLink,
    Unusable,
    Known(Vec<u8>),
}

/// Finds out where the symbolic links of `entries` lead and which are made.
fn decide_symbolic(
    entries: &[ExternalEntry],
    links: &HashMap<&Path, usize>,
    carrying: &HashSet<usize>,
    is_selected: &dyn Fn(&Path) -> bool,
    archive: &Path,
    read: &mut ReadData<'_>,
    decided: &mut Decided,
) -> Result<(), VfsError> {
    // Reported at once: there can be a million reasons.
    let mut settle = |index: usize, known: Target| {
        let entry = &entries[index];
        let wanted = is_selected(&entry.path);
        let target = match known {
            Target::NoLink => return,
            // Neither made nor reported.
            Target::Unread => {
                decided.fates[index] = Fate::Made;
                return;
            }
            Target::Unusable => Err(target_unusable()),
            Target::Known(bytes) => link_target(&entry.path, &bytes),
        };
        match target {
            Ok(target) => {
                decided.fates[index] = Fate::Made;
                if wanted {
                    decided.links.push(PendingLink {
                        member: entry.path.clone(),
                        target,
                        modified: entry.modified,
                        earlier: Earlier::default(),
                    });
                }
            }
            Err(reason) => {
                decided.fates[index] = Fate::LeftOut;
                if wanted {
                    decided.left_out.add(&entry.path, reason);
                }
            }
        }
    };
    // By how many links to be read are above them: the tool can be told to
    // print a link without what is beneath it, but not both.
    let mut levels: Vec<Vec<usize>> = vec![Vec::new(); MAX_LINK_LEVELS];
    for (index, entry) in entries.iter().enumerate() {
        let Some(link) = &entry.link else { continue };
        let known = match link {
            StoredLink::Hard(_) => continue,
            StoredLink::Listed(target) => Target::Known(target.clone().into_bytes()),
            StoredLink::Missing => Target::Unusable,
            // It may be no link: the tool cannot be told to leave it out then,
            // nor lcmd to read it.
            StoredLink::Data | StoredLink::Reparse if entry.odd_name => Target::Unusable,
            StoredLink::Reparse if entry.size > MAX_REPARSE_BYTES => Target::NoLink,
            StoredLink::Data if entry.size >= MAX_LINK_TARGET_BYTES as u64 => Target::Unusable,
            StoredLink::Data if !is_selected(&entry.path) && !carrying.contains(&index) => {
                Target::Unread
            }
            StoredLink::Data | StoredLink::Reparse => {
                let level = entry
                    .path
                    .ancestors()
                    .skip(1)
                    .filter(|path| {
                        links.get(path).is_some_and(|&link| {
                            entries[link].link.as_ref().is_some_and(StoredLink::in_data)
                        })
                    })
                    .count();
                if let Some(level) = levels.get_mut(level) {
                    level.push(index);
                    continue;
                }
                Target::Unusable
            }
        };
        settle(index, known);
    }
    for level in levels {
        if level.is_empty() {
            continue;
        }
        let wanted: Vec<_> = level
            .iter()
            .map(|index| (&entries[*index], carrying.contains(index)))
            .collect();
        let mut data = read(&wanted)?;
        for index in level {
            let entry = &entries[index];
            let bytes = read_target(&mut data, entry.size, archive)?;
            let known = if entry.link == Some(StoredLink::Reparse) {
                reparse_target(&bytes)
                    .map_or(Target::NoLink, |target| Target::Known(target.into_bytes()))
            } else {
                Target::Known(bytes)
            };
            settle(index, known);
        }
        // More data than the listing said: it cannot be told whose it is.
        if data
            .read(&mut [0])
            .map_err(|error| io_error(archive, error))?
            != 0
        {
            return Err(unread(archive));
        }
    }
    Ok(())
}

/// Leaves out the hard links that do not stand for an earlier file.
fn decide_hard(
    entries: &[ExternalEntry],
    links: &HashMap<&Path, usize>,
    is_selected: &dyn Fn(&Path) -> bool,
    archive: &Path,
    decided: &mut Decided,
) {
    let mut files: HashMap<&Path, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let Some(StoredLink::Hard(target)) = &entry.link else {
            if !entry.dir && decided.fates[index] == Fate::Tool {
                files.insert(&entry.path, index);
            }
            continue;
        };
        // As stored, or by the path a RAR made on Windows gives with `\`.
        let named = |target: &str| {
            external_member(target, archive).ok().filter(|path| {
                files.contains_key(path.as_path()) || links.contains_key(path.as_path())
            })
        };
        let source = named(target).or_else(|| named(&target.replace('\\', "/")));
        if let Some(&source) = source.as_deref().and_then(|source| files.get(source)) {
            decided.sources.insert(index, source);
            files.insert(&entry.path, index);
            continue;
        }
        decided.fates[index] = Fate::LeftOut;
        if is_selected(&entry.path) {
            let known = source
                .as_deref()
                .is_some_and(|path| links.contains_key(path));
            let reason = if !known && leaves_archive(target.as_bytes()) {
                leads_outside(target)
            } else {
                target_not_unpacked(target)
            };
            decided.left_out.add(&entry.path, reason);
        }
    }
}

/// The next `size` bytes of what the tool printed.
fn read_target(data: &mut dyn Read, size: u64, archive: &Path) -> Result<Vec<u8>, VfsError> {
    let mut bytes = Vec::new();
    data.take(size)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error(archive, error))?;
    if bytes.len() as u64 == size {
        Ok(bytes)
    } else {
        Err(unread(archive))
    }
}

/// Has 7-Zip (`program`) print the data of `links`. `lists` are two file names
/// for lists of members, outside the folders the tool unpacks into.
pub(super) fn print_links(
    program: &Path,
    archive: &Path,
    links: &[(&ExternalEntry, bool)],
    lists: [&Path; 2],
    password: Option<&Password>,
    ctx: &JobCtx,
) -> Result<Box<dyn Read>, VfsError> {
    let mut arguments = vec!["x".into(), "-so".into(), "-y".into(), "-bd".into()];
    arguments.extend(selection_switches(
        links.iter().map(|(entry, _)| *entry),
        true,
        lists[0],
        archive,
    )?);
    // A name also selects what is beneath it; with a slash at its end only
    // that, which is not wanted here.
    let mut beneath = String::new();
    for (entry, _) in links.iter().filter(|(_, carrying)| *carrying) {
        member_line(&mut beneath, entry, "/", archive)?;
    }
    if !beneath.is_empty() {
        arguments.push(list_switch("-x@", lists[1], &beneath)?);
    }
    arguments.extend(code_page_switches(archive, ctx));
    let command = seven_zip_tool_command(program, &arguments, archive, password.is_some());
    let mut output: File = lcmd_vfs::temp::unnamed().map_err(|error| io_error(archive, error))?;
    let stdout = output
        .try_clone()
        .map_err(|error| io_error(archive, error))?;
    run_archive_tool(command, archive, password, true, Some(stdout), ctx)?;
    output.rewind().map_err(|error| io_error(archive, error))?;
    Ok(Box::new(BufReader::new(output)))
}

fn unread(archive: &Path) -> VfsError {
    invalid(
        archive,
        crate::n_!("the targets of the symbolic links in this archive could not be read"),
    )
}

/// The target in `data`, a `REPARSE_DATA_BUFFER` of Windows, with `/` between
/// its names: of a symbolic link, a junction or a link of the Windows Subsystem
/// for Linux. `None` when it is none of these or is damaged (7-Zip then does
/// not take it for a link either).
fn reparse_target(data: &[u8]) -> Option<String> {
    const JUNCTION: u32 = 0xA000_0003;
    const SYMBOLIC_LINK: u32 = 0xA000_000C;
    const WSL_LINK: u32 = 0xA000_001D;
    let short = |bytes: &[u8], at: usize| {
        let bytes = bytes.get(at..at + 2)?;
        Some(usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
    };
    let tag = u32::from_le_bytes(data.get(..4)?.try_into().ok()?);
    let body = data.get(8..)?.get(..short(data, 4)?)?;
    let header = match tag {
        JUNCTION => 8,
        SYMBOLIC_LINK => 12,
        // A version, then the target as it is on Linux.
        WSL_LINK => return String::from_utf8(body.get(4..)?.to_vec()).ok(),
        _ => return None,
    };
    let (start, length) = (short(body, 0)?, short(body, 2)?);
    let name = body.get(header..)?.get(start..)?.get(..length)?;
    let units: Vec<u16> = name
        .as_chunks()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    Some(String::from_utf16_lossy(&units).replace('\\', "/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, size: u64, link: StoredLink) -> ExternalEntry {
        ExternalEntry {
            path: path.into(),
            renamed: false,
            symlink: true,
            dir: false,
            size,
            stored: None,
            link: Some(link),
            odd_name: false,
            modified: None,
        }
    }

    /// Reading is told of what is beneath a link, and a link beneath another
    /// is read in a run of its own.
    #[test]
    fn links_beneath_links_are_read_apart() {
        let entries: Vec<_> = ["a", "a/b", "a/b/c", "d"]
            .iter()
            .map(|path| entry(path, 4, StoredLink::Data))
            .collect();
        let mut runs = Vec::new();
        let decided = decide(&entries, &|_| true, Path::new("a.7z"), &mut |links| {
            runs.push(
                links
                    .iter()
                    .map(|(entry, carrying)| (entry.path.to_str().unwrap().to_owned(), *carrying))
                    .collect::<Vec<_>>(),
            );
            Ok(Box::new(std::io::Cursor::new(b"/etc".repeat(links.len()))))
        })
        .unwrap();
        assert_eq!(
            runs,
            [
                vec![("a".to_owned(), true), ("d".to_owned(), false)],
                vec![("a/b".to_owned(), true)],
                vec![("a/b/c".to_owned(), false)],
            ]
        );
        assert_eq!(decided.fates, [Fate::LeftOut; 4]);
    }

    /// A target too long to be one is not even read, nor is what is neither
    /// selected nor in anyone's way.
    #[test]
    fn only_needed_targets_are_read() {
        let entries = [
            entry("long", 1 << 40, StoredLink::Data),
            entry("other", 4, StoredLink::Data),
            entry("big", 1 << 40, StoredLink::Reparse),
        ];
        let decided = decide(
            &entries,
            &|path| path != Path::new("other"),
            Path::new("a.7z"),
            &mut |_| panic!("read"),
        )
        .unwrap();
        assert_eq!(decided.fates, [Fate::LeftOut, Fate::Made, Fate::Tool]);
        assert!(decided.links.is_empty());
    }

    #[test]
    fn data_of_another_length_than_listed_is_refused() {
        for size in [3, 5] {
            let entries = [entry("a", size, StoredLink::Data)];
            let result = decide(&entries, &|_| true, Path::new("a.7z"), &mut |_| {
                Ok(Box::new(&b"/etc"[..]))
            });
            assert!(result.is_err());
        }
    }

    proptest::proptest! {
        /// Whatever a member marked as a reparse point holds is read or not
        /// taken for a link.
        #[test]
        fn damaged_reparse_points_are_no_links(
            tag in proptest::sample::select(vec![0xA000_0003_u32, 0xA000_000C, 0xA000_001D, 1]),
            rest in proptest::collection::vec(proptest::num::u8::ANY, 0..64),
        ) {
            let data = [&tag.to_le_bytes()[..], &rest].concat();
            for end in 0..=data.len() {
                let _ = reparse_target(&data[..end]);
            }
        }
    }
}
