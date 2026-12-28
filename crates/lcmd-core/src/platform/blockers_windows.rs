//! Windows: the processes that hold files, through the Restart Manager
//! (`RmStartSession`, `RmRegisterResources`, `RmGetList`), the service that
//! installers use to find the programs to close. Registered are the files
//! given and, for a folder, the files under it that can be listed within a
//! small budget (a count and a time). It does not see a process whose current
//! directory is the folder.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use super::blockers::{Blocker, grown_capacity};

/// The most files registered for a folder.
const MAX_FILES: usize = 1000;
/// Retries of `RmGetList` when the list grows between the two calls.
const MAX_RETRIES: usize = 3;

/// An open Restart Manager session, ended when dropped.
struct Session(u32);

impl Session {
    fn start() -> Option<Self> {
        let mut handle = 0_u32;
        let mut key = [0_u16; CCH_RM_SESSION_KEY as usize + 1];
        // SAFETY: both pointers are valid for the call; `key` has the
        // `CCH_RM_SESSION_KEY + 1` characters the function needs.
        let status = unsafe { RmStartSession(&raw mut handle, 0, key.as_mut_ptr()) };
        (status == ERROR_SUCCESS).then_some(Self(handle))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful `RmStartSession` and is
        // ended once, here.
        unsafe { RmEndSession(self.0) };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// The files to register: each given file, and for a folder the files under it, up to [`MAX_FILES`] and until `deadline`.
fn files_of(paths: &[PathBuf], deadline: Instant) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for path in paths {
        // A folder is not registered itself: the Restart Manager fails the
        // whole list with "access denied" when it holds a directory.
        if path.is_dir() {
            folders.push(path.clone());
        } else {
            files.push(path.clone());
        }
    }
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if files.len() >= MAX_FILES || Instant::now() >= deadline {
                return files;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files
}

fn text_of(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// The executable of process `pid`, when the user may query it.
fn image_of(pid: u32) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: plain call; a failure returns a null handle.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0_u16; 4096];
    let mut length = u32::try_from(buffer.len()).unwrap_or(0);
    // SAFETY: `handle` is a valid process handle, `buffer` holds `length`
    // characters and `length` is updated with the number written.
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &raw mut length) };
    // SAFETY: the handle came from `OpenProcess` and is closed once.
    unsafe { CloseHandle(handle) };
    (ok != 0).then(|| {
        let length = (length as usize).min(buffer.len());
        PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]))
    })
}

pub(super) fn scan(paths: &[PathBuf], budget: Duration) -> Vec<Blocker> {
    let deadline = Instant::now() + budget;
    let files = files_of(paths, deadline);
    if files.is_empty() {
        return Vec::new();
    }
    let names: Vec<Vec<u16>> = files.iter().map(|file| wide(file)).collect();
    let pointers: Vec<*const u16> = names.iter().map(Vec::as_ptr).collect();
    let Ok(count) = u32::try_from(pointers.len()) else {
        return Vec::new();
    };
    let Some(session) = Session::start() else {
        return Vec::new();
    };
    // SAFETY: `pointers` holds `count` pointers to NUL-terminated strings
    // that outlive the call (`names`); no applications or services are given.
    let status = unsafe {
        RmRegisterResources(
            session.0,
            count,
            pointers.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    };
    if status != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut capacity = 8_u32;
    for _ in 0..MAX_RETRIES {
        // SAFETY: `RM_PROCESS_INFO` is plain data; all-zero is a valid value.
        let mut list: Vec<RM_PROCESS_INFO> = (0..capacity)
            .map(|_| unsafe { std::mem::zeroed() })
            .collect();
        let mut needed = 0_u32;
        let mut have = capacity;
        let mut reasons = 0_u32;
        // SAFETY: `list` has room for `have` entries; the other pointers are
        // valid for the call.
        let status = unsafe {
            RmGetList(
                session.0,
                &raw mut needed,
                &raw mut have,
                list.as_mut_ptr(),
                &raw mut reasons,
            )
        };
        if status == ERROR_MORE_DATA {
            match grown_capacity(capacity, needed) {
                Some(grown) => capacity = grown,
                None => return Vec::new(),
            }
            continue;
        }
        if status != ERROR_SUCCESS {
            return Vec::new();
        }
        let have = (have as usize).min(list.len());
        return list[..have]
            .iter()
            .map(|info| {
                let pid = info.Process.dwProcessId;
                let image = image_of(pid);
                let mut name = text_of(&info.strAppName);
                if name.is_empty() {
                    name = image
                        .as_deref()
                        .and_then(Path::file_stem)
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default();
                }
                Blocker {
                    pid,
                    name,
                    path: image,
                }
            })
            .collect();
    }
    Vec::new()
}
