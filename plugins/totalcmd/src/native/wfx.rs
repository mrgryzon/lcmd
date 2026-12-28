//! A file system plugin: loading it, calling it, and being called by it.

use std::ffi::{c_int, c_void};
use std::io;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};

use super::abi::{Ansi, Handle, SetDefaultParams, Wide};
use super::library::{self, Characters, Either, default_params, either, function};
use super::system::{clear_last_error, from_ansi, to_ansi_exactly};
use super::wfx_abi::{
    self as abi, FileTime, FindClose, FindData, FindFirst, FindNext, GetFile, INVALID_HANDLE, Init,
    PutFile, RemoteInfo, RenMovFile, SetTime, StatusInfo, WithPath,
};
use crate::text::{Text, until_nul};

/// Version 2.10 of the interface.
const INTERFACE: u32 = 10;
/// The number this process gives the plugin.
const NUMBER: c_int = 1;
/// How many characters of a text of a plugin are read at most.
const LONGEST_TEXT: usize = 4096;
/// Room for the names a plugin gets, in characters: it may write to them.
const ROOM: usize = 1024;
/// The same for plugins without functions for wide characters.
const OLD_ROOM: usize = 260;

/// The numbers of a [`Failure`].
pub mod code {
    pub use super::abi::{
        FS_FILE_EXISTS, FS_FILE_EXISTSRESUMEALLOWED, FS_FILE_NOTFOUND, FS_FILE_NOTSUPPORTED,
        FS_FILE_READERROR, FS_FILE_USERABORT, FS_FILE_WRITEERROR,
    };
}

/// Why a call failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// What a function for files returned: one of [`code`], or any other number.
    Code(i32),
    /// The function only says that it failed; the error of the system it left, or 0.
    System(i32),
    /// The plugin has no such function.
    Missing,
    /// The plugin cannot be told this name: too long, or with characters its functions do
    /// not have.
    Name,
}

/// What a plugin wants to know from the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A text; what it is, in words, when the plugin has none itself.
    Text(&'static str),
    Password,
    /// Only to be read.
    Message,
    YesNo,
    OkCancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub kind: Kind,
    pub title: String,
    pub text: String,
    /// The answer the plugin suggests; never for a password.
    pub suggested: String,
}

/// What a message in the plugin's log is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogKind {
    Connected,
    Disconnected,
    Error,
}

/// What a plugin asks and tells while it works. Called on the thread that called the
/// plugin, or on one the plugin made.
pub trait Asked: Send + Sync {
    /// Something was done; whether to go on.
    fn progress(&self) -> bool;

    fn log(&self, kind: LogKind, text: &str);

    /// The answer of the user, which only matters for a text and a password; `None` for
    /// no.
    fn question(&self, question: Question) -> Option<String>;
}

static ASKED: Mutex<Option<Arc<dyn Asked>>> = Mutex::new(None);

/// Whom the callbacks ask. A panic must not reach the plugin: then, and when there is
/// nobody, the answer is `otherwise`.
fn ask<T>(otherwise: T, question: impl FnOnce(&dyn Asked) -> T) -> T {
    let asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    asked
        .and_then(|asked| catch_unwind(AssertUnwindSafe(|| question(&*asked))).ok())
        .unwrap_or(otherwise)
}

/// 0 to go on, for the narrow and the wide characters alike.
extern "system" fn progress<C>(_: c_int, _source: *mut C, _target: *mut C, _: c_int) -> c_int {
    ask(1, |asked| c_int::from(!asked.progress()))
}

/// The text at `pointer` up to its NUL, `limit` characters at most; empty for a null pointer.
///
/// # Safety
///
/// The pointer must be null or lead to a text with a NUL at its end, or to `limit`
/// characters.
unsafe fn read<C: Copy + Default + PartialEq>(pointer: *const C, limit: usize) -> Vec<C> {
    let mut text = Vec::new();
    while !pointer.is_null() && text.len() < limit {
        // SAFETY: up to the caller; nothing behind the NUL is read.
        let character = unsafe { pointer.add(text.len()).read_unaligned() };
        if character == C::default() {
            break;
        }
        text.push(character);
    }
    text
}

