//! A packer plugin: loading it, calling it, and being called by it.

use std::ffi::c_int;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};

use super::abi::{
    self, Ansi, CanYouHandleThisFile, CloseArchive, DeleteFiles, GetPackerCaps, Handle, HeaderData,
    HeaderDataEx, OpenArchive, OpenArchiveData, PackFiles, ProcessFile, ReadHeader,
    SetChangeVolume, SetCrypt, SetDefaultParams, SetProcessData, Wide,
};
use super::library::{self, Characters, Either, default_params, either, function};
use super::system::{from_ansi, to_ansi};
use crate::text::{Text, until_nul};

/// Version 2.22 of the interface.
const INTERFACE: u32 = 22;

/// What a call that failed returned: one of [`code`], or any other number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure(pub i32);

/// The numbers of a [`Failure`].
pub mod code {
    pub use super::abi::{
        E_BAD_ARCHIVE, E_BAD_DATA, E_EABORTED, E_ECLOSE, E_ECREATE, E_EOPEN, E_EREAD, E_EWRITE,
        E_NO_FILES, E_NO_MEMORY, E_NOT_SUPPORTED, E_SMALL_BUF, E_TOO_MANY_FILES, E_UNKNOWN_FORMAT,
    };
}

/// What a plugin asks while it works. It has no way to say which archive it means, so
/// there is one for the process. Called on the thread that called the plugin, or on
/// one the plugin made.
pub trait Asked: Send + Sync {
    /// Something was done, with `size` bytes or as the plugin counts; whether to go on.
    fn progress(&self, size: i32) -> bool;

    /// The password of the archive. `quietly`: only if nobody has to be asked.
    fn password(&self, quietly: bool) -> Option<String>;

    /// The next part of the archive is in another file, which the plugin did not find.
    fn volume_missing(&self);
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

/// Not 0 to go on, for the narrow and the wide characters alike.
extern "system" fn process_data<C>(_name: *mut C, size: c_int) -> c_int {
    ask(0, |asked| c_int::from(asked.progress(size)))
}

extern "system" fn change_volume<C>(_archive: *mut C, mode: c_int) -> c_int {
    ask(0, |asked| {
        if mode == abi::PK_VOL_ASK {
            asked.volume_missing();
            return 0;
        }
        c_int::from(asked.progress(0))
    })
}

extern "system" fn crypt_ansi(
    _: c_int,
    mode: c_int,
    _archive: *mut Ansi,
    password: *mut Ansi,
    room: c_int,
) -> c_int {
    give_password(mode, password.cast::<u8>(), room, to_ansi)
}

extern "system" fn crypt_wide(
    _: c_int,
    mode: c_int,
    _archive: *mut Wide,
    password: *mut Wide,
    room: c_int,
) -> c_int {
    give_password(mode, password, room, |text| {
        Some(text.encode_utf16().collect())
    })
}

/// Writes the password with a final NUL to the `room` characters at `buffer`.
/// Nothing is ever stored for the plugin.
fn give_password<C: Copy + Default>(
    mode: c_int,
    buffer: *mut C,
    room: c_int,
    encode: impl FnOnce(&str) -> Option<Vec<C>>,
) -> c_int {
    let quietly = match mode {
        abi::PK_CRYPT_LOAD_PASSWORD => false,
        abi::PK_CRYPT_LOAD_PASSWORD_NO_UI => true,
        _ => return abi::E_EWRITE,
    };
    if buffer.is_null() {
        return abi::E_EREAD;
    }
    let Some(password) = ask(None, |asked| asked.password(quietly)) else {
        return abi::E_EREAD;
    };
    let Some(mut password) = encode(&password) else {
        return abi::E_EREAD;
    };
    password.push(C::default());
    if usize::try_from(room).is_ok_and(|room| password.len() <= room) {
        // SAFETY: the plugin says that `room` characters fit, which are not fewer.
        unsafe { ptr::copy_nonoverlapping(password.as_ptr(), buffer, password.len()) };
        abi::E_SUCCESS
    } else {
        abi::E_SMALL_BUF
    }
}

enum Headers {
    Old(ReadHeader<HeaderData>),
    Ansi(ReadHeader<HeaderDataEx<u8>>),
    Wide(ReadHeader<HeaderDataEx<u16>>),
}

/// A loaded packer plugin. It must be used on one thread only, as most plugins were
/// written for that; the type cannot leave the thread it was made on.
pub struct Wcx {
    open: Either<OpenArchive<Ansi>, OpenArchive<Wide>>,
    headers: Headers,
    process: Either<ProcessFile<Ansi>, ProcessFile<Wide>>,
    close: CloseArchive,
    set_volume: Option<Either<SetChangeVolume<Ansi>, SetChangeVolume<Wide>>>,
    set_progress: Option<Either<SetProcessData<Ansi>, SetProcessData<Wide>>>,
    can_handle: Option<Either<CanYouHandleThisFile<Ansi>, CanYouHandleThisFile<Wide>>>,
    pack: Option<Either<PackFiles<Ansi>, PackFiles<Wide>>>,
    delete: Option<Either<DeleteFiles<Ansi>, DeleteFiles<Wide>>>,
    /// It can ask for passwords.
    asks_password: bool,
    caps: Option<GetPackerCaps>,
    _one_thread: PhantomData<*const ()>,
}

/// An open archive.
pub struct Archive {
    handle: Handle,
    /// Some plugins keep the pointer to the path instead of copying it.
    _path: Characters,
}

/// Why an archive is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    List,
    Extract,
}

