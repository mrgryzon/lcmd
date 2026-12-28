//! A packer plugin (WCX) as archive types of lcmd: [`Packer`] calls the plugin, on its
//! thread; [`Archives`] answers lcmd's requests with it.

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lcmd_plugin::archive::{self, Archive, Extract, Member, MemberSender, Write};
use lcmd_plugin::{ErrorCode, ErrorReply, Info, Plugin, Request, Value};

use crate::members::{self, member};
use crate::native::wcx::{self, Failure, Header, Mode, Operation, Wcx, WriteFailure, code};
use crate::packing::{self, Set};
use crate::temporary::Folder;
use crate::text::Text;
use crate::worker::{Signals, State, Turn, Worker};

/// How many headers are read in one job, and for how long.
const HEADERS: usize = 256;
const HEADERS_TIME: Duration = Duration::from_millis(200);
/// For how many members lcmd's wishes are looked up at once.
const WINDOW: u64 = 1024;
/// As many members as lcmd takes; a plugin may never come to an end.
const MAX_MEMBERS: usize = 1_000_000;
/// How much larger than the archive a file of unknown size may become: what lcmd allows
/// unless the user changes it, and a little for small archives.
const MAX_RATIO: u64 = 1000;
const MIN_LIMIT: u64 = 1024 * 1024;
/// The most bytes of names in memory.
const MAX_NAMES: usize = 256 * 1024 * 1024;

/// The plugin and the archive it has open. Lives on the thread of the [`Worker`].
pub struct Packer {
    plugin: Result<Wcx, String>,
    signals: Arc<Signals>,
    open: Option<Open>,
}

struct Open {
    archive: wcx::Archive,
    /// The place of the next header to read, from 0.
    next: u64,
    /// The member of the last header needs a password.
    encrypted: bool,
}

/// The next member that is wanted.
enum Found {
    Member(u64, Header),
    /// None before this place; those after it have not been looked up.
    NotYet(u64),
    End,
}

type Headers = (Vec<(u64, Header)>, bool);

impl Packer {
    /// Loads the plugin at `path`, which keeps its settings in `ini`.
    pub fn load(path: &Path, ini: &str, signals: &Arc<Signals>) -> Self {
        let plugin = crate::binary::check(path)
            .and_then(|()| Wcx::load(path, ini, Arc::<Signals>::clone(signals)));
        Self {
            plugin,
            signals: Arc::clone(signals),
            open: None,
        }
    }

    fn plugin(&self) -> Result<&Wcx, ErrorReply> {
        self.plugin.as_ref().map_err(|reason| {
            let text = format!("The Total Commander plugin cannot be loaded: {reason}");
            ErrorReply::new(ErrorCode::Internal, text)
        })
    }

    /// Whether the file is one for the plugin. One that cannot tell takes every file
    /// with its suffix.
    fn can_handle(&self, path: &str) -> Result<bool, ErrorReply> {
        self.signals.begin_call(false);
        Ok(self.plugin()?.can_handle(path).unwrap_or(true))
    }

    /// Whether the plugin says that its archives can hold several files.
    pub fn holds_many(&self) -> bool {
        self.plugin.as_ref().is_ok_and(Wcx::holds_many)
    }

    fn open(&mut self, path: &str, mode: Mode) -> Result<(), ErrorReply> {
        self.reset();
        // Even the names may be encrypted.
        self.signals.begin_call(true);
        let opened = self.plugin()?.open(path, mode);
        let archive = opened.map_err(|failure| self.explain(failure))?;
        self.open = Some(Open {
            archive,
            next: 0,
            encrypted: false,
        });
        Ok(())
    }

    /// Runs `call` with the plugin and the open archive.
    fn with_open<T>(
        &mut self,
        may_ask: bool,
        call: impl FnOnce(&Wcx, &mut Open) -> Result<T, Failure>,
    ) -> Result<T, ErrorReply> {
        let (Ok(plugin), Some(open)) = (&self.plugin, &mut self.open) else {
            return Err(ErrorReply::new(ErrorCode::Internal, "No archive is open."));
        };
        self.signals.begin_call(may_ask);
        call(plugin, open).map_err(|failure| self.explain(failure))
    }

