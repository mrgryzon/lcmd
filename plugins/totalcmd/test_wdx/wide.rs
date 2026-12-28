//! A content plugin with all functions, those for wide characters among them.
#![allow(unsafe_code, non_snake_case)]

// Not every plugin uses all of it.
#[allow(dead_code)]
mod common;

use std::ffi::c_void;

unsafe fn text(path: *const u16) -> String {
    // SAFETY: the interface promises a NUL.
    String::from_utf16(&unsafe { common::units(path) }).unwrap()
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ContentGetSupportedField(
    index: i32,
    name: *mut u8,
    units: *mut u8,
    room: i32,
) -> i32 {
    // SAFETY: as the interface promises.
    unsafe { common::field(common::FIELDS, index, name, units, room) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ContentGetValueW(
    path: *const u16,
    index: i32,
    unit: i32,
    target: *mut c_void,
    room: i32,
    flags: i32,
) -> i32 {
    assert_eq!(flags, 0);
    // SAFETY: as the interface promises.
    unsafe { common::value(common::FIELDS, &text(path), index, unit, target, room, true) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ContentStopGetValueW(path: *const u16) {
    // SAFETY: as the interface promises.
    common::stop(&unsafe { text(path) });
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ContentGetDetectString(text: *mut u8, room: i32) -> i32 {
    // SAFETY: as the interface promises.
    unsafe { common::detect(text, room) };
    0
}

#[unsafe(no_mangle)]
extern "system" fn ContentGetSupportedFieldFlags(index: i32) -> i32 {
    if [-1, common::SEARCH].contains(&index) {
        64
    } else {
        0
    }
}

#[unsafe(no_mangle)]
extern "system" fn ContentPluginUnloading() {
    common::unloading();
}

#[repr(C)]
struct Params {
    size: i32,
    version: [u32; 2],
    ini: [u8; 260],
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ContentSetDefaultParams(params: *const Params) {
    // SAFETY: as the interface promises.
    let params = unsafe { &*params };
    assert_eq!((params.size, params.version), (272, [12, 2]));
    let end = params.ini.iter().position(|byte| *byte == 0).unwrap();
    common::settings(std::str::from_utf8(&params.ini[..end]).unwrap().to_owned());
}

/// Newer plugins still have the old function; it must not be used.
#[unsafe(no_mangle)]
extern "system" fn ContentGetValue(
    _: *mut c_void,
    _: i32,
    _: i32,
    _: *mut c_void,
    _: i32,
    _: i32,
) -> i32 {
    std::process::abort();
}
