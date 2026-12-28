//! A content plugin with nothing but the functions every one must have.
#![allow(unsafe_code, non_snake_case)]

// Not every plugin uses all of it.
#[allow(dead_code)]
mod common;

use std::ffi::c_void;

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
unsafe extern "system" fn ContentGetValue(
    path: *const u8,
    index: i32,
    unit: i32,
    target: *mut c_void,
    room: i32,
    flags: i32,
) -> i32 {
    assert_eq!(flags, 0);
    // SAFETY: as the interface promises.
    unsafe {
        let path = String::from_utf8(common::units(path)).unwrap();
        common::value(common::FIELDS, &path, index, unit, target, room, false)
    }
}
