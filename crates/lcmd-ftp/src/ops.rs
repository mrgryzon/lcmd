//! What lcmd does on a server, as commands of one connection.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::sync::{Arc, mpsc};
use std::time::SystemTime;

use lcmd_core::i18n::gettext;
use lcmd_core::vfs::listing::Part;
use lcmd_core::{Attrs, CancelToken, Entry, EntryKind, Location, Properties, VfsError};

use crate::cache::{Known, find};
use crate::connection::Conn;
use crate::encoding::os_name;
use crate::error::{Failure, Meaning, meaning};
use crate::listing::{Format, Kind, Listed, ListingReader, parse_stat};
use crate::pool::{Server, lock};
use crate::reply::Reply;
use crate::time;
use crate::uri::FtpUri;

/// In how many links of one listing the target is looked at.
const MAX_LINKS: usize = 200;

/// A command that takes the path of `uri`.
async fn on_path(conn: &mut Conn, verb: &str, uri: &FtpUri) -> Result<Reply, Failure> {
    let path = conn.server_path(&uri.path)?;
    conn.command(verb, Some(&path)).await
}

/// `reply`, or the failure it is.
fn accepted(reply: Reply) -> Result<Reply, Failure> {
    if reply.is_ok() {
        Ok(reply)
    } else {
        Err(Failure::Refused(reply))
    }
}

// ---------------------------------------------------------------------------
// Listings

/// Takes entries of a listing while it arrives.
type Early<'a> = dyn FnMut(&[Listed]) -> Result<(), Failure> + 'a;

/// Who hears of the entries before the listing is complete.
struct Watcher<'a, 'b> {
    early: &'a mut Early<'b>,
    /// How many entries of the listing it was given.
    given: usize,
}

impl Watcher<'_, '_> {
    fn hear(&mut self, entries: &[Listed]) -> Result<(), Failure> {
        let new = &entries[self.given.min(entries.len())..];
        self.given = entries.len();
        (self.early)(new)
    }
}

/// Runs one listing. With a `watcher`, the entries of complete lines are given
/// to it as they arrive, once `ready` says that the listing is the one asked
/// for.
async fn transfer_listing(
    conn: &mut Conn,
    verb: &str,
    argument: Option<&[u8]>,
    format: Format,
    mut watcher: Option<&mut Watcher<'_, '_>>,
    ready: impl Fn(&ListingReader) -> bool,
) -> Result<ListingReader, Failure> {
    let mut data = conn.open_data(verb, argument, 0).await?;
    let mut reader = ListingReader::new(format);
    let mut buffer = vec![0; 32 * 1024];
    loop {
        let count = conn.receive(&mut data, &mut buffer).await?;
        let read = if count == 0 {
            break;
        } else {
            reader.push(&buffer[..count])
        };
        let read = read.map_err(Failure::Listing).and_then(|()| {
            match watcher.as_deref_mut().filter(|_| ready(&reader)) {
                Some(watcher) => watcher.hear(&reader.entries),
                None => Ok(()),
            }
        });
        if let Err(failure) = read {
            conn.give_up(data).await;
            return Err(failure);
        }
    }
    // The server's word first: a listing cut off in a line is a lost
    // connection, not a strange line.
    conn.finish(data).await?;
    reader.finish().map_err(Failure::Listing)?;
    Ok(reader)
}

/// Every entry of the folder `uri`, without `.` and `..`. `early` is given
/// each of them once, in order: as they arrive where it is clear that they
/// belong to the result, else at the end.
async fn list(
    conn: &mut Conn,
    uri: &FtpUri,
    early: &mut Early<'_>,
) -> Result<Vec<Listed>, Failure> {
    let mut watcher = Watcher { early, given: 0 };
    let entries = list_watched(conn, uri, &mut watcher).await?;
    watcher.hear(&entries)?;
    Ok(entries)
}

