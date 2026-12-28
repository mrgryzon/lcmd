//! The archive as a plugin gets it: bytes it reads through lcmd, or a file with
//! a path.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use lcmd_plugin_host::protocol::message::{PasswordParams, Source};
use lcmd_plugin_host::protocol::{ErrorCode, ErrorReply};
use lcmd_plugin_host::{Callbacks, PluginError, Problem};
use lcmd_vfs::error::Refused;

use super::super::rewritable::NeedsPassword;
use super::{FreeSpace, Plugin};
use crate::Password;
use crate::i18n::gettext;
use crate::vfs::{CancelToken, ReadSeek};

/// The id of the archive in every request: there is only one source.
const SOURCE: u32 = 1;

/// An archive during a request (or two after each other), and what the plugin
/// asked about it.
pub(super) struct Served {
    name: String,
    size: u64,
    path: Option<String>,
    copy: Option<Arc<LocalCopy>>,
    file: Mutex<Box<dyn ReadSeek + Send>>,
    answers: Mutex<Answers>,
}

#[derive(Default)]
struct Answers {
    password: Option<Password>,
    /// The plugin got the password.
    gave: bool,
    /// Why the archive could not be read: the plugin only knows that.
    unreadable: Option<io::Error>,
}

impl Served {
    pub(super) fn new(
        mut file: Box<dyn ReadSeek + Send>,
        name: String,
        path: Option<String>,
        copy: Option<Arc<LocalCopy>>,
        password: Option<Password>,
    ) -> io::Result<Arc<Self>> {
        // The size of a member of another archive is known without reading it.
        let size = file.seek(SeekFrom::End(0))?;
        Ok(Arc::new(Self {
            name,
            size,
            path,
            copy,
            file: Mutex::new(file),
            answers: Mutex::new(Answers {
                password,
                ..Answers::default()
            }),
        }))
    }

    pub(super) fn source(&self) -> Source {
        Source {
            id: SOURCE,
            name: self.name.clone(),
            size: Some(self.size),
            path: self.path.clone(),
        }
    }

    pub(super) fn copy(&self) -> Option<Arc<LocalCopy>> {
        self.copy.clone()
    }

    fn answers(&self) -> std::sync::MutexGuard<'_, Answers> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn gave_password(&self) -> bool {
        self.answers().gave
    }

    /// Whether requests about both get the same password.
    pub(super) fn has_password_of(&self, other: &Self) -> bool {
        let own = self.answers().password.clone();
        own == other.answers().password
    }

    /// At most `length` bytes at `offset`.
    pub(super) fn read_at(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        (&mut *file).take(length as u64).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// This archive as the callbacks of a request.
    pub(super) fn callbacks(self: &Arc<Self>) -> Arc<dyn Callbacks> {
        Arc::new(Handle(Arc::clone(self)))
    }

    /// The error of a request that failed with `error`; [`NeedsPassword`] when that
    /// is about a password.
    pub(super) fn failure(&self, plugin: &Plugin, error: PluginError) -> io::Error {
        let mut answers = self.answers();
        if matches!(
            error.code(),
            Some(ErrorCode::PasswordRequired | ErrorCode::WrongPassword)
        ) {
            return io::Error::other(NeedsPassword {
                wrong: answers.password.is_some(),
            });
        }
        if let Some(cause) = answers.unreadable.take() {
            return cause;
        }
        drop(answers);
        let kind = match error.code() {
            Some(ErrorCode::InvalidData) => io::ErrorKind::InvalidData,
            Some(ErrorCode::NoSpace) => io::ErrorKind::StorageFull,
            _ if error.problem == Problem::TimedOut => io::ErrorKind::TimedOut,
            // Not "not found" or "permission denied": those would be taken for
            // the archive itself, and lose the name of the plugin.
            _ => io::ErrorKind::Other,
        };
        // Whether lcmd cancelled is known to the caller. A plugin that gives up
        // by itself has failed.
        let error = if error.is_cancelled() {
            plugin.error(Problem::Reply(ErrorReply::new(ErrorCode::Cancelled, "")))
        } else {
            error
        };
        // A plugin that will not do this says so in a sentence of its own,
        // which needs no "I/O error at" around it.
        if matches!(&error.problem, Problem::Reply(reply) if reply.code == ErrorCode::Unsupported) {
            return io::Error::new(kind, Refused(error.to_string()));
        }
        io::Error::new(kind, error)
    }
}

/// [`Served`] for the threads of the host.
struct Handle(Arc<Served>);

impl Callbacks for Handle {
    fn password(&self, params: &PasswordParams, _: &CancelToken) -> Result<Password, ErrorReply> {
        if params.wrong {
            return Err(ErrorReply::new(ErrorCode::WrongPassword, "wrong password"));
        }
        let mut answers = self.0.answers();
        let password = answers
            .password
            .clone()
            .ok_or_else(|| ErrorReply::new(ErrorCode::PasswordRequired, "a password is needed"))?;
        answers.gave = true;
        Ok(password)
    }