    fn header(&mut self) -> Result<Option<(u64, Header)>, ErrorReply> {
        self.with_open(true, |plugin, open| {
            Ok(plugin.next(&mut open.archive)?.map(|header| {
                let place = open.next;
                open.next += 1;
                open.encrypted = header.encrypted;
                (place, header)
            }))
        })
    }

    fn process(&mut self, operation: Operation) -> Result<(), ErrorReply> {
        // lcmd gives a password only for members listed with `encrypted`.
        let may_ask = matches!(operation, Operation::Extract(_))
            && self.open.as_ref().is_some_and(|open| open.encrypted);
        self.with_open(may_ask, |plugin, open| {
            plugin.process(&mut open.archive, operation)
        })
    }

    /// Adds files to the archive at `path`, which need not exist.
    pub fn pack(&mut self, path: &str, set: &Set) -> Result<(), ErrorReply> {
        self.reset();
        self.signals.begin_call(true);
        let files = wcx::Files {
            folder: set.folder.as_deref(),
            source: &set.source,
            names: &set.names,
            encrypt: set.encrypt,
        };
        let packed = self.plugin()?.pack(path, &files);
        let folder = set.folder.as_deref().unwrap_or_default();
        packed.map_err(|failure| self.explain_writing(failure, &set.names, folder))?;
        if set.encrypt && !self.signals.findings().given {
            // One with a dialog of its own, which nobody has seen.
            let text = "The plugin did not ask lcmd for the password, so it cannot encrypt here.";
            return Err(ErrorReply::new(ErrorCode::Unsupported, text));
        }
        Ok(())
    }

    /// Deletes members of the archive at `path`, by their names as the plugin wants them.
    pub fn delete(&mut self, path: &str, names: &[Text]) -> Result<(), ErrorReply> {
        self.reset();
        self.signals.begin_call(true);
        let deleted = self.plugin()?.delete(path, names);
        deleted.map_err(|failure| self.explain_writing(failure, names, ""))
    }

    /// What the user is told when an archive was not written. `names` and the `folder` in the
    /// archive are those the plugin was given.
    fn explain_writing(&self, failure: WriteFailure, names: &[Text], folder: &str) -> ErrorReply {
        let failure = match failure {
            WriteFailure::Code(failure) => failure,
            WriteFailure::Name(place) => {
                let name = names.get(place).map(Text::to_lossy).unwrap_or_default();
                return packing::impossible_name(&name);
            }
            WriteFailure::Folder => return packing::impossible_name(folder),
        };
        let reply = self.explain(failure);
        // Where `explain` has only a sentence for the number, there is a better one.
        let text = match failure.0 {
            _ if reply.code != ErrorCode::Io && reply.code != ErrorCode::Internal => return reply,
            code::E_EOPEN => "The plugin cannot open the archive or a file to pack.",
            code::E_ECREATE => "The plugin cannot create the new archive.",
            code::E_EREAD => "The plugin cannot read the archive or a file to pack.",
            code::E_EWRITE => "The plugin cannot write the new archive. The disk may be full.",
            code::E_NO_FILES => "The plugin has found nothing to pack.",
            code::E_TOO_MANY_FILES => "These are too many files for an archive of this kind.",
            _ => return reply,
        };
        ErrorReply::new(reply.code, text)
    }

    fn check_cancelled(&self) -> Result<(), ErrorReply> {
        if self.signals.is_cancelled() {
            return Err(ErrorReply::cancelled());
        }
        Ok(())
    }

    /// The next headers, and whether these were the last.
    fn headers(&mut self) -> Result<Headers, ErrorReply> {
        let begin = Instant::now();
        let mut headers = Vec::new();
        while headers.len() < HEADERS && begin.elapsed() < HEADERS_TIME {
            self.check_cancelled()?;
            let Some(header) = self.header()? else {
                return Ok((headers, true));
            };
            headers.push(header);
            self.process(Operation::Skip)?;
        }
        Ok((headers, false))
    }