async fn list_watched(
    conn: &mut Conn,
    uri: &FtpUri,
    watcher: &mut Watcher<'_, '_>,
) -> Result<Vec<Listed>, Failure> {
    if conn.caps().mlsd {
        let path = conn.server_path(&uri.path)?;
        let listed = transfer_listing(
            conn,
            "MLSD",
            Some(&path),
            Format::Facts,
            Some(&mut *watcher),
            |_| true,
        )
        .await;
        match listed {
            Err(Failure::Refused(reply))
                if watcher.given == 0 && meaning(&reply) == Meaning::NotOffered =>
            {
                conn.learn(|caps| caps.mlsd = false);
            }
            result => return result.map(|reader| reader.entries),
        }
    }
    // Not `LIST path`: with options, or a space in the path, servers
    // disagree about what that means.
    accepted(on_path(conn, "CWD", uri).await?)?;
    let now = time::from_system(SystemTime::now());
    let known = conn.caps().list_all;
    let everything = if known == Some(false) {
        None
    } else {
        // Until `.` or `..` shows up, the server may have taken `-a` for the
        // name of a file.
        let ready = |reader: &ListingReader| known == Some(true) || reader.saw_itself;
        let format = Format::List { now };
        match transfer_listing(
            conn,
            "LIST",
            Some(b"-a"),
            format,
            Some(&mut *watcher),
            ready,
        )
        .await
        {
            Ok(reader) => Some(reader),
            Err(Failure::Refused(reply))
                if watcher.given == 0 && (reply.code >= 500 || no_files(&reply)) =>
            {
                None
            }
            Err(failure) => return Err(failure),
        }
    };
    if let Some(reader) = &everything
        && (known == Some(true) || reader.saw_itself)
    {
        conn.learn(|caps| caps.list_all = Some(true));
        return Ok(everything.map(|reader| reader.entries).unwrap_or_default());
    }
    // With a listing of `-a` to compare with, it is not yet known which of the
    // two is the result.
    let alone = everything.is_none();
    let format = Format::List { now };
    let listed = transfer_listing(conn, "LIST", None, format, Some(&mut *watcher), |_| alone).await;
    let visible = match listed {
        Ok(reader) => reader.entries,
        Err(Failure::Refused(reply)) if watcher.given == 0 && no_files(&reply) => Vec::new(),
        Err(failure) => return Err(failure),
    };
    // Without `.` and `..` it is not certain that `-a` was understood: a
    // server can take it for the name of a file.
    match everything {
        Some(all) if all.entries.len() >= visible.len() => Ok(all.entries),
        _ => {
            if !visible.is_empty() {
                conn.learn(|caps| caps.list_all = Some(false));
            }
            Ok(visible)
        }
    }
}

/// Whether an answer to `LIST` in a folder that exists means "it is empty".
fn no_files(reply: &Reply) -> bool {
    matches!(reply.code, 450 | 550) && reply.says(&["no files", "no such file", "not found"])
}

/// [`list`], remembered for the questions that follow.
async fn list_folder(
    conn: &mut Conn,
    server: &Server,
    uri: &FtpUri,
    early: &mut Early<'_>,
) -> Result<Vec<Listed>, Failure> {
    // Only a complete listing gets as far as being remembered.
    let entries = list(conn, uri, early).await?;
    if !conn.caps().mlst {
        lock(&server.folders).store(&uri.path, by_name(conn, &entries));
    }
    Ok(entries)
}

fn by_name(conn: &Conn, entries: &[Listed]) -> HashMap<Vec<u8>, Listed> {
    entries
        .iter()
        .map(|listed| (conn.names.of_server(&listed.name), listed.clone()))
        .collect()
}

pub(crate) fn entry_of(uri: &FtpUri, listed: &Listed) -> Entry {
    let name = uri.name();
    Entry {
        name: os_name(name),
        location: Location::Remote { uri: uri.to_uri() },
        kind: match &listed.kind {
            Kind::File => EntryKind::File,
            Kind::Dir => EntryKind::Dir,
            Kind::Special => EntryKind::Special,
            Kind::Link(target) => EntryKind::Symlink {
                target: os_name(target),
                broken: false,
                to_dir: false,
            },
        },
        size: listed.size.filter(|_| listed.kind == Kind::File),
        modified: listed.modified.and_then(time::to_system),
        created: None,
        attrs: Attrs {
            unix_mode: listed.mode,
            uid: listed.uid,
            gid: listed.gid,
            hidden: name.starts_with(b"."),
            ..Attrs::default()
        },
        content_type: None,
        extra: Properties::default(),
    }
}

/// What the server says about the size of a file, following links.
pub(crate) async fn size(conn: &mut Conn, uri: &FtpUri) -> Result<Option<u64>, Failure> {
    if !conn.caps().size {
        return Ok(None);
    }
    let reply = on_path(conn, "SIZE", uri).await?;
    if reply.code == 213 {
        return Ok(String::from_utf8_lossy(reply.first()).trim().parse().ok());
    }
    if meaning(&reply) == Meaning::NotOffered {
        conn.learn(|caps| caps.size = false);
        return Ok(None);
    }
    Err(Failure::Refused(reply))
}

