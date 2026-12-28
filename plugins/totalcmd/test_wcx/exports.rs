//! The functions of a packer plugin, for one kind of characters. The including file
//! has a module `kind` with what differs.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use super::common::{self, Archive, CALLBACKS, E_END_ARCHIVE};
use super::kind::{self, Char};

type Progress = extern "system" fn(*mut Char, i32) -> i32;
type Volume = extern "system" fn(*mut Char, i32) -> i32;
type Crypt = extern "system" fn(i32, i32, *mut Char, *mut Char, i32) -> i32;

static PACKING: AtomicBool = AtomicBool::new(false);
static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);
static VOLUME: Mutex<Option<Volume>> = Mutex::new(None);
static CRYPT: Mutex<Option<Crypt>> = Mutex::new(None);

#[repr(C)]
pub struct OpenData {
    path: *mut Char,
    mode: i32,
    result: i32,
    comment: *mut Char,
    numbers: [i32; 3],
}

/// The text at `pointer` up to its NUL.
unsafe fn text(pointer: *const Char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the interface promises a NUL.
    let units = unsafe {
        let mut length = 0;
        while *pointer.add(length) != Char::default() {
            length += 1;
        }
        std::slice::from_raw_parts(pointer, length)
    };
    Some(kind::decode(units))
}

pub unsafe fn open(data: *mut OpenData) -> *mut c_void {
    // SAFETY: a valid structure, by the interface.
    let data = unsafe { &mut *data };
    assert!(data.comment.is_null() && data.numbers == [0; 3]);
    // SAFETY: as above.
    let path = unsafe { text(data.path) }.unwrap();
    match common::open(&path, data.mode) {
        Ok(archive) => archive.cast(),
        Err(code) => {
            data.result = code;
            std::ptr::null_mut()
        }
    }
}

pub unsafe fn read_header(handle: *mut c_void, header: *mut kind::Header) -> i32 {
    // SAFETY: a handle of `open` that was not closed, and a valid structure.
    let (archive, target) = unsafe { (&mut *handle.cast::<Archive>(), &mut *header) };
    match common::next(archive) {
        Ok(header) => {
            kind::fill(target, &header);
            0
        }
        Err(code) => code,
    }
}

pub unsafe fn process(
    handle: *mut c_void,
    operation: i32,
    folder: *mut Char,
    target: *mut Char,
) -> i32 {
    assert!(folder.is_null());
    // SAFETY: as above.
    let (archive, target) = unsafe { (&mut *handle.cast::<Archive>(), text(target)) };
    common::process(archive, operation, target)
}

pub unsafe fn can_handle(path: *mut Char) -> i32 {
    // SAFETY: the interface promises a NUL.
    i32::from(common::can_handle(&unsafe { text(path) }.unwrap()))
}

pub fn set_progress(callback: Progress) {
    *PROGRESS.lock().unwrap() = Some(callback);
    CALLBACKS.lock().unwrap().progress = Some(|size| {
        let callback = PROGRESS.lock().unwrap().unwrap();
        callback(std::ptr::null_mut(), size) != 0
    });
}

/// The callbacks for packing are set without an archive.
pub fn no_archive(handle: *mut c_void) {
    PACKING.store(handle.addr() == usize::MAX, Ordering::SeqCst);
}

/// The texts at `pointer`, up to an empty one.
unsafe fn list(mut pointer: *const Char) -> Vec<String> {
    let mut all = Vec::new();
    loop {
        // SAFETY: the interface promises a NUL after each text and one more at the end, so
        // there is something after each text that is not empty.
        let next = unsafe { text(pointer) }.unwrap();
        if next.is_empty() {
            return all;
        }
        // SAFETY: as above; the length is that in the memory of the caller.
        unsafe {
            while *pointer != Char::default() {
                pointer = pointer.add(1);
            }
            pointer = pointer.add(1);
        }
        all.push(next);
    }
}

pub unsafe fn pack(
    path: *mut Char,
    folder: *mut Char,
    source: *mut Char,
    names: *mut Char,
    flags: i32,
    is_single: bool,
) -> i32 {
    assert!(
        PACKING.load(Ordering::SeqCst),
        "the callbacks are those of an archive"
    );
    // SAFETY: as the interface promises; only the folder may be null.
    let (path, folder, source, names) =
        unsafe { (text(path), text(folder), text(source), list(names)) };
    let (path, source) = (path.unwrap(), source.unwrap());
    common::pack(&path, folder.as_deref(), &source, &names, flags, is_single)
}

pub unsafe fn delete(path: *mut Char, names: *mut Char) -> i32 {
    assert!(
        PACKING.load(Ordering::SeqCst),
        "the callbacks are those of an archive"
    );
    // SAFETY: as the interface promises.
    let (path, names) = unsafe { (text(path), list(names)) };
    common::delete(&path.unwrap(), &names)
}

pub fn set_volume(callback: Volume) {
    *VOLUME.lock().unwrap() = Some(callback);
    CALLBACKS.lock().unwrap().volume = Some(|mode| {
        let callback = VOLUME.lock().unwrap().unwrap();
        callback(std::ptr::null_mut(), mode) != 0
    });
}

pub fn set_crypt(callback: Crypt) {
    *CRYPT.lock().unwrap() = Some(callback);
    CALLBACKS.lock().unwrap().password = Some(|mode| {
        let callback = CRYPT.lock().unwrap().unwrap();
        let mut buffer = [Char::default(); 64];
        let result = callback(1, mode, std::ptr::null_mut(), buffer.as_mut_ptr(), 64);
        let end = buffer.iter().position(|c| *c == Char::default()).unwrap();
        (result, kind::decode(&buffer[..end]))
    });
}

#[unsafe(no_mangle)]
unsafe extern "system" fn CloseArchive(handle: *mut c_void) -> i32 {
    // SAFETY: made by `open` from a box, and closed once.
    let archive = unsafe { Box::from_raw(handle.cast::<Archive>()) };
    common::close(&archive);
    0
}

const _: () = assert!(E_END_ARCHIVE == 10);
