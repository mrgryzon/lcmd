//! Deleting members of a TAR archive ([`super::DeleteFromZip`]).
//!
//! The archive is read three times: to find out what has to be done, to write
//! the new one beside it, and that one to check it before it takes the place of
//! the old one.
//!
//! A member that stays is written with the bytes it has: its header (names,
//! owner, times, device numbers, sparse map), its extension headers and its
//! data. Global PAX headers stay where they are. Only hard links to what goes are
//! changed: the first that stays gets the data, with the header of the member
//! that held it (all names of a file share its mode, owner and times), and the
//! ones after it link to that one ([`Step`]).
//!
//! What cannot be kept is refused: data behind the end of the archive (another
//! archive, a signature), and sparse files whose map does not fit their header,
//! behind which the next member is not found.
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::fileops::fault::{self, Point};
use crate::i18n::gettext;
use crate::jobs::{JobCtx, JobPhase, Plan};
use crate::tar_headers::{Extensions, NameField, RawHeader, Resolved, set_name};
use crate::vfs::archive::is_trailing_data;
use crate::vfs::archive::member_names::MemberNames;
use crate::{Location, VfsError};

use super::PackFormat;
use super::external::{advance_file, copy_cancellable};
use super::names::{invalid, io_error};
use super::pack::{PartialFile, partial_file};
use super::rewrite::compressed_to;
use super::tar_extract::{refuse_sparse_blocks, tar_stream};

const BLOCK: usize = 512;

/// What becomes of a member.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Drop,
    /// Stays as it is.
    Keep,
    /// A hard link that now leads to the member stored under this name.
    Relink(Vec<u8>),
    /// A hard link that takes over the data with this number.
    Carry(usize),
}

/// The members of an archive in their order: which data each path stands for,
/// as the archive browser sees it, and what becomes of each.
///
/// Every member that is neither a folder nor a hard link is data, numbered from
/// 0; a hard link to a device or symbolic link stands for that.
struct Members {
    excluded: HashSet<PathBuf>,
    names: MemberNames,
    count: usize,
    /// The data at each path so far.
    data: HashMap<PathBuf, usize>,
    /// The stored names of the members that stay, by their data.
    holders: HashMap<usize, VecDeque<Box<[u8]>>>,
}

impl Members {
    fn without(excluded: &[PathBuf]) -> Self {
        Self {
            excluded: excluded.iter().cloned().collect(),
            names: MemberNames::native().replacing(),
            count: 0,
            data: HashMap::new(),
            holders: HashMap::new(),
        }
    }

    fn goes(&self, path: &Path) -> bool {
        path.ancestors()
            .any(|ancestor| !ancestor.as_os_str().is_empty() && self.excluded.contains(ancestor))
    }

    /// The name of a member that stays and still stands for `data`, but not of
    /// one at `own`.
    fn holder(&mut self, data: usize, own: Option<&Path>) -> Option<Vec<u8>> {
        let holders = self.holders.get_mut(&data)?;
        let mut index = 0;
        while let Some(name) = holders.get(index) {
            let path = self.names.lookup(name);
            if path.as_ref().and_then(|path| self.data.get(path)) != Some(&data) {
                // Stored again since: it never stands for this data again.
                holders.remove(index);
            } else if path.as_deref() == own {
                index += 1;
            } else {
                return Some(name.to_vec());
            }
        }
        None
    }