    /// Goes on to the next file that is wanted: `wanted[0]` is about the member at the
    /// place `from`, and so on.
    fn find(&mut self, from: u64, wanted: &[bool]) -> Result<Found, ErrorReply> {
        loop {
            self.check_cancelled()?;
            let place = self.open.as_ref().map_or(0, |open| open.next);
            let index = place.checked_sub(from).map(usize::try_from);
            if index.is_some_and(|index| index.is_err() || index.is_ok_and(|i| i >= wanted.len())) {
                return Ok(Found::NotYet(place));
            }
            let Some((place, header)) = self.header()? else {
                return Ok(Found::End);
            };
            let is_wanted = index.is_some_and(|index| index.is_ok_and(|i| wanted[i]));
            // Folders have no contents.
            if is_wanted && member(place, &header).is_some_and(|member| !member.folder) {
                return Ok(Found::Member(place, header));
            }
            self.process(Operation::Skip)?;
        }
    }

    /// What the user is told when the plugin returned `failure`.
    fn explain(&self, failure: Failure) -> ErrorReply {
        let findings = self.signals.findings();
        if findings.too_long {
            return ErrorReply::new(ErrorCode::InvalidData, "The file is longer than it can be.");
        }
        if self.signals.is_cancelled() {
            return ErrorReply::cancelled();
        }
        if let Some(reply) = findings.no_password {
            return reply;
        }
        if findings.volume_missing {
            return ErrorReply::new(
                ErrorCode::Unsupported,
                "The archive goes on in another file, which the plugin cannot find. Put all \
                 parts into one folder and open the first.",
            );
        }
        if findings.asked_wrongly {
            return ErrorReply::new(
                ErrorCode::InvalidData,
                "The plugin wants a password for a file it does not list as encrypted.",
            );
        }
        let encrypted = self.open.as_ref().is_some_and(|open| open.encrypted);
        let has_password = findings.given_now || (findings.given && encrypted);
        let (code, text) = match failure.0 {
            // There is no result for a wrong password: the data looks damaged.
            code::E_BAD_DATA | code::E_BAD_ARCHIVE if has_password => {
                (ErrorCode::WrongPassword, "The password is wrong.")
            }
            code::E_NO_MEMORY => (ErrorCode::Internal, "The plugin has too little memory."),
            code::E_BAD_DATA => (ErrorCode::InvalidData, "The data is damaged."),
            code::E_BAD_ARCHIVE => (ErrorCode::InvalidData, "The archive is damaged."),
            code::E_UNKNOWN_FORMAT => (
                ErrorCode::InvalidData,
                "The plugin does not know the format of the file.",
            ),
            code::E_EOPEN => (ErrorCode::Io, "The plugin cannot open the archive."),
            code::E_ECREATE => (ErrorCode::Io, "The plugin cannot create a temporary file."),
            code::E_ECLOSE => (ErrorCode::Io, "The plugin cannot close a file."),
            code::E_EREAD => (ErrorCode::Io, "The plugin cannot read the archive."),
            code::E_EWRITE => (
                ErrorCode::Io,
                "The plugin cannot write a temporary file. The disk may be full.",
            ),
            code::E_SMALL_BUF => (ErrorCode::Internal, "A buffer of the plugin is too small."),
            code::E_EABORTED => (ErrorCode::Internal, "The plugin has stopped the work."),
            code::E_NOT_SUPPORTED => (ErrorCode::Unsupported, "The plugin cannot do this."),
            other => {
                let text = format!("The plugin has failed with the number {other}.");
                return ErrorReply::new(ErrorCode::Internal, text);
            }
        };
        ErrorReply::new(code, text)
    }
}

impl State for Packer {
    /// Closes the archive.
    fn reset(&mut self) {
        if let (Ok(plugin), Some(open)) = (&self.plugin, self.open.take()) {
            self.signals.begin_call(false);
            plugin.close(open.archive);
        }
    }
}

/// Answers the requests about archives.
#[derive(Clone)]
pub struct Archives {
    pub info: Info,
    pub worker: Arc<Worker<Packer>>,
    pub folder: Arc<Folder>,
    /// The drive that shows `/`, when this program runs in Wine: the files to pack come with
    /// the paths of Linux.
    pub root_drive: Option<char>,
}

impl Plugin for Archives {
    fn info(&self) -> Info {
        self.info.clone()
    }

    fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
        archive::call(self, request, method, params)
    }
}

impl archive::Archives for Archives {
    fn check(&self, archive: &Archive<'_>, _: &[u8], _: &[u8]) -> Result<bool, ErrorReply> {
        let path = path(archive)?;
        self.worker
            .turn(archive.request)?
            .run(None, move |packer| packer.can_handle(&path))?
    }

