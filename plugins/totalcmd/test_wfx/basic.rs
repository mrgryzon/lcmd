//! A file system plugin that cannot rename.
#![allow(unsafe_code, non_snake_case)]

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod exports;

use std::ffi::c_void;

use exports::set_error;
use kind::Char;

const NOT_FOUND: i32 = exports::ERRORS[0];
const DENIED: i32 = exports::ERRORS[1];
const NO_MORE_FILES: i32 = exports::ERRORS[2];

mod kind {
    pub type Char = u16;

    pub fn encode(text: &str) -> Vec<Char> {
        // This one stands for half a character.
        let text = text.encode_utf16();
        text.map(|unit| if unit == 0x2666 { 0xd800 } else { unit })
            .collect()
    }

    pub fn decode(text: &[Char]) -> String {
        String::from_utf16(text).unwrap()
    }

    pub fn log_otherwise(_: i32, _: i32, _: &str) -> bool {
        false
    }
}

exports::exports!(FsInitW FsFindFirstW FsFindNextW FsGetFileW FsPutFileW FsDeleteFileW
    FsRemoveDirW FsMkDirW FsSetTimeW FsStatusInfoW FsDisconnectW);
