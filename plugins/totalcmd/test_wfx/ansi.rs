//! A file system plugin without functions for wide characters.
#![allow(unsafe_code, non_snake_case)]
#![allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]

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
    use std::ffi::c_char;

    pub type Char = c_char;

    pub fn encode(text: &str) -> Vec<Char> {
        text.bytes().map(|byte| byte as Char).collect()
    }

    pub fn decode(text: &[Char]) -> String {
        let text = text.iter().map(|c| *c as u8).collect();
        String::from_utf8(text).unwrap()
    }

    pub fn log_otherwise(_: i32, _: i32, _: &str) -> bool {
        false
    }
}

exports::exports!(FsInit FsFindFirst FsFindNext FsGetFile FsPutFile FsDeleteFile
    FsRemoveDir FsMkDir FsSetTime FsStatusInfo FsDisconnect);
exports::export_rename!(FsRenMovFile);
