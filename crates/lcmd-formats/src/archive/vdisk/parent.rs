//! Parent chains of differencing and snapshot images (why it works
//! this way: `docs/DISK_IMAGES.md`): finding the parent image a container names
//! ([`super::ParentLink`]), checking it, and joining the chain into one disk.
//!
//! A container whose image has a parent returns its disk with a
//! [`ParentLink`] ([`Disk::with_parent_link`]): the paths stored in the image,
//! the identities the parent must have and its format if the image says.
//! [`resolve`] finds the parent of a local image, then the parent's parent,
//! and so on:
//!
//! 1. Candidate paths, in this order ([`candidates`]): each stored relative
//!    path against the child's folder; each stored absolute path (on Windows
//!    a drive-letter path as it is; elsewhere Windows paths count by their
//!    file name only; network paths `\\server\share` never); the bare file
//!    name in the child's folder, then in the folder above it (`VirtualBox`
//!    keeps `Snapshots/` below the base image). When none of them is the
//!    parent and the disk has a [`ParentScan`] (formats that name their
//!    parent by identity: VDI), the files of those two folders named like it
//!    whose header holds the identity ([`scanned`]; at most
//!    [`MAX_FOLDER_SCAN`] names and [`MAX_SCANNED_HEADERS`] headers read).
//! 2. A candidate must be a regular local file after following symbolic
//!    links: its type is checked before it is opened (`stat`), so a device,
//!    FIFO or socket is never opened (opening a FIFO blocks; `/dev/zero`
//!    never ends), and the opened file is checked again (on Linux it is
//!    opened with `O_NONBLOCK`). Paths are opened by the operating system
//!    only, never through the archive layer, so a parent is never inside an
//!    archive; an image that is itself inside an archive has no parents
//!    found. The candidate must probe as a container (its format hint
//!    first), open, and have every identity the link names; the first that
//!    does is the parent (identities of one kind are alternatives: one of
//!    them is enough; one of every kind present is needed). A link without
//!    identities (nothing to verify: a raw format hint, QCOW2 backing files) accepts only files named like
//!    disk images (a suffix of a registered container: `.img`, `.raw`,
//!    `.qcow2` …): otherwise a hostile image could name any readable file
//!    (`~/.ssh/id_ed25519`, by an absolute path or one with `..`) as its raw
//!    parent, show its bytes and copy them into the image when it is
//!    written ([`NAME_RULE`]).
//! 3. Chains are at most [`MAX_CHAIN`] images deep (the child included). A
//!    file reached twice (the same [`FileId`]: device and inode, or volume
//!    serial number and file index on Windows) is a loop.
//! 4. Refusals ([`super::Refusal`] in the category
//!    [`Category::ParentImage`]): "Parent image missing" lists the stored
//!    references and every path tried with why it was not used; "Parent
//!    image changed after the snapshot" names the identity expected and the
//!    one found. A parent whose file was modified at another time than the
//!    image says ([`Disk::parent_modified`], VHD), or whose version is not
//!    the one the image says ([`Disk::parent_version`], VDI), is noted in the
//!    image facts ([`Resolved::notes`]), not refused.
//!
//! The parents found ([`Resolved`]) may be locked (encrypted): the caller
//! unlocks them as it unlocks the child (images that share a key store
//! unlock once: [`ChainKeys`]), then [`assemble`] gives the child
//! its parent disk ([`Disk::with_parent`]), whose image file stays open
//! ([`PinnedFile`]: every reader has its own position in it). Only the top
//! image of a chain is ever written; [`child_of`] finds an image whose
//! parent is the one about to be written (in its folder and the folder's
//! direct subfolders), which refuses the write.
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::file_id::FileId;
use crate::i18n::{Fill, gettext};
use crate::n_;
use crate::vfs::{CancelToken, ReadSeek};
use lcmd_vfs::time::{DEFAULT_TIME_PATTERN, Utc, format_time};

use super::container::{ContainerInput, ContainerKind, ContainerProbe, MAX_FOLDER_SCAN, Siblings};
use super::crypt::{Decryption, LockedImage};
use super::device::{ChainEntry, Disk, Identity, ParentDisk, ParentImage, ParentLink, ParentScan};
use super::diagnosis::{Category, Fact, Item, ParentProblem, Refusal};
use super::{DEEP_AT, DEEP_BYTES, DiskError, HEAD_BYTES, TAIL_BYTES};