/// Finds out where a link leads: a folder can be entered, a file has a size.
async fn resolve_link(conn: &mut Conn, uri: &FtpUri, entry: &mut Entry) -> Result<(), Failure> {
    let EntryKind::Symlink { broken, to_dir, .. } = &mut entry.kind else {
        return Ok(());
    };
    if on_path(conn, "CWD", uri).await?.is_ok() {
        *to_dir = true;
        return Ok(());
    }
    match size(conn, uri).await {
        Ok(size) => entry.size = size,
        Err(Failure::Refused(_)) => *broken = true,
        Err(failure) => return Err(failure),
    }
    Ok(())
}

/// Where the entries of a listing go while it is read. A listing that lost its
/// connection is read once more (see [`Server::run`]): what was sent before is
/// not sent again.
pub(crate) struct Found {
    sender: mpsc::Sender<Part>,
    /// The names sent by attempts before this one.
    before: RefCell<HashSet<OsString>>,
    /// The names sent by this one.
    sent: RefCell<Vec<OsString>>,
}

impl Found {
    pub(crate) fn new(sender: mpsc::Sender<Part>) -> Self {
        Self {
            sender,
            before: RefCell::default(),
            sent: RefCell::default(),
        }
    }

    fn start_attempt(&self) {
        self.before.borrow_mut().extend(self.sent.take());
    }

    fn send(&self, mut entries: Vec<Entry>) {
        let before = self.before.borrow();
        entries.retain(|entry| !before.contains(&entry.name));
        if entries.is_empty() {
            return;
        }
        self.sent
            .borrow_mut()
            .extend(entries.iter().map(|entry| entry.name.clone()));
        // Nobody listens when the caller has given up.
        let _ = self.sender.send(Part::Entries(entries));
    }
}

