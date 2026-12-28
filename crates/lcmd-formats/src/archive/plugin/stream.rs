//! The data of members: `archive.read`, one request for a file, and
//! `archive.extract`, one pass over the archive for many.
//!
//! Both hold back the end of a file until the plugin said that all of it was
//! sent, so an error after the last byte still makes the read fail, and a file
//! that is longer or shorter than listed never looks complete.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::sync::{Arc, Mutex, PoisonError};

use lcmd_plugin_host::protocol::archive::{EXTRACT, ExtractParams, MemberParams, Part, READ};
use lcmd_plugin_host::{Call, Event, PluginError};

use super::super::rewritable::NeedsPassword;
use super::Plugin;
use super::source::Served;
use crate::vfs::CancelToken;

/// The longest list of ids in one request, as JSON: well below the longest
/// message, whose other parts are short.
const MAX_IDS: usize = 700 * 1024;

/// Bytes of a file of which `size` are expected.
struct Expected {
    size: u64,
    seen: u64,
}

impl Expected {
    fn new(size: u64) -> Self {
        Self { size, seen: 0 }
    }

    /// Counts bytes; whether these were the last.
    fn count(&mut self, plugin: &Plugin, bytes: &[u8]) -> io::Result<bool> {
        self.seen = self.seen.saturating_add(bytes.len() as u64);
        if self.seen > self.size {
            return Err(plugin.damaged("a file is longer than it was listed"));
        }
        Ok(self.seen == self.size)
    }

    fn finish(&self, plugin: &Plugin) -> io::Result<()> {
        if self.seen == self.size {
            Ok(())
        } else {
            Err(plugin.damaged("a file is shorter than it was listed"))
        }
    }
}

/// Where a [`Chunks`] gets its data.
trait Feed: Send {
    /// The next bytes; `None` at the end, which is only reached when everything
    /// was right.
    fn next(&mut self) -> io::Result<Option<Vec<u8>>>;
}

/// A [`Feed`] as a reader, one chunk ahead: the chunk that ends a file is only
/// handed out once the feed has confirmed the end.
struct Chunks<F> {
    feed: F,
    chunk: Vec<u8>,
    position: usize,
}

impl<F: Feed> Chunks<F> {
    /// Waits for the first bytes, so that opening a member fails when it cannot
    /// be read at all.
    fn open(mut feed: F) -> io::Result<Self> {
        let chunk = feed.next()?.unwrap_or_default();
        Ok(Self {
            feed,
            chunk,
            position: 0,
        })
    }
}

impl<F: Feed> Read for Chunks<F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.position == self.chunk.len() {
            match self.feed.next()? {
                Some(chunk) => {
                    self.chunk = chunk;
                    self.position = 0;
                }
                None => return Ok(0),
            }
        }
        let rest = &self.chunk[self.position..];
        let count = rest.len().min(buffer.len());
        buffer[..count].copy_from_slice(&rest[..count]);
        self.position += count;
        Ok(count)
    }
}

/// Reads the file `id` with a request of its own.
pub(super) fn read_one(
    plugin: &Arc<Plugin>,
    id: &[u8],
    size: u64,
    served: &Arc<Served>,
    cancel: &CancelToken,
) -> io::Result<Box<dyn Read + Send>> {
    let params = MemberParams {
        kind: plugin.spec.name.clone(),
        source: served.source(),
        member: text(id),
    };
    let call = plugin
        .open(READ, &params, served, cancel)
        .map_err(|error| served.failure(plugin, error))?;
    Ok(Box::new(Chunks::open(One {
        plugin: Arc::clone(plugin),
        served: Arc::clone(served),
        call,
        expected: Expected::new(size),
        over: false,
    })?))
}

/// An id as it came from the plugin, which was text.
fn text(id: &[u8]) -> String {
    String::from_utf8_lossy(id).into_owned()
}

struct One {
    plugin: Arc<Plugin>,
    served: Arc<Served>,
    call: Call,
    expected: Expected,
    over: bool,
}