fn words(text: Text) -> String {
    match text {
        Text::Unicode(text) => text,
        Text::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// # Safety
///
/// As for [`read`], with [`LONGEST_TEXT`].
unsafe fn read_ansi(pointer: *const u8, limit: usize) -> String {
    // SAFETY: up to the caller.
    words(from_ansi(&unsafe { read(pointer, limit) }))
}

/// # Safety
///
/// As for [`read`], with [`LONGEST_TEXT`].
unsafe fn read_wide(pointer: *const Wide, limit: usize) -> String {
    // SAFETY: up to the caller.
    String::from_utf16_lossy(&unsafe { read(pointer, limit) })
}

extern "system" fn log_ansi(_: c_int, kind: c_int, text: *mut Ansi) {
    // SAFETY: the plugin passes a text that ends with a NUL.
    log(kind, || unsafe { read_ansi(text.cast(), LONGEST_TEXT) });
}

extern "system" fn log_wide(_: c_int, kind: c_int, text: *mut Wide) {
    // SAFETY: the plugin passes a text that ends with a NUL.
    log(kind, || unsafe { read_wide(text, LONGEST_TEXT) });
}

fn log(kind: c_int, text: impl FnOnce() -> String) {
    let kind = match kind {
        abi::MSGTYPE_CONNECT => LogKind::Connected,
        abi::MSGTYPE_DISCONNECT => LogKind::Disconnected,
        abi::MSGTYPE_IMPORTANTERROR => LogKind::Error,
        // The others tell what happens on the connection, which nobody reads here.
        _ => return,
    };
    ask((), |asked| asked.log(kind, &text()));
}

extern "system" fn request_ansi(
    _: c_int,
    kind: c_int,
    title: *mut Ansi,
    text: *mut Ansi,
    returned: *mut Ansi,
    room: c_int,
) -> c_int {
    // SAFETY: the plugin passes texts that end with a NUL, or null, and `returned` has
    // `room` characters.
    let read = |pointer: *mut u8, limit| unsafe { read_ansi(pointer, limit) };
    let texts = [title, text, returned].map(<*mut Ansi>::cast);
    request(kind, texts, room, read, to_ansi_exactly)
}

extern "system" fn request_wide(
    _: c_int,
    kind: c_int,
    title: *mut Wide,
    text: *mut Wide,
    returned: *mut Wide,
    room: c_int,
) -> c_int {
    // SAFETY: as in `request_ansi`.
    let read = |pointer: *mut Wide, limit| unsafe { read_wide(pointer, limit) };
    request(kind, [title, text, returned], room, read, |answer| {
        Some(answer.encode_utf16().collect())
    })
}

/// Asks the user, and writes the answer with a final NUL to the `room` characters at
/// `returned`. 1 for yes.
fn request<C: Copy + Default>(
    kind: c_int,
    [title, text, returned]: [*mut C; 3],
    room: c_int,
    read: impl Fn(*mut C, usize) -> String,
    encode: impl FnOnce(&str) -> Option<Vec<C>>,
) -> c_int {
    let kind = match kind {
        abi::RT_OTHER => Kind::Text("Text"),
        abi::RT_USER_NAME => Kind::Text("User name"),
        abi::RT_PASSWORD | abi::RT_PASSWORD_FIREWALL => Kind::Password,
        abi::RT_ACCOUNT => Kind::Text("Account"),
        abi::RT_USER_NAME_FIREWALL => Kind::Text("User name for the firewall"),
        abi::RT_TARGET_DIR => Kind::Text("Folder"),
        abi::RT_URL => Kind::Text("Address"),
        abi::RT_MSG_OK => Kind::Message,
        abi::RT_MSG_YES_NO => Kind::YesNo,
        abi::RT_MSG_OK_CANCEL => Kind::OkCancel,
        _ => return 0,
    };
    let wants_text = matches!(kind, Kind::Text(_) | Kind::Password);
    let room = usize::try_from(room).unwrap_or(0);
    if wants_text && (returned.is_null() || room == 0) {
        return 0;
    }
    let question = || Question {
        kind,
        title: read(title, LONGEST_TEXT),
        text: read(text, LONGEST_TEXT),
        suggested: match kind {
            Kind::Text(_) => read(returned, room.min(LONGEST_TEXT)),
            _ => String::new(),
        },
    };
    let Some(answer) = ask(None, |asked| asked.question(question())) else {
        return 0;
    };
    if !wants_text {
        return 1;
    }
    let Some(mut answer) = encode(&answer) else {
        return 0;
    };
    answer.push(C::default());
    if answer.len() > room {
        return 0;
    }
    // SAFETY: the plugin says that `room` characters fit, which are not fewer.
    unsafe { ptr::copy_nonoverlapping(answer.as_ptr(), returned, answer.len()) };
    1
}

/// A loaded file system plugin. It must be used on one thread only, as most plugins were
/// written for that; the type cannot leave the thread it was made on.
///
/// Its names are paths with `\` before each part, and `\` alone for the root.
pub struct Wfx {
    find_first: Either<FindFirst<Ansi, u8>, FindFirst<Wide, u16>>,
    find_next: Either<FindNext<u8>, FindNext<u16>>,
    find_close: FindClose,
    get_file: Option<Either<GetFile<Ansi>, GetFile<Wide>>>,
    put_file: Option<Either<PutFile<Ansi>, PutFile<Wide>>>,
    ren_mov_file: Option<Either<RenMovFile<Ansi>, RenMovFile<Wide>>>,
    delete_file: Option<OnPath>,
    remove_dir: Option<OnPath>,
    mk_dir: Option<OnPath>,
    disconnect: Option<OnPath>,
    set_time: Option<Either<SetTime<Ansi>, SetTime<Wide>>>,
    status_info: Option<Either<StatusInfo<Ansi>, StatusInfo<Wide>>>,
    _one_thread: PhantomData<*const ()>,
}

type OnPath = Either<WithPath<Ansi>, WithPath<Wide>>;

/// A folder that is being listed.
pub struct Search {
    handle: Handle,
    /// A plugin may keep the pointer instead of copying the path.
    _path: Characters,
}

/// An entry as the plugin filled it in. No value is checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    /// The name has parts that are no characters, which were replaced.
    pub is_damaged: bool,
    pub attributes: u32,
    pub size: u64,
    pub created: u64,
    pub modified: u64,
    pub mode: u32,
}

/// What the plugin has said about a file that it is to read or rename.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub size: u64,
    pub modified: u64,
    pub attributes: u32,
}