    /// The next member of the archive: what becomes of it, and the data it
    /// stands for (none: a folder, or a link to nothing).
    fn next(&mut self, member: &Resolved, header: &tar::Header) -> (Step, Option<usize>) {
        let kind = header.entry_type();
        // Before the link takes its own name.
        let linked = member
            .link
            .as_deref()
            .filter(|_| kind.is_hard_link())
            .and_then(|link| self.names.lookup(link));
        let data = if kind.is_hard_link() {
            linked
                .as_ref()
                .and_then(|path| self.data.get(path).copied())
        } else if kind.is_dir() {
            None
        } else {
            self.count += 1;
            Some(self.count - 1)
        };
        // A member whose name cannot be shown is not listed, so nobody can have
        // chosen it.
        let path = self
            .names
            .place_tracked(&member.path, kind.is_dir())
            .ok()
            .map(|placement| placement.path);
        let step = if path.as_deref().is_some_and(|path| self.goes(path)) {
            Step::Drop
        } else {
            match (linked, data) {
                (Some(linked), Some(data)) if self.goes(&linked) => self
                    .holder(data, path.as_deref())
                    .map_or(Step::Carry(data), Step::Relink),
                _ => Step::Keep,
            }
        };
        if let Some(path) = path
            && !kind.is_dir()
        {
            if let Some(data) = data {
                self.data.insert(path, data);
                if step != Step::Drop {
                    let holders = self.holders.entry(data).or_default();
                    holders.push_back(member.path.clone().into());
                }
            } else {
                self.data.remove(&path);
            }
        }
        (step, data)
    }
}

/// Calls `visit` for each member of the TAR stream `input`, which it reads to
/// its end. Gives the headers that no member follows.
fn each_member<R: Read>(
    input: R,
    archive: &Path,
    ctx: &JobCtx,
    mut visit: impl FnMut(&mut tar::Entry<'_, R>, Resolved) -> Result<(), VfsError>,
) -> Result<(R, Vec<RawHeader>), VfsError> {
    let failed = |error: io::Error| invalid(archive, error.to_string());
    let max_entries = ctx.registry.archives().config().max_entries;
    let mut tar = tar::Archive::new(input);
    let mut extensions = Extensions::default();
    for (index, entry) in tar.entries().map_err(failed)?.raw(true).enumerate() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        if index >= max_entries {
            return Err(invalid(archive, "archive entry limit exceeded"));
        }
        let mut entry = entry.map_err(failed)?;
        if extensions.absorb(&mut entry).map_err(failed)? {
            continue;
        }
        let member = extensions.resolve(&entry).map_err(failed)?;
        refuse_sparse_blocks(entry.header(), archive)?;
        visit(&mut entry, member)?;
    }
    extensions.finish().map_err(failed)?;
    let mut input = tar.into_inner();
    nothing_follows(&mut input, archive, ctx)?;
    Ok((input, extensions.into_headers()))
}

/// Reads what follows the end marker of the archive: nothing but zeros, or the
/// new archive would lose it.
fn nothing_follows(input: &mut impl Read, archive: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    let other_data = || {
        invalid(
            archive,
            // Translators: why nothing can be deleted from a TAR archive: something else follows it in the same file.
            gettext(
                "other data follows the archive in its file, such as a second archive or a signature, and would be lost",
            ),
        )
    };
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        match input.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) if buffer[..count].iter().all(|&byte| byte == 0) => {}
            Ok(_) => return Err(other_data()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if is_trailing_data(&error) => return Err(other_data()),
            Err(error) => return Err(invalid(archive, error.to_string())),
        }
    }
}

/// What deleting takes, found by reading the archive once.
#[derive(Clone, Debug)]
pub(super) struct Deletion {
    /// The data hard links take over.
    carried: HashSet<usize>,
    /// Whether anything goes at all.
    any: bool,
    pub(super) plan: Plan,
}