/// What to do with the member whose header was read last.
#[derive(Clone, Copy, Debug)]
pub enum Operation<'a> {
    Skip,
    /// Write it to this path.
    Extract(&'a str),
}

/// A header as the plugin filled it in. No value is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub name: Text,
    pub size: u64,
    pub packed: u64,
    pub time: i32,
    pub attributes: i32,
    pub encrypted: bool,
}

/// What a plugin can do besides reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent of each other
pub struct Abilities {
    pub create: bool,
    pub add: bool,
    pub delete: bool,
    pub encrypt: bool,
}

/// Files to pack.
#[derive(Clone, Copy, Debug)]
pub struct Files<'a> {
    /// The folder they go to in the archive.
    pub folder: Option<&'a str>,
    /// The folder they are in, which ends with a separator.
    pub source: &'a str,
    /// Their names in both; those of folders end with a separator.
    pub names: &'a [Text],
    pub encrypt: bool,
}

/// Why an archive was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteFailure {
    Code(Failure),
    /// The plugin cannot be told the name at this place.
    Name(usize),
    /// Or that of the folder in the archive.
    Folder,
}

impl From<Failure> for WriteFailure {
    fn from(failure: Failure) -> Self {
        Self::Code(failure)
    }
}

impl Wcx {
    /// Loads the plugin at the absolute path `path`, which runs its code. It keeps
    /// its settings in the file `ini`. `asked` answers its questions.
    pub fn load(path: &Path, ini: &str, asked: Arc<dyn Asked>) -> Result<Self, String> {
        *ASKED.lock().unwrap_or_else(PoisonError::into_inner) = Some(asked);
        let library = library::load(path)?;
        let missing = |name: &str| format!("it has no function {name}, so it is no packer plugin");

        // SAFETY: in this block each name goes with the type the documentation gives
        // it (`abi`).
        let (mut plugin, set_params, set_crypt) = unsafe {
            let headers = function(library, "ReadHeaderExW", 2)
                .map(Headers::Wide)
                .or_else(|| function(library, "ReadHeaderEx", 2).map(Headers::Ansi))
                .or_else(|| function(library, "ReadHeader", 2).map(Headers::Old));
            let plugin = Self {
                open: either!(library, "OpenArchive", 1).ok_or(missing("OpenArchive"))?,
                headers: headers.ok_or(missing("ReadHeader"))?,
                process: either!(library, "ProcessFile", 4).ok_or(missing("ProcessFile"))?,
                close: function(library, "CloseArchive", 1).ok_or(missing("CloseArchive"))?,
                set_volume: either!(library, "SetChangeVolProc", 2),
                set_progress: either!(library, "SetProcessDataProc", 2),
                can_handle: either!(library, "CanYouHandleThisFile", 1),
                pack: either!(library, "PackFiles", 5),
                delete: either!(library, "DeleteFiles", 2),
                asks_password: false,
                caps: function(library, "GetPackerCaps", 0),
                _one_thread: PhantomData,
            };
            let set_crypt: Option<Either<SetCrypt<Ansi>, SetCrypt<Wide>>> =
                either!(library, "PkSetCryptCallback", 3);
            let set_params: Option<SetDefaultParams> = function(library, "PackSetDefaultParams", 1);
            (plugin, set_params, set_crypt)
        };

        if let Some(set_params) = set_params
            && let Some(mut params) = default_params(ini, INTERFACE)
        {
            // SAFETY: the structure is valid during the call, and says its size.
            unsafe { set_params(&raw mut params) };
        }
        plugin.asks_password = set_crypt.is_some();
        let crypt = 1;
        // SAFETY: the callbacks are functions, valid for ever.
        unsafe {
            match set_crypt {
                Some(Either::Wide(set)) => set(crypt_wide, crypt, abi::PK_CRYPTOPT_MASTERPASS_SET),
                Some(Either::Ansi(set)) => set(crypt_ansi, crypt, abi::PK_CRYPTOPT_MASTERPASS_SET),
                None => {}
            }
        }
        Ok(plugin)
    }

