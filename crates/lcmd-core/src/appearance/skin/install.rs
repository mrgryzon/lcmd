//! Adding a skin someone else made, from a folder or an archive, and removing
//! one.
//!
//! [`prepare`] reads the source into a private folder next to the skins folder,
//! takes only what a skin is made of ([`is_taken`]), checks it and says what it
//! holds; [`Staged::install`] moves that folder in place. A [`Staged`] that is
//! dropped leaves nothing behind. Both read and write files: call them on a
//! worker thread.
//!
//! The source is hostile input. An archive is listed and unpacked by
//! `fileops::ops::archive::private`, which is Unpack's extractor with its
//! checks; a folder is walked without following links. Both end in the same
//! rules ([`choose`]).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use super::{ADWAITA, Builtin, DESKTOP, Loaded, MAX_TOML_BYTES, custom_skins, load, parse, shown};
use crate::i18n::{Fill, gettext};
use crate::jobs::JobCtx;
use crate::ops::archive::fold_path;
use crate::ops::archive::private::{self, Bounds, Member, MemberKind, Refusal};
use crate::vfs::WINDOWS_RESERVED_NAMES;
use crate::{CancelToken, Location, PlatformServices, VfsError};

/// The most a skin may hold.
pub const MAX_BYTES: u64 = 50 * 1024 * 1024;
/// The most files and folders of a skin's archive or folder.
pub const MAX_ENTRIES: usize = 2000;
const BOUNDS: Bounds = Bounds {
    max_entries: MAX_ENTRIES,
    max_bytes: MAX_BYTES,
    max_depth: MAX_FOLDERS_DEEP,
};
/// The most folders inside each other, in an archive or a folder.
pub const MAX_FOLDERS_DEEP: usize = 16;
/// The most left out names a summary lists (all are counted).
pub const MAX_LISTED: usize = 12;
/// The longest skin name shown, in characters.
const MAX_SHOWN_NAME: usize = 80;
/// The longest file name or problem shown, in characters.
const MAX_SHOWN_LINE: usize = 300;
/// The longest refusal shown, in characters.
const MAX_SHOWN_MESSAGE: usize = 1000;
/// The longest folder name made, in bytes.
const MAX_FOLDER_NAME: usize = 100;
/// The names of the private folders, next to the skins folder.
const STAGING_PREFIX: &str = ".skin-add-";
/// In a private folder: the skin being replaced, while the new one moves in.
const PREVIOUS: &str = "previous";
/// How old a private folder has to be to count as left by a program that was
/// killed.
const STALE: Duration = Duration::from_hours(24);

/// Why a skin is not added or removed.
#[derive(Debug, thiserror::Error)]
pub enum AddError {
    #[error("not a folder, ZIP or TAR archive")]
    Unsupported,
    #[error("unsafe name: {0}")]
    UnsafeName(String),
    #[error("names that clash: {0}")]
    Clash(String),
    #[error("password protected")]
    Encrypted,
    #[error("too many files")]
    TooMany,
    #[error("too large")]
    TooLarge,
    #[error("folders too deep")]
    TooDeep,
    #[error("no skin")]
    NoSkin,
    #[error("more than one skin")]
    TwoSkins,
    /// `skin.toml` cannot be used; the message is translated.
    #[error("{0}")]
    BrokenToml(String),
    /// A failed replacement whose old skin could not be put back.
    #[error("the replaced skin is kept in {0}")]
    Stranded(PathBuf),
    #[error("not a skin of yours")]
    NotCustom,
    #[error(transparent)]
    Vfs(#[from] VfsError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl AddError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Vfs(VfsError::Cancelled))
    }

    /// The sentence to show.
    pub fn message(&self) -> String {
        // Names and reasons come from the source.
        shown(&self.sentence(), MAX_SHOWN_MESSAGE)
    }