/// What a series of calls is for; some plugins connect or tidy up by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    List,
    Get,
    Put,
    Rename,
    Delete,
    SetTime,
    CreateFolder,
}

fn join(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

fn split(value: u64) -> FileTime {
    #[allow(clippy::cast_possible_truncation)] // the lower half
    let low = value as u32;
    FileTime {
        low,
        high: (value >> 32) as u32,
    }
}

impl Info {
    fn to_abi(self) -> RemoteInfo {
        let size = split(self.size);
        RemoteInfo {
            size_low: size.low,
            size_high: size.high,
            modified: split(self.modified),
            attributes: self.attributes,
        }
    }
}

fn found<D: Copy + Default + PartialEq>(
    data: &FindData<D>,
    decode: impl FnOnce(&[D]) -> (String, bool),
) -> Found {
    let (name, is_damaged) = decode(until_nul(&data.name));
    let time = |time: FileTime| join(time.high, time.low);
    Found {
        name,
        is_damaged,
        attributes: data.attributes,
        size: join(data.size_high, data.size_low),
        created: time(data.created),
        modified: time(data.modified),
        mode: data.mode,
    }
}

fn found_ansi(data: &FindData<u8>) -> Found {
    found(data, |name| match from_ansi(name) {
        Text::Unicode(name) => (name, false),
        bytes @ Text::Bytes(_) => (words(bytes), true),
    })
}

fn found_wide(data: &FindData<u16>) -> Found {
    found(data, |name| match String::from_utf16(name) {
        Ok(name) => (name, false),
        Err(_) => (String::from_utf16_lossy(name), true),
    })
}

/// The error of the system the plugin has left.
fn system_error() -> Failure {
    Failure::System(io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// Calls `$function`, one of an [`Either`], with these names, which are [`Characters`], and
/// further arguments.
macro_rules! call {
    ($function:expr, ($($name:expr),+) $(, $more:expr)*) => {
        match $function {
            Either::Ansi(function) => function($($name.as_ansi(),)+ $($more),*),
            Either::Wide(function) => function($($name.as_wide(),)+ $($more),*),
        }
    };
}

/// A name in the plugin's file system for `function`, of at most `longest` characters with
/// the final NUL.
fn remote<A, W>(
    function: &Either<A, W>,
    path: &str,
    longest: usize,
) -> Result<Characters, Failure> {
    let characters = Characters::exactly(function, path);
    let characters = characters.filter(|text| text.len() <= longest);
    let characters = characters.and_then(|text| text.padded(ROOM));
    characters.ok_or(Failure::Name)
}

/// A path of the system for `function`.
fn local<A, W>(function: &Either<A, W>, path: &str) -> Result<Characters, Failure> {
    let characters = Characters::like(function, path).ok_or(Failure::Name)?;
    let is_longer = characters.len() > ROOM;
    let room = if is_longer { 32 * ROOM } else { ROOM };
    characters.padded(room).ok_or(Failure::Name)
}

fn result(code: c_int) -> Result<(), Failure> {
    match code {
        abi::FS_FILE_OK => Ok(()),
        other => Err(Failure::Code(other)),
    }
}

impl Wfx {
    /// Loads the plugin at the absolute path `path`, which runs its code. It keeps
    /// its settings in the file `ini`. `asked` answers its questions.
    pub fn load(path: &Path, ini: &str, asked: Arc<dyn Asked>) -> Result<Self, String> {
        *ASKED.lock().unwrap_or_else(PoisonError::into_inner) = Some(asked);
        let library = library::load(path)?;
        let missing =
            |name: &str| format!("it has no function {name}, so it is no file system plugin");

        // SAFETY: in this block each name goes with the type the documentation gives
        // it (`wfx_abi`).
        let (plugin, init, set_params) = unsafe {
            let plugin = Self {
                find_first: either!(library, "FsFindFirst", 2).ok_or(missing("FsFindFirst"))?,
                find_next: either!(library, "FsFindNext", 2).ok_or(missing("FsFindNext"))?,
                find_close: function(library, "FsFindClose", 1).ok_or(missing("FsFindClose"))?,
                get_file: either!(library, "FsGetFile", 4),
                put_file: either!(library, "FsPutFile", 3),
                ren_mov_file: either!(library, "FsRenMovFile", 5),
                delete_file: either!(library, "FsDeleteFile", 1),
                remove_dir: either!(library, "FsRemoveDir", 1),
                mk_dir: either!(library, "FsMkDir", 1),
                disconnect: either!(library, "FsDisconnect", 1),
                set_time: either!(library, "FsSetTime", 4),
                status_info: either!(library, "FsStatusInfo", 3),
                _one_thread: PhantomData,
            };
            let init: (Option<Init<Ansi>>, Option<Init<Wide>>) = (
                function(library, "FsInit", 4),
                function(library, "FsInitW", 4),
            );
            if init.0.is_none() && init.1.is_none() {
                return Err(missing("FsInit"));
            }
            let set_params: Option<SetDefaultParams> = function(library, "FsSetDefaultParams", 1);
            (plugin, init, set_params)
        };
        // A plugin with both gets both: some call the narrow callbacks although they have the
        // wide ones, without looking whether they were given any. The wide ones come last, for
        // plugins that keep only one set. What it returns has no meaning yet.
        // SAFETY: the callbacks are functions, valid for ever.
        unsafe {
            if let Some(init) = init.0 {
                init(NUMBER, progress::<Ansi>, log_ansi, request_ansi);
            }
            if let Some(init) = init.1 {
                init(NUMBER, progress::<Wide>, log_wide, request_wide);
            }
        }
        if let Some(set_params) = set_params
            && let Some(mut params) = default_params(ini, INTERFACE)
        {
            // SAFETY: the structure is valid during the call, and says its size.
            unsafe { set_params(&raw mut params) };
        }
        Ok(plugin)
    }

    /// Whether files can be renamed.
    pub fn can_rename(&self) -> bool {
        self.ren_mov_file.is_some()
    }

    /// A name in the plugin's file system for `function`. Plugins without functions for
    /// wide characters come from a time when no path was longer than [`OLD_ROOM`].
    fn remote<A, W>(&self, function: &Either<A, W>, path: &str) -> Result<Characters, Failure> {
        let longest = match self.find_first {
            Either::Ansi(_) => OLD_ROOM,
            Either::Wide(_) => ROOM,
        };
        remote(function, path, longest)
    }

    /// Whether the plugin can be told this name.
    pub fn check_name(&self, path: &str) -> Result<(), Failure> {
        self.remote(&self.find_first, path).map(drop)
    }

    /// Tells the plugin that `operation` in `folder` starts or ends. All calls for it are
    /// made in between.
    pub fn status(&self, folder: &str, starts: bool, operation: Operation) {
        let Some(status_info) = &self.status_info else {
            return;
        };
        let Ok(mut folder) = self.remote(status_info, folder) else {
            return;
        };
        let start_or_end = if starts {
            abi::FS_STATUS_START
        } else {
            abi::FS_STATUS_END
        };
        let operation = match operation {
            Operation::List => abi::FS_STATUS_OP_LIST,
            Operation::Get => abi::FS_STATUS_OP_GET_SINGLE,
            Operation::Put => abi::FS_STATUS_OP_PUT_SINGLE,
            Operation::Rename => abi::FS_STATUS_OP_RENMOV_SINGLE,
            Operation::Delete => abi::FS_STATUS_OP_DELETE,
            Operation::SetTime => abi::FS_STATUS_OP_ATTRIB,
            Operation::CreateFolder => abi::FS_STATUS_OP_MKDIR,
        };
        // SAFETY: the name ends with a NUL and lives until the call is over.
        unsafe { call!(status_info, (folder), start_or_end, operation) };
    }

    /// The first entry of a folder; `None` when it is empty. End the search with
    /// [`Wfx::close`].
    pub fn first(&self, folder: &str) -> Result<Option<(Search, Found)>, Failure> {
        let mut path = self.remote(&self.find_first, folder)?;
        clear_last_error();
        // SAFETY: the path ends with a NUL and lives as long as the search; the structure
        // is valid during the call, zeroed, and longer than any the plugin may know.
        let (handle, failure, found) = unsafe {
            match self.find_first {
                Either::Ansi(find) => {
                    let mut data = Box::new(FindData::new());
                    let handle = find(path.as_ansi(), &raw mut *data);
                    // At once: anything may change the number.
                    (handle, system_error(), found_ansi(&data))
                }
                Either::Wide(find) => {
                    let mut data = Box::new(FindData::new());
                    let handle = find(path.as_wide(), &raw mut *data);
                    (handle, system_error(), found_wide(&data))
                }
            }
        };
        if handle.addr() != INVALID_HANDLE {
            let search = Search {
                handle,
                _path: path,
            };
            return Ok(Some((search, found)));
        }
        if failure == Failure::System(NO_MORE_FILES) {
            return Ok(None);
        }
        Err(failure)
    }

    /// The next entry; `None` after the last one.
    pub fn next(&self, search: &mut Search) -> Option<Found> {
        // SAFETY: `Search` holds a handle that is still open; the structure is as in
        // `first`.
        unsafe {
            match self.find_next {
                Either::Ansi(find) => {
                    let mut data = Box::new(FindData::new());
                    (find(search.handle, &raw mut *data) != 0).then(|| found_ansi(&data))
                }
                Either::Wide(find) => {
                    let mut data = Box::new(FindData::new());
                    (find(search.handle, &raw mut *data) != 0).then(|| found_wide(&data))
                }
            }
        }
    }

    #[allow(clippy::needless_pass_by_value)] // it is gone afterwards
    pub fn close(&self, search: Search) {
        // SAFETY: the handle is open, and nobody has it afterwards.
        unsafe { (self.find_close)(search.handle) };
    }

    /// Writes the file `path` to `target`, a path of the system where nothing is.
    pub fn get(&self, path: &str, target: &str, info: Info) -> Result<(), Failure> {
        let get_file = self.get_file.as_ref().ok_or(Failure::Missing)?;
        let (mut path, mut target) = (self.remote(get_file, path)?, local(get_file, target)?);
        let mut info = info.to_abi();
        // SAFETY: both names end with a NUL and have room for changes; they and the
        // structure live until the call is over.
        result(unsafe { call!(get_file, (path, target), 0, &raw mut info) })
    }

    /// Stores the file `source` of the system as `path`.
    pub fn put(&self, source: &str, path: &str, replace: bool) -> Result<(), Failure> {
        let put_file = self.put_file.as_ref().ok_or(Failure::Missing)?;
        let (mut source, mut path) = (local(put_file, source)?, self.remote(put_file, path)?);
        let flags = if replace {
            abi::FS_COPYFLAGS_OVERWRITE | abi::FS_COPYFLAGS_EXISTS_SAMECASE
        } else {
            0
        };
        // SAFETY: as in `get`.
        result(unsafe { call!(put_file, (source, path), flags) })
    }

    /// Renames or moves `from` to `to`, or copies it there and replaces what is there.
    /// `info` is about `from`; `None` for a folder.
    pub fn rename(
        &self,
        from: &str,
        to: &str,
        copy: bool,
        info: Option<Info>,
    ) -> Result<(), Failure> {
        let ren_mov = self.ren_mov_file.as_ref().ok_or(Failure::Missing)?;
        let (mut from, mut to) = (self.remote(ren_mov, from)?, self.remote(ren_mov, to)?);
        // What the documentation says for folders.
        let info = info.unwrap_or(Info {
            size: 0xffff_ffff << 32,
            attributes: FOLDER,
            modified: 0,
        });
        let mut info = info.to_abi();
        let (is_move, overwrite) = (c_int::from(!copy), c_int::from(copy));
        // SAFETY: as in `get`.
        result(unsafe { call!(ren_mov, (from, to), is_move, overwrite, &raw mut info) })
    }

    fn with_path(&self, function: Option<&OnPath>, path: &str) -> Result<(), Failure> {
        let function = function.ok_or(Failure::Missing)?;
        let mut path = self.remote(function, path)?;
        clear_last_error();
        // SAFETY: the name ends with a NUL and lives until the call is over.
        match unsafe { call!(function, (path)) } {
            0 => Err(system_error()),
            _ => Ok(()),
        }
    }

    pub fn delete_file(&self, path: &str) -> Result<(), Failure> {
        self.with_path(self.delete_file.as_ref(), path)
    }

    pub fn remove_folder(&self, path: &str) -> Result<(), Failure> {
        self.with_path(self.remove_dir.as_ref(), path)
    }

    pub fn create_folder(&self, path: &str) -> Result<(), Failure> {
        self.with_path(self.mk_dir.as_ref(), path)
    }

    /// Closes the connection with this root, which the plugin has told in its log.
    pub fn disconnect(&self, root: &str) -> Result<(), Failure> {
        self.with_path(self.disconnect.as_ref(), root)
    }

    /// Sets when the file was changed, in 100-nanosecond steps since 1601.
    pub fn set_time(&self, path: &str, modified: u64) -> Result<(), Failure> {
        let set_time = self.set_time.as_ref().ok_or(Failure::Missing)?;
        let mut path = self.remote(set_time, path)?;
        let mut modified = split(modified);
        let none = ptr::null_mut::<FileTime>();
        clear_last_error();
        // SAFETY: as in `get`; null means that this time stays as it is.
        match unsafe { call!(set_time, (path), none, none, &raw mut modified) } {
            0 => Err(system_error()),
            _ => Ok(()),
        }
    }
}

/// `FILE_ATTRIBUTE_DIRECTORY`.
pub const FOLDER: u32 = 0x10;
/// The error an empty folder has: on Windows that there are no more files, elsewhere
/// `EISDIR`, as Double Commander defines it.
const NO_MORE_FILES: i32 = if cfg!(windows) { 18 } else { 21 };

/// The type of handles is a pointer nobody follows.
const _: () = assert!(size_of::<Handle>() == size_of::<*mut c_void>());

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers that show what was asked; they go through a global, so everything is in
    /// one test.
    struct Answers(Mutex<Vec<Question>>);

    impl Asked for Answers {
        fn progress(&self) -> bool {
            panic!("a bug")
        }

        fn log(&self, _: LogKind, text: &str) {
            assert_eq!(text, "żółw");
        }

        fn question(&self, question: Question) -> Option<String> {
            self.0.lock().unwrap().push(question);
            Some("żółw".to_owned())
        }
    }

    #[test]
    fn callbacks_keep_to_the_buffer_and_do_not_panic() {
        assert_eq!(
            progress::<Wide>(1, ptr::null_mut(), ptr::null_mut(), 1),
            1,
            "nobody to ask"
        );
        let answers = Arc::new(Answers(Mutex::default()));
        *ASKED.lock().unwrap() = Some(Arc::<Answers>::clone(&answers));
        assert_eq!(
            progress::<Ansi>(1, ptr::null_mut(), ptr::null_mut(), -1),
            1,
            "a panic"
        );
        let mut text: Vec<u16> = "żółw\0x".encode_utf16().collect();
        log_wide(1, abi::MSGTYPE_IMPORTANTERROR, text.as_mut_ptr());
        // Of no interest, and not even read.
        log_wide(1, 3, ptr::without_provenance_mut(2));

        let null = ptr::null_mut();
        let mut buffer = [7u16, 0, 7, 7, 7, 7];
        let mut give = |kind, room| {
            let result = request_wide(1, kind, null, text.as_mut_ptr(), buffer.as_mut_ptr(), room);
            (result, buffer)
        };
        for room in [i32::MIN, -1, 0, 1, 4] {
            let given = give(abi::RT_PASSWORD, room);
            assert_eq!(given, (0, [7, 0, 7, 7, 7, 7]), "{room}");
        }
        // The buffer is not touched by a message, nor for a type nobody knows.
        assert_eq!(give(abi::RT_MSG_YES_NO, 6), (1, [7, 0, 7, 7, 7, 7]));
        assert_eq!(give(11, 6), (0, [7, 0, 7, 7, 7, 7]));
        assert_eq!(give(-1, 6), (0, [7, 0, 7, 7, 7, 7]));
        let (result, filled) = give(abi::RT_USER_NAME, 5);
        assert_eq!((result, filled[4], filled[5]), (1, 0, 7));
        assert_eq!(String::from_utf16_lossy(&filled[..4]), "żółw");
        assert_eq!(request_wide(1, abi::RT_URL, null, null, null, 9), 0);
        assert_eq!(request_wide(1, abi::RT_MSG_OK, null, null, null, 9), 1);

        let asked = std::mem::take(&mut *answers.0.lock().unwrap());
        // What a password field holds is nobody's business.
        assert_eq!((asked[0].kind, &*asked[0].suggested), (Kind::Password, ""));
        let user = asked
            .iter()
            .find(|asked| matches!(asked.kind, Kind::Text(_)));
        let user = user.unwrap();
        assert_eq!((&*user.text, &*user.suggested), ("żółw", "\u{7}"));
        *ASKED.lock().unwrap() = None;
    }

    #[test]
    fn a_text_without_an_end_is_read_up_to_the_limit() {
        let text = [b'a'; 8];
        // SAFETY: never more than the 8 bytes there are.
        unsafe {
            assert_eq!(read(text.as_ptr(), 8), text);
            assert_eq!(read(text.as_ptr(), 3), b"aaa");
            assert_eq!(read(ptr::null::<u8>(), 3), b"");
        }
    }

    #[test]
    fn numbers_are_put_together_from_halves() {
        let value = 0x0123_4567_89ab_cdef;
        let halves = split(value);
        assert_eq!((halves.high, halves.low), (0x0123_4567, 0x89ab_cdef));
        assert_eq!(join(halves.high, halves.low), value);
    }

    #[test]
    fn names_get_room_and_never_lose_their_end() {
        let wide: Either<(), ()> = Either::Wide(());
        for (length, fits) in [(1, true), (1023, true), (1024, false)] {
            assert_eq!(remote(&wide, &"a".repeat(length), ROOM).is_ok(), fits);
        }
        let Ok(Characters::Wide(units)) = remote(&wide, "\\a", ROOM) else {
            panic!("no name");
        };
        assert_eq!((units.len(), units[1], units[2]), (1024, 0x61, 0));
        assert!(remote(&wide, &"a".repeat(260), OLD_ROOM).is_err());
        // A long path of the system.
        assert!(local(&wide, &"a".repeat(5000)).is_ok());
    }
}