    fn list(
        &self,
        archive: &Archive<'_>,
        _: Option<&str>,
        members: &mut MemberSender<'_>,
    ) -> Result<(), ErrorReply> {
        let turn = self.open(archive, Mode::List)?;
        let mut found = Vec::new();
        let mut unsure = Vec::new();
        let mut names = 0;
        loop {
            let (headers, last) = turn.run(None, Packer::headers)??;
            for (place, header) in headers {
                names += header.name.len();
                if found.len() >= MAX_MEMBERS || names > MAX_NAMES {
                    return Err(too_many());
                }
                if let Some(member) = member(place, &header) {
                    // Reading asks for the password, listing must not.
                    let unknown = members::size(&header).is_none() && !header.encrypted;
                    if !member.folder && unknown {
                        unsure.push((place, found.len()));
                    }
                    found.push(member);
                }
            }
            if last {
                break;
            }
        }
        // A plugin for compressed single files seldom knows how large the file is, and
        // says 0 or the size of the archive.
        if let [only] = &found[..]
            && unsure.is_empty()
            && only.encrypted == Some(false)
            && let Some(place) = only.id.as_ref().and_then(|id| id.parse().ok())
            && (only.size == Some(0) || !turn.run(None, |packer| packer.holds_many())?)
        {
            unsure.push((place, 0));
        }
        // lcmd may take its time, and measuring needs a turn of its own.
        drop(turn);
        self.measure(archive, &unsure, &mut found)?;
        found.iter().try_for_each(|member| members.add(member))
    }

    fn write(&self, write: &mut Write<'_>) -> Result<(), ErrorReply> {
        packing::write(self, write)
    }

    fn extract(&self, archive: &Archive<'_>, output: &mut Extract<'_>) -> Result<(), ErrorReply> {
        // Ids are numbers, so this one is wanted only when all are.
        let all = output.wants("all");
        let mut next = 0;
        let mut turn = self.open(archive, Mode::Extract)?;
        while !output.is_complete() {
            let wants = |place: u64| output.wants(&place.to_string());
            let Some((place, header)) = seek(&turn, next, wants)? else {
                if all {
                    return Ok(());
                }
                let text = "The archive has fewer files than before.";
                return Err(ErrorReply::new(ErrorCode::InvalidData, text));
            };
            next = place + 1;
            let file = self.folder.new_file(&header.name)?;
            let result = extract_one(&turn, &file.path, &header, archive.size());
            // One password counts for the whole archive, and a cancel for all.
            if let Err(reply) = &result
                && matches!(
                    reply.code,
                    ErrorCode::Cancelled | ErrorCode::PasswordRequired | ErrorCode::WrongPassword
                )
            {
                return result.map(drop);
            }
            turn.pause();
            let id = place.to_string();
            match result {
                Ok(mut contents) => {
                    output.begin(&id)?;
                    archive.send_all(&mut contents)?;
                    output.done(&id)?;
                }
                Err(reply) => output.fail(&id, reply)?,
            }
            drop(file);
            if !turn.resume() && !output.is_complete() {
                drop(turn);
                turn = self.open(archive, Mode::Extract)?;
            }
        }
        Ok(())
    }
}

impl Archives {
    /// Waits for the plugin and opens the archive. It is closed with the turn.
    fn open<'a>(
        &'a self,
        archive: &Archive<'a>,
        mode: Mode,
    ) -> Result<Turn<'a, Packer>, ErrorReply> {
        let path = path(archive)?;
        let turn = self.worker.turn(archive.request)?;
        turn.run(None, move |packer| packer.open(&path, mode))??;
        Ok(turn)
    }

    /// Finds out the sizes the plugin does not know, by extracting: lcmd must be told the
    /// exact size of a file before it reads it. `unsure` has the places of the files in
    /// the archive and in `members`.
    fn measure(
        &self,
        archive: &Archive<'_>,
        unsure: &[(u64, usize)],
        members: &mut [Member],
    ) -> Result<(), ErrorReply> {
        let mut left: HashMap<u64, usize> = unsure.iter().copied().collect();
        if left.is_empty() {
            return Ok(());
        }
        let turn = self.open(archive, Mode::Extract)?;
        let mut next = 0;
        while !left.is_empty()
            && let Some((place, header)) = seek(&turn, next, |place| left.contains_key(&place))?
        {
            next = place + 1;
            let file = self.folder.new_file(&header.name)?;
            let size = match extract_one(&turn, &file.path, &header, archive.size()) {
                Ok(contents) => contents.metadata()?.len(),
                Err(reply) if reply.code == ErrorCode::Cancelled => return Err(reply),
                // Listed all the same, but not as empty: reading it tells the user what
                // is wrong.
                Err(_) => 1,
            };
            if let Some(index) = left.remove(&place) {
                members[index].size = Some(size);
            }
        }
        Ok(())
    }
}

