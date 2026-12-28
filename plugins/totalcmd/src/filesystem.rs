//! A file system plugin (WFX) as a place of lcmd: [`Files`] calls the plugin, on its thread;
//! [`Places`] answers lcmd's requests with it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lcmd_plugin::filesystem::{
    self, Entry, EntrySender, FileSystems, LIST, Length, Output, READ, ReadParams, STAT, Target,
    WRITE, WriteParams,
};
use lcmd_plugin::{ErrorCode, ErrorReply, Info, Plugin, Request, Value, from_value, json};

use crate::entries::{self, Known, Memorised, Memory, entry, file_time, split, to_plugin};
use crate::native::wfx::{self, Failure, Found, Operation, Search, Wfx, code};
use crate::talk::Talk;
use crate::temporary::Folder;
use crate::text::Text;
use crate::worker::{Signals, State, Turn, Worker};

/// How many entries are read in one job, and for how long.
const BATCH: usize = 256;
const BATCH_TIME: Duration = Duration::from_millis(200);
/// As many entries as lcmd takes; a plugin may never come to an end.
const MAX_ENTRIES: usize = 1_000_000;
/// The most bytes of names in memory.
const MAX_NAMES: usize = 256 * 1024 * 1024;
/// How often the user is asked for a password while lcmd connects.
const TRIES: usize = 5;

/// The plugin and the folder it lists. Lives on the thread of the [`Worker`].
pub struct Files {
    plugin: Result<Wfx, String>,
    signals: Arc<Signals>,
    talk: Arc<Talk>,
    open: Option<Open>,
}

struct Open {
    /// `None` when the plugin has no more entries.
    search: Option<Search>,
    /// The first one, which comes with the search.
    first: Option<Found>,
    folder: String,
}

fn internal(text: &str) -> ErrorReply {
    ErrorReply::new(ErrorCode::Internal, text)
}

impl Files {
    /// Loads the plugin at `path`, which keeps its settings in `ini`.
    pub fn load(path: &Path, ini: &str, signals: &Arc<Signals>, talk: &Arc<Talk>) -> Self {
        let plugin = crate::binary::check(path)
            .and_then(|()| Wfx::load(path, ini, Arc::<Talk>::clone(talk)));
        Self {
            plugin,
            signals: Arc::clone(signals),
            talk: Arc::clone(talk),
            open: None,
        }
    }

    fn plugin(&self) -> Result<&Wfx, ErrorReply> {
        self.plugin.as_ref().map_err(|reason| {
            internal(&format!(
                "The Total Commander plugin cannot be loaded: {reason}"
            ))
        })
    }

    /// Runs `act` with the plugin for an operation in `folder`.
    fn operate<T>(
        &mut self,
        folder: &str,
        operation: Operation,
        act: impl FnOnce(&Wfx) -> Result<T, Failure>,
    ) -> Result<T, ErrorReply> {
        self.reset();
        let plugin = self.plugin()?;
        plugin.check_name(folder).map_err(|_| bad_name())?;
        self.talk.begin(folder, false);
        plugin.status(folder, true, operation);
        let result = act(plugin).map_err(|failure| self.explain(failure));
        plugin.status(folder, false, operation);
        if result.is_ok() {
            self.talk.succeeded();
        }
        result
    }

    /// Deletes the part of a file that was not stored, also after a cancel. That it was not
    /// is what the user is told, whatever comes of this.
    fn tidy_up(&self, folder: &str, path: &str) {
        if let Ok(plugin) = &self.plugin {
            self.talk.tidy_up();
            plugin.status(folder, true, Operation::Delete);
            let _ = plugin.delete_file(path);
            plugin.status(folder, false, Operation::Delete);
        }
    }