    fn read(
        &self,
        source: u32,
        offset: u64,
        buffer: &mut [u8],
        cancel: &CancelToken,
    ) -> io::Result<usize> {
        if source != SOURCE {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such source"));
        }
        if offset >= self.0.size {
            return Ok(0);
        }
        let mut file = self.0.file.lock().unwrap_or_else(PoisonError::into_inner);
        if cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let result = file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| file.read(buffer));
        drop(file);
        result.map_err(|error| {
            let answer = io::Error::new(error.kind(), "the archive cannot be read");
            if !cancel.is_cancelled() {
                self.0.answers().unreadable.get_or_insert(error);
            }
            answer
        })
    }
}

/// A private copy of an archive that has no path, deleted when dropped.
pub(super) struct LocalCopy {
    path: PathBuf,
    /// The copy is the only thing in it.
    _folder: Box<dyn std::any::Any + Send + Sync>,
}

impl LocalCopy {
    pub(super) fn path(&self) -> &str {
        // Checked when it was made.
        self.path.to_str().unwrap_or_default()
    }

    /// Copies `file`, whose name is `name`; a name this system may not take is
    /// replaced by one with `suffix`. `cap`: the largest file the user allows.
    pub(super) fn make(
        file: &mut (dyn ReadSeek + Send),
        name: &str,
        suffix: &str,
        cap: Option<u64>,
        free_space: Option<&FreeSpace>,
        cancel: &CancelToken,
    ) -> io::Result<Self> {
        let size = file.seek(SeekFrom::End(0))?;
        file.seek(SeekFrom::Start(0))?;
        if cap.is_some_and(|cap| size > cap) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                gettext("the archive is too large to be copied for the plugin"),
            ));
        }
        let folder = lcmd_vfs::temp::shared_dir("lcmd-plugin-")?;
        if free_space
            .and_then(|free_space| free_space(folder.path()))
            .is_some_and(|free| free < size)
        {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                gettext("there is no room for a temporary copy of the archive"),
            ));
        }
        let name = if is_plain(name) {
            name.to_owned()
        } else {
            format!("archive{suffix}")
        };
        let path = folder.path().join(name);
        if path.to_str().is_none() {
            return Err(io::Error::other(
                "the folder for temporary files has a name that is not Unicode",
            ));
        }
        let mut output = File::create_new(&path)?;
        let mut buffer = vec![0; 256 * 1024];
        let mut left = size;
        while left > 0 {
            if cancel.is_cancelled() {
                return Err(io::Error::other("cancelled"));
            }
            let wanted = usize::try_from(left).map_or(buffer.len(), |left| left.min(buffer.len()));
            let count = file.read(&mut buffer[..wanted])?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            output.write_all(&buffer[..count])?;
            left -= count as u64;
        }
        Ok(Self {
            path,
            _folder: Box::new(folder),
        })
    }
}

/// Whether `name` can be the name of a file on every system.
pub(in crate::archive) fn is_plain(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    !name.is_empty()
        && name.len() <= 200
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        && Path::new(name).file_name() == Some(name.as_ref())
        && !["con", "prn", "aux", "nul"].contains(&stem.trim_end())
        && !(stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(name: &str, cap: Option<u64>, free: Option<u64>) -> io::Result<LocalCopy> {
        let free_space: FreeSpace = Arc::new(move |_| free);
        LocalCopy::make(
            &mut io::Cursor::new(vec![7; 300_000]),
            name,
            ".x",
            cap,
            Some(&free_space),
            &CancelToken::default(),
        )
    }

    #[test]
    fn a_copy_keeps_a_plain_name_and_is_deleted() {
        for (name, expected) in [
            ("mail one.eml", "mail one.eml"),
            ("../up.eml", "archive.x"),
            ("a:b", "archive.x"),
            ("nul.txt", "archive.x"),
            ("", "archive.x"),
            ("..", "archive.x"),
        ] {
            let copy = copy(name, None, None).unwrap();
            let path = PathBuf::from(copy.path());
            assert_eq!(path.file_name().unwrap(), expected);
            assert_eq!(std::fs::read(&path).unwrap(), vec![7; 300_000]);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let folder = std::fs::metadata(path.parent().unwrap()).unwrap();
                assert_eq!(folder.permissions().mode() & 0o777, 0o700);
            }
            drop(copy);
            assert!(!path.parent().unwrap().exists());
        }
    }

    #[test]
    fn a_copy_needs_room_and_respects_the_cap() {
        assert!(copy("a", Some(300_000), Some(300_000)).is_ok());
        assert_eq!(
            copy("a", Some(299_999), None).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            copy("a", None, Some(299_999)).err().unwrap().kind(),
            io::ErrorKind::StorageFull
        );
    }

    #[test]
    fn a_cancelled_copy_leaves_nothing() {
        let cancel = CancelToken::default();
        cancel.cancel();
        let seen = Arc::new(Mutex::new(PathBuf::new()));
        let folder = Arc::clone(&seen);
        let free_space: FreeSpace = Arc::new(move |path| {
            *folder.lock().unwrap() = path.to_path_buf();
            None
        });
        let result = LocalCopy::make(
            &mut io::Cursor::new(vec![7; 10]),
            "a",
            "",
            None,
            Some(&free_space),
            &cancel,
        );
        assert!(result.is_err());
        let folder = seen.lock().unwrap();
        assert!(folder.is_absolute() && !folder.exists());
    }
}
