//! The binary interface of packer plugins (WCX), as published for writers of
//! plugins: "WCX Writer's Reference" of Total Commander
//! (<https://www.ghisler.com/plugins.htm>) and, for Linux, the plugin SDK of Double
//! Commander (<https://github.com/doublecmd/doublecmd/tree/master/sdk>). Written
//! from the description; no text of those headers is here.
//!
//! `int` is 32 bits and a wide character 16 bits on every system, also on Linux.
//! The calling convention is `stdcall` on 32-bit Windows and that of C elsewhere,
//! which is what `extern "system"` means.

use std::ffi::{c_char, c_int, c_void};

/// Length of the names in the oldest structures, and of `default_ini`.
pub const MAX_PATH: usize = 260;
/// Length of the names in the newer structures.
pub const LONG_PATH: usize = 1024;

/// What comes after the attributes in a header: a pointer and a few numbers for a
/// comment, and reserved bytes. Compilers do not agree where they are (the
/// documentation does not say whether the structure is packed), and Double Commander
/// has added a field at the end. All of it stays zero, which means "no comment
/// wanted" either way, and there is room for a longer structure.
const REST: usize = 4096;

// `OpenArchiveData::mode`
pub const PK_OM_LIST: c_int = 0;
pub const PK_OM_EXTRACT: c_int = 1;

// Operations of `ProcessFile`
pub const PK_SKIP: c_int = 0;
pub const PK_EXTRACT: c_int = 2;

// Results
pub const E_SUCCESS: c_int = 0;
pub const E_END_ARCHIVE: c_int = 10;
pub const E_NO_MEMORY: c_int = 11;
pub const E_BAD_DATA: c_int = 12;
pub const E_BAD_ARCHIVE: c_int = 13;
pub const E_UNKNOWN_FORMAT: c_int = 14;
pub const E_EOPEN: c_int = 15;
pub const E_ECREATE: c_int = 16;
pub const E_ECLOSE: c_int = 17;
pub const E_EREAD: c_int = 18;
pub const E_EWRITE: c_int = 19;
pub const E_SMALL_BUF: c_int = 20;
pub const E_EABORTED: c_int = 21;
pub const E_NO_FILES: c_int = 22;
pub const E_TOO_MANY_FILES: c_int = 23;
pub const E_NOT_SUPPORTED: c_int = 24;

/// `PackFiles`: keep the folders of the names.
pub const PK_PACK_SAVE_PATHS: c_int = 2;
/// `PackFiles`: ask for a password and encrypt with it.
pub const PK_PACK_ENCRYPT: c_int = 4;

/// `GetPackerCaps`: new archives can be made.
pub const PK_CAPS_NEW: c_int = 1;
/// `GetPackerCaps`: files can be added to an archive.
pub const PK_CAPS_MODIFY: c_int = 2;

/// `GetPackerCaps`: an archive can hold several files.
pub const PK_CAPS_MULTIPLE: c_int = 4;
/// `GetPackerCaps`: files can be deleted from an archive.
pub const PK_CAPS_DELETE: c_int = 8;
/// `GetPackerCaps`: [`PK_PACK_ENCRYPT`] works.
pub const PK_CAPS_ENCRYPT: c_int = 512;
/// `GetPackerCaps`: the plugin can tell its archives by their content.
pub const PK_CAPS_BY_CONTENT: c_int = 64;

// Modes of the callback for the next volume
pub const PK_VOL_ASK: c_int = 0;

// Modes of the password callback. The others store, copy or delete passwords.
pub const PK_CRYPT_LOAD_PASSWORD: c_int = 2;
pub const PK_CRYPT_LOAD_PASSWORD_NO_UI: c_int = 3;
/// The password store can be used.
pub const PK_CRYPTOPT_MASTERPASS_SET: c_int = 1;

/// `HeaderData…::flags`: a password is needed.
pub const RHDF_ENCRYPTED: c_int = 4;

/// `tOpenArchiveData` (`C` = `c_char`) and `tOpenArchiveDataW` (`C` = `u16`).
#[repr(C)]
pub struct OpenArchiveData<C> {
    pub archive: *mut C,
    pub mode: c_int,
    pub result: c_int,
    pub comment: *mut C,
    pub comment_room: c_int,
    pub comment_size: c_int,
    pub comment_state: c_int,
}

/// `tHeaderData`.
#[repr(C, align(16))]
pub struct HeaderData {
    pub archive: [u8; MAX_PATH],
    pub name: [u8; MAX_PATH],
    pub flags: c_int,
    pub packed: u32,
    pub size: u32,
    pub host_os: c_int,
    pub crc: c_int,
    pub time: c_int,
    pub version: c_int,
    pub method: c_int,
    pub attributes: c_int,
    rest: [u8; REST],
}

/// `tHeaderDataEx` (`C` = `u8`) and `tHeaderDataExW` (`C` = `u16`).
#[repr(C, align(16))]
pub struct HeaderDataEx<C> {
    pub archive: [C; LONG_PATH],
    pub name: [C; LONG_PATH],
    pub flags: c_int,
    pub packed: u32,
    pub packed_high: u32,
    pub size: u32,
    pub size_high: u32,
    pub host_os: c_int,
    pub crc: c_int,
    pub time: c_int,
    pub version: c_int,
    pub method: c_int,
    pub attributes: c_int,
    rest: [u8; REST],
}

impl HeaderData {
    pub fn new() -> Self {
        Self {
            archive: [0; MAX_PATH],
            name: [0; MAX_PATH],
            flags: 0,
            packed: 0,
            size: 0,
            host_os: 0,
            crc: 0,
            time: 0,
            version: 0,
            method: 0,
            attributes: 0,
            rest: [0; REST],
        }
    }
}