    /// Begins to list `folder`.
    fn begin(&mut self, folder: &str) -> Result<(), ErrorReply> {
        self.reset();
        let plugin = self.plugin()?;
        plugin.check_name(folder).map_err(|_| bad_name())?;
        self.talk.begin(folder, true);
        plugin.status(folder, true, Operation::List);
        let result = plugin.first(folder);
        let (search, first) = match result {
            Ok(Some((search, first))) => (Some(search), Some(first)),
            Ok(None) => (None, None),
            Err(failure) => {
                let reply = self.explain_listing(failure);
                plugin.status(folder, false, Operation::List);
                return Err(reply);
            }
        };
        self.open = Some(Open {
            search,
            first,
            folder: folder.to_owned(),
        });
        // An empty folder may be one the plugin could not ask about.
        if let Some(reply) = self.talk.refused().filter(|reply| needs_user(reply.code)) {
            self.reset();
            return Err(reply);
        }
        self.talk.succeeded();
        Ok(())
    }

    /// The next entries, and whether these were the last.
    fn entries(&mut self) -> Result<(Vec<Found>, bool), ErrorReply> {
        let (Ok(plugin), Some(open)) = (&self.plugin, &mut self.open) else {
            return Err(internal("No folder is being listed."));
        };
        let begin = Instant::now();
        let mut entries: Vec<Found> = open.first.take().into_iter().collect();
        while entries.len() < BATCH && begin.elapsed() < BATCH_TIME {
            if self.signals.is_cancelled() {
                return Err(ErrorReply::cancelled());
            }
            self.signals.live();
            let next = open.search.as_mut().and_then(|search| plugin.next(search));
            let Some(found) = next else {
                return Ok((entries, true));
            };
            entries.push(found);
        }
        Ok((entries, false))
    }

    fn explain_listing(&self, failure: Failure) -> ErrorReply {
        let Failure::System(number) = failure else {
            return self.explain(failure);
        };
        let kind = io::Error::from_raw_os_error(number).kind();
        // It got the password and came no further. Nothing tells whether that is why.
        let is_missing = kind == io::ErrorKind::NotFound;
        if self.talk.refused().is_none()
            && !self.signals.is_cancelled()
            && self.talk.suspect_passwords(is_missing)
        {
            let text = self.talk.message();
            let text = text.unwrap_or_else(|| "The password may be wrong.".into());
            return ErrorReply::new(ErrorCode::WrongPassword, text);
        }
        let mut reply = self.explain_with(
            failure,
            "The plugin cannot open this folder, but does not say why.",
        );
        if reply.code == ErrorCode::Io {
            reply.code = match kind {
                io::ErrorKind::NotFound => ErrorCode::NotFound,
                io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
                _ => ErrorCode::Io,
            };
        }
        reply
    }

    /// What the user is told when a call has failed.
    fn explain(&self, failure: Failure) -> ErrorReply {
        let unknown = "The plugin says that this has failed, but not why.";
        self.explain_with(failure, unknown)
    }

    /// The same, with the text for a failure without any reason.
    fn explain_with(&self, failure: Failure, unknown: &str) -> ErrorReply {
        if self.signals.findings().too_long {
            return ErrorReply::new(ErrorCode::InvalidData, LONGER);
        }
        if self.signals.is_cancelled() {
            return ErrorReply::cancelled();
        }
        if let Some(reply) = self.talk.refused() {
            return reply;
        }
        let declined = self.talk.declined();
        let (code, text) = match failure {
            Failure::Name => return bad_name(),
            Failure::Missing => (ErrorCode::Unsupported, "The plugin cannot do this."),
            Failure::System(_) => (ErrorCode::Io, unknown),
            Failure::Code(number) => match number {
                code::FS_FILE_EXISTS | code::FS_FILE_EXISTSRESUMEALLOWED => {
                    (ErrorCode::AlreadyExists, "The name is taken.")
                }
                code::FS_FILE_NOTFOUND => (ErrorCode::NotFound, "The file does not exist."),
                code::FS_FILE_READERROR => (ErrorCode::Io, "The plugin cannot read the file."),
                code::FS_FILE_WRITEERROR => (
                    ErrorCode::Io,
                    "The plugin cannot write the file. There may be no room left.",
                ),
                code::FS_FILE_USERABORT => (ErrorCode::Io, "The plugin has stopped the work."),
                code::FS_FILE_NOTSUPPORTED => {
                    (ErrorCode::Unsupported, "The plugin cannot do this.")
                }
                other => {
                    let text = format!("The plugin has failed with the number {other}.");
                    return internal(&text);
                }
            },
        };
        match self.talk.message() {
            Some(message) => ErrorReply::new(code, format!("The plugin says: {message}")),
            None if declined => ErrorReply::new(
                code,
                "The plugin has not gone on, as the answer to its question was no.",
            ),
            None => ErrorReply::new(code, text),
        }
    }
}