    fn sentence(&self) -> String {
        match self {
            Self::Unsupported => {
                gettext("A skin is added from a folder or from a ZIP or TAR archive.")
            }
            // Translators: {name} is the name of a file in an archive.
            Self::UnsafeName(name) => {
                gettext("\u{201c}{name}\u{201d} is not a safe file name.")
                    .fill(&[("name", &shown(name, MAX_SHOWN_LINE))])
            }
            Self::Clash(name) => gettext(
                // Translators: {name} is the name of a file in a skin.
                "\u{201c}{name}\u{201d} is there twice, or differs from another name only in upper and lower case.",
            )
            .fill(&[("name", &shown(name, MAX_SHOWN_LINE))]),
            Self::Encrypted => gettext("The archive is protected with a password."),
            // Translators: {count} is the largest number of files of a skin.
            Self::TooMany => gettext("A skin may hold at most {count} files and folders.")
                .fill(&[("count", &MAX_ENTRIES)]),
            // Translators: {size} is a number of MiB.
            Self::TooLarge => gettext("A skin may hold at most {size} MiB.")
                .fill(&[("size", &(MAX_BYTES / (1024 * 1024)))]),
            // Translators: {count} is the largest number of folders inside
            // each other in a skin.
            Self::TooDeep => gettext("A skin may hold folders at most {count} deep.")
                .fill(&[("count", &MAX_FOLDERS_DEEP)]),
            Self::NoSkin => gettext(
                "No skin was found: there has to be a skin.toml or skin.css at the top, or in the only folder there.",
            ),
            Self::TwoSkins => gettext("There is more than one skin. Add them one at a time."),
            Self::BrokenToml(message) => message.clone(),
            // Translators: {folder} is the path of a folder.
            Self::Stranded(folder) => gettext("The replaced skin is kept in {folder}.")
                .fill(&[("folder", &folder.display())]),
            Self::NotCustom => gettext("Only your own skins can be removed."),
            Self::Vfs(VfsError::InvalidArchive { reason, .. }) => {
                // Translators: {error} is what is wrong with an archive.
                gettext("The archive cannot be used: {error}").fill(&[("error", reason)])
            }
            Self::Vfs(error) => error.to_string(),
            Self::Io(error) => error.to_string(),
        }
    }
}

impl From<Refusal> for AddError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Unsupported => Self::Unsupported,
            Refusal::UnsafeName(name) => Self::UnsafeName(name),
            Refusal::Clash(name) => Self::Clash(name),
            Refusal::Encrypted => Self::Encrypted,
            Refusal::TooMany => Self::TooMany,
            Refusal::TooLarge => Self::TooLarge,
            Refusal::TooDeep => Self::TooDeep,
            Refusal::Failed(error) => Self::Vfs(error),
        }
    }
}

/// What a skin holds, for the question before it is added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// As the skin calls itself, else its folder or archive.
    pub name: String,
    /// Whether it has colors for light and for dark.
    pub light: bool,
    pub dark: bool,
    pub pictures: usize,
    pub icons: usize,
    /// Whether there is a `skin.css` (used or not: see `problems`).
    pub style_sheet: bool,
    /// The first [`MAX_LISTED`] files that are not taken.
    pub left_out: Vec<String>,
    pub left_out_count: usize,
    /// What the skin engine will not use, translated.
    pub problems: Vec<String>,
}

/// How [`Staged::install`] treats a skin of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existing {
    Replace,
    KeepBoth,
}

/// A checked skin in its private folder, ready to be installed. Dropping it
/// removes the folder.
#[derive(Debug)]
pub struct Staged {
    pub summary: Summary,
    /// The folder name of your skin of the same name, if there is one.
    pub same_name: Option<String>,
    folder_name: String,
    skins: PathBuf,
    builtins: &'static [Builtin],
    private: TempDir,
}

/// The folder of the staged skin inside its private folder.
const STAGED: &str = "skin";

