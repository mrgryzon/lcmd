use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    GetVolumeInformationW, SetFileAttributesW,
};
use windows_sys::Win32::System::Diagnostics::Debug::SetThreadErrorMode;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::probe::ProbeCache;
use super::{FreeSpace, Volume, VolumeKind, drive_display_name};
use crate::{Location, VfsError};

// `GetDriveType` results.
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;
/// `SEM_FAILCRITICALERRORS`: no "There is no disk in the drive" dialog.
const FAIL_CRITICAL_ERRORS: u32 = 1;
/// `ERROR_CONNECTION_UNAVAIL`: a remembered mapping that is not connected;
/// the buffer still holds its `\\server\share`.
const CONNECTION_UNAVAILABLE: u32 = 1201;
/// How long a network drive may take to answer before it counts as
/// unavailable for now. Asking an unreachable server takes 20 seconds or more.
const NETWORK_PROBE_WAIT: Duration = Duration::from_millis(1500);
/// How long an answer of a network drive is reused.
const NETWORK_PROBE_FRESH: Duration = Duration::from_secs(10);

/// The label and file system of network drives (`None`: no answer), by letter.
static NETWORK_PROBES: LazyLock<ProbeCache<char, Option<(String, String)>>> =
    LazyLock::new(|| ProbeCache::new(NETWORK_PROBE_FRESH));

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buffer: &[u16]) -> String {
    let length = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// Keeps the "no disk in the drive" dialog away while the thread asks about
/// empty card readers and optical drives.
struct QuietErrors(u32);

impl QuietErrors {
    fn new() -> Self {
        let mut previous = 0;
        // SAFETY: changes only the error mode of this thread; `previous` is a valid
        // output slot for the call.
        unsafe { SetThreadErrorMode(FAIL_CRITICAL_ERRORS, std::ptr::from_mut(&mut previous)) };
        Self(previous)
    }
}

impl Drop for QuietErrors {
    fn drop(&mut self) {
        // SAFETY: restores the mode `new` saved on this thread; a null output
        // pointer is allowed and means the previous mode is not wanted.
        unsafe { SetThreadErrorMode(self.0, std::ptr::null_mut()) };
    }
}

/// The volume label and file system name of a drive root such as `C:\`;
/// `None` when it cannot be read (no medium, locked volume).
fn volume_information(root: &[u16]) -> Option<(String, String)> {
    const LENGTH: u32 = 261;
    let mut label = [0_u16; LENGTH as usize];
    let mut filesystem = [0_u16; LENGTH as usize];
    // SAFETY: `root` is NUL-terminated (every caller makes it with `wide`), both
    // buffers are writable for the `LENGTH` UTF-16 units passed with them, and
    // the pointers that are not wanted may be null.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            LENGTH,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            filesystem.as_mut_ptr(),
            LENGTH,
        )
    };
    (ok != 0).then(|| (from_wide(&label), from_wide(&filesystem)))
}

/// The `\\server\share` a mapped drive letter (`Z:`) points to, as the
/// system remembers it, without contacting the server.
fn remote_share(drive: &str) -> Option<String> {
    const LENGTH: u32 = 1024;
    let local = wide(drive);
    let mut buffer = [0_u16; LENGTH as usize];
    let mut length = LENGTH;
    // SAFETY: `local` is NUL-terminated, `buffer` is writable for the `length`
    // UTF-16 units passed with it, and `length` is a valid in and out slot.
    let status = unsafe {
        WNetGetConnectionW(
            local.as_ptr(),
            buffer.as_mut_ptr(),
            std::ptr::from_mut(&mut length),
        )
    };
    (status == 0 || status == CONNECTION_UNAVAILABLE)
        .then(|| from_wide(&buffer))
        .filter(|share| !share.is_empty())
}

