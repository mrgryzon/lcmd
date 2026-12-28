//! The functions of a file system plugin, for one kind of characters. The including file has
//! a module `kind` with what differs, and names them with `exports!`.

use std::ffi::c_void;
use std::sync::OnceLock;

use super::common::{self, Callbacks, Listed, Search};
use super::kind::{self, Char};

pub type Progress = extern "system" fn(i32, *mut Char, *mut Char, i32) -> i32;
pub type Log = extern "system" fn(i32, i32, *mut Char);
pub type Request = extern "system" fn(i32, i32, *mut Char, *mut Char, *mut Char, i32) -> i32;

static GIVEN: OnceLock<(i32, Progress, Log, Request)> = OnceLock::new();

/// `WIN32_FIND_DATA`.
#[repr(C)]
pub struct FindData {
    attributes: u32,
    /// The creation, the last access and the last change, each the lower half first.
    times: [u32; 6],
    size_high: u32,
    size_low: u32,
    mode: u32,
    reserved: u32,
    name: [Char; 260],
    short_name: [Char; 14],
}

fn encode(text: &str) -> Vec<Char> {
    let mut text = kind::encode(text);
    text.push(Char::default());
    text
}

/// The text at `pointer` up to its NUL.
pub unsafe fn text(pointer: *const Char) -> String {
    // SAFETY: the interface promises a NUL.
    let units = unsafe {
        let mut length = 0;
        while *pointer.add(length) != Char::default() {
            length += 1;
        }
        std::slice::from_raw_parts(pointer, length)
    };
    kind::decode(units)
}

/// The same of a name, which is overwritten: a plugin may do that.
pub unsafe fn name(pointer: *mut Char) -> String {
    // SAFETY: names have room for 260 characters at least.
    unsafe {
        let text = text(pointer);
        for at in 0..259 {
            *pointer.add(at) = *encode("#").first().unwrap();
        }
        *pointer.add(259) = Char::default();
        text
    }
}

pub fn init(number: i32, progress: Progress, log: Log, request: Request) -> i32 {
    let _ = GIVEN.set((number, progress, log, request));
    common::init(Callbacks {
        progress: |percent| {
            let (number, progress, ..) = GIVEN.get().unwrap();
            // Not every plugin says which file it is.
            progress(*number, std::ptr::null_mut(), std::ptr::null_mut(), percent) != 0
        },
        log: |kind, text| {
            let (number, _, log, _) = GIVEN.get().unwrap();
            if kind::log_otherwise(*number, kind, text) {
                return;
            }
            log(*number, kind, encode(text).as_mut_ptr());
        },
        request: |kind, title, text, returned| {
            let (number, .., request) = GIVEN.get().unwrap();
            let mut buffer = encode(returned);
            buffer.resize(64, Char::default());
            let title = match title {
                "" => std::ptr::null_mut(),
                title => encode(title).leak().as_mut_ptr(),
            };
            // Nothing is written for a message.
            let returned = if kind >= 8 {
                std::ptr::null_mut()
            } else {
                buffer.as_mut_ptr()
            };
            let text = encode(text).leak().as_mut_ptr();
            let answer = request(*number, kind, title, text, returned, 64);
            let end = buffer.iter().position(|c| *c == Char::default()).unwrap();
            (answer != 0).then(|| kind::decode(&buffer[..end]))
        },
    });
    0
}

fn fill(data: &mut FindData, listed: &Listed) {
    #[allow(clippy::cast_possible_truncation)]
    let halves = |number: u64| [number as u32, (number >> 32) as u32];
    let ([low, high], time) = (halves(listed.size), halves(listed.time));
    data.attributes = listed.attributes;
    data.times = [0, 0, 0, 0, time[0], time[1]];
    (data.size_low, data.size_high) = (low, high);
    data.mode = listed.mode;
    // Without a NUL when it does not fit.
    let name = encode(&listed.name);
    let count = name.len().min(260);
    data.name[..count].copy_from_slice(&name[..count]);
}

pub unsafe fn find_first(path: *mut Char, data: *mut FindData) -> *mut c_void {
    // SAFETY: as the interface promises.
    let (path, data) = unsafe { (name(path), &mut *data) };
    match common::find_first(&path) {
        Ok((search, first)) => {
            fill(data, &first);
            Box::into_raw(Box::new(search)).cast()
        }
        Err(error) => {
            super::set_error(error);
            std::ptr::without_provenance_mut(usize::MAX)
        }
    }
}

pub unsafe fn find_next(handle: *mut c_void, data: *mut FindData) -> i32 {
    // SAFETY: a handle of `find_first` that was not closed, and a valid structure.
    let (search, data) = unsafe { (&mut *handle.cast::<Search>(), &mut *data) };
    let next = common::find_next(search);
    next.map_or(0, |next| {
        fill(data, &next);
        1
    })
}

#[unsafe(no_mangle)]
unsafe extern "system" fn FsFindClose(handle: *mut c_void) -> i32 {
    // SAFETY: made by `find_first` from a box, and closed once.
    common::find_close(*unsafe { Box::from_raw(handle.cast::<Search>()) });
    0
}