/// Reads the folder or archive `source` and checks the skin in it. `skins` is
/// the skins folder and `builtins` the skins whose ids it may not take.
pub fn prepare(
    source: &Path,
    skins: &Path,
    builtins: &'static [Builtin],
    cancel: &CancelToken,
) -> Result<Staged, AddError> {
    let ctx = JobCtx::detached(cancel.clone());
    // What the user picked may be a link; nothing inside is followed.
    let source = source.canonicalize()?;
    let private = private_folder(skins)?;
    let is_folder = fs::metadata(&source)?.is_dir();
    let target = private.path().join(STAGED);
    let (chosen, title) = if is_folder {
        let chosen = choose(walk(&source, cancel)?)?;
        // Files may have grown since the folder was walked.
        let mut left = MAX_BYTES;
        for file in &chosen.files {
            let from = source.join(&chosen.root).join(file);
            left -= private::copy_file(&from, &target.join(file), left, &ctx)?;
        }
        let title = source.join(&chosen.root);
        let title = title.file_name().unwrap_or_default().to_string_lossy();
        (chosen, title.into_owned())
    } else {
        let copy = private.path().join("archive");
        private::copy_file(&source, &copy, MAX_BYTES, &ctx)?;
        let (format, members) = private::members(&copy, &source, BOUNDS, &ctx)?;
        let chosen = choose(members)?;
        let unpacked = private.path().join("unpacked");
        let files: Vec<PathBuf> = chosen
            .files
            .iter()
            .map(|file| chosen.root.join(file))
            .collect();
        private::unpack(&copy, format, &unpacked, &files, chosen.bytes, &ctx)?;
        fs::rename(unpacked.join(&chosen.root), &target)?;
        fs::remove_file(&copy)?;
        let title = if chosen.root.as_os_str().is_empty() {
            archive_stem(&source)
        } else {
            chosen.root.to_string_lossy().into_owned()
        };
        (chosen, title)
    };
    if cancel.is_cancelled() {
        return Err(VfsError::Cancelled.into());
    }
    let own_name = check_toml(&target)?;
    let loaded = load::load_own(STAGED, private.path());
    let name = shown(&own_name.unwrap_or(title), MAX_SHOWN_NAME);
    let summary = summarize(name, &loaded, &chosen, &target, skins, builtins);
    let folder_name = safe_folder_name(&summary.name);
    let same_name = same_name(skins, &folder_name, &summary.name, builtins);
    Ok(Staged {
        summary,
        same_name,
        folder_name,
        skins: skins.to_path_buf(),
        builtins,
        private,
    })
}

impl Staged {
    /// Moves the skin in place and returns its folder name. `existing` says
    /// what happens to [`Staged::same_name`]; without one it does not matter.
    pub fn install(self, existing: Existing) -> Result<String, AddError> {
        fs::create_dir_all(&self.skins)?;
        let staged = self.private.path().join(STAGED);
        if let (Existing::Replace, Some(id)) = (existing, &self.same_name) {
            let target = self.skins.join(id);
            let previous = self.private.path().join(PREVIOUS).join(id);
            fs::create_dir_all(self.private.path().join(PREVIOUS))?;
            // The old skin stays until the new one is in place.
            fs::rename(&target, &previous)?;
            if let Err(error) = fs::rename(&staged, &target) {
                if let Err(back) = fs::rename(&previous, &target) {
                    // Keep the private folder: it holds the only copy.
                    let kept = self.private.keep().join(PREVIOUS);
                    drop(back);
                    return Err(AddError::Stranded(kept));
                }
                return Err(error.into());
            }
            return Ok(id.clone());
        }
        let id = free_name(&self.skins, &self.folder_name, self.builtins)?;
        fs::rename(&staged, self.skins.join(&id))?;
        Ok(id)
    }
}

/// Removes your skin in the folder `id` of `skins`: into the trash, or for
/// good without `use_trash`.
pub fn remove(
    skins: &Path,
    id: &str,
    builtins: &[Builtin],
    use_trash: bool,
    platform: &dyn PlatformServices,
) -> Result<(), AddError> {
    if !custom_skins(skins, builtins)
        .iter()
        .any(|(known, _)| known == id)
    {
        return Err(AddError::NotCustom);
    }
    let folder = skins.join(id);
    if use_trash {
        platform.trash(&[Location::local(&folder)])?;
    } else if fs::symlink_metadata(&folder)?.is_symlink() {
        // Only the link: what it points to is not in the skins folder.
        fs::remove_file(&folder).or_else(|_| fs::remove_dir(&folder))?;
    } else {
        fs::remove_dir_all(&folder)?;
    }
    Ok(())
}

