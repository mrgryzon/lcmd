//! Archive types ("Archive types" in `docs/PLUGIN_PROTOCOL.md`): implement
//! [`Archives`] and pass the requests on with [`call`].
//!
//! ```no_run
//! use std::io::{BufRead as _, BufReader, Read as _};
//!
//! use lcmd_plugin::archive::{self, Archive, Archives, Member, MemberSender};
//! use lcmd_plugin::{ErrorCode, ErrorReply, Info, Plugin, Request, Value};
//!
//! /// Files whose first line is the name of the only member.
//! struct Notes;
//!
//! impl Archives for Notes {
//!     fn list(
//!         &self,
//!         archive: &Archive<'_>,
//!         _folder: Option<&str>,
//!         members: &mut MemberSender<'_>,
//!     ) -> Result<(), ErrorReply> {
//!         let mut name = String::new();
//!         let start = BufReader::new(archive.file()).read_line(&mut name)?;
//!         members.add(&Member::file(name.trim_end(), start, archive.size() - start as u64))
//!     }
//!
//!     fn read(&self, archive: &Archive<'_>, member: &str) -> Result<(), ErrorReply> {
//!         let start = member
//!             .parse()
//!             .map_err(|_| ErrorReply::new(ErrorCode::NotFound, "no such member"))?;
//!         archive.send_all(&mut archive.file_from(start))
//!     }
//! }
//!
//! impl Plugin for Notes {
//!     fn info(&self) -> Info {
//!         Info::new("org.example.notes", "1.0", &["archive"])
//!     }
//!
//!     fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
//!         archive::call(self, request, method, params)
//!     }
//! }
//! ```

use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use lcmd_plugin_protocol::frame::MAX_DATA;
use serde_json::json;

pub use lcmd_plugin_protocol::archive::{
    CHECK, CheckParams, CheckReply, EXTRACT, ExtractParams, LIST, ListParams, Member, MemberParams,
    Members, Part, READ,
};

pub use crate::archive_write::{Addition, Change, Renaming, Target, WRITE, Write, WriteParams};
use crate::{ErrorCode, ErrorReply, Request, Source, Value, parse};

/// A list of members is sent when it is about this long, as JSON.
const BATCH: usize = 64 * 1024;

/// The archive types of a plugin. What a method does not do, because the manifest
/// does not ask for it, needs no implementation.
pub trait Archives {
    /// `archive.check`: whether the plugin can list the file, which starts with
    /// `head` and ends with `tail`.
    fn check(&self, archive: &Archive<'_>, head: &[u8], tail: &[u8]) -> Result<bool, ErrorReply> {
        let _ = (archive, head, tail);
        Ok(true)
    }

    /// `archive.list`: the members of the archive, or of its deferred folder.
    fn list(
        &self,
        archive: &Archive<'_>,
        folder: Option<&str>,
        members: &mut MemberSender<'_>,
    ) -> Result<(), ErrorReply>;

    /// `archive.read`: the contents of the file with this id, with
    /// [`Request::send`].
    fn read(&self, archive: &Archive<'_>, member: &str) -> Result<(), ErrorReply> {
        let _ = (archive, member);
        Err(unknown_method())
    }

    /// `archive.extract`: the files that `output` wants, for `ordered` types.
    fn extract(&self, archive: &Archive<'_>, output: &mut Extract<'_>) -> Result<(), ErrorReply> {
        let _ = (archive, output);
        Err(unknown_method())
    }

    /// `archive.write`: a new archive, or one with changes, for types with `can`.
    fn write(&self, write: &mut Write<'_>) -> Result<(), ErrorReply> {
        let _ = write;
        Err(unknown_method())
    }
}

fn unknown_method() -> ErrorReply {
    ErrorReply::new(ErrorCode::UnknownMethod, "unknown method")
}

/// Answers the methods of archives through `archives`; others are unknown.
pub fn call(
    archives: &impl Archives,
    request: &Request,
    method: &str,
    params: Value,
) -> Result<Value, ErrorReply> {
    let archive = |kind, source| Archive {
        request,
        kind,
        source,
    };
    match method {
        CHECK => {
            let params: CheckParams = parse(params)?;
            let decode = |text: &str| {
                BASE64
                    .decode(text)
                    .map_err(|_| ErrorReply::new(ErrorCode::InvalidParams, "not Base64"))
            };
            let (head, tail) = (decode(&params.head)?, decode(&params.tail)?);
            let archive = archive(params.kind, params.source);
            let matches = archives.check(&archive, &head, &tail)?;
            Ok(json!(CheckReply { matches }))
        }
        LIST => {
            let params: ListParams = parse(params)?;
            let mut members = MemberSender {
                request,
                batch: Members::default(),
                length: 0,
            };
            let archive = archive(params.kind, params.source);
            archives.list(&archive, params.folder.as_deref(), &mut members)?;
            members.flush()?;
            Ok(Value::Null)
        }
        READ => {
            let params: MemberParams = parse(params)?;
            archives.read(&archive(params.kind, params.source), &params.member)?;
            Ok(Value::Null)
        }
        EXTRACT => {
            let params: ExtractParams = parse(params)?;
            let mut output = Extract {
                request,
                wanted: params.members.map(|ids| ids.into_iter().collect()),
            };
            archives.extract(&archive(params.kind, params.source), &mut output)?;
            Ok(Value::Null)
        }
        WRITE => {
            archives.write(&mut Write::new(request, parse(params)?))?;
            Ok(Value::Null)
        }
        _ => Err(unknown_method()),
    }
}