impl Feed for One {
    fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut last = None;
        while !self.over {
            let event = self
                .call
                .next_event()
                .map_err(|error| self.served.failure(&self.plugin, error))?;
            match event {
                Some(Event::Data(bytes)) => {
                    if self.expected.count(&self.plugin, &bytes)? {
                        // Data frames are never empty, so more would be an error.
                        last = Some(bytes);
                    } else {
                        return Ok(Some(bytes));
                    }
                }
                Some(Event::Partial(_)) => {
                    return Err(self.plugin.broken("a partial result of archive.read"));
                }
                Some(Event::Progress(_) | Event::DataEnd) => {}
                Some(Event::Done(_)) | None => {
                    self.expected.finish(&self.plugin)?;
                    self.over = true;
                }
            }
        }
        Ok(last)
    }
}

/// Files of an ordered type that somebody is going to read, most likely in the
/// order of the archive. While they do, one request serves them; whoever goes
/// back, or comes after an error, starts another one for the files that are left.
pub(super) struct Pass {
    /// In the order of the archive.
    files: Vec<(Arc<[u8]>, u64)>,
    places: HashMap<Arc<[u8]>, usize>,
    /// These are all files of the archive.
    all: bool,
    /// Whose pass it is.
    cancel: CancelToken,
    progress: Mutex<Progress>,
}

struct Progress {
    /// The files not read to their end yet.
    wanted: Vec<bool>,
    /// The request under way, when no file is being read from it.
    running: Option<Running>,
}

impl Pass {
    pub(super) fn new(files: Vec<(Arc<[u8]>, u64)>, all: bool, cancel: &CancelToken) -> Self {
        Self {
            places: files
                .iter()
                .enumerate()
                .map(|(place, (id, _))| (Arc::clone(id), place))
                .collect(),
            progress: Mutex::new(Progress {
                wanted: vec![true; files.len()],
                running: None,
            }),
            files,
            all,
            cancel: cancel.clone(),
        }
    }

    /// Whether a read of `id` for the work that `cancel` cancels belongs to it.
    pub(super) fn serves(&self, id: &[u8], cancel: &CancelToken) -> bool {
        self.cancel.is_same(cancel) && self.places.contains_key(id)
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A request for the files that are left, from `place` on.
    fn start(&self, plugin: &Plugin, place: usize, served: &Arc<Served>) -> io::Result<Running> {
        let mut requested = HashSet::new();
        let mut ids = Vec::new();
        let mut length = 0;
        {
            let progress = self.progress();
            for (at, (id, _)) in self.files.iter().enumerate().skip(place) {
                if !(progress.wanted[at] || at == place) {
                    continue;
                }
                let id_text = text(id);
                // With quotes, comma and escapes.
                length += serde_json::to_string(&id_text).map_or(id.len(), |json| json.len()) + 1;
                if length > MAX_IDS && !ids.is_empty() {
                    break;
                }
                requested.insert(at);
                ids.push(id_text);
            }
        }
        let params = ExtractParams {
            kind: plugin.spec.name.clone(),
            source: served.source(),
            members: (!self.all || requested.len() < self.files.len()).then_some(ids),
        };
        let call = plugin
            .open(EXTRACT, &params, served, &self.cancel)
            .map_err(|error| served.failure(plugin, error))?;
        Ok(Running {
            call,
            served: Arc::clone(served),
            requested,
            at: At::Before(place),
        })
    }

    /// The place of a file the plugin names, which must be one that was asked for.
    fn place(&self, plugin: &Plugin, running: &Running, id: &str) -> io::Result<usize> {
        self.places
            .get(id.as_bytes())
            .copied()
            .filter(|place| running.requested.contains(place))
            .ok_or_else(|| plugin.broken("archive.extract sends a file nobody asked for"))
    }
}

/// A request for files under way.
struct Running {
    call: Call,
    served: Arc<Served>,
    /// The places of the files asked for.
    requested: HashSet<usize>,
    at: At,
}

/// How far a request has come.
#[derive(Clone, Copy, Debug)]
enum At {
    /// Every file before this place is over.
    Before(usize),
    /// The data of the file at this place comes, or its end; so many bytes were
    /// seen.
    In(usize, u64),
}

/// What came next from a request.
enum Step {
    Data(Vec<u8>),
    Part(Part),
}

/// Why a file cannot be read.
enum Trouble {
    /// Only this file: the request goes on with the next.
    File(io::Error),
    /// The request is over.
    Request(io::Error),
}

impl Running {
    fn step(&mut self, plugin: &Plugin) -> io::Result<Step> {
        loop {
            let event = self
                .call
                .next_event()
                .map_err(|error| self.served.failure(plugin, error))?;
            match event {
                Some(Event::Data(bytes)) => return Ok(Step::Data(bytes)),
                Some(Event::Partial(value)) => {
                    return Part::from_value(value)
                        .map(Step::Part)
                        .ok_or_else(|| plugin.broken("a partial result of archive.extract"));
                }
                Some(Event::Progress(_) | Event::DataEnd) => {}
                Some(Event::Done(_)) | None => {
                    return Err(plugin.broken("archive.extract left out a file"));
                }
            }
        }
    }