const LONGER: &str = "The file is longer than the plugin said.";

fn bad_name() -> ErrorReply {
    ErrorReply::new(
        ErrorCode::Io,
        "The plugin cannot be told this name: it is too long, or has characters that are not in \
         the plugin's character set.",
    )
}

fn needs_user(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::PasswordRequired | ErrorCode::WrongPassword | ErrorCode::QuestionRequired
    )
}

impl State for Files {
    /// Ends the listing.
    fn reset(&mut self) {
        if let (Ok(plugin), Some(open)) = (&self.plugin, self.open.take()) {
            if let Some(search) = open.search {
                plugin.close(search);
            }
            plugin.status(&open.folder, false, Operation::List);
        }
    }

    /// Closes the connections the plugin has told of.
    fn end(&mut self) {
        self.reset();
        if let Ok(plugin) = &self.plugin {
            for root in self.talk.take_roots() {
                // Nobody is there to hear that it failed.
                let _ = plugin.disconnect(&root);
            }
        }
    }
}

/// Answers the requests about files.
#[derive(Clone)]
pub struct Places {
    pub info: Info,
    pub worker: Arc<Worker<Files>>,
    pub folder: Arc<Folder>,
    pub talk: Arc<Talk>,
    memory: Arc<Mutex<Memory>>,
}

impl Plugin for Places {
    fn info(&self) -> Info {
        self.info.clone()
    }

    fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
        let wrong = |error: &dyn std::fmt::Display| {
            ErrorReply::new(ErrorCode::InvalidParams, error.to_string())
        };
        // The plugin reads and writes files itself, so these two get their paths.
        match method {
            READ => {
                let params = from_value(params).map_err(|error| wrong(&error))?;
                self.get(request, &params)
            }
            WRITE => {
                let params = from_value(params).map_err(|error| wrong(&error))?;
                self.put(request, &params)
            }
            _ => filesystem::call(self, request, method, params),
        }
        .inspect_err(|_| {
            // What a cancelled or failed change has done is not known.
            if !matches!(method, STAT | LIST) {
                self.memory().clear();
            }
        })
    }
}

