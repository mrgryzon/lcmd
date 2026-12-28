//! An example plugin for lcmd: txtar files open like folders, and can be made and
//! changed. A txtar file is a
//! comment followed by files, each after a line "-- name --".
//!
//! `cargo build --release -p lcmd-plugin --example txtar`, then copy
//! `target/release/examples/txtar` and the `plugin.toml` of this folder into
//! the folder `org.example.txtar-rust` of the plugin folder.

use std::fs::File;
use std::io::{self, BufRead as _, BufReader, BufWriter, Read, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use lcmd_plugin::archive::{self, Archive, Archives, Change, Member, MemberSender, Write};
use lcmd_plugin::{ErrorCode, ErrorReply, Info, Plugin, Request, Value};

struct Txtar;

/// The name of the file that `line` starts, if it starts one.
fn marker(line: &[u8]) -> Option<String> {
    let mut line = line;
    while let [rest @ .., b'\r' | b'\n'] = line {
        line = rest;
    }
    let name = line.strip_prefix(b"-- ")?.strip_suffix(b" --")?;
    Some(String::from_utf8_lossy(name).trim().to_owned())
}

/// What txtar files have no way to say.
fn unsupported(message: String) -> ErrorReply {
    ErrorReply::new(ErrorCode::Unsupported, message)
}

/// A file for a new archive: `size` bytes of `path` from `start` on.
struct Part {
    /// Of a file that was in the archive.
    id: Option<String>,
    name: String,
    path: PathBuf,
    start: u64,
    size: u64,
}

impl Part {
    fn data(&self) -> io::Result<impl Read + use<>> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.start))?;
        Ok(file.take(self.size))
    }

    /// Whether another file can follow: a marker is a line of its own.
    fn ends_a_line(&self) -> io::Result<bool> {
        if self.size == 0 {
            return Ok(true);
        }
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.start + self.size - 1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        Ok(last == *b"\n")
    }

    /// The file `path` of the user.
    fn new(name: String, path: &str, size: u64) -> Result<Self, ErrorReply> {
        let part = Self {
            id: None,
            name,
            path: path.into(),
            start: 0,
            size,
        };
        let mut reader = BufReader::new(part.data()?);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            if marker(&line).is_some() {
                return Err(unsupported(format!(
                    "“{}” has a line that would start another file.",
                    part.name
                )));
            }
            line.clear();
        }
        Ok(part)
    }
}

/// The comment and the files of the archive at `path`.
fn parts(path: &Path) -> Result<(Part, Vec<Part>), ErrorReply> {
    let part = |name, start, size, id| Part {
        id,
        name,
        path: path.to_path_buf(),
        start,
        size,
    };
    let mut files = Vec::new();
    let comment = for_each_file(File::open(path)?, |name, start, size| {
        files.push(part(name, start, size, Some(id(start, size))));
        Ok(())
    })?;
    Ok((part(String::new(), 0, comment, None), files))
}

/// The id says where the file is: reading it needs no second look.
fn id(start: u64, size: u64) -> String {
    format!("{start}:{size}")
}

/// Calls `found` with the name, the start and the size of each file. Returns the
/// size of the comment.
fn for_each_file(
    archive: impl Read,
    mut found: impl FnMut(String, u64, u64) -> Result<(), ErrorReply>,
) -> Result<u64, ErrorReply> {
    let mut reader = BufReader::new(archive);
    let mut line = Vec::new();
    let mut position = 0;
    let mut comment = None;
    // The file under way: its name and where its contents begin.
    let mut current: Option<(String, u64)> = None;
    loop {
        line.clear();
        let length = reader.read_until(b'\n', &mut line)? as u64;
        let next = marker(&line);
        if length == 0 || next.is_some() {
            comment.get_or_insert(position);
            if let Some((name, start)) = current.take() {
                found(name, start, position - start)?;
            }
        }
        if length == 0 {
            return Ok(comment.unwrap_or_default());
        }
        position += length;
        if let Some(name) = next {
            current = Some((name, position));
        }
    }
}