/// Reads the archive to find out what deleting `members` takes; refuses what
/// could not be kept.
pub(super) fn plan(
    archive: &Path,
    format: PackFormat,
    members: &[PathBuf],
    ctx: &JobCtx,
) -> Result<Deletion, VfsError> {
    let file = File::open(archive).map_err(|error| io_error(archive, error))?;
    let input = tar_stream(archive, format, Box::new(file))?;
    let mut deletion = Deletion {
        carried: HashSet::new(),
        any: false,
        plan: Plan::default(),
    };
    let mut tree = Members::without(members);
    let mut sizes = Vec::new();
    let mut bytes = 0_u64;
    each_member(input, archive, ctx, |entry, member| {
        let known = tree.count;
        let (step, _) = tree.next(&member, entry.header());
        if tree.count > known {
            sizes.push(entry.size());
        }
        deletion.plan.files += 1;
        match step {
            Step::Drop => deletion.any = true,
            Step::Keep | Step::Relink(_) => bytes = bytes.saturating_add(entry.size()),
            Step::Carry(data) => {
                let size = sizes.get(data).copied().unwrap_or_default();
                bytes = bytes.saturating_add(size);
                if deletion.carried.insert(data) {
                    // Put aside first.
                    bytes = bytes.saturating_add(size);
                }
            }
        }
        Ok(())
    })?;
    deletion.plan.bytes = bytes;
    Ok(deletion)
}

/// Counts and hashes the bytes that pass.
struct Hashed<T> {
    inner: T,
    hash: blake3::Hasher,
    len: u64,
}

impl<T> Hashed<T> {
    fn new(inner: T) -> Self {
        Self {
            inner,
            hash: blake3::Hasher::new(),
            len: 0,
        }
    }

    fn note(&mut self, bytes: &[u8]) {
        self.hash.update(bytes);
        self.len += bytes.len() as u64;
    }

    fn sum(&self) -> (u64, blake3::Hash) {
        (self.len, self.hash.finalize())
    }
}

impl<R: Read> Read for Hashed<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.note(&buffer[..count]);
        Ok(count)
    }
}

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(buffer)?;
        self.note(&buffer[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The members of the new archive, one after the other: the name of each and
/// the data of the old archive it stands for.
#[derive(Default)]
struct Contents(blake3::Hasher);

impl Contents {
    fn add(&mut self, path: &[u8], is_dir: bool, data: Option<usize>) {
        self.0.update(&(path.len() as u64).to_le_bytes());
        self.0.update(path);
        self.0.update(&[u8::from(is_dir), u8::from(data.is_some())]);
        self.0
            .update(&(data.unwrap_or_default() as u64).to_le_bytes());
    }
}

/// What was written, to compare the file with.
struct Written {
    stream: (u64, blake3::Hash),
    contents: blake3::Hash,
    /// The number in the old archive of each data in the new one.
    data: Vec<usize>,
}

/// A member whose data hard links take over.
struct Carried {
    header: tar::Header,
    /// Without the global ones.
    headers: Vec<RawHeader>,
    /// Where its data is in the file it was put aside in.
    offset: u64,
    size: u64,
}

/// The new archive while it is written.
struct Rewriter<'a, W> {
    output: Hashed<W>,
    archive: &'a Path,
    ctx: &'a JobCtx,
}

impl<W: Write> Rewriter<'_, W> {
    fn bytes(&mut self, bytes: &[u8]) -> Result<(), VfsError> {
        self.output
            .write_all(bytes)
            .map_err(|error| io_error(self.archive, error))
    }

    fn padding(&mut self, size: u64) -> Result<(), VfsError> {
        let last = usize::try_from(size % BLOCK as u64).unwrap_or(0);
        if last > 0 {
            self.bytes(&[0; BLOCK][last..])?;
        }
        Ok(())
    }

    fn headers<'h>(
        &mut self,
        headers: impl IntoIterator<Item = &'h RawHeader>,
    ) -> Result<(), VfsError> {
        for raw in headers {
            self.bytes(raw.header.as_bytes())?;
            self.bytes(&raw.data)?;
            self.padding(raw.data.len() as u64)?;
        }
        Ok(())
    }

    /// A member of `size` bytes with its header.
    fn member(
        &mut self,
        header: &tar::Header,
        data: &mut impl Read,
        size: u64,
    ) -> Result<(), VfsError> {
        self.bytes(header.as_bytes())?;
        copy_exactly(data, &mut self.output, size, self.archive, self.ctx)?;
        self.padding(size)
    }
}