/// The archive a request is about.
pub struct Archive<'a> {
    pub request: &'a Request,
    /// The `type` of the manifest.
    pub kind: String,
    pub source: Source,
}

impl<'a> Archive<'a> {
    pub fn size(&self) -> u64 {
        self.source.size.unwrap_or(0)
    }

    /// The archive as a file, read through lcmd. Every read is a request: put a
    /// [`std::io::BufReader`] around it.
    pub fn file(&self) -> SourceFile<'a> {
        self.file_from(0)
    }

    /// [`Archive::file`], positioned at `start`.
    pub fn file_from(&self, start: u64) -> SourceFile<'a> {
        let mut file = SourceFile::new(self.request, self.source.id, self.size());
        file.position = start;
        file
    }

    /// Sends all of `reader` as the contents of a file.
    pub fn send_all(&self, reader: &mut impl Read) -> Result<(), ErrorReply> {
        let mut buffer = vec![0; MAX_DATA];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(count) => self.request.send(&buffer[..count])?,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Opens something with the password of the archive: `open` returns `None`
    /// when the password is wrong. Pass the error on, lcmd then asks the user and
    /// sends the request again.
    pub fn unlock<T>(
        &self,
        open: impl FnOnce(&str) -> Result<Option<T>, ErrorReply>,
    ) -> Result<T, ErrorReply> {
        let password = self.request.password(None, false)?;
        open(&password)?.ok_or_else(|| ErrorReply::new(ErrorCode::WrongPassword, "wrong password"))
    }
}

/// A [`Source`] as a file.
pub struct SourceFile<'a> {
    request: &'a Request,
    source: u32,
    size: u64,
    position: u64,
}

impl<'a> SourceFile<'a> {
    pub(crate) fn new(request: &'a Request, source: u32, size: u64) -> Self {
        Self {
            request,
            source,
            size,
            position: 0,
        }
    }
}

impl Read for SourceFile<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = buffer.len().min(MAX_DATA);
        let count = self
            .request
            .read(self.source, self.position, &mut buffer[..length])
            .map_err(io::Error::other)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for SourceFile<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.size.checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// Sends the members of an archive, many in a message.
pub struct MemberSender<'a> {
    request: &'a Request,
    batch: Members,
    length: usize,
}

impl MemberSender<'_> {
    pub fn add(&mut self, member: &Member) -> Result<(), ErrorReply> {
        let length = serde_json::to_vec(member)
            .map_err(|error| ErrorReply::new(ErrorCode::Internal, error.to_string()))?
            .len();
        if self.length + length > BATCH {
            self.flush()?;
        }
        self.length += length + 1;
        self.batch.members.push(member.clone());
        Ok(())
    }

    fn flush(&mut self) -> Result<(), ErrorReply> {
        self.request.check_cancelled()?;
        if self.batch.members.is_empty() {
            return Ok(());
        }
        self.length = 0;
        self.request.partial(json!(std::mem::take(&mut self.batch)))
    }
}

/// The files of a pass over an ordered archive. For each one that is
/// [wanted](Extract::wants), in order: [`Extract::begin`], [`Request::send`],
/// [`Extract::done`], or [`Extract::fail`] at any time.
pub struct Extract<'a> {
    request: &'a Request,
    /// The files still to come; `None`: all.
    wanted: Option<HashSet<String>>,
}

impl Extract<'_> {
    pub fn wants(&self, id: &str) -> bool {
        self.wanted.as_ref().is_none_or(|ids| ids.contains(id))
    }

    /// Whether the pass may end here.
    pub fn is_complete(&self) -> bool {
        self.wanted.as_ref().is_some_and(HashSet::is_empty)
    }

    pub fn begin(&mut self, id: &str) -> Result<(), ErrorReply> {
        self.part(&Part::Begin(id.to_owned()))
    }

    pub fn done(&mut self, id: &str) -> Result<(), ErrorReply> {
        self.over(id);
        self.part(&Part::Done(id.to_owned()))
    }

    /// Only this file failed; the next ones may follow.
    pub fn fail(&mut self, id: &str, reply: ErrorReply) -> Result<(), ErrorReply> {
        self.over(id);
        self.part(&Part::Failed(id.to_owned(), reply))
    }

    fn over(&mut self, id: &str) {
        if let Some(ids) = &mut self.wanted {
            ids.remove(id);
        }
    }

    fn part(&self, part: &Part) -> Result<(), ErrorReply> {
        self.request.partial(part.to_value())
    }
}
