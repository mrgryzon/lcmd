//! File systems ("File systems" in `docs/PLUGIN_PROTOCOL.md`): implement
//! [`FileSystems`] and pass the requests on with [`call`].
//!
//! ```no_run
//! use lcmd_plugin::filesystem::{self, Entry, EntrySender, FileSystems, Output, Target};
//! use lcmd_plugin::{ErrorCode, ErrorReply, Info, Plugin, Request, Value};
//!
//! /// One folder with one file, which can only be read.
//! struct Hello;
//!
//! const TEXT: &[u8] = b"Hello";
//!
//! impl FileSystems for Hello {
//!     fn list(&self, _: &Target<'_>, entries: &mut EntrySender<'_>) -> Result<(), ErrorReply> {
//!         entries.add(&Entry::file("hello.txt", TEXT.len() as u64))
//!     }
//!
//!     fn stat(&self, target: &Target<'_>) -> Result<Entry, ErrorReply> {
//!         match target.path.as_str() {
//!             "/hello.txt" => Ok(Entry::file("hello.txt", TEXT.len() as u64)),
//!             _ => Err(ErrorReply::new(ErrorCode::NotFound, "no such file")),
//!         }
//!     }
//!
//!     fn read(&self, _: &Target<'_>, output: &mut Output<'_>) -> Result<(), ErrorReply> {
//!         output.send(TEXT)
//!     }
//! }
//!
//! impl Plugin for Hello {
//!     fn info(&self) -> Info {
//!         Info::new("org.example.hello", "1.0", &["filesystem"])
//!     }
//!
//!     fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
//!         filesystem::call(self, request, method, params)
//!     }
//! }
//! ```

use std::fs::File;
use std::io::{self, Read, Write as _};

use lcmd_plugin_protocol::frame::MAX_DATA;
use serde_json::json;

pub use lcmd_plugin_protocol::filesystem::{
    Ability, CONNECT, COPY, CREATE_FOLDER, Connection, Entries, Entry, LIST, Length, ListReply,
    PathParams, Place, READ, REMOVE, RENAME, ReadParams, RemoveParams, SET, SPACE, STAT, SetParams,
    Space, TargetParams, WRITE, WriteParams, safe_name,
};

use crate::{ErrorCode, ErrorReply, Request, Value, parse};

/// A list of entries is sent when it is about this long, as JSON.
const BATCH: usize = 32 * 1024;

/// The file systems of a plugin. Only listing and reading are needed; the rest is for
/// what `can` in the manifest says.
pub trait FileSystems {
    /// `filesystem.connect`: the only request in which the user can be asked
    /// ([`Request::password`], [`Request::choose`]). The path is empty.
    fn connect(&self, target: &Target<'_>) -> Result<(), ErrorReply> {
        let _ = target;
        Ok(())
    }

    /// `filesystem.list`. [`EntrySender::limit`] says when less is possible in the
    /// folder than elsewhere.
    fn list(&self, target: &Target<'_>, entries: &mut EntrySender<'_>) -> Result<(), ErrorReply>;

    /// `filesystem.stat`.
    fn stat(&self, target: &Target<'_>) -> Result<Entry, ErrorReply>;

    /// `filesystem.read`. When the file cannot be read to its end, return an error:
    /// what was sent counts as all of it otherwise.
    fn read(&self, target: &Target<'_>, output: &mut Output<'_>) -> Result<(), ErrorReply>;

    /// `filesystem.write`: reads `input` to its end and stores it.
    fn write(&self, target: &Target<'_>, input: &mut Input<'_>) -> Result<(), ErrorReply> {
        let _ = (target, input);
        Err(unsupported())
    }

    /// `filesystem.create_folder`.
    fn create_folder(&self, target: &Target<'_>) -> Result<(), ErrorReply> {
        let _ = target;
        Err(unsupported())
    }

    /// `filesystem.remove`: a file or link, or an empty folder (`folder`, only asked with
    /// `remove_folder` in the manifest).
    fn remove(&self, target: &Target<'_>, folder: bool) -> Result<(), ErrorReply> {
        let _ = (target, folder);
        Err(unsupported())
    }

    /// `filesystem.rename`: within a folder, or into another with `move`.
    fn rename(&self, target: &Target<'_>, to: &str) -> Result<(), ErrorReply> {
        let _ = (target, to);
        Err(unsupported())
    }

    /// `filesystem.copy`: a file, replacing one at `to`.
    fn copy(&self, target: &Target<'_>, to: &str) -> Result<(), ErrorReply> {
        let _ = (target, to);
        Err(unsupported())
    }

    /// `filesystem.set`: the time (seconds since 1970), the mode, or both.
    fn set(
        &self,
        target: &Target<'_>,
        modified: Option<f64>,
        mode: Option<u32>,
    ) -> Result<(), ErrorReply> {
        let _ = (target, modified, mode);
        Err(unsupported())
    }

    /// `filesystem.space`.
    fn space(&self, target: &Target<'_>) -> Result<Space, ErrorReply> {
        let _ = target;
        Err(unsupported())
    }
}

fn unsupported() -> ErrorReply {
    ErrorReply::new(ErrorCode::Unsupported, "this is not possible here")
}

/// Answers the methods of file systems through `systems`; others are unknown.
pub fn call(
    systems: &impl FileSystems,
    request: &Request,
    method: &str,
    params: Value,
) -> Result<Value, ErrorReply> {
    let target = |place, path| Target {
        request,
        place,
        path,
    };
    let path = |params| {
        let params: PathParams = parse(params)?;
        Ok::<_, ErrorReply>(target(params.place, params.path))
    };
    match method {
        CONNECT => {
            systems.connect(&target(parse(params)?, String::new()))?;
            Ok(Value::Null)
        }
        LIST => {
            let mut entries = EntrySender {
                request,
                batch: Entries::default(),
                length: 0,
                reply: ListReply::default(),
            };
            systems.list(&path(params)?, &mut entries)?;
            entries.flush()?;
            Ok(json!(entries.reply))
        }
        STAT => Ok(json!(systems.stat(&path(params)?)?)),
        READ => {
            let params: ReadParams = parse(params)?;
            let file = params
                .local_path
                .map(|path| File::options().write(true).create_new(true).open(path));
            let mut output = Output {
                request,
                offset: params.offset,
                length: params.length,
                file: file.transpose()?,
                sent: 0,
            };
            systems.read(&target(params.place, params.path), &mut output)?;
            Ok(json!(Length {
                length: output.sent
            }))
        }
        WRITE => {
            let params: WriteParams = parse(params)?;
            let mut input = Input {
                request,
                offset: params.offset,
                new: params.new,
                size: params.size,
                file: params.local_path.map(File::open).transpose()?,
                received: 0,
            };
            systems.write(&target(params.place, params.path), &mut input)?;
            Ok(json!(Length {
                length: input.received
            }))
        }
        CREATE_FOLDER => systems.create_folder(&path(params)?).map(|()| Value::Null),
        REMOVE => {
            let params: RemoveParams = parse(params)?;
            systems.remove(&target(params.place, params.path), params.folder)?;
            Ok(Value::Null)
        }
        RENAME => {
            let params: TargetParams = parse(params)?;
            systems.rename(&target(params.place, params.path), &params.to)?;
            Ok(Value::Null)
        }
        COPY => {
            let params: TargetParams = parse(params)?;
            systems.copy(&target(params.place, params.path), &params.to)?;
            Ok(Value::Null)
        }
        SET => {
            let params: SetParams = parse(params)?;
            systems.set(
                &target(params.place, params.path),
                params.modified,
                params.mode,
            )?;
            Ok(Value::Null)
        }
        SPACE => Ok(json!(systems.space(&path(params)?)?)),
        _ => Err(ErrorReply::new(ErrorCode::UnknownMethod, "unknown method")),
    }
}

/// The file or folder a request is about.
pub struct Target<'a> {
    pub request: &'a Request,
    pub place: Place,
    /// `/` for the root, otherwise `/` before each name.
    pub path: String,
}

