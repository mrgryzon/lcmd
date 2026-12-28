//! What a run of lcmd leaves unfinished when it ends without warning: the
//! desktop went away first, the computer was shut down, the process was killed.
//!
//! While a job writes a temporary file, a [`Unfinished`] guard stands for it.
//! What lasts longer than a moment is written down in a small file of this run
//! in the state folder, and struck out when the guard goes. The next start
//! reads the notes of runs that are over ([`sweep`]) and tidies up.
//!
//! - **Cheap.** A guard is an entry in memory. A thread writes down, twice a
//!   second, what is there at that moment, so that copying many small files
//!   costs nothing. Nothing is synced: the notes are for the end of the
//!   process, which the system outlives. A file that was there for less than
//!   that moment may stay behind unnoted.
//! - **A run that is over** is told as in [`crate::diagnostics::run`]: the file
//!   is locked while the run lasts, and the lock goes with the process.
//! - **Two kinds.** What is noted with [`part`] is half a copy of something
//!   that is still there: it may be removed. What is noted with [`aside`] is
//!   an old item under a temporary name, maybe the only one there is: it is
//!   never removed, but gets its name back.
//! - Not noted: what [`crate::save`] and the file comments write, as it can be
//!   the only copy of what the user typed, and links, which are made in an
//!   instant.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::Location;
use crate::diagnostics::run::{RunInfo, create_locked};
use crate::file_id::FileId;

mod sweep;

pub use sweep::{Found, Left, sweep};

/// The folder of the notes, below the state folder.
pub const DIR_NAME: &str = "unfinished";
/// The ending of the file of a run.
const NOTES: &str = "notes";
/// The line after the last note: what follows is left of an earlier, longer
/// list.
const END: &str = ".";
/// How often the thread looks for something new to write down.
const TICK: Duration = Duration::from_millis(500);

/// What identifies a file or folder, also after the computer or the disk was
/// away in between.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    device: u64,
    /// The number of the file system ([`FileSystem::id`]).
    system: u64,
    index: u64,
    /// When it was made, in nanoseconds, where the file system says so: an
    /// index is used again.
    born: Option<u64>,
}

impl Identity {
    /// Of the entry `path` itself, not of what it leads to.
    fn of(path: &Path, metadata: &fs::Metadata, system: u64) -> Option<Self> {
        let (id, _) = FileId::with_link_count(path, metadata).ok()?;
        let born = || {
            let since = metadata.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
            u64::try_from(since.as_nanos()).ok()
        };
        Some(Self {
            device: id.device(),
            system,
            index: id.index(),
            born: born(),
        })
    }

    /// Whether both are one file. The device may have another number after
    /// the computer or the disk was away; the file system then says who it is.
    fn is(&self, other: &Self) -> bool {
        self.index == other.index
            && self.born == other.born
            && (self.device == other.device || (self.system != 0 && self.system == other.system))
    }
}

/// The file system something is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileSystem {
    /// Where it was mounted.
    point: OsString,
    device: u64,
    /// The number the file system gives itself; 0 when there is none. Many
    /// device numbers change with every start of the computer.
    id: u64,
}

impl FileSystem {
    /// The one mounted at `point`.
    fn at(point: PathBuf) -> Option<Self> {
        Some(Self {
            device: FileId::of_path(&point).ok()?.device(),
            id: system_number(&point),
            point: point.into_os_string(),
        })
    }

    /// The one of the folder `folder` (free of links).
    fn of(folder: &Path) -> Option<Self> {
        #[cfg(target_os = "linux")]
        let point = lcmd_vfs::local::mounts::lookup(folder)?.mount.point;
        #[cfg(not(target_os = "linux"))]
        let point: PathBuf = folder
            .components()
            .take_while(|part| !matches!(part, std::path::Component::Normal(_)))
            .collect();
        Self::at(point)
    }