impl FileSystems for Places {
    fn connect(&self, target: &Target<'_>) -> Result<(), ErrorReply> {
        struct Connecting<'a>(&'a Talk);
        impl Drop for Connecting<'_> {
            fn drop(&mut self) {
                self.0.connected();
            }
        }
        let turn = self.worker.turn(target.request)?;
        let pending = self.talk.connect();
        let _connecting = Connecting(&self.talk);
        let folder = pending.as_ref().map_or("\\", |pending| &pending.folder);
        for left in (0..TRIES).rev() {
            let folder = folder.to_owned();
            match turn.run(None, move |files| files.begin(&folder))? {
                // Asked again with the next try.
                Err(reply) if reply.code == ErrorCode::WrongPassword && left > 0 => {}
                other => {
                    other?;
                    break;
                }
            }
        }
        if let Some(pending) = pending {
            turn.run(None, move |files| {
                files.reset();
                files.talk.ask_pending(pending)
            })??;
        }
        Ok(())
    }

    fn list(&self, target: &Target<'_>, entries: &mut EntrySender<'_>) -> Result<(), ErrorReply> {
        let turn = self.worker.turn(target.request)?;
        self.read_folder(&turn, &target.path, |batch| {
            batch
                .iter()
                .try_for_each(|known| entries.add(&known.entry))?;
            entries.flush()
        })
    }

    fn stat(&self, target: &Target<'_>) -> Result<Entry, ErrorReply> {
        let turn = self.worker.turn(target.request)?;
        Ok(self.known(&turn, &target.path)?.entry)
    }

    /// Not reached: [`Places::get`] answers these requests.
    fn read(&self, _: &Target<'_>, _: &mut Output<'_>) -> Result<(), ErrorReply> {
        Err(unsupported())
    }

    fn create_folder(&self, target: &Target<'_>) -> Result<(), ErrorReply> {
        let turn = self.worker.turn(target.request)?;
        let (folder, path) = names(&target.path)?;
        let own = path.clone();
        let result = turn.run(None, move |files| {
            files.operate(&folder, Operation::CreateFolder, |plugin| {
                plugin.create_folder(&own)
            })
        })?;
        if let Err(reply) = result {
            // The plugin does not say whether the name was taken.
            self.memory().clear();
            if reply.code == ErrorCode::Io && self.find(&turn, &target.path)?.is_some() {
                let text = "The name is taken.";
                return Err(ErrorReply::new(ErrorCode::AlreadyExists, text));
            }
            return Err(reply);
        }
        let info = wfx::Info {
            attributes: wfx::FOLDER,
            ..wfx::Info::default()
        };
        let entry = Entry::folder("");
        self.memory()
            .set(&target.path, Some(Known::guess(entry, info)));
        Ok(())
    }

    fn remove(&self, target: &Target<'_>, is_folder: bool) -> Result<(), ErrorReply> {
        let turn = self.worker.turn(target.request)?;
        let (folder, path) = names(&target.path)?;
        turn.run(None, move |files| {
            files.operate(&folder, Operation::Delete, |plugin| {
                if is_folder {
                    plugin.remove_folder(&path)
                } else {
                    plugin.delete_file(&path)
                }
            })
        })??;
        self.memory().set(&target.path, None);
        Ok(())
    }

    fn rename(&self, target: &Target<'_>, to: &str) -> Result<(), ErrorReply> {
        let known = self.transfer(target, to, false)?;
        let mut memory = self.memory();
        memory.set(&target.path, None);
        memory.set(to, Some(known));
        Ok(())
    }

    fn copy(&self, target: &Target<'_>, to: &str) -> Result<(), ErrorReply> {
        let known = self.transfer(target, to, true)?;
        self.memory().set(to, Some(known));
        Ok(())
    }

    fn set(
        &self,
        target: &Target<'_>,
        modified: Option<f64>,
        mode: Option<u32>,
    ) -> Result<(), ErrorReply> {
        if mode.is_some() {
            return Err(unsupported());
        }
        let Some(modified) = modified else {
            return Ok(());
        };
        let no_time = || ErrorReply::new(ErrorCode::InvalidParams, "The plugin has no such time.");
        let time = file_time(modified).ok_or_else(no_time)?;
        let turn = self.worker.turn(target.request)?;
        let (folder, path) = names(&target.path)?;
        turn.run(None, move |files| {
            files.operate(&folder, Operation::SetTime, |plugin| {
                plugin.set_time(&path, time)
            })
        })??;
        let mut memory = self.memory();
        // For a folder this would drop what is known of its contents.
        if let Memorised::There(mut known) = memory.find(&target.path)
            && !known.entry.folder
        {
            known.entry.modified = Some(modified);
            known.info.modified = time;
            memory.set(&target.path, Some(known));
        }
        Ok(())
    }
}

fn unsupported() -> ErrorReply {
    ErrorReply::new(ErrorCode::Unsupported, "This is not possible here.")
}

/// The folder of a file and the file itself, as the plugin knows them.
fn names(path: &str) -> Result<(String, String), ErrorReply> {
    let own = to_plugin(path)?;
    if own == "\\" {
        let text = "This is not possible with the root.";
        return Err(ErrorReply::new(ErrorCode::Unsupported, text));
    }
    Ok((to_plugin(split(path).0)?, own))
}