    /// The abilities the plugin tells of (`PK_CAPS_…`).
    fn caps(&self) -> c_int {
        // SAFETY: a function without parameters.
        self.caps.map_or(0, |caps| unsafe { caps() })
    }

    /// Whether an archive can hold several files. A plugin for compressed single files,
    /// such as bzip2, says no; so do some that only never thought about it.
    pub fn holds_many(&self) -> bool {
        self.caps() & abi::PK_CAPS_MULTIPLE != 0
    }

    /// What it can do besides reading: what it says, as far as it has the functions.
    pub fn abilities(&self) -> Abilities {
        let caps = self.caps();
        let says = |cap| caps & cap != 0;
        let many = says(abi::PK_CAPS_MULTIPLE);
        let packs = self.pack.is_some();
        Abilities {
            create: packs && says(abi::PK_CAPS_NEW),
            add: packs && many && says(abi::PK_CAPS_MODIFY),
            delete: self.delete.is_some() && many && says(abi::PK_CAPS_DELETE),
            encrypt: packs && self.asks_password && says(abi::PK_CAPS_ENCRYPT),
        }
    }

    /// Whether the plugin says that it can open the file, judging by its contents;
    /// `None` when it cannot tell.
    pub fn can_handle(&self, path: &str) -> Option<bool> {
        if self.caps() & abi::PK_CAPS_BY_CONTENT == 0 {
            return None;
        }
        let function = self.can_handle.as_ref()?;
        let mut path = Characters::like(function, path)?;
        // SAFETY: the path ends with a NUL and lives until the call is over.
        let answer = unsafe {
            match function {
                Either::Ansi(can_handle) => can_handle(path.as_ansi()),
                Either::Wide(can_handle) => can_handle(path.as_wide()),
            }
        };
        Some(answer != 0)
    }

    /// Opens an archive. Close it with [`Wcx::close`].
    pub fn open(&self, path: &str, mode: Mode) -> Result<Archive, Failure> {
        let mut path = Characters::like(&self.open, path).ok_or(Failure(code::E_EOPEN))?;
        let mode = match mode {
            Mode::List => abi::PK_OM_LIST,
            Mode::Extract => abi::PK_OM_EXTRACT,
        };
        // SAFETY: the structure is valid during the call, the path longer than that.
        let (handle, result) = unsafe {
            match self.open {
                Either::Ansi(open) => {
                    let mut data = open_data(path.as_ansi(), mode);
                    (open(&raw mut data), data.result)
                }
                Either::Wide(open) => {
                    let mut data = open_data(path.as_wide(), mode);
                    (open(&raw mut data), data.result)
                }
            }
        };
        if handle.is_null() {
            return Err(Failure(match result {
                abi::E_SUCCESS => code::E_EOPEN,
                result => result,
            }));
        }
        self.set_callbacks(handle);
        Ok(Archive {
            handle,
            _path: path,
        })
    }

    /// `handle`: an archive that is open, or [`abi::no_archive`].
    fn set_callbacks(&self, handle: Handle) {
        // SAFETY: the handle is one of the two the interface knows; the callbacks are
        // valid for ever.
        unsafe {
            match self.set_volume {
                Some(Either::Ansi(set)) => set(handle, change_volume::<Ansi>),
                Some(Either::Wide(set)) => set(handle, change_volume::<Wide>),
                None => {}
            }
            match self.set_progress {
                Some(Either::Ansi(set)) => set(handle, process_data::<Ansi>),
                Some(Either::Wide(set)) => set(handle, process_data::<Wide>),
                None => {}
            }
        }
    }