impl Archives for Txtar {
    fn list(
        &self,
        archive: &Archive<'_>,
        _folder: Option<&str>,
        members: &mut MemberSender<'_>,
    ) -> Result<(), ErrorReply> {
        for_each_file(archive.file(), |name, start, size| {
            members.add(&Member::file(&name, id(start, size), size))
        })?;
        Ok(())
    }

    fn read(&self, archive: &Archive<'_>, member: &str) -> Result<(), ErrorReply> {
        let (start, size) = member
            .split_once(':')
            .and_then(|(start, size)| Some((start.parse().ok()?, size.parse().ok()?)))
            .ok_or_else(|| ErrorReply::new(ErrorCode::NotFound, "There is no such file."))?;
        archive.send_all(&mut archive.file_from(start).take(size))
    }

    fn write(&self, write: &mut Write<'_>) -> Result<(), ErrorReply> {
        let (comment, mut files) = match write.original() {
            Some(path) => {
                let (comment, files) = parts(&path)?;
                (Some(comment), files)
            }
            None => (None, Vec::new()),
        };
        let mut folders = Vec::new();
        while let Some(change) = write.next_change()? {
            match change {
                Change::Delete(target) => files.retain(|file| file.id != target.id),
                Change::Rename(renaming) => {
                    for file in &mut files {
                        if file.id == renaming.target.id {
                            file.name.clone_from(&renaming.to);
                        }
                    }
                }
                Change::Add(new) if new.folder => folders.push(new.name),
                Change::Add(new) => {
                    if new.replace {
                        files.retain(|file| file.id != new.id);
                    }
                    let path = new.path.unwrap_or_default();
                    files.push(Part::new(new.name, &path, new.size.unwrap_or(0))?);
                }
            }
        }
        // A folder is there when a file is in it.
        for folder in folders {
            let folder = format!("{folder}/");
            if !files.iter().any(|file| file.name.starts_with(&folder)) {
                return Err(unsupported("Text archives have no empty folders.".into()));
            }
        }
        let mut last = None;
        let mut output = BufWriter::new(File::create_new(write.output())?);
        if let Some(comment) = comment {
            io::copy(&mut comment.data()?, &mut output)?;
            if !comment.ends_a_line()? && !files.is_empty() {
                output.write_all(b"\n")?;
            }
        }
        let mut done = 0;
        for file in &files {
            if !file.ends_a_line()? {
                // Only at the end of the archive.
                if let Some(other) = last.replace(file) {
                    return Err(unsupported(format!(
                        "Only one file can be without a line break at its end, not “{}” and “{}”.",
                        other.name, file.name
                    )));
                }
                continue;
            }
            done += store(file, &mut output)?;
            write.progress(done)?;
        }
        if let Some(file) = last {
            store(file, &mut output)?;
        }
        output.flush()?;
        Ok(())
    }
}

/// Adds `file` to the archive; the bytes of the user's files.
fn store(file: &Part, output: &mut impl io::Write) -> Result<u64, ErrorReply> {
    let line = format!("-- {} --\n", file.name);
    if marker(line.as_bytes()).as_ref() != Some(&file.name) || file.name.contains(['\r', '\n']) {
        return Err(unsupported(format!(
            "Text archives cannot store the name “{}”.",
            file.name
        )));
    }
    output.write_all(line.as_bytes())?;
    io::copy(&mut file.data()?, output)?;
    Ok(if file.id.is_none() { file.size } else { 0 })
}

impl Plugin for Txtar {
    fn info(&self) -> Info {
        Info::new("org.example.txtar-rust", "1.0", &["archive"])
    }

    fn call(&self, request: &Request, method: &str, params: Value) -> Result<Value, ErrorReply> {
        archive::call(self, request, method, params)
    }
}

fn main() -> std::io::Result<()> {
    lcmd_plugin::serve(Txtar)
}
