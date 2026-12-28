//! The binary interface of content plugins (WDX), as published for writers of plugins:
//! "Content Plugin Interface" 2.12 of Total Commander
//! (<https://www.ghisler.com/plugins.htm>). Written from the description; no text of its
//! headers is here. For the rest of the interface see [`super::abi`].

use std::ffi::{c_int, c_void};

use super::abi::Ansi;

// Types of fields, and results of `ContentGetValue`. 9 and 12 are the whole text of a file
// for searching, 100 is a way to compare two; other results are errors.
pub const FT_NO_MORE_FIELDS: c_int = 0;
pub const FT_NUMERIC_32: c_int = 1;
pub const FT_NUMERIC_64: c_int = 2;
pub const FT_NUMERIC_FLOATING: c_int = 3;
pub const FT_DATE: c_int = 4;
pub const FT_TIME: c_int = 5;
pub const FT_BOOLEAN: c_int = 6;
pub const FT_MULTIPLE_CHOICE: c_int = 7;
pub const FT_STRING: c_int = 8;
pub const FT_DATE_TIME: c_int = 10;
pub const FT_STRING_WIDE: c_int = 11;

/// `ContentGetSupportedFieldFlags`: only for searching, as it needs a parameter.
pub const CONTFLAGS_SEARCH_PAGE_ONLY: c_int = 64;

pub type GetSupportedField = unsafe extern "system" fn(
    index: c_int,
    name: *mut Ansi,
    units: *mut Ansi,
    room: c_int,
) -> c_int;
pub type GetValue<C> = unsafe extern "system" fn(
    path: *mut C,
    field: c_int,
    unit: c_int,
    value: *mut c_void,
    room: c_int,
    flags: c_int,
) -> c_int;
pub type StopGetValue<C> = unsafe extern "system" fn(path: *mut C);
pub type GetDetectString = unsafe extern "system" fn(text: *mut Ansi, room: c_int) -> c_int;
pub type GetSupportedFieldFlags = unsafe extern "system" fn(index: c_int) -> c_int;
pub type PluginUnloading = unsafe extern "system" fn();