/// Why a candidate of a link without identities is not used when its name
/// is not that of a disk image (English, for the report).
pub const NAME_RULE: &str =
    "a parent without an identity must have a disk image name (.img, .raw, …)";

/// Most images in a chain, the child included.
pub const MAX_CHAIN: usize = 64;
/// Most stored paths of a link looked at.
const MAX_STORED_PATHS: usize = 16;
/// Longest stored path looked at, in bytes.
const MAX_STORED_PATH: usize = 4096;
/// Most headers of files read when looking for a parent by its identity
/// ([`ParentScan`]).
pub const MAX_SCANNED_HEADERS: usize = 1024;

/// An image file opened once and read at positions: every reader made from
/// it ([`ParentImage::open`]) has its own position.
#[derive(Clone, Debug)]
pub struct PinnedFile(Arc<File>);

impl PinnedFile {
    /// The file `file`, opened and checked (see [`inspect`]).
    pub(super) fn new(file: File) -> Self {
        Self(Arc::new(file))
    }

    /// A reader of the file at its start.
    pub fn reader(&self) -> PinnedReader {
        PinnedReader {
            file: self.0.clone(),
            position: 0,
        }
    }
}

impl ParentImage for PinnedFile {
    fn open(&self) -> io::Result<Box<dyn ReadSeek + Send>> {
        Ok(Box::new(self.reader()))
    }
}

/// `Read + Seek` over a [`PinnedFile`] with a position of its own.
#[derive(Debug)]
pub struct PinnedReader {
    file: Arc<File>,
    position: u64,
}

impl Read for PinnedReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        let count = std::os::unix::fs::FileExt::read_at(&*self.file, buffer, self.position)?;
        #[cfg(windows)]
        let count = std::os::windows::fs::FileExt::seek_read(&*self.file, buffer, self.position)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for PinnedReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.file.metadata()?.len().checked_add_signed(delta),
        };
        self.position =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        Ok(self.position)
    }
}

/// A parent image found for a link: where, its open file and its disk (as
/// its container opened it: locked when it is encrypted, with a
/// [`ParentLink`] of its own when it has a parent in turn).
#[derive(Debug)]
pub struct Resolved {
    pub path: PathBuf,
    pub file: PinnedFile,
    /// The size of the file.
    pub len: u64,
    pub kind: ContainerKind,
    pub disk: Disk,
    /// What the image facts note about it (a parent modified at another
    /// time than its child says, see [`modified_note`]).
    pub notes: Vec<Fact>,
    id: FileId,
}

impl Resolved {
    /// The image, for display.
    pub fn entry(&self) -> ChainEntry {
        ChainEntry {
            format: self.kind.container().label(),
            kind: self.kind.kind(),
            path: self.path.clone(),
            file_size: self.len,
            disk_size: self.disk.size,
            identity: self.disk.identities().first().cloned(),
        }
    }
}

/// The image `entry` in one line, for display (translated): "base.vhd – VHD
/// disk image – 2 MiB – UUID …".
pub fn entry_text(entry: &ChainEntry) -> String {
    let mut parts = vec![
        entry.path.display().to_string(),
        gettext(entry.format),
        super::size_text(entry.file_size),
    ];
    parts.extend(entry.identity.as_ref().map(ToString::to_string));
    parts.join(" – ")
}

/// The facts listing a chain, the child (`child`) first, for the image facts
/// of a diagnosis.
pub fn chain_facts(child: &ChainEntry, parents: &[ChainEntry]) -> Vec<Fact> {
    std::iter::once(child)
        .chain(parents)
        .enumerate()
        .map(|(index, entry)| {
            Fact::new(
                n_!("Image chain"),
                format!("{}. {}", index + 1, entry_text(entry)),
            )
        })
        .collect()
}

