//! Commands ("Commands" in `docs/PLUGIN_PROTOCOL.md`): implement [`Commands`]
//! and pass the requests on with [`call`].
//!
//! ```no_run
//! use std::io::{BufRead as _, BufReader};
//!
//! use lcmd_plugin::command::{self, Commands, RunParams, RunReply};
//! use lcmd_plugin::{ErrorReply, Info, Plugin, Request, Value};
//!
//! struct Lines;
//!
//! impl Commands for Lines {
//!     fn run(&self, request: &Request, params: &RunParams) -> Result<RunReply, ErrorReply> {
//!         let mut lines = 0;
//!         for item in params.items.iter().filter(|item| !item.folder) {
//!             request.check_cancelled()?;
//!             lines += BufReader::new(command::open(request, item)?).split(b'\n').count();
//!         }
//!         Ok(RunReply {
//!             message: Some(format!("Lines: {lines}")),
//!             ..RunReply::default()
//!         })
//!     }
//! }
//!
//! impl Plugin for Lines {
//!     fn info(&self) -> Info {
//!         Info::new("org.example.lines", "1.0", &["command"])
//!     }
//!
//!     fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
//!         command::call(self, request, method, params)
//!     }
//! }
//! ```

use std::fs::File;
use std::io::{self, Read};

pub use lcmd_plugin_protocol::command::{
    Folder, FolderRef, Item, PlaceRef, RUN, RunParams, RunReply,
};

use crate::{ErrorCode, ErrorReply, Request, Value, json, parse};

/// The commands of a plugin.
pub trait Commands {
    /// `command.run`: runs the command `params.command`. Call
    /// [`Request::progress`] every few seconds while the work takes long.
    fn run(&self, request: &Request, params: &RunParams) -> Result<RunReply, ErrorReply>;
}

/// Answers `command.run` through `commands`; other methods are unknown.
pub fn call(
    commands: &impl Commands,
    request: &Request,
    method: &str,
    params: Value,
) -> Result<Value, ErrorReply> {
    if method != RUN {
        return Err(ErrorReply::new(ErrorCode::UnknownMethod, "unknown method"));
    }
    let params: RunParams = parse(params)?;
    Ok(json!(commands.run(request, &params)?))
}

/// The contents of a file: from its path, or through lcmd when it has none.
pub fn open<'a>(request: &'a Request, item: &Item) -> Result<Box<dyn Read + 'a>, ErrorReply> {
    if let Some(path) = &item.path {
        return Ok(Box::new(File::open(path)?));
    }
    let source = item
        .source
        .ok_or_else(|| ErrorReply::new(ErrorCode::Unsupported, "this cannot be read"))?;
    Ok(Box::new(SourceReader {
        request,
        source,
        offset: 0,
    }))
}

struct SourceReader<'a> {
    request: &'a Request,
    source: u32,
    offset: u64,
}

impl Read for SourceReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self
            .request
            .read(self.source, self.offset, buffer)
            .map_err(io::Error::other)?;
        self.offset += count as u64;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::thread;

    use lcmd_plugin_protocol::frame::{self, FrameKind};
    use lcmd_plugin_protocol::message::Message;

    use super::*;
    use crate::{Info, Plugin, json, serve_on};

    /// Answers with what it read of every item.
    struct Reads;

    impl Commands for Reads {
        fn run(&self, request: &Request, params: &RunParams) -> Result<RunReply, ErrorReply> {
            let mut text = String::new();
            for item in &params.items {
                open(request, item)?.read_to_string(&mut text)?;
            }
            Ok(RunReply {
                text: Some(format!("{}: {text}", params.command)),
                ..RunReply::default()
            })
        }
    }

    impl Plugin for Reads {
        fn info(&self) -> Info {
            Info::new("x", "1", &["command"])
        }

        fn call(
            &self,
            request: &Request,
            method: &str,
            params: Value,
        ) -> Result<Value, ErrorReply> {
            call(self, request, method, params)
        }
    }

    /// The answer to the request `method`, after `hello`.
    fn answer(method: &str, params: Value) -> Message {
        let mut input = Vec::new();
        let hello = json!({
            "protocols": [1], "language": "en", "lcmd_version": "0", "plugin_id": "x"
        });
        for (id, method, params) in [(1, "hello", hello), (2, method, params)] {
            let message = Message::Request {
                method: method.to_owned(),
                params,
                parent: None,
            };
            let bytes = message.to_bytes().unwrap();
            frame::write_frame(&mut input, FrameKind::Message, id, &bytes).unwrap();
        }
        let (mut reader, writer) = io::pipe().unwrap();
        // The input stays open until both answers are there.
        let (hold, more) = io::pipe().unwrap();
        let input = io::Cursor::new(input).chain(hold);
        let server = thread::spawn(move || serve_on(Reads, input, writer));
        let mut next = || {
            let frame = frame::read_frame(&mut reader).unwrap().unwrap();
            Message::from_bytes(&frame.payload).unwrap()
        };
        next();
        let second = next();
        drop(more);
        server.join().unwrap().unwrap();
        second
    }

    #[test]
    fn a_command_reads_local_files_and_answers() {
        let folder = std::env::temp_dir().join(format!("lcmd-plugin-run-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, "alpha").unwrap();
        let params = |item: Value| {
            json!({
                "command": "count",
                "folder": {"name": "work"},
                "other_folder": {"name": "work"},
                "language": "en",
                "items": [item],
            })
        };
        let item = json!({"name": "a.txt", "folder": false, "path": file});
        let found = answer(RUN, params(item));
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(
            matches!(&found, Message::Result { result } if result["text"] == "count: alpha"),
            "{found:?}"
        );
        let unreadable = json!({"name": "b", "folder": false});
        assert!(matches!(
            answer(RUN, params(unreadable)),
            Message::Error(reply) if reply.code == ErrorCode::Unsupported
        ));
        assert!(matches!(
            answer("other", Value::Null),
            Message::Error(reply) if reply.code == ErrorCode::UnknownMethod
        ));
    }
}