/// A new private folder next to `skins` (where renaming into it works).
fn private_folder(skins: &Path) -> Result<TempDir, AddError> {
    // The skins folder may be a link to another disk.
    let skins = skins.canonicalize().unwrap_or_else(|_| skins.to_path_buf());
    let parent = skins.parent().ok_or(AddError::Unsupported)?;
    fs::create_dir_all(parent)?;
    sweep(parent);
    let mut builder = tempfile::Builder::new();
    builder.prefix(STAGING_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.tempdir_in(parent)?)
}

/// Removes the private folders a program that was killed left behind. One that
/// holds a replaced skin is left alone.
fn sweep(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGING_PREFIX));
        let stale = ours
            // Of the entry itself, not of what a link points to.
            && entry.metadata().is_ok_and(|metadata| {
                metadata.is_dir()
                    && metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.elapsed().ok())
                        .is_some_and(|age| age > STALE)
            });
        if stale && !entry.path().join(PREVIOUS).exists() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Hidden files and the extra folder of archives made on macOS: never taken,
/// never looked into, and no part of where the skin is.
fn is_junk(path: &Path) -> bool {
    path.components().any(|part| {
        let part = part.as_os_str().to_string_lossy();
        part.starts_with('.') || part == "__MACOSX"
    })
}

/// The members of the folder `root`, links not followed.
fn walk(root: &Path, cancel: &CancelToken) -> Result<Vec<Member>, AddError> {
    let mut members = Vec::new();
    let mut bytes = 0_u64;
    let mut folders = vec![(PathBuf::new(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        for entry in fs::read_dir(root.join(&folder))? {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled.into());
            }
            let entry = entry?;
            if members.len() >= MAX_ENTRIES {
                return Err(AddError::TooMany);
            }
            let Ok(name) = entry.file_name().into_string() else {
                return Err(AddError::UnsafeName(
                    entry.file_name().to_string_lossy().into_owned(),
                ));
            };
            let path = folder.join(name);
            let metadata = fs::symlink_metadata(root.join(&path))?;
            let kind = if metadata.is_symlink() {
                MemberKind::Link
            } else if metadata.is_dir() {
                MemberKind::Folder
            } else if metadata.is_file() {
                MemberKind::File
            } else {
                MemberKind::Special
            };
            let size = if kind == MemberKind::File {
                metadata.len()
            } else {
                0
            };
            if kind == MemberKind::Folder && !is_junk(&path) {
                if depth >= MAX_FOLDERS_DEEP {
                    return Err(AddError::TooDeep);
                }
                folders.push((path.clone(), depth + 1));
            }
            if !is_junk(&path) {
                bytes = bytes.saturating_add(size);
                if bytes > MAX_BYTES {
                    return Err(AddError::TooLarge);
                }
            }
            members.push(Member { path, kind, size });
        }
    }
    Ok(members)
}

/// What is taken of a source.
#[derive(Debug, Default)]
struct Chosen {
    /// The skin's folder in the source: empty, or one name.
    root: PathBuf,
    /// Relative to `root`.
    files: Vec<PathBuf>,
    bytes: u64,
    left_out: Vec<String>,
}

/// A member's path as it is shown, with `/` on every system, as archives write
/// it and as the problems name the skin's files.
fn slashed(path: &Path) -> String {
    let parts: Vec<_> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    parts.join("/")
}