/// Sends the entries of the folder `uri` to `found`. Links are looked at after
/// the listing, as the connection is busy until then, and sent then.
pub(crate) async fn read_folder(
    conn: &mut Conn,
    server: &Server,
    uri: &FtpUri,
    found: &Found,
) -> Result<(), Failure> {
    found.start_attempt();
    let names = conn.names;
    let mut links = Vec::new();
    let mut early = |listed: &[Listed]| {
        let mut entries = Vec::with_capacity(listed.len());
        for listed in listed {
            let Some(child) = uri.child(&names.of_server(&listed.name)) else {
                // Names were checked: the path is too long.
                return Err(Failure::Other(
                    ErrorKind::InvalidFilename,
                    gettext("the path is too long"),
                ));
            };
            let entry = entry_of(&child, listed);
            if entry.is_link() && links.len() < MAX_LINKS {
                links.push((child, entry));
            } else {
                entries.push(entry);
            }
        }
        found.send(entries);
        Ok(())
    };
    if let Err(failure) = list_folder(conn, server, uri, &mut early).await {
        return Err(explain(conn, server, uri, failure).await);
    }
    for (child, mut entry) in links {
        resolve_link(conn, &child, &mut entry).await?;
        found.send(vec![entry]);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// One entry

fn folder(name: &[u8]) -> Listed {
    Listed::new(name, Kind::Dir)
}

/// What is at `uri` (a link itself); `Ok(None)`: nothing.
async fn look(conn: &mut Conn, server: &Server, uri: &FtpUri) -> Result<Option<Listed>, Failure> {
    let Some(parent) = uri.parent() else {
        accepted(on_path(conn, "CWD", uri).await?)?;
        return Ok(Some(folder(b"")));
    };
    if conn.caps().mlst {
        let reply = on_path(conn, "MLST", uri).await?;
        if reply.is_ok() {
            if let Some(listed) = reply.lines.get(1).and_then(|line| parse_stat(line)) {
                return Ok(Some(listed));
            }
            return Err(Failure::Protocol(reply.text()));
        }
        match meaning(&reply) {
            Meaning::NotFound => return Ok(None),
            Meaning::NotOffered => conn.learn(|caps| caps.mlst = false),
            Meaning::Unclear if reply.code / 100 == 5 => {}
            _ => return Err(Failure::Refused(reply)),
        }
    }
    let fold = conn.caps().windows;
    let known = lock(&server.folders).get(&uri.path, fold);
    let found = match known {
        Known::There(listed) => Some(listed),
        Known::Missing => None,
        Known::Nothing => match list_folder(conn, server, &parent, &mut |_| Ok(())).await {
            Ok(entries) => find(&by_name(conn, &entries), uri.name(), fold).cloned(),
            // A folder that may not be listed can have files one may read.
            Err(Failure::Refused(_)) => None,
            Err(failure) => return Err(failure),
        },
    };
    if let Some(mut listed) = found {
        if listed.kind == Kind::File && !listed.exact {
            exact_time(conn, uri, &mut listed).await?;
        }
        return Ok(Some(listed));
    }
    if conn.caps().list_all == Some(true) && known_folder(server, &parent) {
        return Ok(None);
    }
    // The listing may leave things out (hidden files); taking such a file for
    // missing would overwrite it without a question.
    if on_path(conn, "CWD", uri).await?.is_ok() {
        return Ok(Some(folder(uri.name())));
    }
    match size(conn, uri).await {
        Ok(Some(size)) => {
            let mut listed = Listed::new(uri.name(), Kind::File);
            listed.size = Some(size);
            exact_time(conn, uri, &mut listed).await?;
            Ok(Some(listed))
        }
        Ok(None) | Err(Failure::Refused(_)) => Ok(None),
        Err(failure) => Err(failure),
    }
}

/// Whether the folder was listed just now.
fn known_folder(server: &Server, folder: &FtpUri) -> bool {
    folder
        .child(b"x")
        .is_some_and(|child| lock(&server.folders).get(&child.path, false) != Known::Nothing)
}

/// Listings of `LIST` have times to the minute or the day, in a time zone
/// nobody knows; `MDTM` says it to the second in UTC.
async fn exact_time(conn: &mut Conn, uri: &FtpUri, listed: &mut Listed) -> Result<(), Failure> {
    if !conn.caps().mdtm {
        return Ok(());
    }
    let reply = on_path(conn, "MDTM", uri).await?;
    if reply.code == 213
        && let Some(modified) = time::parse_time_val(reply.first().trim_ascii())
    {
        listed.modified = Some(modified);
        listed.exact = true;
    } else if meaning(&reply) == Meaning::NotOffered {
        conn.learn(|caps| caps.mdtm = false);
    }
    Ok(())
}

pub(crate) async fn stat(conn: &mut Conn, server: &Server, uri: &FtpUri) -> Result<Entry, Failure> {
    let listed = look(conn, server, uri).await?.ok_or(Failure::NotFound)?;
    let mut entry = entry_of(uri, &listed);
    resolve_link(conn, uri, &mut entry).await?;
    Ok(entry)
}

/// [`stat`] of a file without the listing that is remembered. `MLST` is asked
/// each time; a server without it is asked for the size and the time alone, and
/// one that tells neither leaves them out.
pub(crate) async fn stat_fresh(
    conn: &mut Conn,
    server: &Server,
    uri: &FtpUri,
) -> Result<Entry, Failure> {
    if conn.caps().mlst {
        return stat(conn, server, uri).await;
    }
    let mut listed = Listed::new(uri.name(), Kind::File);
    listed.size = match size(conn, uri).await {
        Ok(size) => size,
        Err(failure) => return Err(explain(conn, server, uri, failure).await),
    };
    exact_time(conn, uri, &mut listed).await?;
    Ok(entry_of(uri, &listed))
}

/// Makes a refusal that says nothing ("550 Failed to open file") as clear as
/// it can be: is there anything at `uri`?
async fn explain(conn: &mut Conn, server: &Server, uri: &FtpUri, failure: Failure) -> Failure {
    let Failure::Refused(reply) = &failure else {
        return failure;
    };
    if reply.code / 100 != 5 || meaning(reply) != Meaning::Unclear || conn.broken {
        return failure;
    }
    match look(conn, server, uri).await {
        Ok(None) => Failure::NotFound,
        _ => failure,
    }
}

/// [`explain`] for a transfer, where a file that is there and is refused is
/// refused for lack of permission.
pub(crate) async fn explain_transfer(
    conn: &mut Conn,
    server: &Server,
    uri: &FtpUri,
    failure: Failure,
) -> Failure {
    let unclear = matches!(&failure, Failure::Refused(reply)
        if matches!(reply.code, 550 | 553) && meaning(reply) == Meaning::Unclear);
    match explain(conn, server, uri, failure).await {
        Failure::Refused(_) if unclear => Failure::PermissionDenied,
        failure => failure,
    }
}

// ---------------------------------------------------------------------------
// Changes

pub(crate) async fn create_dir(
    conn: &mut Conn,
    server: &Server,
    uri: &FtpUri,
) -> Result<(), Failure> {
    let reply = on_path(conn, "MKD", uri).await?;
    if reply.is_ok() {
        lock(&server.folders).set(&uri.path, folder(uri.name()));
        return Ok(());
    }
    let failure = Failure::Refused(reply);
    match look(conn, server, uri).await {
        Ok(Some(_)) => Err(Failure::Vfs(VfsError::already_exists(&uri.to_uri()))),
        _ => Err(failure),
    }
}

async fn delete(conn: &mut Conn, server: &Server, verb: &str, uri: &FtpUri) -> Result<(), Failure> {
    let reply = on_path(conn, verb, uri).await?;
    if reply.is_ok() {
        lock(&server.folders).remove(&uri.path);
        return Ok(());
    }
    Err(explain(conn, server, uri, Failure::Refused(reply)).await)
}

/// Removes what may be a folder without its contents. `MLSD` of some servers
/// (`ProFTPD`) shows a link to a folder as a folder: `DELE` removes a link and
/// refuses a folder, so it is tried first where that can be. `true`: gone.
async fn unlink(conn: &mut Conn, server: &Server, uri: &FtpUri) -> Result<bool, Failure> {
    if !conn.caps().mlsd {
        return Ok(false);
    }
    let gone = on_path(conn, "DELE", uri).await?.is_ok();
    if gone {
        lock(&server.folders).remove(&uri.path);
    }
    Ok(gone)
}

pub(crate) async fn remove(conn: &mut Conn, server: &Server, uri: &FtpUri) -> Result<(), Failure> {
    let listed = look(conn, server, uri).await?.ok_or(Failure::NotFound)?;
    if listed.kind != Kind::Dir {
        return delete(conn, server, "DELE", uri).await;
    }
    if unlink(conn, server, uri).await? {
        return Ok(());
    }
    delete(conn, server, "RMD", uri).await
}

/// Removes `root` and everything in it, depth first, counting the removed
/// entries. Links are removed, not followed. An entry that cannot be removed
/// does not stop the rest; the first such failure is the result.
pub(crate) async fn remove_tree(
    conn: &mut Conn,
    server: &Server,
    root: &FtpUri,
    cancel: &CancelToken,
) -> Result<(), Failure> {
    let listed = look(conn, server, root).await?.ok_or(Failure::NotFound)?;
    if listed.kind != Kind::Dir {
        delete(conn, server, "DELE", root).await?;
        cancel.add_progress(1);
        return Ok(());
    }
    let mut first = None;
    // (folder, its contents are gone) pairs.
    let mut stack = vec![(root.clone(), false)];
    while let Some((uri, emptied)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(Failure::Vfs(VfsError::Cancelled));
        }
        if emptied {
            let removed = delete(conn, server, "RMD", &uri).await;
            if noted(removed, &uri, &mut first)?.is_some() {
                cancel.add_progress(1);
            }
            continue;
        }
        if unlink(conn, server, &uri).await? {
            cancel.add_progress(1);
            continue;
        }
        let listed = list(conn, &uri, &mut |_| Ok(())).await;
        let Some(children) = noted(listed, &uri, &mut first)? else {
            continue;
        };
        stack.push((uri.clone(), true));
        for listed in children {
            if cancel.is_cancelled() {
                return Err(Failure::Vfs(VfsError::Cancelled));
            }
            let name = conn.names.of_server(&listed.name);
            let Some(child) = uri.child(&name) else {
                let too_long =
                    Failure::Other(ErrorKind::InvalidFilename, gettext("the path is too long"));
                noted(Err::<(), _>(too_long), &uri, &mut first)?;
                continue;
            };
            if listed.kind == Kind::Dir {
                stack.push((child, false));
                continue;
            }
            let removed = delete(conn, server, "DELE", &child).await;
            if noted(removed, &child, &mut first)?.is_some() {
                cancel.add_progress(1);
            }
        }
    }
    first.map_or(Ok(()), |error| Err(Failure::Vfs(error)))
}

/// Keeps the first failure of an entry; one of the connection ends the walk.
fn noted<T>(
    result: Result<T, Failure>,
    uri: &FtpUri,
    first: &mut Option<VfsError>,
) -> Result<Option<T>, Failure> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(failure) if failure.ends_the_connection() => Err(failure),
        Err(failure) => {
            first.get_or_insert_with(|| failure.into_vfs(&uri.to_uri()));
            Ok(None)
        }
    }
}

