//! Names a file system refuses: why ([`name_problem`], for the name fields of
//! the UI), a name it takes instead ([`propose_name`]) and, for copy, move,
//! unpack and restore jobs, the question about them ([`JobCtx::place_name`]).

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::i18n::{Fill, gettext};
use crate::jobs::{Answer, JobCtx, JobQuestion};
use crate::ops::rename_sibling;
use crate::policy;
use crate::vfs::{CaseSensitivity, FsInfo, NameLength, NameProblem, NameRules};
use crate::{Location, Vfs, VfsError};

/// Why `name` cannot be the new name of one entry, for the field it is typed
/// in; `None` when it can. `info` is the file system it is to be created on,
/// when known (else only what holds everywhere is checked). `taken` says
/// whether the folder's listing holds the name already (the caller leaves
/// the entry being renamed out, so that a change of case is allowed).
#[must_use]
pub fn name_problem(name: &str, info: Option<&FsInfo>, taken: bool) -> Option<String> {
    let problem = if name.is_empty() {
        NameProblem::Empty
    } else if name == "." || name == ".." {
        NameProblem::DotName
    } else if let Some(separator) = name.chars().find(|c| matches!(c, '/' | '\\' | '\0')) {
        // No entry is created with a separator in its name, on any system.
        NameProblem::ForbiddenChar(separator)
    } else {
        if let Some(info) = info
            && let Err(denial) = policy::check_name(name, info)
        {
            return Some(shorten_in(&denial.reason, name));
        }
        // Translators: {name} is a file name.
        return taken.then(|| {
            gettext("“{name}” already exists in this folder").fill(&[("name", &shortened(name))])
        });
    };
    Some(problem.to_string())
}

/// The longest name quoted whole in the reason shown under a name field.
const QUOTED_NAME: usize = 60;

/// `name` with its middle left out when it is longer than [`QUOTED_NAME`]
/// characters: the field shows the name, the reason under it must stay short.
fn shortened(name: &str) -> String {
    let count = name.chars().count();
    if count <= QUOTED_NAME {
        return name.to_owned();
    }
    let half = QUOTED_NAME / 2;
    let head: String = name.chars().take(half).collect();
    let tail: String = name.chars().skip(count - half).collect();
    format!("{head}…{tail}")
}

/// `reason` with `name`, where it quotes it, shortened for a name field.
#[must_use]
pub fn shorten_in(reason: &str, name: &str) -> String {
    reason.replace(name, &shortened(name))
}

fn length(name: &str, limit: NameLength) -> usize {
    match limit {
        NameLength::Bytes(_) => name.len(),
        NameLength::Utf16Units(_) => name.encode_utf16().count(),
    }
}

fn limit_of(limit: NameLength) -> usize {
    match limit {
        NameLength::Bytes(max) | NameLength::Utf16Units(max) => max,
    }
}

/// `name` in two parts, before and from the last dot that starts an extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// `stem` + `suffix` within the length limit of `rules`: the stem is cut (at a
/// character boundary), and the extension in `suffix` only when nothing else
/// is left to cut.
fn fitted(stem: &str, suffix: &str, rules: &NameRules) -> String {
    let mut stem = stem.to_owned();
    let mut suffix = suffix.to_owned();
    if let Some(limit) = rules.max_length {
        let max = limit_of(limit);
        while length(&stem, limit) + length(&suffix, limit) > max {
            if stem.chars().count() > 1 {
                stem.pop();
            } else if suffix.pop().is_none() {
                break;
            }
        }
    }
    let mut name = stem + suffix.as_str();
    if rules.forbid_trailing_dot_or_space {
        name.truncate(name.trim_end_matches(['.', ' ']).len());
    }
    if name.is_empty() || name == "." || name == ".." {
        "_".to_owned()
    } else {
        name
    }
}