impl Target<'_> {
    /// The id of the connection; empty when the file system has no fields.
    pub fn connection(&self) -> &str {
        self.place
            .connection
            .as_ref()
            .map_or("", |connection| &connection.id)
    }

    /// The value of a field of the form, `None` when it was left empty.
    pub fn setting(&self, key: &str) -> Option<&Value> {
        self.place.connection.as_ref()?.settings.get(key)
    }

    /// A text of the form; empty when it was left empty.
    pub fn text(&self, key: &str) -> &str {
        self.setting(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

/// Sends the entries of a folder, many in a message.
pub struct EntrySender<'a> {
    request: &'a Request,
    batch: Entries,
    length: usize,
    reply: ListReply,
}

impl EntrySender<'_> {
    pub fn add(&mut self, entry: &Entry) -> Result<(), ErrorReply> {
        let length = serde_json::to_vec(entry)
            .map_err(|error| ErrorReply::new(ErrorCode::Internal, error.to_string()))?
            .len();
        if self.length + length > BATCH {
            self.flush()?;
        }
        self.length += length + 1;
        self.batch.entries.push(entry.clone());
        Ok(())
    }

    /// Sends what was added so far: when the next entries take a while.
    pub fn flush(&mut self) -> Result<(), ErrorReply> {
        self.request.check_cancelled()?;
        if self.batch.entries.is_empty() {
            return Ok(());
        }
        self.length = 0;
        self.request.partial(json!(std::mem::take(&mut self.batch)))
    }

    /// Only this is possible in the folder.
    pub fn limit(&mut self, can: &[Ability]) {
        self.reply.can = Some(can.iter().map(|word| word.as_str().to_owned()).collect());
    }
}

/// Takes the contents of a file, wherever lcmd wants them.
pub struct Output<'a> {
    request: &'a Request,
    /// Where to start; 0 without `ranges`.
    pub offset: u64,
    /// How many bytes at most; `None`: to the end.
    pub length: Option<u64>,
    file: Option<File>,
    sent: u64,
}

impl Output<'_> {
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), ErrorReply> {
        match &mut self.file {
            Some(file) => {
                self.request.check_cancelled()?;
                file.write_all(bytes)?;
            }
            None => self.request.send(bytes)?,
        }
        self.sent += bytes.len() as u64;
        Ok(())
    }

    /// Sends what `reader`, which is at [`Output::offset`], has: at most
    /// [`Output::length`] bytes.
    pub fn send_all(&mut self, reader: impl Read) -> Result<(), ErrorReply> {
        let mut reader = reader.take(self.length.unwrap_or(u64::MAX));
        let mut buffer = vec![0; MAX_DATA];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(count) => self.send(&buffer[..count])?,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// The contents of a file to store, as a reader. An error of it means that the rest
/// does not come: store nothing then.
pub struct Input<'a> {
    request: &'a Request,
    /// Keep this many bytes of the file and write after them.
    pub offset: Option<u64>,
    /// The file must not exist.
    pub new: bool,
    /// How much comes, when lcmd knows it.
    pub size: Option<u64>,
    file: Option<File>,
    received: u64,
}

impl Read for Input<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = match &mut self.file {
            Some(file) => file.read(buffer)?,
            None => self.request.receive(buffer).map_err(io::Error::other)?,
        };
        self.received += count as u64;
        Ok(count)
    }
}