/// Copies `size` bytes; fewer are an error, as the header has announced them.
fn copy_exactly(
    input: &mut impl Read,
    output: &mut impl Write,
    size: u64,
    archive: &Path,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    if copy_cancellable(&mut input.take(size), output, archive, ctx)? == size {
        Ok(())
    } else {
        Err(invalid(archive, "truncated archive"))
    }
}

/// The file the data of deleted members waits in for the hard links to it.
struct Aside {
    /// Removed when dropped.
    _temporary: PartialFile,
    file: File,
    len: u64,
}

impl Aside {
    fn in_folder(folder: &Path) -> Result<Self, VfsError> {
        let temporary = partial_file(folder).map_err(|error| io_error(folder, error))?;
        let file = temporary
            .reopen()
            .map_err(|error| io_error(temporary.path(), error))?;
        Ok(Self {
            _temporary: temporary,
            file,
            len: 0,
        })
    }

    /// Goes to the data of `carried`.
    fn data_of(&mut self, carried: &Carried, archive: &Path) -> Result<&mut File, VfsError> {
        self.file
            .seek(SeekFrom::Start(carried.offset))
            .map_err(|error| io_error(archive, error))?;
        Ok(&mut self.file)
    }

    fn put(
        &mut self,
        data: &mut impl Read,
        size: u64,
        archive: &Path,
        ctx: &JobCtx,
    ) -> Result<u64, VfsError> {
        let offset = self.len;
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|error| io_error(archive, error))?;
        copy_exactly(data, &mut self.file, size, archive, ctx)?;
        self.len += size;
        Ok(offset)
    }
}

/// Copies the TAR stream `input` to `output` without `members`.
fn write_rest<R: Read, W: Write>(
    input: R,
    output: W,
    archive: &Path,
    members: &[PathBuf],
    deletion: &Deletion,
    aside: &mut Option<Aside>,
    ctx: &JobCtx,
) -> Result<Written, VfsError> {
    // The archive is the one that was planned for, so this does not happen.
    let unplanned = || invalid(archive, changed_while_deleting());
    let mut out = Rewriter {
        output: Hashed::new(output),
        archive,
        ctx,
    };
    let mut tree = Members::without(members);
    let mut contents = Contents::default();
    let mut written = Vec::new();
    let mut carried: HashMap<usize, Carried> = HashMap::new();
    let (_, last) = each_member(input, archive, ctx, |entry, member| {
        let known = tree.count;
        let (step, data) = tree.next(&member, entry.header());
        let is_data = tree.count > known;
        let mut header = entry.header().clone();
        let is_dir = header.entry_type().is_dir();
        let size = entry.size();
        let Resolved { path, headers, .. } = member;
        if step != Step::Drop {
            contents.add(&path, is_dir, data);
        }
        if let Some(data) = data.filter(|data| is_data && deletion.carried.contains(data)) {
            let aside = aside.as_mut().ok_or_else(unplanned)?;
            let member = Carried {
                offset: aside.put(entry, size, archive, ctx)?,
                size,
                header: header.clone(),
                headers: headers.iter().filter(|raw| !raw.global).cloned().collect(),
            };
            if step == Step::Drop {
                out.headers(headers.iter().filter(|raw| raw.global))?;
            } else {
                written.push(data);
                out.headers(&headers)?;
                out.member(&header, aside.data_of(&member, archive)?, size)?;
            }
            carried.insert(data, member);
            advance_file(ctx, archive);
            return Ok(());
        }
        match step {
            // Global headers belong to the whole archive.
            Step::Drop => out.headers(headers.iter().filter(|raw| raw.global))?,
            Step::Keep => {
                if is_data {
                    written.extend(data);
                }
                out.headers(&headers)?;
                out.member(&header, entry, size)?;
            }
            Step::Relink(target) => {
                let (global, mut own): (Vec<_>, Vec<_>) =
                    headers.into_iter().partition(|raw| raw.global);
                set_name(&mut header, &mut own, NameField::Link, &target)
                    .map_err(|error| invalid(archive, error.to_string()))?;
                out.headers(global.iter().chain(&own))?;
                out.member(&header, entry, size)?;
            }
            Step::Carry(data) => {
                let source = carried.get(&data).ok_or_else(unplanned)?;
                let mut header = source.header.clone();
                let mut own = source.headers.clone();
                set_name(&mut header, &mut own, NameField::Path, &path)
                    .map_err(|error| invalid(archive, error.to_string()))?;
                out.headers(headers.iter().filter(|raw| raw.global).chain(&own))?;
                let aside = aside.as_mut().ok_or_else(unplanned)?;
                out.member(&header, aside.data_of(source, archive)?, source.size)?;
                written.push(data);
            }
        }
        advance_file(ctx, archive);
        Ok(())
    })?;
    out.headers(&last)?;
    out.bytes(&[0; 2 * BLOCK])?;
    Ok(Written {
        stream: out.output.sum(),
        contents: contents.0.finalize(),
        data: written,
    })
}