impl Places {
    pub fn new(info: Info, worker: Worker<Files>, folder: Folder, talk: Arc<Talk>) -> Self {
        Self {
            info,
            worker: Arc::new(worker),
            folder: Arc::new(folder),
            talk,
            memory: Arc::default(),
        }
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lists the folder `path`; `found` gets the entries as they come.
    fn read_folder(
        &self,
        turn: &Turn<'_, Files>,
        path: &str,
        mut found: impl FnMut(&[Known]) -> Result<(), ErrorReply>,
    ) -> Result<(), ErrorReply> {
        self.memory().forget(path);
        let folder = to_plugin(path)?;
        let in_root = folder == "\\";
        turn.run(None, move |files| files.begin(&folder))??;
        let mut names = HashSet::new();
        let mut all = HashMap::new();
        let (mut count, mut length) = (0, 0);
        loop {
            let (batch, is_last) = turn.run(None, Files::entries)??;
            let mut known = Vec::with_capacity(batch.len());
            for listed in batch {
                // Also those that are left out: they may never end.
                count += 1;
                length += listed.name.len();
                if count > MAX_ENTRIES || length > MAX_NAMES {
                    let text = "The plugin lists too many files.";
                    return Err(ErrorReply::new(ErrorCode::InvalidData, text));
                }
                if let Some(mut one) = entry(&listed, in_root)
                    && entries::is_new(&mut names, &mut one.entry.name)
                {
                    known.push(one);
                }
            }
            found(&known)?;
            all.extend(known.into_iter().map(|one| (one.entry.name.clone(), one)));
            if is_last {
                self.memory().put(path, all);
                return Ok(());
            }
        }
    }

    /// What is at `path`, which the plugin can only tell by listing its folder.
    fn find(&self, turn: &Turn<'_, Files>, path: &str) -> Result<Option<Known>, ErrorReply> {
        to_plugin(path)?;
        let known = self.memory().find(path);
        match known {
            Memorised::There(known) => return Ok(Some(known)),
            Memorised::Missing => return Ok(None),
            Memorised::Unknown => {}
        }
        let (folder, name) = split(path);
        let mut wanted = None;
        self.read_folder(turn, folder, |batch| {
            if let Some(known) = batch.iter().find(|known| known.entry.name == name) {
                wanted = Some(known.clone());
            }
            Ok(())
        })?;
        Ok(wanted)
    }

    fn known(&self, turn: &Turn<'_, Files>, path: &str) -> Result<Known, ErrorReply> {
        let missing = || ErrorReply::new(ErrorCode::NotFound, "The file does not exist.");
        self.find(turn, path)?.ok_or_else(missing)
    }

    /// Renames or copies a file; what is known of it.
    fn transfer(&self, target: &Target<'_>, to: &str, copy: bool) -> Result<Known, ErrorReply> {
        let turn = self.worker.turn(target.request)?;
        let (folder, from) = names(&target.path)?;
        let (_, to) = names(to)?;
        let known = self.known(&turn, &target.path)?;
        if copy && known.entry.folder {
            return Err(unsupported());
        }
        let info = (!known.entry.folder).then_some(known.info);
        turn.run(None, move |files| {
            files.operate(&folder, Operation::Rename, |plugin| {
                plugin.rename(&from, &to, copy, info)
            })
        })??;
        Ok(known)
    }

    /// `filesystem.read`: the plugin writes the file to a private folder, under its own name
    /// if that is harmless. Then it goes where lcmd wants it.
    fn get(&self, request: &Request, params: &ReadParams) -> Result<Value, ErrorReply> {
        let local = params.local_path.as_ref().map(PathBuf::from);
        let local = local.ok_or_else(unsupported)?;
        if params.offset != 0 || params.length.is_some() {
            return Err(unsupported());
        }
        let turn = self.worker.turn(request)?;
        let (folder, path) = names(&params.path)?;
        let mut known = self.known(&turn, &params.path)?;
        if known.is_guess {
            // The plugin wants to be told what it has said itself.
            self.memory().forget(split(&params.path).0);
            known = self.known(&turn, &params.path)?;
        }
        if known.entry.folder {
            return Err(ErrorReply::new(ErrorCode::Io, "This is a folder."));
        }
        let size = known.entry.size.filter(|_| !known.entry.estimated);
        let name = Text::Unicode(split(&params.path).1.to_owned());
        let target = self.folder.new_file(&name)?;
        let own = target
            .path
            .to_str()
            .ok_or_else(|| {
                let text = "The folder for temporary files has a name that is not Unicode.";
                ErrorReply::new(ErrorCode::Io, text)
            })?
            .to_owned();
        turn.run(
            Some((&target.path, size.unwrap_or(u64::MAX))),
            move |files| {
                files.operate(&folder, Operation::Get, |plugin| {
                    plugin.get(&path, &own, known.info)
                })
            },
        )??;
        let failed = |text: &str| Err(ErrorReply::new(ErrorCode::InvalidData, text));
        let Some(written) = written(&target.path) else {
            return failed("The plugin has not written the file.");
        };
        // Not followed: a link could lead to any file of the user.
        let file = fs::symlink_metadata(&written)?;
        if !file.is_file() {
            return failed("The plugin has written something that is not a file, such as a link.");
        }
        match size {
            Some(size) if file.len() > size => return failed(LONGER),
            Some(size) if file.len() < size => {
                return failed("The file is shorter than the plugin said.");
            }
            _ => {}
        }
        if fs::rename(&written, &local).is_err() {
            let mut to = fs::File::create_new(&local)?;
            io::copy(&mut fs::File::open(&written)?, &mut to)?;
        }
        Ok(json!(Length { length: file.len() }))
    }

    /// `filesystem.write`: the plugin reads the file of lcmd.
    fn put(&self, request: &Request, params: &WriteParams) -> Result<Value, ErrorReply> {
        let local = params.local_path.clone().ok_or_else(unsupported)?;
        if params.offset.is_some() {
            return Err(unsupported());
        }
        let length = fs::metadata(&local)?.len();
        let turn = self.worker.turn(request)?;
        let (folder, path) = names(&params.path)?;
        let can_replace = turn.run(None, |files| {
            files.plugin().map(crate::native::wfx::Wfx::can_rename)
        })??;
        // Without renaming, lcmd was told that a file is replaced whole or not at all, which
        // only holds when none is.
        if (params.new || !can_replace) && self.find(&turn, &params.path)?.is_some() {
            return Err(taken(params.new));
        }
        let is_new = params.new;
        let result = turn.run(None, move |files| {
            let result = files.operate(&folder, Operation::Put, |plugin| {
                let exists = |result: &Result<(), Failure>| {
                    matches!(
                        result,
                        Err(Failure::Code(
                            code::FS_FILE_EXISTS | code::FS_FILE_EXISTSRESUMEALLOWED
                        ))
                    )
                };
                let mut result = plugin.put(&local, &path, false);
                if exists(&result) && can_replace && !is_new {
                    result = plugin.put(&local, &path, true);
                }
                result
            });
            // Nothing was there before, so what is there now is a part. lcmd removes one only
            // where it can rename.
            if !can_replace
                && result
                    .as_ref()
                    .is_err_and(|reply| reply.code != ErrorCode::AlreadyExists)
            {
                files.tidy_up(&folder, &path);
            }
            result
        })?;
        result.map_err(|reply| match reply.code {
            ErrorCode::AlreadyExists => taken(params.new),
            _ => reply,
        })?;
        let entry = Entry::file("", length);
        let info = wfx::Info {
            size: length,
            modified: u64::MAX - 1,
            ..wfx::Info::default()
        };
        self.memory()
            .set(&params.path, Some(Known::guess(entry, info)));
        Ok(json!(Length { length }))
    }
}

/// The answer when a file is in the way; `new`: lcmd has asked for that.
fn taken(new: bool) -> ErrorReply {
    if new {
        return ErrorReply::new(ErrorCode::AlreadyExists, "The name is taken.");
    }
    ErrorReply::new(
        ErrorCode::Io,
        "This plugin cannot replace a file safely. Delete the old one first.",
    )
}

/// The file the plugin has written for `target`, which has a folder of its own: it may have
/// changed the name or its ending.
fn written(target: &Path) -> Option<PathBuf> {
    if fs::symlink_metadata(target).is_ok() {
        return Some(target.to_path_buf());
    }
    let mut files = fs::read_dir(target.parent()?).ok()?.flatten();
    let only = files.next()?;
    files.next().is_none().then(|| only.path())
}