/// Whether `stored` is a Windows absolute path (`C:\`, `C:/`).
fn is_drive_path(stored: &str) -> bool {
    let bytes = stored.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// The candidate paths of `link` for an image in the folder `dir`, in the
/// order they are tried (see the module documentation), without repeats.
fn candidates(link: &ParentLink, dir: &Path) -> Vec<PathBuf> {
    let mut relative = Vec::new();
    let mut absolute = Vec::new();
    let mut names = Vec::new();
    for stored in link.paths.iter().take(MAX_STORED_PATHS) {
        if stored.is_empty() || stored.len() > MAX_STORED_PATH || stored.contains('\0') {
            continue;
        }
        let parts: Vec<&str> = stored
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if let Some(name) = parts.last().filter(|name| Siblings::is_plain_name(name)) {
            names.push((*name).to_owned());
        }
        let network = stored.starts_with("\\\\") || stored.starts_with("//");
        if network {
            // Opening a network path could reach out to a server (and send
            // it credentials): the file name only.
            continue;
        }
        if is_drive_path(stored) {
            if cfg!(windows) {
                absolute.push(PathBuf::from(stored));
            }
        } else if stored.starts_with(['/', '\\']) {
            if cfg!(unix) && stored.starts_with('/') {
                absolute.push(PathBuf::from(stored));
            }
        } else if parts.iter().all(|part| !part.contains(':')) && !parts.is_empty() {
            let mut path = dir.to_path_buf();
            path.extend(&parts);
            relative.push(path);
        }
    }
    let up = folder_above(dir);
    let mut all: Vec<PathBuf> = relative;
    all.extend(absolute);
    all.extend(names.iter().map(|name| dir.join(name)));
    if let Some(up) = up {
        all.extend(names.iter().map(|name| up.join(name)));
    }
    let mut unique = Vec::with_capacity(all.len());
    for path in all {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

/// The folder above the folder `dir` (`None` at the root).
fn folder_above(dir: &Path) -> Option<PathBuf> {
    match dir.parent() {
        _ if dir == Path::new(".") => Some(PathBuf::from("..")),
        Some(parent) if parent.as_os_str().is_empty() => Some(PathBuf::from(".")),
        Some(parent) => Some(parent.to_path_buf()),
        None => None,
    }
}

/// Paths looked at for a parent, with why they were not used (English).
type Tried = Vec<(PathBuf, String)>;

/// The files that may be the parent `scan` looks for, for an image in the
/// folder `dir`: in `dir`, then in the folder above, the regular files named
/// with its suffix (letter case ignored; sorted by name in each folder;
/// `skip` left out) whose header holds its identity. Also what was looked
/// at, for the refusal of a missing parent.
fn scanned(
    scan: &ParentScan,
    dir: &Path,
    skip: &[PathBuf],
    cancel: &CancelToken,
) -> Result<(Vec<PathBuf>, Tried), DiskError> {
    let mut found = Vec::new();
    let mut looked = Vec::new();
    let Some(end) = scan
        .at
        .checked_add(scan.bytes.len())
        .filter(|end| *end <= HEAD_BYTES && !scan.bytes.is_empty())
    else {
        return Ok((found, looked));
    };
    let mut names_left = MAX_FOLDER_SCAN;
    let mut headers_left = MAX_SCANNED_HEADERS;
    for folder in std::iter::once(dir.to_path_buf()).chain(folder_above(dir)) {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut names = Vec::new();
        for entry in entries {
            if names_left == 0 {
                break;
            }
            names_left -= 1;
            if cancel.is_cancelled() {
                return Err(DiskError::Cancelled);
            }
            let Ok(entry) = entry else { continue };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if ends_with_ignoring_case(&name, scan.suffix) {
                names.push(name);
            }
        }
        names.sort();
        let mut count = 0;
        for name in names {
            let path = folder.join(&name);
            if skip.contains(&path) {
                continue;
            }
            if headers_left == 0 {
                break;
            }
            headers_left -= 1;
            if cancel.is_cancelled() {
                return Err(DiskError::Cancelled);
            }
            count += 1;
            // Regular files only, opened without blocking.
            let Ok((file, _, _)) = inspect(&path) else {
                continue;
            };
            let mut head = [0; HEAD_BYTES];
            let read = read_some(
                &mut PinnedFile(Arc::new(file)).reader(),
                0,
                &mut head[..end],
            );
            if read.ok() == Some(end) && head[scan.at..end] == scan.bytes[..] {
                found.push(path);
            }
        }
        looked.push((
            folder,
            format!(
                "{count} files named *{} searched for the identity",
                scan.suffix
            ),
        ));
    }
    Ok((found, looked))
}

/// Whether the file name `name` ends with `suffix` (ASCII letter case
/// ignored) and is longer.
fn ends_with_ignoring_case(name: &str, suffix: &str) -> bool {
    name.len() > suffix.len()
        && name
            .get(name.len() - suffix.len()..)
            .is_some_and(|end| end.eq_ignore_ascii_case(suffix))
}

/// Opens `path` for reading without blocking on special files (`O_NONBLOCK`
/// on Linux; the caller checked it is a regular file before).
fn open_file(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed());
    }
    options.open(path)
}

/// Why `path` cannot be a parent image before it is probed (English, for
/// the report), or its open file, size and identity. (Also the check of the
/// other files a container opens by a stored name: QCOW2 external data
/// files.)
pub(super) fn inspect(path: &Path) -> Result<(File, u64, FileId), String> {
    let metadata = fs::metadata(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "not found".to_owned(),
        _ => error.to_string(),
    })?;
    if !metadata.is_file() {
        return Err(if metadata.is_dir() {
            "a folder".to_owned()
        } else {
            "not a regular file".to_owned()
        });
    }
    let id = FileId::of(path, &metadata).map_err(|error| error.to_string())?;
    let file = open_file(path).map_err(|error| error.to_string())?;
    // The file may have been replaced between the check and the open.
    let opened = file.metadata().map_err(|error| error.to_string())?;
    if !opened.is_file() {
        return Err("not a regular file".to_owned());
    }
    if FileId::of_file(&file).ok() != Some(id) {
        return Err("changed while it was opened".to_owned());
    }
    Ok((file, opened.len(), id))
}