/// Refuses names that cannot be together on every system.
fn check_clashes(members: &[Member]) -> Result<(), AddError> {
    // Folded path: the spelling seen, and whether it is a folder.
    let mut seen: HashMap<Vec<u8>, (&Path, bool)> = HashMap::new();
    for member in members.iter().filter(|member| !is_junk(&member.path)) {
        let is_dir = member.kind == MemberKind::Folder;
        for (depth, path) in member.path.ancestors().enumerate() {
            if path.as_os_str().is_empty() {
                break;
            }
            let folder = depth > 0 || is_dir;
            match seen.insert(fold_path(path), (path, folder)) {
                Some((spelled, was_folder)) if spelled != path || !(was_folder && folder) => {
                    return Err(AddError::Clash(path.to_string_lossy().into_owned()));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn is_marker(member: &Member) -> bool {
    member.kind == MemberKind::File
        && !is_junk(&member.path)
        && member
            .path
            .file_name()
            .is_some_and(|name| name == "skin.toml" || name == "skin.css")
}

/// Whether the file `path`, relative to the skin's folder, is part of a skin:
/// its `skin.toml` and `skin.css`, license and readme texts, pictures, and the
/// files of an icon theme.
pub fn is_taken(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let top = path
        .parent()
        .is_none_or(|parent| parent.as_os_str().is_empty());
    if top && (name == "skin.toml" || name == "skin.css") {
        return true;
    }
    let name = name.to_ascii_lowercase();
    let (stem, extension) = name.rsplit_once('.').unwrap_or((&name, ""));
    let text = [
        "license", "licence", "copying", "readme", "authors", "notice", "credits",
    ]
    .iter()
    .any(|word| {
        stem.strip_prefix(word)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_', '.']))
    }) && matches!(extension, "" | "txt" | "md");
    let picture = matches!(extension, "png" | "jpg" | "jpeg" | "svg");
    let theme = name == "index.theme" && path.starts_with("icons");
    text || picture || theme
}

/// Finds the one skin among `members` and what of it is taken.
fn choose(mut members: Vec<Member>) -> Result<Chosen, AddError> {
    check_clashes(&members)?;
    members.sort_by(|a, b| a.path.cmp(&b.path));
    let mut roots: Vec<&Path> = members
        .iter()
        .filter(|member| is_marker(member))
        .filter_map(|member| member.path.parent())
        .collect();
    roots.sort_unstable();
    roots.dedup();
    let root = match roots.as_slice() {
        [] => return Err(AddError::NoSkin),
        [root] => (*root).to_path_buf(),
        _ => return Err(AddError::TwoSkins),
    };
    if !root.as_os_str().is_empty() {
        // Only "a single folder": nothing but files beside it.
        let only = members
            .iter()
            .filter(|member| !is_junk(&member.path))
            .all(|member| {
                member.path.starts_with(&root)
                    || (member.kind != MemberKind::Folder && member.path.components().count() == 1)
            });
        if root.components().count() != 1 || !only {
            return Err(AddError::NoSkin);
        }
    }
    let mut chosen = Chosen {
        root,
        ..Chosen::default()
    };
    for member in &members {
        let relative = member.path.strip_prefix(&chosen.root).ok();
        let taken = relative.filter(|relative| {
            member.kind == MemberKind::File && !is_junk(&member.path) && is_taken(relative)
        });
        if let Some(relative) = taken {
            chosen.bytes = chosen.bytes.saturating_add(member.size);
            chosen.files.push(relative.to_path_buf());
        } else if member.kind != MemberKind::Folder {
            chosen.left_out.push(slashed(&member.path));
        } else if is_junk(&member.path) && !member.path.parent().is_some_and(is_junk) {
            chosen.left_out.push(format!("{}/", slashed(&member.path)));
        }
    }
    Ok(chosen)
}

/// Refuses a `skin.toml` that cannot be read at all, and returns the name it
/// gives.
fn check_toml(folder: &Path) -> Result<Option<String>, AddError> {
    let text = load::read(&folder.join("skin.toml"), "skin.toml", MAX_TOML_BYTES)
        .map_err(AddError::BrokenToml)?;
    let Some(text) = text else {
        return Ok(None);
    };
    let (skin, messages) = parse::parse(&text, "skin.toml");
    if text.parse::<toml::Table>().is_err() {
        return Err(AddError::BrokenToml(messages.join(" ")));
    }
    Ok(skin.name)
}

fn summarize(
    name: String,
    loaded: &Loaded,
    chosen: &Chosen,
    folder: &Path,
    skins: &Path,
    builtins: &[Builtin],
) -> Summary {
    let skin = &loaded.skin;
    let both = skin.accent.is_some() || skin.mark.is_some();
    let mut pictures: Vec<&str> = loaded
        .pictures
        .values()
        .map(|placed| placed.name.as_str())
        .collect();
    pictures.sort_unstable();
    pictures.dedup();
    // The files are named as they are in the skin, not as they are staged.
    let staged = format!("{STAGED}/");
    let mut problems: Vec<String> = loaded
        .messages
        .iter()
        .map(|message| shown(&message.replace(&staged, ""), MAX_SHOWN_LINE))
        .collect();
    if let Some(base) = &skin.base {
        let known = base == DESKTOP
            || base == ADWAITA
            || builtins.iter().any(|builtin| builtin.id == base)
            || custom_skins(skins, &[]).iter().any(|(id, _)| id == base);
        if !known {
            problems.push(
                // Translators: {name} is the name of a skin.
                gettext("No skin named \u{201c}{name}\u{201d} was found.")
                    .fill(&[("name", &shown(base, MAX_SHOWN_NAME))]),
            );
        }
    }
    // A skin may name thousands of files that are not there.
    problems.truncate(MAX_LISTED);
    Summary {
        name,
        light: both || !skin.light.is_empty(),
        dark: both || !skin.dark.is_empty(),
        pictures: pictures.len(),
        icons: loaded.icons.files.len(),
        style_sheet: folder.join("skin.css").is_file(),
        left_out: chosen
            .left_out
            .iter()
            .take(MAX_LISTED)
            .map(|name| shown(name, MAX_SHOWN_LINE))
            .collect(),
        left_out_count: chosen.left_out.len(),
        problems,
    }
}

/// The file name of an archive without its extensions.
fn archive_stem(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let lower = name.to_ascii_lowercase();
    [
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.zstd",
        ".tgz",
        ".tbz2",
        ".txz",
        ".tar",
        ".zip",
    ]
    .iter()
    .find(|suffix| lower.ends_with(*suffix))
    .and_then(|suffix| name.get(..name.len() - suffix.len()))
    .unwrap_or(&name)
    .to_owned()
}

/// A folder name for the skin called `name` that every system takes: no
/// separators or characters Windows refuses, no leading or trailing dot or
/// space, no device name, at most [`MAX_FOLDER_NAME`] bytes.
pub fn safe_folder_name(name: &str) -> String {
    let mut safe = String::new();
    for c in name.chars() {
        let c = if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')' | '\'') {
            c
        } else {
            '-'
        };
        if safe.len() + c.len_utf8() > MAX_FOLDER_NAME {
            break;
        }
        if !(c == '-' && safe.ends_with('-')) {
            safe.push(c);
        }
    }
    let safe = safe.trim_matches([' ', '.', '-']);
    if safe.is_empty() {
        return "skin".to_owned();
    }
    let stem_end = safe.find('.').unwrap_or(safe.len());
    let stem = safe[..stem_end].trim_end_matches(' ');
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem))
    {
        return format!("{}_{}", &safe[..stem.len()], &safe[stem.len()..]);
    }
    safe.to_owned()
}

/// The folder name of your skin that has the folder or shown name of a new one,
/// whatever the case.
fn same_name(skins: &Path, folder: &str, name: &str, builtins: &[Builtin]) -> Option<String> {
    let known = custom_skins(skins, builtins);
    let folder = folder.to_lowercase();
    let name = name.to_lowercase();
    known
        .iter()
        .find(|(id, _)| id.to_lowercase() == folder)
        .or_else(|| known.iter().find(|(_, shown)| shown.to_lowercase() == name))
        .map(|(id, _)| id.clone())
}

/// `name`, or with a number added: not the folder of anything in `skins`,
/// whatever the case, nor a built-in id.
fn free_name(skins: &Path, name: &str, builtins: &[Builtin]) -> Result<String, AddError> {
    let mut taken: Vec<String> = fs::read_dir(skins)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
        .collect();
    taken.extend([DESKTOP, ADWAITA].map(str::to_owned));
    taken.extend(builtins.iter().map(|builtin| builtin.id.to_lowercase()));
    let mut candidate = name.to_owned();
    let mut number = 1_u32;
    while taken.contains(&candidate.to_lowercase()) {
        number += 1;
        candidate = format!("{name} {number}");
    }
    Ok(candidate)
}
