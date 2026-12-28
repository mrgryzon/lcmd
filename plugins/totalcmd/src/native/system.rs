//! Functions of the system that the standard library does not have.

use std::fs::File;
use std::io;
use std::path::Path;

use crate::text::Text;

/// Standard input and output as they were given to this process.
pub struct Streams {
    pub input: File,
    pub output: File,
}

/// Takes standard input and output away from everybody else. They carry the
/// protocol, and a Total Commander plugin is a library in this process that may print or
/// read. Afterwards what it prints goes to standard error, which lcmd shows when
/// something fails, and its standard input is empty. The streams returned are not
/// inherited by programs it starts.
///
/// Call it before the plugin is loaded and before anything was printed.
pub fn take_streams() -> io::Result<Streams> {
    #[cfg(unix)]
    let (input, output) = {
        use std::os::fd::AsFd;
        (
            io::stdin().as_fd().try_clone_to_owned()?,
            io::stdout().as_fd().try_clone_to_owned()?,
        )
    };
    #[cfg(windows)]
    let (input, output) = {
        use std::os::windows::io::AsHandle;
        (
            io::stdin().as_handle().try_clone_to_owned()?,
            io::stdout().as_handle().try_clone_to_owned()?,
        )
    };
    let nothing = File::open(if cfg!(windows) { "NUL" } else { "/dev/null" })?;
    replace_streams(&nothing)?;
    Ok(Streams {
        input: input.into(),
        output: output.into(),
    })
}