/// Fills `buffer` from `reader` at `at` as far as it goes; the bytes read.
fn read_some(reader: &mut PinnedReader, at: u64, buffer: &mut [u8]) -> io::Result<usize> {
    reader.seek(SeekFrom::Start(at))?;
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// The container kind of the image `reader` of `len` bytes: the hint when
/// its probe accepts it, else the first of `containers` that does; a raw
/// hint is taken as it is, without probing (any file is a raw disk, and the
/// bytes of a raw disk are its guest's: they must not be taken for an image
/// with a parent of its own, as QEMU warns of format probing).
fn probe(
    reader: &mut PinnedReader,
    len: u64,
    hint: Option<ContainerKind>,
    containers: &[ContainerKind],
) -> io::Result<Option<ContainerKind>> {
    if hint == Some(ContainerKind::RAW) {
        return Ok(hint);
    }
    let mut head = [0; HEAD_BYTES];
    let head_len = read_some(reader, 0, &mut head)?;
    let mut tail = [0; TAIL_BYTES];
    let tail_len = if len >= TAIL_BYTES as u64 {
        read_some(reader, len - TAIL_BYTES as u64, &mut tail)?
    } else {
        0
    };
    let mut deep = [0; DEEP_BYTES];
    let deep_len = if len >= DEEP_AT + DEEP_BYTES as u64 {
        read_some(reader, DEEP_AT, &mut deep)?
    } else {
        0
    };
    let found = ContainerProbe {
        head: &head[..head_len],
        tail: &tail[..tail_len],
        deep: &deep[..deep_len],
        len,
    };
    Ok(hint
        .into_iter()
        .chain(containers.iter().copied())
        .find(|kind| kind.container().probe(&found)))
}

/// Whether `disk` has the identities of `link`: identities of one kind are
/// alternatives (a VHDX parent may have either of two `DataWriteGuid`s), so
/// for every kind the link names `disk` must have at least one of them.
fn identities_match(link: &ParentLink, disk: &Disk) -> bool {
    link.identities.iter().all(|wanted| {
        link.identities
            .iter()
            .filter(|other| other.kind == wanted.kind)
            .any(|other| disk.identities().contains(other))
    })
}

fn refusal(problem: ParentProblem, message: String, items: Vec<Item>) -> DiskError {
    Refusal {
        category: Category::ParentImage(problem),
        message,
        items,
        facts: Vec::new(),
    }
    .into()
}

/// The stored references of `link`, as items.
fn stored_items(link: &ParentLink) -> Vec<Item> {
    let mut items: Vec<Item> = link
        .paths
        .iter()
        .take(MAX_STORED_PATHS)
        .map(|path| {
            Item::new(
                "stored reference",
                path.chars().take(MAX_STORED_PATH).collect::<String>(),
            )
        })
        .collect();
    items.extend(
        link.identities
            .iter()
            .map(|identity| Item::new("expected identity", identity.to_string())),
    );
    if let Some(format) = link.format {
        items.push(Item::new("expected format", format.kind()));
    }
    items
}

/// The file name of the parent `link` names, for messages (`None`: it
/// names no path).
fn wanted_name(link: &ParentLink) -> Option<String> {
    link.paths
        .iter()
        .find_map(|path| {
            path.rsplit(['/', '\\'])
                .next()
                .filter(|name| !name.is_empty())
        })
        .map(|name| name.chars().take(255).collect())
}

/// The refusal of a parent that is not found: the stored references and
/// every path tried, with why it was not used. `by_identity`: the parent was
/// also looked for by its identity ([`ParentScan`]), so a link without paths
/// still names it.
fn missing(
    link: &ParentLink,
    tried: &[(PathBuf, String)],
    note: Option<&str>,
    by_identity: bool,
) -> DiskError {
    let mut items = stored_items(link);
    items.extend(
        tried
            .iter()
            .map(|(path, why)| Item::new("tried", format!("{}: {why}", path.display()))),
    );
    if let Some(note) = note {
        items.push(Item::new("note", note));
    }
    refusal(
        ParentProblem::Missing,
        match (
            wanted_name(link),
            link.identities.first().filter(|_| by_identity),
        ) {
            // Translators: {name} is the file name of a disk image.
            (Some(name), _) => {
                gettext("The parent image {name} of this differencing image was not found")
                    .fill(&[("name", &name)])
            }
            // Translators: {identity} identifies a disk image, such as
            // "UUID 1234…".
            (None, Some(identity)) => {
                gettext("The parent image with {identity} of this differencing image was not found")
                    .fill(&[("identity", &identity)])
            }
            (None, None) => gettext("This differencing image does not name its parent image"),
        },
        items,
    )
}

/// The refusal of a disk whose parent was not looked for (opened without
/// resolving its chain).
pub fn unresolved(link: &ParentLink) -> DiskError {
    missing(
        link,
        &[],
        Some("the parent image was not looked for"),
        false,
    )
}

/// A candidate checked as a parent.
enum Checked {
    Found(Box<Resolved>),
    /// Not usable: why (English, for the report).
    Unusable(String),
    /// A disk image with other identities than the link's.
    Changed(Vec<Identity>),
    /// A disk image whose container refuses it.
    Unreadable(String),
}

/// Checks the candidate `path` for `link` (files in `seen` are a loop).
fn check(
    path: &Path,
    link: &ParentLink,
    containers: &[ContainerKind],
    seen: &[FileId],
) -> Result<Checked, DiskError> {
    let (file, len, id) = match inspect(path) {
        Ok(opened) => opened,
        Err(why) => return Ok(Checked::Unusable(why)),
    };
    if link.identities.is_empty() && !named_like_image(path, containers) {
        return Ok(Checked::Unusable(NAME_RULE.to_owned()));
    }
    if seen.contains(&id) {
        return Err(refusal(
            ParentProblem::Loop,
            // Translators: {file} is the path of a disk image file.
            gettext("The parent images of this disk image form a loop at {file}")
                .fill(&[("file", &path.display())]),
            vec![Item::new("reached again", path.display().to_string())],
        ));
    }
    let file = PinnedFile(Arc::new(file));
    let mut reader = file.reader();
    let Some(kind) = probe(&mut reader, len, link.format, containers)? else {
        return Ok(Checked::Unusable("not a disk image".to_owned()));
    };
    let siblings = Siblings::of(path);
    let opened = kind.container().open(&mut ContainerInput {
        image: &mut reader,
        len,
        siblings: siblings.as_ref(),
    });
    let disk = match opened {
        Ok(disk) => disk,
        Err(DiskError::Cancelled) => return Err(DiskError::Cancelled),
        Err(error) => {
            return Ok(Checked::Unreadable(
                super::diagnosis::classify(&error).message,
            ));
        }
    };
    if !identities_match(link, &disk) {
        return Ok(Checked::Changed(disk.identities().to_vec()));
    }
    Ok(Checked::Found(Box::new(Resolved {
        path: path.to_path_buf(),
        file,
        len,
        kind,
        disk,
        notes: Vec::new(),
        id,
    })))
}

/// The parent of the image at `child` that `link` names (or that `scan`
/// finds when no stored path leads to it): the first candidate that is a
/// usable parent, or the refusal.
fn find(
    link: &ParentLink,
    scan: Option<&ParentScan>,
    child: &Path,
    containers: &[ContainerKind],
    seen: &[FileId],
    cancel: &CancelToken,
) -> Result<Resolved, DiskError> {
    let dir = match child.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut tried: Tried = Vec::new();
    let mut changed = None;
    let mut unreadable = None;
    let mut consider = |path: PathBuf, tried: &mut Tried| {
        if cancel.is_cancelled() {
            return Err(DiskError::Cancelled);
        }
        match check(&path, link, containers, seen)? {
            Checked::Found(found) => return Ok(Some(*found)),
            Checked::Unusable(why) => tried.push((path, why)),
            Checked::Changed(found) => {
                tried.push((path.clone(), "other identity".to_owned()));
                changed.get_or_insert((path, found));
            }
            Checked::Unreadable(why) => {
                tried.push((path.clone(), why.clone()));
                unreadable.get_or_insert((path, why));
            }
        }
        Ok(None)
    };
    for path in candidates(link, &dir) {
        if let Some(found) = consider(path, &mut tried)? {
            return Ok(found);
        }
    }
    if let Some(scan) = scan {
        let skip: Vec<PathBuf> = tried.iter().map(|(path, _)| path.clone()).collect();
        let (paths, looked) = scanned(scan, &dir, &skip, cancel)?;
        for path in paths {
            if let Some(found) = consider(path, &mut tried)? {
                return Ok(found);
            }
        }
        tried.extend(looked);
    }
    if let Some((path, found)) = changed {
        let expected: Vec<String> = link.identities.iter().map(ToString::to_string).collect();
        let found_text: Vec<String> = found.iter().map(ToString::to_string).collect();
        let found_text = if found_text.is_empty() {
            gettext("none")
        } else {
            found_text.join(", ")
        };
        let mut items = stored_items(link);
        items.push(Item::new("parent image", path.display().to_string()));
        items.extend(
            found
                .iter()
                .map(|identity| Item::new("found identity", identity.to_string())),
        );
        return Err(refusal(
            ParentProblem::Changed,
            // Translators: {file} is the path of a disk image file;
            // {expected} and {found} are identifiers such as "UUID 1234…".
            gettext(
                "The parent image {file} changed after the snapshot: this image expects {expected}, the parent has {found}",
            )
            .fill(&[
                ("file", &path.display()),
                ("expected", &expected.join(", ")),
                ("found", &found_text),
            ]),
            items,
        ));
    }
    if let Some((path, why)) = unreadable {
        let mut items = stored_items(link);
        items.push(Item::new("parent image", path.display().to_string()));
        return Err(refusal(
            ParentProblem::Unreadable,
            // Translators: {file} is the path of a disk image file, {reason}
            // says what is wrong with it.
            gettext("The parent image {file} cannot be read: {reason}")
                .fill(&[("file", &path.display()), ("reason", &why)]),
            items,
        ));
    }
    Err(missing(link, &tried, None, scan.is_some()))
}

/// The parents of `child`, the disk of the image at `image` (`None`: inside
/// an archive), the nearest first, probed among `containers`; empty when it
/// has no [`ParentLink`].
pub fn resolve(
    child: &Disk,
    image: Option<&Path>,
    containers: &[ContainerKind],
    cancel: &CancelToken,
) -> Result<Vec<Resolved>, DiskError> {
    let Some(first) = child.parent_link() else {
        return Ok(Vec::new());
    };
    let Some(image) = image else {
        return Err(missing(
            first,
            &[],
            Some(
                "the image is inside an archive: parent images are looked for next to local images only",
            ),
            child.parent_scan().is_some(),
        ));
    };
    let mut seen = Vec::new();
    if let Ok(id) = FileId::of_path(image) {
        seen.push(id);
    }
    let mut chain: Vec<Resolved> = Vec::new();
    let mut link = first.clone();
    let mut modified = child.parent_modified();
    let mut scan = child.parent_scan().cloned();
    let mut version = child.parent_version().cloned();
    let mut current = image.to_path_buf();
    loop {
        if cancel.is_cancelled() {
            return Err(DiskError::Cancelled);
        }
        // The child and the parents so far, and one more.
        if chain.len() + 2 > MAX_CHAIN {
            return Err(refusal(
                ParentProblem::TooLong,
                // Translators: {max} is a number of disk image files.
                gettext("The parent chain of this disk image is longer than {max} images")
                    .fill(&[("max", &MAX_CHAIN)]),
                vec![Item::new("last image", current.display().to_string())],
            ));
        }
        let mut found = find(&link, scan.as_ref(), &current, containers, &seen, cancel)?;
        seen.push(found.id);
        found.notes.extend(modified_note(modified, &found));
        found.notes.extend(version_note(version.as_ref(), &found));
        modified = found.disk.parent_modified();
        scan = found.disk.parent_scan().cloned();
        version = found.disk.parent_version().cloned();
        current.clone_from(&found.path);
        let next = found.disk.parent_link().cloned();
        chain.push(found);
        match next {
            Some(next) => link = next,
            None => return Ok(chain),
        }
    }
}

/// The note on the parent `found` when its child says it was last modified
/// at `expected` (whole seconds, as VHD stores them) and its file was
/// modified at another time: tools rewrite parents and copies change their
/// times, so this is no refusal (the identity decides).
fn modified_note(expected: Option<SystemTime>, found: &Resolved) -> Option<Fact> {
    let expected = expected?;
    let actual = found.file.0.metadata().ok()?.modified().ok()?;
    let seconds = |time: SystemTime| {
        time.duration_since(UNIX_EPOCH)
            .map_or(0, |after| after.as_secs())
    };
    if seconds(expected) == seconds(actual) {
        return None;
    }
    let text = |time: SystemTime| format!("{} UTC", format_time(&Utc, time, DEFAULT_TIME_PATTERN));
    Some(Fact::new(
        n_!("Parent time stamp"),
        // Translators: {file} is the path of a disk image file; {expected}
        // and {found} are times such as "2026-12-12 10:00:00 UTC".
        gettext(
            "The parent image {file} was modified at {found}, not at {expected} as its child image says; it may have changed after the snapshot",
        )
        .fill(&[
            ("file", &found.path.display()),
            ("found", &text(actual)),
            ("expected", &text(expected)),
        ]),
    ))
}

/// The note on the parent `found` when its child says it was made from the
/// parent's version `expected` (VDI: `uuidParentModify`) and the parent has
/// another one: it was written after the snapshot (or by a tool that changes
/// the version on every write), which is no refusal (the identity decides).
fn version_note(expected: Option<&Identity>, found: &Resolved) -> Option<Fact> {
    let expected = expected?;
    let actual = found.disk.version()?;
    if actual == expected {
        return None;
    }
    Some(Fact::new(
        n_!("Parent version"),
        // Translators: {file} is the path of a disk image file; {expected}
        // and {found} are identifiers such as "uuidModify 1234…".
        gettext(
            "The parent image {file} has {found}, not {expected} as its child image says; it may have changed after the snapshot",
        )
        .fill(&[
            ("file", &found.path.display()),
            ("found", &actual.to_string()),
            ("expected", &expected.to_string()),
        ]),
    ))
}

/// `child` with the parents of `chain` (from [`resolve`], unlocked where
/// they were locked), the nearest first.
pub fn assemble(child: Disk, chain: Vec<Resolved>) -> Disk {
    let mut below: Option<ParentDisk> = None;
    for resolved in chain.into_iter().rev() {
        let entry = Arc::new(resolved.entry());
        let mut disk = resolved.disk;
        if let Some(parent) = below.take() {
            disk = disk.with_parent(parent);
        }
        below = Some(ParentDisk {
            disk: Arc::new(disk),
            image: Arc::new(resolved.file),
            entry,
        });
    }
    match below {
        Some(parent) => child.with_parent(parent),
        None => child,
    }
}

/// Whether the file name of `path` ends with the suffix of a registered
/// container or of one of `containers` (letter case ignored).
fn named_like_image(path: &Path, containers: &[ContainerKind]) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lowercase = name.to_lowercase();
    super::has_disk_suffix(&lowercase) || has_suffix(containers, &lowercase)
}

