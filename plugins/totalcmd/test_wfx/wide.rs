//! A file system plugin with the functions for wide characters.
#![allow(unsafe_code, non_snake_case)]

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod exports;

use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

use exports::set_error;
use kind::Char;

const NOT_FOUND: i32 = exports::ERRORS[0];
const DENIED: i32 = exports::ERRORS[1];
const NO_MORE_FILES: i32 = exports::ERRORS[2];

/// The callback for messages with narrow characters.
type NarrowLog = extern "system" fn(i32, i32, *mut c_char);

static NARROW_LOG: OnceLock<NarrowLog> = OnceLock::new();

/// The function for narrow characters, which some plugins have as well.
#[unsafe(no_mangle)]
extern "system" fn FsInit(
    _: i32,
    _progress: *const c_void,
    log: NarrowLog,
    _request: *const c_void,
) -> i32 {
    let _ = NARROW_LOG.set(log);
    0
}

mod kind {
    use std::ffi::CString;

    pub type Char = u16;

    /// Tells of connections with the narrow callback, without asking whether there is one: the
    /// SFTP plugin of Total Commander does that.
    pub fn log_otherwise(number: i32, kind: i32, text: &str) -> bool {
        if kind == 1 {
            let log = super::NARROW_LOG.get().expect("no FsInit");
            log(number, kind, CString::new(text).unwrap().into_raw());
        }
        kind == 1
    }

    pub fn encode(text: &str) -> Vec<Char> {
        // This one stands for half a character.
        let text = text.encode_utf16();
        text.map(|unit| if unit == 0x2666 { 0xd800 } else { unit })
            .collect()
    }

    pub fn decode(text: &[Char]) -> String {
        String::from_utf16(text).unwrap()
    }
}

exports::exports!(FsInitW FsFindFirstW FsFindNextW FsGetFileW FsPutFileW FsDeleteFileW
    FsRemoveDirW FsMkDirW FsSetTimeW FsStatusInfoW FsDisconnectW);
exports::export_rename!(FsRenMovFileW);
