//! The binary interface of file system plugins (WFX), as published for writers of plugins:
//! "FS-Plugin Writer's Guide" of Total Commander (<https://www.ghisler.com/plugins.htm>)
//! and, for Linux, the plugin SDK of Double Commander
//! (<https://github.com/doublecmd/doublecmd/tree/master/sdk>). Written from the
//! description; no text of those headers is here. [`super::abi`] has what both kinds
//! of plugins share, and says what a character and a calling convention are.

use std::ffi::c_int;

use super::abi::{Handle, MAX_PATH};

/// What `FsFindFirst` returns instead of a handle: -1. Any other value can be one, also 0.
pub const INVALID_HANDLE: usize = usize::MAX;

/// Room after the structure of `FsFindFirst`, which some systems have more fields in.
const REST: usize = 512;

// Results of `FsGetFile`, `FsPutFile` and `FsRenMovFile`
pub const FS_FILE_OK: c_int = 0;
pub const FS_FILE_EXISTS: c_int = 1;
pub const FS_FILE_NOTFOUND: c_int = 2;
pub const FS_FILE_READERROR: c_int = 3;
pub const FS_FILE_WRITEERROR: c_int = 4;
pub const FS_FILE_USERABORT: c_int = 5;
pub const FS_FILE_NOTSUPPORTED: c_int = 6;
pub const FS_FILE_EXISTSRESUMEALLOWED: c_int = 7;

// Flags of `FsPutFile`
pub const FS_COPYFLAGS_OVERWRITE: c_int = 1;
pub const FS_COPYFLAGS_EXISTS_SAMECASE: c_int = 8;

// Types of questions
pub const RT_OTHER: c_int = 0;
pub const RT_USER_NAME: c_int = 1;
pub const RT_PASSWORD: c_int = 2;
pub const RT_ACCOUNT: c_int = 3;
pub const RT_USER_NAME_FIREWALL: c_int = 4;
pub const RT_PASSWORD_FIREWALL: c_int = 5;
pub const RT_TARGET_DIR: c_int = 6;
pub const RT_URL: c_int = 7;
pub const RT_MSG_OK: c_int = 8;
pub const RT_MSG_YES_NO: c_int = 9;
pub const RT_MSG_OK_CANCEL: c_int = 10;

// Types of messages that are used
pub const MSGTYPE_CONNECT: c_int = 1;
pub const MSGTYPE_DISCONNECT: c_int = 2;
pub const MSGTYPE_IMPORTANTERROR: c_int = 6;

// `FsStatusInfo`
pub const FS_STATUS_START: c_int = 0;
pub const FS_STATUS_END: c_int = 1;
pub const FS_STATUS_OP_LIST: c_int = 1;
pub const FS_STATUS_OP_GET_SINGLE: c_int = 2;
pub const FS_STATUS_OP_PUT_SINGLE: c_int = 4;
pub const FS_STATUS_OP_RENMOV_SINGLE: c_int = 6;
pub const FS_STATUS_OP_DELETE: c_int = 8;
pub const FS_STATUS_OP_ATTRIB: c_int = 9;
pub const FS_STATUS_OP_MKDIR: c_int = 10;

/// `FILETIME`: 100-nanosecond steps since 1601.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileTime {
    pub low: u32,
    pub high: u32,
}

/// `WIN32_FIND_DATAA` (`C` = `u8`) and `WIN32_FIND_DATAW` (`C` = `u16`).
#[repr(C, align(16))]
pub struct FindData<C> {
    pub attributes: u32,
    pub created: FileTime,
    pub accessed: FileTime,
    pub modified: FileTime,
    pub size_high: u32,
    pub size_low: u32,
    /// The Unix mode, with `FILE_ATTRIBUTE_UNIX_MODE`.
    pub mode: u32,
    pub reserved: u32,
    pub name: [C; MAX_PATH],
    pub short_name: [C; 14],
    rest: [u8; REST],
}