    fn is(&self, other: &Self) -> bool {
        self.device == other.device || (self.id != 0 && self.id == other.id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    /// Half a copy: a file.
    Part,
    /// A folder a job made for its own files.
    PartFolder,
    /// An old item renamed aside, with the name it had.
    Aside { name: OsString },
}

/// One line of the notes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    kind: Kind,
    place: Place,
    /// Seconds since the Unix epoch.
    noted: u64,
    /// The job ended and could not remove it: the user was told then.
    #[serde(default)]
    told: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Place {
    Local {
        /// Free of links up to the name itself.
        path: OsString,
        /// `None`: it could not be looked at.
        identity: Option<Identity>,
        file_system: Option<FileSystem>,
    },
    /// On a server, also one that is mounted as a folder: only named.
    Server { address: String },
}

fn seconds_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// File systems of the kernel and of FUSE that are on a disk of this computer
/// although they are FUSE.
#[cfg(target_os = "linux")]
const LOCAL_FUSE: [&str; 5] = [
    "fuseblk",
    "fuse.ntfs-3g",
    "fuse.exfat",
    "fuse.exfat-fuse",
    "fuse.mergerfs",
];
/// File systems of another computer.
#[cfg(target_os = "linux")]
const REMOTE: [&str; 13] = [
    "cifs", "smb3", "smbfs", "nfs", "nfs4", "afs", "ceph", "9p", "virtiofs", "vboxsf", "davfs",
    "coda", "lustre",
];

#[cfg(target_os = "linux")]
fn is_remote_type(kind: &str) -> bool {
    REMOTE.contains(&kind) || (kind.starts_with("fuse") && !LOCAL_FUSE.contains(&kind))
}

/// Whether the folder `folder` (free of links) is on a server.
fn on_server(folder: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        lcmd_vfs::local::mounts::lookup(folder)
            .is_some_and(|mount| is_remote_type(&mount.mount.fs_type))
    }
    #[cfg(not(target_os = "linux"))]
    {
        // What Windows makes of a mapped drive.
        folder.to_string_lossy().starts_with(r"\\?\UNC\")
    }
}

/// The number the file system of `folder` gives itself, or 0.
fn system_number(folder: &Path) -> u64 {
    #[cfg(target_os = "linux")]
    {
        rustix::fs::statvfs(folder).map_or(0, |stat| stat.f_fsid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = folder;
        0
    }
}

/// A temporary item a job has not finished: noted while this lives. Of a run
/// that takes no notes it does nothing.
#[derive(Debug, Default)]
#[must_use]
pub(crate) struct Unfinished(Option<(Arc<Notes>, Vec<u64>)>);

impl Unfinished {
    /// Strikes it out at once: from here on it is not to be removed, whatever
    /// happens.
    pub(crate) fn strike(&mut self) {
        if let Some((notes, ids)) = self.0.take() {
            notes.strike(&ids);
        }
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        self.strike();
    }
}

struct Entry {
    location: Location,
    kind: Kind,
    /// What is in the file.
    note: Option<Note>,
    /// It could not be removed: it stays noted without its guard.
    stays: bool,
}

#[derive(Default)]
struct State {
    next: u64,
    entries: BTreeMap<u64, Entry>,
    /// The thread waits to be woken.
    idle: bool,
    file: NoteFile,
}

/// The file of this run, made with the first note.
#[derive(Default)]
enum NoteFile {
    #[default]
    None,
    Open(PathBuf, File),
    /// The state folder cannot be written or locks nothing.
    Unusable,
}

/// The notes of one run.
pub(crate) struct Notes {
    dir: PathBuf,
    run: RunInfo,
    state: Mutex<State>,
    wake: Condvar,
}

impl std::fmt::Debug for Notes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Notes").finish_non_exhaustive()
    }
}

impl Notes {
    fn new(dir: PathBuf, run: RunInfo) -> Arc<Self> {
        let notes = Arc::new(Self {
            dir,
            run,
            state: Mutex::default(),
            wake: Condvar::new(),
        });
        let own = Arc::clone(&notes);
        // Without the thread nothing but what is set aside is noted.
        let _ = std::thread::Builder::new()
            .name("lcmd-unfinished".to_owned())
            .spawn(move || {
                loop {
                    own.wait_for_work();
                    // Most of what wakes it is done by then.
                    std::thread::sleep(TICK);
                    own.write_down_new();
                }
            });
        notes
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(self: &Arc<Self>, items: Vec<(Location, Kind)>) -> Unfinished {
        let mut state = self.lock();
        let mut ids = Vec::with_capacity(items.len());
        for (location, kind) in items {
            if !matches!(location, Location::Local(_) | Location::Remote { .. }) {
                continue;
            }
            let id = state.next;
            state.next += 1;
            state.entries.insert(
                id,
                Entry {
                    location,
                    kind,
                    note: None,
                    stays: false,
                },
            );
            ids.push(id);
        }
        if state.idle {
            self.wake.notify_one();
        }
        Unfinished(Some((Arc::clone(self), ids)))
    }

    fn strike(&self, ids: &[u64]) {
        let mut state = self.lock();
        let mut written = false;
        for id in ids {
            if state.entries.get(id).is_some_and(|entry| !entry.stays)
                && let Some(entry) = state.entries.remove(id)
            {
                written |= entry.note.is_some();
            }
        }
        if written {
            self.write(&mut state);
        }
    }

    fn wait_for_work(&self) {
        let mut state = self.lock();
        while state.entries.values().all(|entry| entry.note.is_some()) {
            state.idle = true;
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.idle = false;
    }

    /// Writes down what is there and not noted yet.
    fn write_down_new(&self) {
        let new: Vec<(u64, Location, Kind)> = self
            .lock()
            .entries
            .iter()
            .filter(|(_, entry)| entry.note.is_none())
            .map(|(id, entry)| (*id, entry.location.clone(), entry.kind.clone()))
            .collect();
        // Not under the lock: a disk that does not answer must not stop the
        // jobs on the others.
        let found: Vec<(u64, Note)> = new
            .into_iter()
            .filter_map(|(id, location, kind)| Some((id, describe(&location, &kind)?)))
            .collect();
        if found.is_empty() {
            return;
        }
        let mut state = self.lock();
        let mut changed = false;
        for (id, note) in found {
            if let Some(entry) = state.entries.get_mut(&id) {
                entry.note = Some(note);
                changed = true;
            }
        }
        if changed {
            self.write(&mut state);
        }
    }

    /// Writes the list in one go over the old one: a kill in between finds the
    /// one or the other.
    fn write(&self, state: &mut State) {
        let mut text = self.run.to_text();
        for note in state
            .entries
            .values()
            .filter_map(|entry| entry.note.as_ref())
        {
            // Cannot fail: plain data.
            if let Ok(line) = serde_json::to_string(note) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        text.push_str(END);
        text.push('\n');
        if matches!(state.file, NoteFile::None) {
            state.file = match create_locked(&self.dir, &self.run.id, NOTES, &text) {
                Ok((path, file)) => NoteFile::Open(path, file),
                Err(_) => NoteFile::Unusable,
            };
        } else if let NoteFile::Open(_, file) = &mut state.file {
            let _ = overwrite(file, &text);
        }
    }

    /// Finds the entries at `location`.
    fn settle(&self, location: &Location, gone: bool) {
        let mut state = self.lock();
        let Some(id) = state
            .entries
            .iter()
            .find(|(_, entry)| entry.location == *location)
            .map(|(id, _)| *id)
        else {
            return;
        };
        let known = state.entries.get_mut(&id).is_some_and(|entry| {
            let Some(note) = &mut entry.note else {
                return false;
            };
            entry.stays = !gone
                && matches!(
                    note.place,
                    Place::Local {
                        identity: Some(_),
                        ..
                    }
                );
            note.told = entry.stays;
            entry.stays
        });
        if known {
            self.write(&mut state);
        } else if gone {
            let entry = state.entries.remove(&id);
            if entry.is_some_and(|entry| entry.note.is_some()) {
                self.write(&mut state);
            }
        }
    }

    /// Removes the file unless something in it stays unfinished.
    fn finish(&self) {
        let mut state = self.lock();
        if state.entries.values().any(|entry| entry.note.is_some()) {
            return;
        }
        if let NoteFile::Open(path, _) = std::mem::take(&mut state.file) {
            let _ = fs::remove_file(path);
        }
    }
}

fn overwrite(file: &mut File, text: &str) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(text.as_bytes())?;
    file.set_len(text.len() as u64)
}

/// The note of what is at `location` now; `None` when nothing is.
fn describe(location: &Location, kind: &Kind) -> Option<Note> {
    let note = |place| {
        Some(Note {
            kind: kind.clone(),
            place,
            noted: seconds_now(),
            told: false,
        })
    };
    let path = match location {
        Location::Local(path) => path,
        Location::Remote { .. } => {
            return note(Place::Server {
                address: location.to_string(),
            });
        }
        _ => return None,
    };
    let name = path.file_name()?;
    // Free of links: later a link on the way is one that was put there.
    let Ok(folder) = fs::canonicalize(path.parent()?) else {
        // Written through the administrator helper, where this process may not
        // look.
        return note(Place::Local {
            path: std::path::absolute(path).ok()?.into_os_string(),
            identity: None,
            file_system: None,
        });
    };
    if on_server(&folder) {
        return note(Place::Server {
            address: path.display().to_string(),
        });
    }
    let path = folder.join(name);
    let identity = match fs::symlink_metadata(&path) {
        Ok(metadata) => Identity::of(&path, &metadata, system_number(&folder)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(_) => None,
    };
    note(Place::Local {
        path: path.into_os_string(),
        identity,
        file_system: FileSystem::of(&folder),
    })
}

static THIS_RUN: OnceLock<Arc<Notes>> = OnceLock::new();

/// Has this process take notes in `dir` ([`DIR_NAME`] in the state folder).
/// Only the first call counts.
pub fn start(dir: PathBuf, run: &RunInfo) {
    let _ = THIS_RUN.set(Notes::new(dir, run.clone()));
    lcmd_vfs::temp::set_watcher(|folder| Box::new(part_folder(folder)));
}

/// The orderly end of this run: nothing is left to find, unless something
/// could not be removed.
pub fn finish() {
    if let Some(notes) = THIS_RUN.get() {
        notes.finish();
    }
}

fn add(items: impl FnOnce() -> Vec<(Location, Kind)>) -> Unfinished {
    THIS_RUN
        .get()
        .map_or_else(Unfinished::default, |notes| notes.add(items()))
}

/// Notes the temporary file `temp`, half a copy of what is still elsewhere.
/// Its name must be one of lcmd's with the process id in it
/// ([`lcmd_vfs::temp::PART`]).
pub(crate) fn part(temp: &Location) -> Unfinished {
    add(|| vec![(temp.clone(), Kind::Part)])
}

/// [`part`] for a folder of such files.
pub(crate) fn part_folder(temp: &Path) -> Unfinished {
    add(|| vec![(Location::local(temp), Kind::PartFolder)])
}

/// Notes, at once, that each item of `renamed` (its name, then its temporary
/// name in the same folder) is about to be renamed aside. Never removed.
pub(crate) fn aside<'a>(
    renamed: impl IntoIterator<Item = (&'a Location, &'a Location)>,
) -> Unfinished {
    let Some(notes) = THIS_RUN.get() else {
        return Unfinished::default();
    };
    notes.set_aside(renamed)
}

impl Notes {
    fn set_aside<'a>(
        self: &Arc<Self>,
        renamed: impl IntoIterator<Item = (&'a Location, &'a Location)>,
    ) -> Unfinished {
        let mut items = Vec::new();
        let mut found = Vec::new();
        for (name, temp) in renamed {
            let original = match name {
                Location::Local(path) => path.file_name().map(OsString::from),
                Location::Remote { .. } => Some(OsString::from(name.to_string())),
                _ => None,
            };
            let Some(original) = original else { continue };
            let kind = Kind::Aside { name: original };
            // It is still under its own name.
            let note = describe(name, &kind).and_then(|note| moved(note, temp));
            items.push((temp.clone(), kind));
            found.push(note);
        }
        let guard = self.add(items);
        let mut state = self.lock();
        if let Some((_, ids)) = &guard.0 {
            for (id, note) in ids.iter().zip(found) {
                if let Some(entry) = state.entries.get_mut(id) {
                    entry.note = note;
                }
            }
        }
        if state.entries.values().any(|entry| entry.note.is_some()) {
            self.write(&mut state);
        }
        drop(state);
        guard
    }
}

/// `note` of an item that is about to be at `temp`, in the same folder.
fn moved(mut note: Note, temp: &Location) -> Option<Note> {
    match (&mut note.place, temp) {
        (Place::Local { path, .. }, Location::Local(temp)) => {
            *path = Path::new(path)
                .with_file_name(temp.file_name()?)
                .into_os_string();
        }
        (Place::Server { address }, Location::Local(temp)) => {
            *address = temp.display().to_string();
        }
        (Place::Server { address }, temp) => *address = temp.to_string(),
        _ => return None,
    }
    Some(note)
}

/// The job could not remove the temporary item `temp`, and says so: on a disk
/// of this computer it is tried again at the next start.
pub(crate) fn left(temp: &Location) {
    if let Some(notes) = THIS_RUN.get() {
        notes.settle(temp, false);
    }
}

/// The temporary item `temp` that was [`left`] is gone now.
pub(crate) fn gone(temp: &Location) {
    if let Some(notes) = THIS_RUN.get() {
        notes.settle(temp, true);
    }
}

#[cfg(test)]
mod tests;
