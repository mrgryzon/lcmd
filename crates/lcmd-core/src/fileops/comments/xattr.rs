//! Comments in the extended attribute `user.xdg.comment` of local files
//! (Linux; the attribute freedesktop.org names for a file comment).

use std::ffi::OsString;
use std::io;
use std::path::Path;

/// The attribute that holds the comment.
pub const ATTRIBUTE: &str = "user.xdg.comment";

/// The most bytes of a comment read from an attribute.
#[cfg(target_os = "linux")]
const MAX_BYTES: usize = 64 * 1024;

/// Whether this build can keep comments in attributes.
#[must_use]
pub const fn supported() -> bool {
    cfg!(target_os = "linux")
}

/// The comment of the file at `path`; `None` when it has none or its file
/// system keeps no attributes.
///
/// # Errors
///
/// An I/O error other than "no such attribute" or "not supported".
#[cfg(target_os = "linux")]
pub fn read(path: &Path) -> io::Result<Option<String>> {
    use rustix::io::Errno;
    let mut buffer = vec![0_u8; MAX_BYTES];
    match rustix::fs::getxattr(path, ATTRIBUTE, &mut buffer) {
        Ok(length) => {
            buffer.truncate(length);
            let text = String::from_utf8_lossy(&buffer);
            let comment = super::descript::normalize(&text);
            Ok((!comment.is_empty()).then_some(comment))
        }
        Err(Errno::NODATA | Errno::OPNOTSUPP | Errno::NOENT | Errno::PERM | Errno::ACCESS) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// Sets (`Some`, non-empty) or removes the comment of the file at `path`.
///
/// # Errors
///
/// The file system keeps no attributes, the file cannot be changed, or the
/// comment does not fit.
#[cfg(target_os = "linux")]
pub fn write(path: &Path, comment: Option<&str>) -> io::Result<()> {
    use rustix::fs::XattrFlags;
    use rustix::io::Errno;
    let comment = comment.map(super::descript::normalize).unwrap_or_default();
    if comment.is_empty() {
        return match rustix::fs::removexattr(path, ATTRIBUTE) {
            Ok(()) | Err(Errno::NODATA) => Ok(()),
            Err(error) => Err(error.into()),
        };
    }
    rustix::fs::setxattr(path, ATTRIBUTE, comment.as_bytes(), XattrFlags::empty())
        .map_err(io::Error::from)
}

#[cfg(not(target_os = "linux"))]
pub fn read(_path: &Path) -> io::Result<Option<String>> {
    Ok(None)
}

#[cfg(not(target_os = "linux"))]
pub fn write(_path: &Path, _comment: Option<&str>) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// The comments of the entries `names` of the local folder `directory`, read
/// one by one.
#[must_use]
pub fn read_names(directory: &Path, names: &[OsString]) -> super::FolderComments {
    super::FolderComments::from_pairs(names.iter().filter_map(|name| {
        let comment = read(&directory.join(name)).ok().flatten()?;
        Some((name.to_str()?.to_owned(), comment))
    }))
}