/// Whether `lowercase` ends with a suffix of one of `containers`.
fn has_suffix(containers: &[ContainerKind], lowercase: &str) -> bool {
    containers.iter().any(|kind| {
        kind.container()
            .suffixes()
            .iter()
            .any(|suffix| lowercase.len() > suffix.len() && lowercase.ends_with(suffix))
    })
}

/// An image whose parent is the image at `image` (a local file): one in its
/// folder or the folder's direct subfolders (names with the suffix of one of
/// `containers`; at most [`MAX_FOLDER_SCAN`] names in all), whose
/// [`ParentLink`] resolves to it. Writing the image would break that child.
pub fn child_of(
    image: &Path,
    containers: &[ContainerKind],
    cancel: &CancelToken,
) -> Result<Option<PathBuf>, DiskError> {
    let own = FileId::of_path(image)?;
    let dir = match image.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut budget = MAX_FOLDER_SCAN;
    let mut folders = vec![dir];
    let mut index = 0;
    while index < folders.len() {
        let folder = folders[index].clone();
        let top = index == 0;
        index += 1;
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            if budget == 0 {
                return Ok(None);
            }
            budget -= 1;
            if cancel.is_cancelled() {
                return Err(DiskError::Cancelled);
            }
            let Ok(entry) = entry else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                // Direct subfolders only (symbolic links to folders are not
                // followed).
                if top {
                    folders.push(path);
                }
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_lowercase) else {
                continue;
            };
            if !has_suffix(containers, &name) {
                continue;
            }
            if names_parent(&path, &own, containers, cancel)? {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

/// Whether the image at `path` has a parent link that resolves to the file
/// `own`.
fn names_parent(
    path: &Path,
    own: &FileId,
    containers: &[ContainerKind],
    cancel: &CancelToken,
) -> Result<bool, DiskError> {
    let Ok((file, len, id)) = inspect(path) else {
        return Ok(false);
    };
    if id == *own {
        return Ok(false);
    }
    let file = PinnedFile(Arc::new(file));
    let mut reader = file.reader();
    let Ok(Some(kind)) = probe(&mut reader, len, None, containers) else {
        return Ok(false);
    };
    let siblings = Siblings::of(path);
    let disk = match kind.container().open(&mut ContainerInput {
        image: &mut reader,
        len,
        siblings: siblings.as_ref(),
    }) {
        Ok(disk) => disk,
        Err(DiskError::Cancelled) => return Err(DiskError::Cancelled),
        Err(_) => return Ok(false),
    };
    let Some(link) = disk.parent_link() else {
        return Ok(false);
    };
    match find(link, disk.parent_scan(), path, containers, &[id], cancel) {
        Ok(found) => Ok(found.id == *own),
        Err(DiskError::Cancelled) => Err(DiskError::Cancelled),
        Err(_) => Ok(false),
    }
}

/// The keys of the encrypted images of a chain, by the digest of their
/// lock ([`LockedImage::header_digest`]): the images of a chain may share one
/// key store (the snapshots of an encrypted `VirtualBox` disk use their
/// base's), so one password unlocks them all and the key is derived once.
#[derive(Default)]
pub struct ChainKeys(Vec<([u8; 32], Decryption)>);

impl std::fmt::Debug for ChainKeys {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "ChainKeys({} keys)", self.0.len())
    }
}