/// A name close to `name` that `rules` take: forbidden characters become `_`,
/// trailing dots and spaces go, a reserved name gets `_` after it and a name
/// that is too long is cut before its extension.
#[must_use]
pub fn propose_name(name: &str, rules: &NameRules) -> String {
    let mut clean: String = name
        .chars()
        .map(|c| {
            let refused = c == '/'
                || c == '\0'
                || rules.forbidden_chars.contains(c)
                || rules.forbid_control_chars && u32::from(c) < 0x20;
            if refused { '_' } else { c }
        })
        .collect();
    if rules.forbid_trailing_dot_or_space {
        clean.truncate(clean.trim_end_matches(['.', ' ']).len());
    }
    if clean.is_empty() || clean == "." || clean == ".." {
        "_".clone_into(&mut clean);
    }
    let stem_end = clean.find('.').unwrap_or(clean.len());
    let device = clean[..stem_end].trim_end_matches(' ');
    if rules
        .reserved_names
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(device))
    {
        clean.insert(device.len(), '_');
    }
    let (stem, extension) = split_extension(&clean);
    fitted(stem, extension, rules)
}

/// `name (number).ext`, within the length limit of `rules`.
fn numbered_name(name: &str, number: u32, rules: &NameRules) -> String {
    let (stem, extension) = split_extension(name);
    fitted(stem, &format!(" ({number}){extension}"), rules)
}

/// What a job does about the names it was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NamePolicy {
    Skip,
    Rename,
}

/// The names a job changed (per job).
#[derive(Debug, Default)]
pub(crate) struct Names {
    /// What a refused destination of a source became (`None`: left out), so
    /// that a retry and the entries of a folder keep to it.
    assigned: HashMap<(Location, Location), Option<Location>>,
    /// The destinations taken by a changed name, folded as the target folds
    /// them: another source that would land there is renamed too.
    claimed: HashSet<String>,
    pub(crate) renamed: u64,
    /// The files and folders of an archive that are unpacked under another
    /// name than the stored one, by the path they are shown at.
    unpacked: HashSet<PathBuf>,
    /// The names in the source folder looked at last, in lower case.
    beside: Option<(Location, Arc<HashSet<String>>)>,
}

impl Names {
    /// How many names the job changed.
    pub(crate) fn changed(&self) -> u64 {
        self.renamed + self.unpacked.len() as u64
    }
}

fn fold(location: &Location, case: CaseSensitivity) -> String {
    let text = location.to_string();
    match case {
        CaseSensitivity::Sensitive => text,
        CaseSensitivity::Insensitive | CaseSensitivity::InsensitivePreserving => {
            text.to_lowercase()
        }
    }
}

/// One entry about to be written as `dst`.
pub(crate) struct Placing<'a> {
    pub(crate) src: &'a Location,
    pub(crate) dst: &'a Location,
    /// The backend of the destination.
    pub(crate) vfs: &'a dyn Vfs,
    pub(crate) info: &'a FsInfo,
    /// Whether the folder the source is in holds this name too: it is left to
    /// that entry.
    pub(crate) sibling: &'a dyn Fn(&str) -> bool,
    /// The system refused the name although the rules of `info` take it.
    pub(crate) refused: bool,
}

/// Where an entry goes, from [`JobCtx::place_name`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Placed {
    /// Under its own name.
    Keep,
    /// Here instead.
    Renamed(Location),
    /// Nowhere; with the reason.
    Skip(String),
}

