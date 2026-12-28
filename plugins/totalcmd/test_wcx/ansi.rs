//! A packer plugin without functions for wide characters.
#![allow(unsafe_code, non_snake_case, clippy::cast_possible_truncation)]
#![allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]

// Not every plugin uses all of it.
#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod exports;

use std::ffi::c_void;

use exports::OpenData;
use kind::Char;

mod kind {
    use super::common;

    pub type Char = std::ffi::c_char;

    pub fn decode(text: &[Char]) -> String {
        std::str::from_utf8(&text.iter().map(|c| *c as u8).collect::<Vec<_>>())
            .unwrap()
            .to_owned()
    }

    /// `tHeaderDataEx`, without the end that means nothing here.
    #[repr(C)]
    pub struct Header {
        archive: [u8; 1024],
        name: [u8; 1024],
        numbers: [i32; 11],
    }

    pub fn fill(target: &mut Header, header: &common::Header) {
        common::fill(&mut target.name, &header.bytes);
        target.numbers = [
            header.flags,
            header.packed as i32,
            (header.packed >> 32) as i32,
            header.size as i32,
            (header.size >> 32) as i32,
            -1,
            -1,
            header.time,
            -1,
            -1,
            header.attributes,
        ];
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn OpenArchive(data: *mut OpenData) -> *mut c_void {
    // SAFETY: as the interface promises.
    unsafe { exports::open(data) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ReadHeaderEx(handle: *mut c_void, header: *mut kind::Header) -> i32 {
    // SAFETY: as the interface promises.
    unsafe { exports::read_header(handle, header) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ProcessFile(
    handle: *mut c_void,
    operation: i32,
    folder: *mut Char,
    target: *mut Char,
) -> i32 {
    // SAFETY: as the interface promises.
    unsafe { exports::process(handle, operation, folder, target) }
}

#[unsafe(no_mangle)]
extern "system" fn SetProcessDataProc(
    handle: *mut c_void,
    callback: extern "system" fn(*mut Char, i32) -> i32,
) {
    exports::no_archive(handle);
    exports::set_progress(callback);
}

#[unsafe(no_mangle)]
extern "system" fn SetChangeVolProc(
    _: *mut c_void,
    callback: extern "system" fn(*mut Char, i32) -> i32,
) {
    exports::set_volume(callback);
}

#[unsafe(no_mangle)]
extern "system" fn PkSetCryptCallback(
    callback: extern "system" fn(i32, i32, *mut Char, *mut Char, i32) -> i32,
    _: i32,
    flags: i32,
) {
    assert_eq!(flags, 1);
    exports::set_crypt(callback);
}

#[unsafe(no_mangle)]
unsafe extern "system" fn CanYouHandleThisFile(path: *mut Char) -> i32 {
    // SAFETY: as the interface promises.
    unsafe { exports::can_handle(path) }
}

/// Everything: new archives, changing and deleting, several files, by content, passwords.
#[unsafe(no_mangle)]
extern "system" fn GetPackerCaps() -> i32 {
    1 | 2 | 4 | 8 | 64 | 512
}

#[unsafe(no_mangle)]
unsafe extern "system" fn PackFiles(
    path: *mut Char,
    folder: *mut Char,
    source: *mut Char,
    names: *mut Char,
    flags: i32,
) -> i32 {
    // SAFETY: as the interface promises.
    unsafe { exports::pack(path, folder, source, names, flags, false) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DeleteFiles(path: *mut Char, names: *mut Char) -> i32 {
    // SAFETY: as the interface promises.
    unsafe { exports::delete(path, names) }
}