    /// Goes on to the start of the data of the file at `wanted`; files before it
    /// are dropped.
    fn seek(&mut self, plugin: &Plugin, pass: &Pass, wanted: usize) -> Result<(), Trouble> {
        loop {
            match (self.step(plugin).map_err(Trouble::Request)?, self.at) {
                (Step::Data(bytes), At::In(place, seen)) => {
                    let mut expected = Expected {
                        size: pass.files[place].1,
                        seen,
                    };
                    expected.count(plugin, &bytes).map_err(Trouble::Request)?;
                    self.at = At::In(place, expected.seen);
                }
                (Step::Data(_), At::Before(_)) => {
                    return Err(Trouble::Request(
                        plugin.broken("data of archive.extract without a file"),
                    ));
                }
                (Step::Part(part), at) => {
                    let id = match &part {
                        Part::Begin(id) | Part::Done(id) | Part::Failed(id, _) => id,
                    };
                    let place = pass.place(plugin, self, id).map_err(Trouble::Request)?;
                    let fits = match (at, &part) {
                        (At::Before(next), Part::Begin(_) | Part::Failed(..)) => place >= next,
                        (At::In(now, _), Part::Done(_) | Part::Failed(..)) => place == now,
                        _ => false,
                    };
                    if !fits {
                        return Err(Trouble::Request(
                            plugin.broken("the parts of archive.extract are out of order"),
                        ));
                    }
                    if place > wanted {
                        // It cannot be sent any more.
                        return Err(Trouble::Request(
                            plugin.broken("archive.extract left out a file"),
                        ));
                    }
                    match part {
                        Part::Begin(_) => {
                            self.at = At::In(place, 0);
                            if place == wanted {
                                return Ok(());
                            }
                        }
                        Part::Done(_) => self.at = At::Before(place + 1),
                        Part::Failed(_, reply) => {
                            self.at = At::Before(place + 1);
                            if place == wanted {
                                let error = PluginError::reply(&plugin.name, &reply);
                                return Err(Trouble::File(self.served.failure(plugin, error)));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Whether the file at `place` is still to come.
    fn reaches(&self, place: usize) -> bool {
        self.requested.contains(&place)
            && match self.at {
                At::Before(next) => place >= next,
                At::In(now, _) => place > now,
            }
    }
}

/// Reads the file `id` of `pass`, from its request if that still comes to it.
pub(super) fn read_ordered(
    plugin: &Arc<Plugin>,
    pass: &Arc<Pass>,
    id: &[u8],
    served: &Arc<Served>,
) -> io::Result<Box<dyn Read + Send>> {
    let place = *pass
        .places
        .get(id)
        .ok_or_else(|| plugin.broken("a file of another pass"))?;
    let running = pass.progress().running.take();
    if let Some(running) = running.filter(|running| running.reaches(place)) {
        let same_password = running.served.has_password_of(served);
        match Chunks::open(File::seek(plugin, pass, running, place)) {
            Ok(reader) => return Ok(Box::new(reader)),
            Err(error) if pass.cancel.is_cancelled() => return Err(error),
            // The plugin answered about this file and would do so again, unless
            // it has another password now.
            Err(error)
                if pass.progress().running.is_some()
                    && (same_password || NeedsPassword::of(&error).is_none()) =>
            {
                return Err(error);
            }
            // The request failed, perhaps with a file nobody wants.
            Err(_) => pass.progress().running = None,
        }
    }
    let running = pass.start(plugin, place, served)?;
    Ok(Box::new(Chunks::open(File::seek(
        plugin, pass, running, place,
    ))?))
}

/// The data of one file of a [`Pass`].
struct File {
    plugin: Arc<Plugin>,
    pass: Arc<Pass>,
    place: usize,
    /// The request, until the file is over.
    running: Option<Running>,
    begun: bool,
}

impl File {
    fn seek(plugin: &Arc<Plugin>, pass: &Arc<Pass>, running: Running, place: usize) -> Self {
        Self {
            plugin: Arc::clone(plugin),
            pass: Arc::clone(pass),
            place,
            running: Some(running),
            begun: false,
        }
    }

    /// The next bytes; `None` when the file is over and right.
    fn advance(&mut self, running: &mut Running) -> Result<Option<Vec<u8>>, Trouble> {
        if !self.begun {
            running.seek(&self.plugin, &self.pass, self.place)?;
            self.begun = true;
        }
        let At::In(_, seen) = running.at else {
            return Ok(None);
        };
        let mut expected = Expected {
            size: self.pass.files[self.place].1,
            seen,
        };
        let mut last = None;
        loop {
            match running.step(&self.plugin).map_err(Trouble::Request)? {
                Step::Data(bytes) => {
                    let complete = expected
                        .count(&self.plugin, &bytes)
                        .map_err(Trouble::Request)?;
                    running.at = At::In(self.place, expected.seen);
                    if !complete {
                        return Ok(Some(bytes));
                    }
                    last = Some(bytes);
                }
                Step::Part(part) => {
                    let id = match &part {
                        Part::Begin(id) | Part::Done(id) | Part::Failed(id, _) => id,
                    };
                    let place = self
                        .pass
                        .place(&self.plugin, running, id)
                        .map_err(Trouble::Request)?;
                    if place != self.place || matches!(part, Part::Begin(_)) {
                        return Err(Trouble::Request(
                            self.plugin
                                .broken("the parts of archive.extract are out of order"),
                        ));
                    }
                    running.at = At::Before(place + 1);
                    if let Part::Failed(_, reply) = part {
                        let error = PluginError::reply(&self.plugin.name, &reply);
                        return Err(Trouble::File(running.served.failure(&self.plugin, error)));
                    }
                    expected.finish(&self.plugin).map_err(Trouble::File)?;
                    self.pass.progress().wanted[place] = false;
                    return Ok(last);
                }
            }
        }
    }
}

impl Feed for File {
    fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Some(mut running) = self.running.take() else {
            return Ok(None);
        };
        match self.advance(&mut running) {
            Ok(data) => {
                if matches!(running.at, At::In(..)) {
                    self.running = Some(running);
                } else {
                    self.pass.progress().running = Some(running);
                }
                Ok(data)
            }
            Err(Trouble::File(error)) => {
                self.pass.progress().running = Some(running);
                Err(error)
            }
            // Dropping the request cancels it.
            Err(Trouble::Request(error)) => Err(error),
        }
    }
}

impl Drop for File {
    /// A file not read to its end: the request can still serve the next ones,
    /// which skips the rest.
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            self.pass.progress().running = Some(running);
        }
    }
}