    /// Adds files to `archive`, which is made when it does not exist.
    pub fn pack(&self, archive: &str, files: &Files<'_>) -> Result<(), WriteFailure> {
        let missing = Failure(code::E_NOT_SUPPORTED);
        let pack = self.pack.as_ref().ok_or(missing)?;
        let mut names = Characters::list(pack, files.names).map_err(WriteFailure::Name)?;
        let path = |path: &str, error| Characters::like(pack, path).ok_or(Failure(error));
        let mut archive = path(archive, code::E_ECREATE)?;
        let mut source = path(files.source, code::E_EOPEN)?;
        let mut folder = match files.folder {
            Some(folder) => {
                let folder = Characters::exactly(pack, folder);
                Some(folder.ok_or(WriteFailure::Folder)?)
            }
            None => None,
        };
        let encrypt = if files.encrypt {
            abi::PK_PACK_ENCRYPT
        } else {
            0
        };
        let flags = abi::PK_PACK_SAVE_PATHS | encrypt;
        self.set_callbacks(abi::no_archive());
        // SAFETY: the texts end with a NUL, the list with two, and live until the call is
        // over; the folder may be null.
        let result = unsafe {
            match pack {
                Either::Ansi(pack) => pack(
                    archive.as_ansi(),
                    folder.as_mut().map_or(ptr::null_mut(), Characters::as_ansi),
                    source.as_ansi(),
                    names.as_ansi(),
                    flags,
                ),
                Either::Wide(pack) => pack(
                    archive.as_wide(),
                    folder.as_mut().map_or(ptr::null_mut(), Characters::as_wide),
                    source.as_wide(),
                    names.as_wide(),
                    flags,
                ),
            }
        };
        written(result)
    }

    /// Deletes members of `archive`, a folder as its name with `*.*` in it.
    pub fn delete(&self, archive: &str, names: &[Text]) -> Result<(), WriteFailure> {
        let missing = Failure(code::E_NOT_SUPPORTED);
        let delete = self.delete.as_ref().ok_or(missing)?;
        let mut names = Characters::list(delete, names).map_err(WriteFailure::Name)?;
        let mut archive = Characters::like(delete, archive).ok_or(Failure(code::E_EOPEN))?;
        self.set_callbacks(abi::no_archive());
        // SAFETY: as in `pack`.
        let result = unsafe {
            match delete {
                Either::Ansi(delete) => delete(archive.as_ansi(), names.as_ansi()),
                Either::Wide(delete) => delete(archive.as_wide(), names.as_wide()),
            }
        };
        written(result)
    }

    /// The header of the next member; `None` after the last one. [`Wcx::process`] must
    /// be called before the next one can be read.
    pub fn next(&self, archive: &mut Archive) -> Result<Option<Header>, Failure> {
        fn call<H>(read: ReadHeader<H>, archive: &Archive, header: &mut H) -> c_int {
            // SAFETY: `Archive` holds a handle that is still open; the structure is
            // valid, zeroed, and longer than any the plugin may know.
            unsafe { read(archive.handle, ptr::from_mut(header)) }
        }
        let long = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
        let encrypted = |flags: c_int| flags & abi::RHDF_ENCRYPTED != 0;
        let (result, header) = match self.headers {
            Headers::Old(read) => {
                let mut data = Box::new(HeaderData::new());
                let result = call(read, archive, &mut data);
                let header = Header {
                    name: from_ansi(until_nul(&data.name)),
                    // Without the fields for larger files, -1 is what says "unknown".
                    size: match data.size {
                        u32::MAX => u64::MAX,
                        size => size.into(),
                    },
                    packed: data.packed.into(),
                    time: data.time,
                    attributes: data.attributes,
                    encrypted: encrypted(data.flags),
                };
                (result, header)
            }
            Headers::Ansi(read) => {
                let mut data = Box::new(HeaderDataEx::<u8>::new());
                let result = call(read, archive, &mut data);
                let header = Header {
                    name: from_ansi(until_nul(&data.name)),
                    size: long(data.size_high, data.size),
                    packed: long(data.packed_high, data.packed),
                    time: data.time,
                    attributes: data.attributes,
                    encrypted: encrypted(data.flags),
                };
                (result, header)
            }
            Headers::Wide(read) => {
                let mut data = Box::new(HeaderDataEx::<u16>::new());
                let result = call(read, archive, &mut data);
                let header = Header {
                    name: Text::Unicode(String::from_utf16_lossy(until_nul(&data.name))),
                    size: long(data.size_high, data.size),
                    packed: long(data.packed_high, data.packed),
                    time: data.time,
                    attributes: data.attributes,
                    encrypted: encrypted(data.flags),
                };
                (result, header)
            }
        };
        match result {
            abi::E_SUCCESS => Ok(Some(header)),
            abi::E_END_ARCHIVE => Ok(None),
            other => Err(Failure(other)),
        }
    }