/// Goes on to the next file from `next` on that `wants` is true for; `None` after the
/// last member. The answers are looked up here and not on the thread of the plugin.
fn seek(
    turn: &Turn<'_, Packer>,
    mut next: u64,
    wants: impl Fn(u64) -> bool,
) -> Result<Option<(u64, Header)>, ErrorReply> {
    loop {
        let wanted: Vec<bool> = (next..next + WINDOW).map(&wants).collect();
        match turn.run(None, move |packer| packer.find(next, &wanted))?? {
            Found::Member(place, header) => return Ok(Some((place, header))),
            Found::NotYet(place) => next = place,
            Found::End => return Ok(None),
        }
    }
}

/// The headers of all members, with their places.
pub fn headers(turn: &Turn<'_, Packer>, path: &str) -> Result<Vec<(u64, Header)>, ErrorReply> {
    let path = path.to_owned();
    turn.run(None, move |packer| packer.open(&path, Mode::List))??;
    let mut all = Vec::new();
    let mut names = 0;
    loop {
        let (headers, last) = turn.run(None, Packer::headers)??;
        names += headers
            .iter()
            .map(|(_, header)| header.name.len())
            .sum::<usize>();
        if all.len() + headers.len() > MAX_MEMBERS || names > MAX_NAMES {
            return Err(too_many());
        }
        all.extend(headers);
        if last {
            return Ok(all);
        }
    }
}

fn too_many() -> ErrorReply {
    ErrorReply::new(ErrorCode::InvalidData, "The plugin lists too many files.")
}

/// The path of the archive; the manifest asks for one.
fn path(archive: &Archive<'_>) -> Result<String, ErrorReply> {
    let no_path = || ErrorReply::new(ErrorCode::InvalidParams, "The archive has no path.");
    archive.source.path.clone().ok_or_else(no_path)
}

/// Lets the plugin write the member it has come to, whose header is `header`, to `target`,
/// and opens the file. `archive` is the size of the archive.
fn extract_one(
    turn: &Turn<'_, Packer>,
    target: &Path,
    header: &Header,
    archive: u64,
) -> Result<File, ErrorReply> {
    let failed = |text: &str| Err(ErrorReply::new(ErrorCode::InvalidData, text));
    let known = members::size(header).filter(|size| *size > 0);
    if members::size(header).is_none() && header.encrypted {
        turn.run(None, |packer| packer.process(Operation::Skip))??;
        return failed(members::UNKNOWN_SIZE);
    }
    // Where the size may be wrong, lcmd compares what comes with what was listed, which
    // was measured then.
    let exact = known.filter(|_| turn.run(None, |packer| packer.holds_many()) == Ok(true));
    let limit = exact.unwrap_or_else(|| archive.saturating_mul(MAX_RATIO).max(MIN_LIMIT));
    let path = target
        .to_str()
        .ok_or_else(|| {
            let text = "The folder for temporary files has a name that is not Unicode.";
            ErrorReply::new(ErrorCode::Io, text)
        })?
        .to_owned();
    turn.run(Some((target, limit)), move |packer| {
        packer.process(Operation::Extract(&path))
    })??;
    // Not followed: a plugin may restore a symbolic link, which could lead to any file
    // of the user.
    let Ok(written) = fs::symlink_metadata(target) else {
        return failed("The plugin has not written the file.");
    };
    if !written.is_file() {
        return failed("The plugin has written something that is not a file, such as a link.");
    }
    if exact.is_some_and(|size| written.len() != size) {
        return failed("The file has another size than the plugin said.");
    }
    if written.len() > limit {
        return failed("The file is much too large for this archive.");
    }
    Ok(File::open(target)?)
}