/// `FsDefaultParamStruct`.
#[repr(C)]
struct Params {
    size: i32,
    version: [u32; 2],
    ini: [u8; 260],
}

#[unsafe(no_mangle)]
unsafe extern "system" fn FsSetDefaultParams(params: *mut Params) {
    // SAFETY: as the interface promises.
    let params = unsafe { &*params };
    let end = params.ini.iter().position(|byte| *byte == 0).unwrap();
    let ini = std::str::from_utf8(&params.ini[..end]).unwrap();
    common::set_params(params.size, params.version, ini);
}

pub unsafe fn time(pointer: *const [u32; 2]) -> Option<u64> {
    // SAFETY: null or a valid `FILETIME`.
    let [low, high] = *unsafe { pointer.as_ref() }?;
    Some(u64::from(high) << 32 | u64::from(low))
}

/// Defines the functions with these names.
macro_rules! exports {
    ($init:ident $first:ident $next:ident $get:ident $put:ident $delete:ident $rmdir:ident
     $mkdir:ident $time:ident $status:ident $disconnect:ident) => {
        #[unsafe(no_mangle)]
        extern "system" fn $init(
            number: i32,
            progress: exports::Progress,
            log: exports::Log,
            request: exports::Request,
        ) -> i32 {
            exports::init(number, progress, log, request)
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $first(
            path: *mut Char,
            data: *mut exports::FindData,
        ) -> *mut c_void {
            // SAFETY: as the interface promises.
            unsafe { exports::find_first(path, data) }
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $next(handle: *mut c_void, data: *mut exports::FindData) -> i32 {
            // SAFETY: as the interface promises.
            unsafe { exports::find_next(handle, data) }
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $get(
            remote: *mut Char,
            local: *mut Char,
            flags: i32,
            info: *const [u32; 5],
        ) -> i32 {
            // SAFETY: as the interface promises.
            let (remote, local) = unsafe { (exports::name(remote), exports::name(local)) };
            // SAFETY: as the interface promises.
            let info = unsafe { *info };
            common::get(&remote, &local, flags, info)
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $put(local: *mut Char, remote: *mut Char, flags: i32) -> i32 {
            // SAFETY: as the interface promises.
            let (local, remote) = unsafe { (exports::name(local), exports::name(remote)) };
            common::put(&local, &remote, flags)
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $delete(path: *mut Char) -> i32 {
            // SAFETY: as the interface promises.
            i32::from(common::delete(&unsafe { exports::name(path) }))
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $rmdir(path: *mut Char) -> i32 {
            // SAFETY: as the interface promises.
            i32::from(common::remove_folder(&unsafe { exports::name(path) }))
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $mkdir(path: *mut Char) -> i32 {
            // SAFETY: as the interface promises.
            i32::from(common::create_folder(&unsafe { exports::name(path) }))
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $time(
            path: *mut Char,
            created: *const [u32; 2],
            accessed: *const [u32; 2],
            modified: *const [u32; 2],
        ) -> i32 {
            // SAFETY: as the interface promises.
            let (path, times) = unsafe {
                let times = [created, accessed, modified].map(|time| exports::time(time));
                (exports::name(path), times)
            };
            i32::from(common::set_time(&path, times))
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $status(folder: *mut Char, start_or_end: i32, operation: i32) {
            // SAFETY: as the interface promises.
            common::status(&unsafe { exports::name(folder) }, start_or_end, operation);
        }

        #[unsafe(no_mangle)]
        unsafe extern "system" fn $disconnect(root: *mut Char) -> i32 {
            // SAFETY: as the interface promises.
            i32::from(common::disconnect(&unsafe { exports::name(root) }))
        }
    };
}
pub(crate) use exports;

/// Defines the function to rename, which one of the plugins does not have.
#[allow(unused_macros)]
macro_rules! export_rename {
    ($rename:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "system" fn $rename(
            from: *mut Char,
            to: *mut Char,
            is_move: i32,
            overwrite: i32,
            info: *const [u32; 5],
        ) -> i32 {
            // SAFETY: as the interface promises.
            let (from, to, info) = unsafe { (exports::name(from), exports::name(to), *info) };
            common::rename(&from, &to, is_move != 0, overwrite != 0, info)
        }
    };
}
#[allow(unused_imports)] // by that one
pub(crate) use export_rename;

/// Leaves the error of the system for the caller.
pub fn set_error(error: i32) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetLastError(error: u32);
        }
        // SAFETY: sets a number of this thread.
        unsafe { SetLastError(error.cast_unsigned()) };
    }
    #[cfg(not(windows))]
    // SAFETY: the pointer to the number of this thread is always valid.
    unsafe {
        *libc::__errno_location() = error;
    }
}

/// "Not found", "access denied" and "no more files", which an empty folder has.
pub const ERRORS: [i32; 3] = if cfg!(windows) {
    [3, 5, 18]
} else {
    [2, 13, 21]
};