pub(crate) async fn rename(
    conn: &mut Conn,
    server: &Server,
    from: &FtpUri,
    to: &FtpUri,
) -> Result<(), Failure> {
    // Before the first half is sent.
    conn.server_path(&to.path)?;
    let reply = on_path(conn, "RNFR", from).await?;
    if reply.code != 350 {
        return Err(explain(conn, server, from, Failure::Refused(reply)).await);
    }
    let reply = on_path(conn, "RNTO", to).await?;
    if reply.is_ok() {
        lock(&server.folders).rename(&from.path, &to.path);
        return Ok(());
    }
    if meaning(&reply) == Meaning::Unclear && look(conn, server, to).await?.is_some() {
        return Err(Failure::Vfs(VfsError::already_exists(&to.to_uri())));
    }
    Err(Failure::Refused(reply))
}

pub(crate) async fn set_modified(
    conn: &mut Conn,
    server: &Server,
    uri: &FtpUri,
    modified: SystemTime,
) -> Result<(), Failure> {
    let stamp = time::format_time_val(modified).ok_or(Failure::Unsupported)?;
    let path = conn.server_path(&uri.path)?;
    let mut argument = stamp.into_bytes();
    argument.push(b' ');
    argument.extend_from_slice(&path);
    let caps = conn.caps();
    if caps.mfmt {
        let reply = conn.command("MFMT", Some(&argument)).await?;
        if meaning(&reply) != Meaning::NotOffered || reply.is_ok() {
            lock(&server.folders).forget_folder_of(&uri.path);
            return accepted(reply).map(|_| ());
        }
        conn.learn(|caps| caps.mfmt = false);
    }
    if !caps.mdtm_sets {
        return Err(Failure::Unsupported);
    }
    let reply = conn.command("MDTM", Some(&argument)).await?;
    // Believed only when it did something: some servers answer with the time
    // of the file whatever stands in front of it.
    if reply.is_ok() {
        let mut listed = Listed::new(uri.name(), Kind::File);
        exact_time(conn, uri, &mut listed).await?;
        if listed.modified == Some(time::from_system(modified)) {
            lock(&server.folders).forget_folder_of(&uri.path);
            return Ok(());
        }
    }
    conn.learn(|caps| caps.mdtm_sets = false);
    Err(Failure::Unsupported)
}