impl ChainKeys {
    /// Remembers the key of `unlocked`, the disk that `lock` locked.
    pub fn remember(&mut self, lock: &dyn LockedImage, unlocked: &Disk) {
        let digest = lock.header_digest();
        if let Some(decryption) = unlocked.decryption()
            && !self.0.iter().any(|(known, _)| *known == digest)
        {
            self.0.push((digest, decryption.clone()));
        }
    }

    /// The locked `disk` unlocked with a key remembered for a lock like its
    /// own, if there is one.
    pub fn unlock(&self, disk: &Disk) -> Option<Disk> {
        let lock = disk.lock()?;
        let digest = lock.header_digest();
        self.0
            .iter()
            .find(|(known, _)| *known == digest)
            .map(|(_, decryption)| disk.unlocked(decryption.clone()))
    }
}

/// The refusal to write an image that is the parent of `child`.
pub fn parent_refusal(child: &Path) -> DiskError {
    let name = child.file_name().map_or_else(
        || child.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    refusal(
        ParentProblem::HasChildren,
        // Translators: {child} is the file name of a disk image.
        gettext(
            "This image is the parent of {child}; change the newest image of the chain instead",
        )
        .fill(&[("child", &name)]),
        vec![Item::new("child image", child.display().to_string())],
    )
}

#[cfg(test)]
#[path = "parent_tests.rs"]
pub(crate) mod tests;