#[cfg(unix)]
fn replace_streams(nothing: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    for (from, to) in [(nothing.as_raw_fd(), 0), (2, 1)] {
        // SAFETY: `dup2` only changes the table of descriptors. 0 and 1 belong to
        // the standard streams, which nobody closes, so no owner loses its file.
        if unsafe { libc::dup2(from, to) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn replace_streams(nothing: &File) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, IntoRawHandle};
    // Two tables: that of the C library, which has numbers, and the handles of the
    // process, which a C library loaded later starts from.
    let nothing = nothing.try_clone()?.into_raw_handle();
    // SAFETY: the handle is valid and never closed; a descriptor of the C library
    // takes it over, which is why it is a copy. 0, 1 and 2 are the standard streams,
    // which lcmd always connects.
    unsafe {
        let empty = libc::open_osfhandle(nothing as isize, 0);
        if empty < 0 || libc::dup2(empty, 0) != 0 || libc::dup2(2, 1) != 0 {
            return Err(io::Error::other("the standard streams cannot be replaced"));
        }
    }
    for (number, handle) in [
        (windows::INPUT, nothing),
        (windows::OUTPUT, io::stderr().as_raw_handle()),
    ] {
        // SAFETY: both handles stay open as long as the process.
        if unsafe { windows::SetStdHandle(number, handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Makes a crash of the plugin end the process at once, without a dialog of
/// Windows that waits for the user.
pub fn crash_without_dialog() {
    #[cfg(windows)]
    // SAFETY: sets a number of this process.
    unsafe {
        windows::SetErrorMode(windows::FAIL_CRITICAL_ERRORS | windows::NO_CRASH_DIALOG);
    }
}

/// Lets this process find libraries in `folder`, and no longer in the current folder.
#[cfg(windows)]
pub fn find_libraries_in(folder: &Path) {
    use std::os::windows::ffi::OsStrExt;
    let folder: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the text ends with a NUL and is copied. A failure shows when a library is
    // not found.
    unsafe { windows::SetDllDirectoryW(folder.as_ptr()) };
}

/// The fields of a local time as seconds since 1970; `None` when there is no such
/// time. `month` and `day` count from 1.
pub fn local_time(date: [i32; 3], time: [i32; 3]) -> Option<i64> {
    let ([_, month, day], [hour, minute, second]) = (date, time);
    let valid = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && (0..24).contains(&hour)
        && (0..60).contains(&minute)
        && (0..60).contains(&second);
    if !valid {
        return None;
    }
    system_time(date, time)
}

#[cfg(unix)]
fn system_time(date: [i32; 3], time: [i32; 3]) -> Option<i64> {
    let ([year, month, day], [hour, minute, second]) = (date, time);
    // SAFETY: numbers, and on some systems a pointer that may be null.
    let mut fields: libc::tm = unsafe { std::mem::zeroed() };
    fields.tm_year = year.checked_sub(1900)?;
    fields.tm_mon = month - 1;
    fields.tm_mday = day;
    fields.tm_hour = hour;
    fields.tm_min = minute;
    fields.tm_sec = second;
    // Whether it is summer time is for the system to find out.
    fields.tm_isdst = -1;
    // Set by the call unless it fails: -1 as the result is also a second of 1969.
    fields.tm_wday = -1;
    // SAFETY: `fields` is valid, and written to only during the call.
    let seconds = unsafe { libc::mktime(&raw mut fields) };
    // A day the month does not have was moved to the next month.
    let same_day = fields.tm_mday == day;
    #[allow(clippy::useless_conversion)] // not 64 bits everywhere
    let seconds = i64::from(seconds);
    (fields.tm_wday != -1 && same_day).then_some(seconds)
}

/// By the functions of the system: those of the C library know no time before 1970, and
/// take a time zone in the variable `TZ` for one in their own form.
#[cfg(windows)]
fn system_time(date: [i32; 3], time: [i32; 3]) -> Option<i64> {
    /// 1970 in seconds since 1601.
    const EPOCH: i64 = 11_644_473_600;
    let number = |number: i32| u16::try_from(number).ok();
    let ([year, month, day], [hour, minute, second]) = (date, time);
    let local = windows::SystemTime {
        year: number(year)?,
        month: number(month)?,
        weekday: 0,
        day: number(day)?,
        hour: number(hour)?,
        minute: number(minute)?,
        second: number(second)?,
        milliseconds: 0,
    };
    let mut utc = windows::SystemTime::default();
    let mut file_time = [0u32; 2];
    // SAFETY: the structures are valid during the calls; without a time zone it is the
    // one of the system. The first call refuses days a month does not have.
    let is_done = unsafe {
        windows::SystemTimeToFileTime(&raw const local, &raw mut file_time) != 0
            && windows::TzSpecificLocalTimeToSystemTime(
                std::ptr::null(),
                &raw const local,
                &raw mut utc,
            ) != 0
            && windows::SystemTimeToFileTime(&raw const utc, &raw mut file_time) != 0
    };
    let steps = u64::from(file_time[1]) << 32 | u64::from(file_time[0]);
    is_done.then(|| (steps / 10_000_000).cast_signed() - EPOCH)
}

/// The bytes the user can still write to the volume of `folder`, when known.
pub fn free_space(folder: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let folder = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
        // SAFETY: a structure of numbers.
        let mut found: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: the path ends with a NUL, the structure is valid.
        let is_done = unsafe { libc::statvfs(folder.as_ptr(), &raw mut found) } == 0;
        #[allow(clippy::useless_conversion)] // not 64 bits everywhere
        is_done.then(|| u64::from(found.f_bavail).saturating_mul(u64::from(found.f_frsize)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let folder: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0;
        // SAFETY: the path ends with a NUL; the numbers that are not wanted are null.
        let is_done = unsafe {
            windows::GetDiskFreeSpaceExW(
                folder.as_ptr(),
                &raw mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (is_done != 0).then_some(free)
    }
}

/// `path` for a function that takes bytes, without the final NUL.
///
/// On Windows those are characters of the system's code page. A path it cannot
/// express is replaced by its short form (`C:\USERS\XYZ~1`); `None` when the volume
/// has none. Elsewhere the bytes of the path are used.
#[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))]
pub fn to_ansi(path: &str) -> Option<Vec<u8>> {
    #[cfg(not(windows))]
    return Some(path.as_bytes().to_vec());
    #[cfg(windows)]
    windows::to_code_page(path).or_else(|| windows::to_code_page(&windows::short_path(path)?))
}

/// `name` in the bytes a plugin expects, without the final NUL; `None` when the code page
/// of Windows does not have its characters. For names that are no path of the system.
#[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))]
pub fn to_ansi_exactly(name: &str) -> Option<Vec<u8>> {
    #[cfg(not(windows))]
    return Some(name.as_bytes().to_vec());
    #[cfg(windows)]
    windows::to_code_page(name)
}

/// Forgets the last error of the system, so that one a plugin leaves can be told apart.
pub fn clear_last_error() {
    #[cfg(windows)]
    // SAFETY: sets a number of this thread.
    unsafe {
        windows::SetLastError(0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: the pointer to the number of this thread is always valid.
    unsafe {
        *libc::__errno_location() = 0;
    }
}

/// A name in bytes from a plugin: in the system's code page on Windows, elsewhere
/// UTF-8, or raw bytes when it is not.
pub fn from_ansi(bytes: &[u8]) -> Text {
    #[cfg(not(windows))]
    return match std::str::from_utf8(bytes) {
        Ok(text) => Text::Unicode(text.to_owned()),
        Err(_) => Text::Bytes(bytes.to_vec()),
    };
    #[cfg(windows)]
    windows::from_code_page(bytes).map_or_else(|| Text::Bytes(bytes.to_vec()), Text::Unicode)
}

#[cfg(windows)]
mod windows {
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr;

    pub const INPUT: u32 = 0u32.wrapping_sub(10);
    pub const OUTPUT: u32 = 0u32.wrapping_sub(11);
    pub const FAIL_CRITICAL_ERRORS: u32 = 1;
    pub const NO_CRASH_DIALOG: u32 = 2;
    /// The code page of the functions that end in `A`.
    const CP_ACP: u32 = 0;
    const NO_BEST_FIT: u32 = 0x400;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn SetStdHandle(number: u32, handle: *mut c_void) -> c_int;
        pub fn SetLastError(number: u32);
        pub fn SetErrorMode(mode: u32) -> u32;
        pub fn SetDllDirectoryW(folder: *const u16) -> c_int;
        pub fn SystemTimeToFileTime(time: *const SystemTime, file_time: *mut [u32; 2]) -> c_int;
        pub fn TzSpecificLocalTimeToSystemTime(
            zone: *const c_void,
            local: *const SystemTime,
            utc: *mut SystemTime,
        ) -> c_int;
        pub fn GetDiskFreeSpaceExW(
            folder: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> c_int;
        fn GetACP() -> u32;
        fn GetShortPathNameW(long: *const u16, short: *mut u16, room: u32) -> u32;
        fn WideCharToMultiByte(
            code_page: u32,
            flags: u32,
            wide: *const u16,
            wide_length: c_int,
            bytes: *mut c_char,
            room: c_int,
            replacement: *const c_char,
            replaced: *mut c_int,
        ) -> c_int;
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            bytes: *const c_char,
            length: c_int,
            wide: *mut u16,
            room: c_int,
        ) -> c_int;
    }

    /// `SYSTEMTIME`.
    #[repr(C)]
    #[derive(Default)]
    pub struct SystemTime {
        pub year: u16,
        pub month: u16,
        pub weekday: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub milliseconds: u16,
    }

    pub fn to_code_page(text: &str) -> Option<Vec<u8>> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return Some(Vec::new());
        }
        // No code page needs more than four bytes for a UTF-16 unit.
        let mut bytes = vec![0u8; wide.len() * 4];
        let mut replaced = 0;
        // SAFETY: the pointers and lengths are those of the two buffers.
        let count = unsafe {
            WideCharToMultiByte(
                CP_ACP,
                NO_BEST_FIT,
                wide.as_ptr(),
                c_int::try_from(wide.len()).ok()?,
                bytes.as_mut_ptr().cast(),
                c_int::try_from(bytes.len()).ok()?,
                ptr::null(),
                &raw mut replaced,
            )
        };
        if count > 0 && replaced == 0 {
            bytes.truncate(usize::try_from(count).ok()?);
            return Some(bytes);
        }
        // UTF-8 as the code page of the system refuses the last two parameters.
        // SAFETY: a function without parameters.
        (unsafe { GetACP() } == 65001).then(|| text.as_bytes().to_vec())
    }

    pub fn from_code_page(bytes: &[u8]) -> Option<String> {
        if bytes.is_empty() {
            return Some(String::new());
        }
        let mut wide = vec![0u16; bytes.len()];
        // SAFETY: the pointers and lengths are those of the two buffers; a byte
        // never becomes more than one UTF-16 unit.
        let count = unsafe {
            MultiByteToWideChar(
                CP_ACP,
                0,
                bytes.as_ptr().cast(),
                c_int::try_from(bytes.len()).ok()?,
                wide.as_mut_ptr(),
                c_int::try_from(wide.len()).ok()?,
            )
        };
        let count = usize::try_from(count).ok().filter(|count| *count > 0)?;
        Some(String::from_utf16_lossy(wide.get(..count)?))
    }

    pub fn short_path(path: &str) -> Option<String> {
        let long: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut short = vec![0u16; 32768];
        // SAFETY: `long` ends with a NUL; the room is that of `short`.
        let count = unsafe {
            GetShortPathNameW(
                long.as_ptr(),
                short.as_mut_ptr(),
                u32::try_from(short.len()).ok()?,
            )
        };
        let count = usize::try_from(count).ok().filter(|count| *count > 0)?;
        String::from_utf16(short.get(..count)?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impossible_times_are_none() {
        assert!(local_time([2026, 12, 24], [23, 59, 58]).is_some());
        for (date, time) in [
            ([2026, 0, 1], [0, 0, 0]),
            ([2026, 13, 1], [0, 0, 0]),
            ([2026, 1, 0], [0, 0, 0]),
            ([2026, 2, 31], [0, 0, 0]),
            ([2026, 1, 1], [24, 0, 0]),
            ([2026, 1, 1], [0, 60, 0]),
            ([2026, 1, 1], [0, 0, 62]),
        ] {
            assert_eq!(local_time(date, time), None);
        }
        let (a, b) = (
            local_time([2026, 6, 1], [12, 0, 0]).unwrap(),
            local_time([2026, 6, 2], [12, 0, 0]).unwrap(),
        );
        assert_eq!(b - a, 86400);
        // Long ago; within a day of UTC in every time zone.
        for (date, seconds) in [([1950, 1, 1], -631_152_000), ([1969, 12, 31], -86400)] {
            let found = local_time(date, [0, 0, 0]).unwrap();
            assert!((found - seconds).abs() < 86400, "{date:?}: {found}");
        }
    }

    #[test]
    fn there_is_room_somewhere() {
        assert!(free_space(&std::env::temp_dir()).is_some_and(|free| free > 0));
        assert_eq!(free_space(Path::new("/no such folder")), None);
    }

    #[test]
    fn text_goes_through_the_code_page() {
        assert_eq!(to_ansi("a/b c").unwrap(), b"a/b c");
        assert_eq!(from_ansi(b"a b"), Text::Unicode("a b".into()));
        #[cfg(not(windows))]
        {
            assert_eq!(to_ansi("ż").unwrap(), "ż".as_bytes());
            assert_eq!(from_ansi(b"a\xff"), Text::Bytes(b"a\xff".to_vec()));
        }
    }
}