/// The last component of `location`, as text.
fn name_of(location: &Location) -> String {
    crate::location::location_name(location)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether the rules of `info` refuse the name of `location`.
pub(crate) fn refuses(location: &Location, info: &FsInfo) -> bool {
    let name = name_of(location);
    !name.is_empty() && policy::check_name(&name, info).is_err()
}

/// The rules of `info`, or those of Windows when the system refused a name
/// they take (the strictest there are, so that the proposal holds).
fn rules_for(info: &FsInfo, refused: bool, name: &str) -> NameRules {
    if refused && info.traits.names.validate(name).is_ok() {
        NameRules::windows()
    } else {
        info.traits.names.clone()
    }
}

impl JobCtx {
    /// Notes, for the count of changed names, what of the name `stored` in an
    /// archive is changed in `member`, the path it is unpacked at. A changed
    /// folder counts once however much is in it.
    pub(crate) fn note_member_name(&self, stored: &[u8], member: &Path) {
        let stored: Vec<&[u8]> = stored
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty() && *part != b".")
            .collect();
        let shown: Vec<&OsStr> = member.iter().collect();
        if stored.len() != shown.len() {
            self.names().unpacked.insert(member.to_path_buf());
            return;
        }
        let mut names = self.names();
        let mut at = PathBuf::new();
        for (stored, shown) in stored.into_iter().zip(shown) {
            at.push(shown);
            if stored != shown.as_encoded_bytes() {
                names.unpacked.insert(at.clone());
            }
        }
    }

    /// Checks the name of `placing.dst` against the target and, when it is
    /// refused, asks what to do ([`JobQuestion::InvalidName`]; the job's
    /// "do this for all" answer applies). A new name is never one that is
    /// taken, so nothing is overwritten and no two sources meet in one.
    pub(crate) fn place_name(&self, placing: &Placing<'_>) -> Result<Placed, VfsError> {
        let name = name_of(placing.dst);
        if name.is_empty() {
            return Ok(Placed::Keep);
        }
        let case = placing.info.traits.case;
        let key = (placing.src.clone(), placing.dst.clone());
        let (problem, collides) = {
            let names = self.names();
            if let Some(assigned) = names.assigned.get(&key) {
                return Ok(assigned
                    .clone()
                    .map_or_else(|| Placed::Skip(skipped_reason(&name)), Placed::Renamed));
            }
            let problem = policy::check_name(&name, placing.info)
                .err()
                .map(|denial| denial.reason)
                .or_else(|| {
                    placing.refused.then(|| {
                        // Translators: {name} is a file name.
                        gettext("The destination refuses the name “{name}”")
                            .fill(&[("name", &name)])
                    })
                });
            let collides =
                !names.claimed.is_empty() && names.claimed.contains(&fold(placing.dst, case));
            (problem, collides)
        };
        if problem.is_none() && !collides {
            return Ok(Placed::Keep);
        }
        let rules = rules_for(placing.info, placing.refused, &name);
        let proposal = propose_name(&name, &rules);
        // A name that only meets one the job gave needs no question.
        let policy = if problem.is_none() {
            Some(NamePolicy::Rename)
        } else {
            self.name_policy()
        };
        let chosen = match (policy, problem) {
            (Some(NamePolicy::Skip), _) => None,
            (Some(NamePolicy::Rename), _) => Some(self.free_name(placing, &proposal, &rules)?),
            (None, problem) => {
                self.ask_name(placing, problem.unwrap_or_default(), &proposal, &rules)?
            }
        };
        let mut names = self.names();
        names.assigned.insert(key, chosen.clone());
        Ok(match chosen {
            Some(location) => {
                names.claimed.insert(fold(&location, case));
                names.renamed += 1;
                Placed::Renamed(location)
            }
            None => Placed::Skip(skipped_reason(&name)),
        })
    }

    /// Whether `folder`, where a source is, holds `name`, or a name that is the
    /// same on a target that ignores case.
    pub(crate) fn is_beside(
        &self,
        folder: &Location,
        name: &str,
        vfs: &dyn Vfs,
        case: CaseSensitivity,
    ) -> bool {
        let there = || {
            crate::checksum::child_location(folder, OsStr::new(name))
                .is_some_and(|location| vfs.stat(&location).is_ok())
        };
        if case == CaseSensitivity::Sensitive {
            return there();
        }
        let known = self
            .names()
            .beside
            .as_ref()
            .filter(|(known, _)| known == folder)
            .map(|(_, names)| names.clone());
        let names = if let Some(names) = known {
            names
        } else {
            let mut names = HashSet::new();
            let listed = vfs.read_dir(folder, &self.cancel, &mut |entries| {
                names.extend(
                    entries
                        .iter()
                        .map(|entry| entry.name.to_string_lossy().to_lowercase()),
                );
            });
            if listed.is_err() {
                return there();
            }
            let names = Arc::new(names);
            self.names().beside = Some((folder.clone(), names.clone()));
            names
        };
        names.contains(&name.to_lowercase())
    }

    /// The location of `candidate` next to the destination, when nothing is
    /// there, no changed name took it and the source folder does not hold it.
    fn unused(&self, placing: &Placing<'_>, candidate: &str) -> Result<Option<Location>, VfsError> {
        let location = rename_sibling(placing.dst, candidate)?;
        let case = placing.info.traits.case;
        let claimed = self.names().claimed.contains(&fold(&location, case));
        if claimed || (placing.sibling)(candidate) {
            return Ok(None);
        }
        match placing.vfs.stat(&location) {
            Ok(_) => Ok(None),
            Err(missing) if missing.is_not_found() => Ok(Some(location)),
            // What cannot be looked at is never written over.
            Err(error) => Err(error),
        }
    }

    /// The first unused of `proposal`, `proposal (2)`, ….
    fn free_name(
        &self,
        placing: &Placing<'_>,
        proposal: &str,
        rules: &NameRules,
    ) -> Result<Location, VfsError> {
        if let Some(location) = self.unused(placing, proposal)? {
            return Ok(location);
        }
        for number in 2..100_000 {
            if self.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            if let Some(location) = self.unused(placing, &numbered_name(proposal, number, rules))? {
                return Ok(location);
            }
        }
        Err(VfsError::Io {
            location: placing.dst.to_string(),
            source: std::io::Error::other(gettext("could not find an available conflict name")),
        })
    }

    /// Asks about a refused name until the answer can be carried out.
    fn ask_name(
        &self,
        placing: &Placing<'_>,
        reason: String,
        proposal: &str,
        rules: &NameRules,
    ) -> Result<Option<Location>, VfsError> {
        let mut reason = reason;
        let mut offered = name_of(&self.free_name(placing, proposal, rules)?);
        loop {
            let answer = self.ask(JobQuestion::InvalidName {
                src: placing.src.clone(),
                dst: placing.dst.clone(),
                reason: reason.clone(),
                proposal: offered.clone(),
                rules: rules.clone(),
            });
            let (answer, all) = match answer {
                Answer::ApplyToAll(answer) => (*answer, true),
                answer => (answer, false),
            };
            match answer {
                Answer::Skip => {
                    if all {
                        self.set_name_policy(NamePolicy::Skip);
                    }
                    return Ok(None);
                }
                Answer::Rename(typed) => {
                    if all {
                        self.set_name_policy(NamePolicy::Rename);
                    }
                    let typed = if typed.is_empty() {
                        offered.clone()
                    } else {
                        typed
                    };
                    // A name, not a path; else it is checked by the target's rules.
                    let path = std::path::Path::new(&typed);
                    let problem = if path.file_name() == Some(OsStr::new(&typed)) {
                        rules.validate(&typed).err().map(|p| p.to_string())
                    } else {
                        name_problem(&typed, None, false)
                    };
                    if let Some(problem) = problem {
                        reason = problem;
                    } else if let Some(location) = self.unused(placing, &typed)? {
                        return Ok(Some(location));
                    } else {
                        reason = gettext("“{name}” already exists in this folder")
                            .fill(&[("name", &typed)]);
                    }
                    offered =
                        name_of(&self.free_name(placing, &propose_name(&typed, rules), rules)?);
                }
                _ => {
                    self.cancel.cancel();
                    return Err(VfsError::Cancelled);
                }
            }
        }
    }
}

/// Why an entry with a refused name is left out, for the job's report.
fn skipped_reason(name: &str) -> String {
    // Translators: {name} is a file name.
    gettext("not copied: the destination cannot hold the name “{name}”").fill(&[("name", &name)])
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod tests;