pub(crate) async fn set_permissions(
    conn: &mut Conn,
    server: &Server,
    uri: &FtpUri,
    mode: u32,
) -> Result<(), Failure> {
    if !conn.caps().chmod {
        return Err(Failure::Unsupported);
    }
    let path = conn.server_path(&uri.path)?;
    let mut argument = format!("CHMOD {:03o} ", mode & 0o7777).into_bytes();
    argument.extend_from_slice(&path);
    let reply = conn.command("SITE", Some(&argument)).await?;
    if meaning(&reply) == Meaning::NotOffered && !reply.is_ok() {
        conn.learn(|caps| caps.chmod = false);
        return Err(Failure::Unsupported);
    }
    lock(&server.folders).forget_folder_of(&uri.path);
    accepted(reply).map(|_| ())
}

/// Permissions and time of the entry itself. `SITE CHMOD` and `MFMT` follow
/// links, so a link is left alone.
pub(crate) async fn set_attributes(
    conn: &mut Conn,
    server: &Arc<Server>,
    uri: &FtpUri,
    mode: Option<u32>,
    modified: Option<SystemTime>,
) -> Result<(), Failure> {
    let listed = look(conn, server, uri).await?.ok_or(Failure::NotFound)?;
    if matches!(listed.kind, Kind::Link(_)) {
        return Err(Failure::Unsupported);
    }
    if let Some(mode) = mode {
        set_permissions(conn, server, uri, mode).await?;
    }
    if let Some(modified) = modified {
        set_modified(conn, server, uri, modified).await?;
    }
    Ok(())
}

/// A file as it is after an upload of `size` bytes.
pub(crate) fn uploaded(uri: &FtpUri, size: u64) -> Listed {
    let mut listed = Listed::new(uri.name(), Kind::File);
    listed.size = Some(size);
    listed.modified = Some(time::from_system(SystemTime::now()));
    listed
}
