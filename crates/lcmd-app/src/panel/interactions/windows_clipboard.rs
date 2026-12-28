//! The files on the Windows clipboard as Explorer has them: `CF_HDROP` and
//! "Preferred `DropEffect`". GTK neither writes nor reads these, so lcmd does,
//! next to GDK's own clipboard: writing files empties the clipboard, which
//! GDK notices like a copy in another program, and GDK empties it again when
//! lcmd copies anything else. The data is written at once (nothing is rendered
//! later), so it can be pasted after lcmd is closed. The bytes are handled in
//! [`lcmd_core::windows_clipboard`].

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use clipboard_win::{Clipboard, SysResult, raw};
use lcmd_core::windows_clipboard::{
    DropFilesError, MAX_BYTES, drop_effect, encode_drop_files, explorer_path, is_move,
    parse_drop_files,
};

use crate::i18n::{Fill, gettext};

/// The predefined clipboard format of a file list.
const CF_HDROP: u32 = 15;
const DROP_EFFECT: &str = "Preferred DropEffect";
/// What GTK programs, lcmd among them, read a file list from.
const URI_LIST: &str = "text/uri-list";

/// The clipboard sequence number of the file list lcmd wrote last (0: none,
/// or lcmd has copied something else since).
static OWN: AtomicU32 = AtomicU32::new(0);

/// A file list read from the clipboard.
pub(super) struct Files {
    pub(super) paths: Vec<PathBuf>,
    /// Cut: paste moves the files.
    pub(super) moving: bool,
    /// Says whether the clipboard still holds this list.
    pub(super) sequence: u32,
}

/// Whether the clipboard holds a file list. Does not open the clipboard.
pub(super) fn has_files() -> bool {
    raw::is_format_avail(CF_HDROP)
}

/// Whether the clipboard holds the file list lcmd wrote. Then it is newer than
/// what GDK may still think it has there.
pub(super) fn holds_own_files() -> bool {
    OWN.load(Ordering::Relaxed) == sequence()
}

/// lcmd is about to copy something through GDK, which replaces the file list a
/// moment later.
pub(super) fn forget_own_files() {
    OWN.store(0, Ordering::Relaxed);
}

fn sequence() -> u32 {
    raw::seq_num().map_or(u32::MAX, std::num::NonZeroU32::get)
}

/// Opens the clipboard; another program may hold it for a moment.
fn open(attempts: u32) -> SysResult<Clipboard> {
    let mut left = attempts;
    loop {
        match Clipboard::new() {
            Err(_) if left > 1 => {
                left -= 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

/// Puts `paths` on the clipboard, cut or copied. Waits 100 ms at most for
/// the clipboard, so that it can run on the main thread.
pub(super) fn write(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let wide: Vec<Vec<u16>> = paths
        .iter()
        .map(|path| explorer_path(&path.as_os_str().encode_wide().collect::<Vec<_>>()))
        .collect();
    let mut uris = String::new();
    for path in paths {
        uris.push_str(&gio::prelude::FileExt::uri(&gio::File::for_path(path)));
        uris.push_str("\r\n");
    }
    let failed = |error: clipboard_win::ErrorCode| error.to_string();
    let register = |name| {
        raw::register_format(name)
            .map(std::num::NonZeroU32::get)
            .ok_or_else(|| std::io::Error::last_os_error().to_string())
    };
    let (effect, uri_list) = (register(DROP_EFFECT)?, register(URI_LIST)?);
    let clipboard = open(10).map_err(failed)?;
    raw::empty().map_err(failed)?;
    raw::set_without_clear(CF_HDROP, &encode_drop_files(&wide)).map_err(failed)?;
    raw::set_without_clear(effect, &drop_effect(cut)).map_err(failed)?;
    raw::set_without_clear(uri_list, uris.as_bytes()).map_err(failed)?;
    drop(clipboard);
    OWN.store(sequence(), Ordering::Relaxed);
    Ok(())
}

/// The file list on the clipboard, `None` when there is none. May wait for the
/// program that owns it to hand the data over: not for the main thread. The
/// error is a message for the user.
pub(super) fn read() -> Result<Option<Files>, String> {
    let failed = |error: clipboard_win::ErrorCode| {
        gettext("Could not read the clipboard: {error}").fill(&[("error", &error)])
    };
    let refused = |error: DropFilesError| match error {
        DropFilesError::Path => gettext(
            "Nothing was pasted: the clipboard names a path that is not a file or folder lcmd accepts",
        ),
        DropFilesError::Malformed | DropFilesError::TooLarge => {
            gettext("Nothing was pasted: the file list on the clipboard is damaged or too long")
        }
    };
    let effect = raw::register_format(DROP_EFFECT);
    let _clipboard = open(50).map_err(failed)?;
    if !has_files() {
        return Ok(None);
    }
    if raw::size(CF_HDROP).is_some_and(|size| size.get() > MAX_BYTES) {
        return Err(refused(DropFilesError::TooLarge));
    }
    let mut data = Vec::new();
    raw::get_vec(CF_HDROP, &mut data).map_err(failed)?;
    let paths = parse_drop_files(&data).map_err(refused)?;
    let mut bytes = Vec::new();
    let moving = effect.is_some_and(|effect| {
        let effect = effect.get();
        raw::size(effect).is_some_and(|size| size.get() <= 64)
            && raw::get_vec(effect, &mut bytes).is_ok()
            && is_move(&bytes)
    });
    Ok(Some(Files {
        paths: paths
            .iter()
            .map(|path| PathBuf::from(OsString::from_wide(path)))
            .collect(),
        moving,
        // Read last: data rendered on request counts as a change.
        sequence: sequence(),
    }))
}

/// Empties the clipboard if it still holds what was read as `sequence`, as
/// Explorer does after a cut was pasted. A clipboard that another program
/// keeps open is left as it is.
pub(super) fn empty_if_unchanged(sequence: u32) {
    let Ok(_clipboard) = open(10) else {
        return;
    };
    if self::sequence() == sequence {
        // Nothing to report: the files are moved either way.
        let _ = raw::empty();
    }
}