impl<C: Copy + Default> FindData<C> {
    pub fn new() -> Self {
        Self {
            attributes: 0,
            created: FileTime::default(),
            accessed: FileTime::default(),
            modified: FileTime::default(),
            size_high: 0,
            size_low: 0,
            mode: 0,
            reserved: 0,
            name: [C::default(); MAX_PATH],
            short_name: [C::default(); 14],
            rest: [0; REST],
        }
    }
}

/// `RemoteInfoStruct`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteInfo {
    pub size_low: u32,
    pub size_high: u32,
    pub modified: FileTime,
    pub attributes: u32,
}

// Callbacks. A `BOOL` is an `int`.
pub type Progress<C> =
    extern "system" fn(plugin: c_int, source: *mut C, target: *mut C, percent: c_int) -> c_int;
pub type Log<C> = extern "system" fn(plugin: c_int, kind: c_int, text: *mut C);
pub type Request<C> = extern "system" fn(
    plugin: c_int,
    kind: c_int,
    title: *mut C,
    text: *mut C,
    returned: *mut C,
    room: c_int,
) -> c_int;

// Functions of a plugin
pub type Init<C> =
    unsafe extern "system" fn(plugin: c_int, Progress<C>, Log<C>, Request<C>) -> c_int;
/// `FsFindFirst` with characters `C`, and bytes or units `D` in the structure.
pub type FindFirst<C, D> = unsafe extern "system" fn(path: *mut C, *mut FindData<D>) -> Handle;
pub type FindNext<D> = unsafe extern "system" fn(Handle, *mut FindData<D>) -> c_int;
pub type FindClose = unsafe extern "system" fn(Handle) -> c_int;
pub type GetFile<C> = unsafe extern "system" fn(
    remote: *mut C,
    local: *mut C,
    flags: c_int,
    info: *mut RemoteInfo,
) -> c_int;
pub type PutFile<C> =
    unsafe extern "system" fn(local: *mut C, remote: *mut C, flags: c_int) -> c_int;
pub type RenMovFile<C> = unsafe extern "system" fn(
    old: *mut C,
    new: *mut C,
    is_move: c_int,
    overwrite: c_int,
    info: *mut RemoteInfo,
) -> c_int;
/// `FsMkDir`, `FsDeleteFile`, `FsRemoveDir` and `FsDisconnect`.
pub type WithPath<C> = unsafe extern "system" fn(path: *mut C) -> c_int;
pub type SetTime<C> = unsafe extern "system" fn(
    path: *mut C,
    created: *mut FileTime,
    accessed: *mut FileTime,
    modified: *mut FileTime,
) -> c_int;
pub type StatusInfo<C> =
    unsafe extern "system" fn(folder: *mut C, start_or_end: c_int, operation: c_int);

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn the_structures_are_laid_out_as_documented() {
        type Narrow = FindData<u8>;
        type Wide = FindData<u16>;
        assert_eq!(offset_of!(Wide, created), 4);
        assert_eq!(offset_of!(Wide, accessed), 12);
        assert_eq!(offset_of!(Wide, modified), 20);
        assert_eq!(offset_of!(Wide, size_high), 28);
        assert_eq!(offset_of!(Wide, size_low), 32);
        assert_eq!(offset_of!(Wide, mode), 36);
        assert_eq!(offset_of!(Wide, name), 44);
        assert_eq!(offset_of!(Wide, short_name), 564);
        assert_eq!(offset_of!(Wide, rest), 592);
        assert_eq!(offset_of!(Narrow, name), 44);
        assert_eq!(offset_of!(Narrow, short_name), 304);
        assert_eq!(offset_of!(Narrow, rest), 318);
        assert_eq!(offset_of!(RemoteInfo, modified), 8);
        assert_eq!(offset_of!(RemoteInfo, attributes), 16);
        assert_eq!(size_of::<RemoteInfo>(), 20);
    }
}