/// Writes the archive without `members` into `temporary` and reads it back;
/// `false` when none of them is in it, so that it can stay as it is.
pub(super) fn delete_to_temp(
    archive: &Path,
    temporary: &tempfile::NamedTempFile,
    format: PackFormat,
    members: &[PathBuf],
    deletion: &Deletion,
    ctx: &JobCtx,
) -> Result<bool, VfsError> {
    if !deletion.any {
        return Ok(false);
    }
    let file = File::open(archive).map_err(|error| io_error(archive, error))?;
    let input = tar_stream(archive, format, Box::new(file))?;
    let mut aside = if deletion.carried.is_empty() {
        None
    } else {
        let folder = temporary.path().parent().unwrap_or_else(|| Path::new("."));
        Some(Aside::in_folder(folder)?)
    };
    let written = compressed_to(temporary, format, archive, |output| {
        write_rest(input, output, archive, members, deletion, &mut aside, ctx)
    })?;
    drop(aside);
    let _phase = ctx.enter_phase(JobPhase::Verifying, &Location::local(archive));
    check(temporary, format, archive, &written, ctx)?;
    Ok(true)
}

/// Fails unless the new archive in `temporary` reads as what was `written`:
/// the same bytes, and in them the members that stay, each with its data.
fn check(
    temporary: &tempfile::NamedTempFile,
    format: PackFormat,
    archive: &Path,
    written: &Written,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    let file = fault::hit(Point::Read, temporary.path())
        .and_then(|()| temporary.reopen())
        .map_err(|error| io_error(temporary.path(), error))?;
    let mut tree = Members::without(&[]);
    let mut contents = Contents::default();
    let read = tar_stream(archive, format, Box::new(file)).and_then(|input| {
        each_member(Hashed::new(input), archive, ctx, |entry, member| {
            let header = entry.header();
            let (_, data) = tree.next(&member, header);
            // Data that was not written makes the sums differ.
            let data = data.map(|data| written.data.get(data).copied().unwrap_or(usize::MAX));
            contents.add(&member.path, header.entry_type().is_dir(), data);
            Ok(())
        })
    });
    match read {
        Ok((input, _))
            if input.sum() == written.stream && contents.0.finalize() == written.contents =>
        {
            Ok(())
        }
        Err(VfsError::Cancelled) => Err(VfsError::Cancelled),
        _ => Err(invalid(
            archive,
            // Translators: why deleting from an archive failed: lcmd reads the new archive before it replaces the old one.
            gettext("the new archive was not written correctly; nothing was deleted"),
        )),
    }
}

pub(super) fn changed_while_deleting() -> String {
    // Translators: why deleting from an archive failed: another program wrote the archive while lcmd was rewriting it.
    gettext("the archive was changed by another program; nothing was deleted")
}