impl<C: Copy + Default> HeaderDataEx<C> {
    pub fn new() -> Self {
        Self {
            archive: [C::default(); LONG_PATH],
            name: [C::default(); LONG_PATH],
            flags: 0,
            packed: 0,
            packed_high: 0,
            size: 0,
            size_high: 0,
            host_os: 0,
            crc: 0,
            time: 0,
            version: 0,
            method: 0,
            attributes: 0,
            rest: [0; REST],
        }
    }
}

/// `PackDefaultParamStruct`.
#[repr(C)]
pub struct DefaultParams {
    pub size: c_int,
    pub version_low: u32,
    pub version_high: u32,
    pub default_ini: [u8; MAX_PATH],
}

pub type Handle = *mut c_void;

/// `INVALID_HANDLE_VALUE`: the handle the callbacks are set with when no archive is open,
/// as Total Commander does before it packs.
pub fn no_archive() -> Handle {
    std::ptr::without_provenance_mut(usize::MAX)
}

// Callbacks
pub type ChangeVolume<C> = extern "system" fn(archive: *mut C, mode: c_int) -> c_int;
pub type ProcessData<C> = extern "system" fn(name: *mut C, size: c_int) -> c_int;
pub type Crypt<C> = extern "system" fn(
    crypt: c_int,
    mode: c_int,
    archive: *mut C,
    password: *mut C,
    room: c_int,
) -> c_int;

// Functions of a plugin
pub type OpenArchive<C> = unsafe extern "system" fn(*mut OpenArchiveData<C>) -> Handle;
/// `ReadHeader`, `ReadHeaderEx` and `ReadHeaderExW`, by the structure.
pub type ReadHeader<H> = unsafe extern "system" fn(Handle, *mut H) -> c_int;
pub type ProcessFile<C> =
    unsafe extern "system" fn(Handle, operation: c_int, folder: *mut C, name: *mut C) -> c_int;
pub type CloseArchive = unsafe extern "system" fn(Handle) -> c_int;
pub type PackFiles<C> = unsafe extern "system" fn(
    archive: *mut C,
    folder_in_archive: *mut C,
    source: *mut C,
    names: *mut C,
    flags: c_int,
) -> c_int;
pub type DeleteFiles<C> = unsafe extern "system" fn(archive: *mut C, names: *mut C) -> c_int;
pub type SetChangeVolume<C> = unsafe extern "system" fn(Handle, ChangeVolume<C>);
pub type SetProcessData<C> = unsafe extern "system" fn(Handle, ProcessData<C>);
pub type SetCrypt<C> = unsafe extern "system" fn(Crypt<C>, crypt: c_int, flags: c_int);
pub type CanYouHandleThisFile<C> = unsafe extern "system" fn(*mut C) -> c_int;
pub type SetDefaultParams = unsafe extern "system" fn(*mut DefaultParams);
pub type GetPackerCaps = unsafe extern "system" fn() -> c_int;

/// The character of the older functions.
pub type Ansi = c_char;
/// The character of the functions that end in `W`.
pub type Wide = u16;

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    type Narrow = HeaderDataEx<u8>;
    type Broad = HeaderDataEx<u16>;

    #[test]
    fn headers_are_laid_out_as_documented() {
        assert_eq!(offset_of!(HeaderData, name), 260);
        assert_eq!(offset_of!(HeaderData, flags), 520);
        assert_eq!(offset_of!(HeaderData, packed), 524);
        assert_eq!(offset_of!(HeaderData, size), 528);
        assert_eq!(offset_of!(HeaderData, crc), 536);
        assert_eq!(offset_of!(HeaderData, time), 540);
        assert_eq!(offset_of!(HeaderData, attributes), 552);
        assert_eq!(offset_of!(HeaderData, rest), 556);

        assert_eq!(offset_of!(Narrow, name), 1024);
        assert_eq!(offset_of!(Narrow, flags), 2048);
        assert_eq!(offset_of!(Narrow, packed_high), 2056);
        assert_eq!(offset_of!(Narrow, size), 2060);
        assert_eq!(offset_of!(Narrow, size_high), 2064);
        assert_eq!(offset_of!(Narrow, crc), 2072);
        assert_eq!(offset_of!(Narrow, time), 2076);
        assert_eq!(offset_of!(Narrow, attributes), 2088);
        assert_eq!(offset_of!(Narrow, rest), 2092);

        assert_eq!(offset_of!(Broad, name), 2048);
        assert_eq!(offset_of!(Broad, flags), 4096);
        assert_eq!(offset_of!(Broad, size), 4108);
        assert_eq!(offset_of!(Broad, attributes), 4136);
        assert_eq!(offset_of!(Broad, rest), 4140);
        // The longest known structure: a comment pointer with padding, three
        // numbers, 1024 reserved bytes, a time with padding.
        assert!(size_of::<Broad>() >= 4140 + 4 + 8 + 12 + 1024 + 4 + 8);
    }

    #[test]
    fn the_other_structures_are_laid_out_as_documented() {
        type Data = OpenArchiveData<Wide>;
        let pointer = size_of::<usize>();
        assert_eq!(offset_of!(Data, mode), pointer);
        assert_eq!(offset_of!(Data, result), pointer + 4);
        assert_eq!(offset_of!(Data, comment), pointer + 8);
        assert_eq!(offset_of!(Data, comment_room), 2 * pointer + 8);
        assert_eq!(offset_of!(Data, comment_state), 2 * pointer + 16);
        assert_eq!(offset_of!(DefaultParams, version_low), 4);
        assert_eq!(offset_of!(DefaultParams, default_ini), 12);
        assert_eq!(size_of::<DefaultParams>(), 272);
    }
}