pub(super) fn volumes() -> Result<Vec<Volume>, VfsError> {
    // SAFETY: `GetLogicalDrives` takes no arguments and returns a bit mask.
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(VfsError::from_io(
            &"logical drives",
            io::Error::last_os_error(),
        ));
    }
    let _quiet = QuietErrors::new();
    Ok((0..26)
        .filter(|index| mask & (1 << index) != 0)
        .filter_map(|index| {
            let letter = char::from(b'A' + index);
            let root = format!("{letter}:\\");
            let root_wide = wide(&root);
            // SAFETY: `root_wide` is NUL-terminated (made by `wide`) and lives
            // for the whole call.
            let kind = match unsafe { GetDriveTypeW(root_wide.as_ptr()) } {
                DRIVE_FIXED | DRIVE_RAMDISK => VolumeKind::Fixed,
                DRIVE_REMOVABLE => VolumeKind::Removable,
                DRIVE_CDROM => VolumeKind::Optical,
                DRIVE_REMOTE => VolumeKind::Network,
                // Unknown or without a root directory: nothing to list.
                _ => return None,
            };
            let (label, filesystem, share, available) = if kind == VolumeKind::Network {
                // Asking the server can take a long time (or never end):
                // the drive is listed from what the system remembers, and
                // is available only if it answered in time.
                let share = remote_share(&format!("{letter}:"));
                let probe_root = root_wide.clone();
                let answer = NETWORK_PROBES
                    .get(&letter, NETWORK_PROBE_WAIT, move || {
                        volume_information(&probe_root)
                    })
                    .flatten();
                match answer {
                    Some((label, filesystem)) => (
                        Some(label),
                        Some(filesystem).filter(|name| !name.is_empty()),
                        share,
                        true,
                    ),
                    None => (None, None, share, false),
                }
            } else {
                match volume_information(&root_wide) {
                    Some((label, filesystem)) => (
                        Some(label),
                        Some(filesystem).filter(|name| !name.is_empty()),
                        None,
                        true,
                    ),
                    // An empty card reader or optical drive: no medium, no place.
                    None if kind != VolumeKind::Fixed => return None,
                    None => (None, None, None, true),
                }
            };
            Some(Volume {
                name: drive_display_name(letter, kind, label.as_deref(), share.as_deref()),
                location: Location::local(&root),
                filesystem,
                kind,
                available,
            })
        })
        .collect())
}

pub(super) fn free_space(path: &Path) -> io::Result<FreeSpace> {
    let metadata = std::fs::metadata(path)?;
    let path = if metadata.is_dir() {
        path
    } else {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    };
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::gettext("path contains NUL"),
        ));
    }
    wide.push(0);
    let mut available = 0;
    let mut total = 0;
    // SAFETY: `wide` ends with its only NUL, the two output pointers refer to
    // writable `u64`s, and the third one may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            std::ptr::from_mut(&mut available),
            std::ptr::from_mut(&mut total),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FreeSpace { available, total })
}

pub(super) fn reveal(path: &Path) -> io::Result<()> {
    let absolute = std::path::absolute(path)?;
    let mut arg = std::ffi::OsString::from_wide(&"/select,".encode_utf16().collect::<Vec<_>>());
    arg.push(absolute);
    Command::new("explorer.exe").arg(arg).spawn().map(|_| ())
}

pub(super) fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::gettext("path contains NUL"),
        ));
    }
    wide.push(0);
    let attributes = if attributes == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        attributes
    };
    // SAFETY: `wide` ends with its only NUL and lives for the whole call.
    if unsafe { SetFileAttributesW(wide.as_ptr(), attributes) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Whether this process runs with an elevated token (started with "Run as
/// administrator"). Any failure counts as not elevated.
pub(super) fn process_is_elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `GetCurrentProcess` returns a pseudo handle that is valid here and
    // needs no closing; `token` is a valid output slot.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            std::ptr::from_mut(&mut token),
        )
    } == 0
    {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned = 0;
    let size = u32::try_from(std::mem::size_of::<TOKEN_ELEVATION>()).unwrap_or(0);
    // SAFETY: `token` is the open token handle from above, the buffer is a
    // `TOKEN_ELEVATION` of `size` bytes and `returned` a valid output slot.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            std::ptr::from_mut(&mut elevation).cast(),
            size,
            std::ptr::from_mut(&mut returned),
        )
    };
    // SAFETY: `token` was opened above, is not used after this and is closed
    // only here.
    unsafe { CloseHandle(token) };
    ok != 0 && elevation.TokenIsElevated != 0
}