    /// Skips or extracts the member whose header was just read.
    pub fn process(&self, archive: &mut Archive, operation: Operation<'_>) -> Result<(), Failure> {
        let (operation, target) = match operation {
            Operation::Skip => (abi::PK_SKIP, None),
            Operation::Extract(path) => (
                abi::PK_EXTRACT,
                Some(Characters::like(&self.process, path).ok_or(Failure(code::E_ECREATE))?),
            ),
        };
        let mut target = target;
        // SAFETY: the handle is open. The name is null or ends with a NUL and lives
        // until the call is over; the folder may be null, the name is a full path then.
        let result = unsafe {
            match self.process {
                Either::Ansi(process) => process(
                    archive.handle,
                    operation,
                    ptr::null_mut(),
                    target.as_mut().map_or(ptr::null_mut(), Characters::as_ansi),
                ),
                Either::Wide(process) => process(
                    archive.handle,
                    operation,
                    ptr::null_mut(),
                    target.as_mut().map_or(ptr::null_mut(), Characters::as_wide),
                ),
            }
        };
        match result {
            abi::E_SUCCESS => Ok(()),
            other => Err(Failure(other)),
        }
    }

    #[allow(clippy::needless_pass_by_value)] // it is gone afterwards
    pub fn close(&self, archive: Archive) {
        // SAFETY: the handle is open, and nobody has it afterwards.
        unsafe { (self.close)(archive.handle) };
    }
}

fn written(result: c_int) -> Result<(), WriteFailure> {
    match result {
        abi::E_SUCCESS => Ok(()),
        other => Err(Failure(other).into()),
    }
}

/// What `OpenArchive` gets, without room for a comment.
fn open_data<C>(archive: *mut C, mode: c_int) -> OpenArchiveData<C> {
    OpenArchiveData {
        archive,
        mode,
        result: abi::E_SUCCESS,
        comment: ptr::null_mut(),
        comment_room: 0,
        comment_size: 0,
        comment_state: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers to one question of a plugin; they go through a global, so
    /// everything is in one test.
    struct Answers;

    impl Asked for Answers {
        fn progress(&self, _: i32) -> bool {
            panic!("a bug")
        }

        fn password(&self, quietly: bool) -> Option<String> {
            (!quietly).then(|| "żółw".to_owned())
        }

        fn volume_missing(&self) {}
    }

    #[test]
    fn callbacks_keep_to_the_buffer_and_do_not_panic() {
        assert_eq!(process_data::<Wide>(ptr::null_mut(), 1), 0);
        *ASKED.lock().unwrap() = Some(Arc::new(Answers));
        assert_eq!(process_data::<Ansi>(ptr::null_mut(), -1), 0);
        assert_eq!(change_volume::<Ansi>(ptr::null_mut(), abi::PK_VOL_ASK), 0);

        let mut buffer = [7u16; 6];
        let mut give = |mode, room| {
            let result = crypt_wide(1, mode, ptr::null_mut(), buffer.as_mut_ptr(), room);
            (result, buffer)
        };
        let load = abi::PK_CRYPT_LOAD_PASSWORD;
        for room in [i32::MIN, -1, 0, 1, 4] {
            assert_eq!(give(load, room), (abi::E_SMALL_BUF, [7; 6]));
        }
        assert_eq!(
            give(abi::PK_CRYPT_LOAD_PASSWORD_NO_UI, 6),
            (abi::E_EREAD, [7; 6])
        );
        // Storing, copying, moving and deleting passwords, and nonsense.
        for mode in [1, 4, 5, 6, 99, -1] {
            assert_eq!(give(mode, 6), (abi::E_EWRITE, [7; 6]));
        }
        let (result, buffer) = give(load, 5);
        assert_eq!(result, abi::E_SUCCESS);
        assert_eq!(buffer[4..], [0, 7]);
        assert_eq!(String::from_utf16_lossy(&buffer[..4]), "żółw");
        assert_eq!(
            crypt_wide(1, load, ptr::null_mut(), ptr::null_mut(), 5),
            abi::E_EREAD
        );
        *ASKED.lock().unwrap() = None;
    }
}
