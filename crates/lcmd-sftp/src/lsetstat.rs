//! Changing the attributes of an entry itself. `SSH_FXP_SETSTAT` follows a
//! symbolic link; OpenSSH's `lsetstat@openssh.com` does not.

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, Packet, SftpString, StatusCode};

use lcmd_core::VfsError;

use crate::connection::Conn;
use crate::error::from_sftp;
use crate::uri::SftpUri;

pub(crate) const EXTENSION: &str = "lsetstat@openssh.com";

/// `SSH_FILEXFER_ATTR_PERMISSIONS` and `SSH_FILEXFER_ATTR_ACMODTIME`.
const PERMISSIONS: u32 = 0x4;
const TIMES: u32 = 0x8;

fn word(data: &mut Vec<u8>, value: u32) {
    data.extend_from_slice(&value.to_be_bytes());
}

/// The data of the request: the path, then the attributes as SFTP 3 writes
/// them.
fn request(path: &[u8], mode: Option<u32>, times: Option<(u32, u32)>) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(path.len() + 20);
    word(&mut data, u32::try_from(path.len()).ok()?);
    data.extend_from_slice(path);
    let flags = mode.map_or(0, |_| PERMISSIONS) | times.map_or(0, |_| TIMES);
    word(&mut data, flags);
    if let Some(mode) = mode {
        word(&mut data, mode);
    }
    if let Some((accessed, modified)) = times {
        word(&mut data, accessed);
        word(&mut data, modified);
    }
    Some(data)
}

async fn lsetstat(conn: &Conn, data: Vec<u8>) -> Result<(), SftpError> {
    match conn.sftp.extended(EXTENSION, data).await? {
        Packet::Status(status) if status.status_code == StatusCode::Ok => Ok(()),
        Packet::Status(status) => Err(SftpError::Status(status)),
        _ => Err(SftpError::UnexpectedPacket),
    }
}

/// Sets the mode and the modification time (seconds) of `uri` itself. Without
/// the extension (or where it fails, such as a system that cannot `chmod`
/// without following) a `setstat` is used, but never on a symbolic link: that
/// is [`VfsError::Unsupported`].
pub(crate) async fn set(
    conn: &Conn,
    uri: &SftpUri,
    mode: Option<u32>,
    modified: Option<u32>,
) -> Result<(), VfsError> {
    let location = uri.to_uri();
    let path = SftpString::from(uri.path.clone());
    let found = conn
        .sftp
        .lstat(path.clone())
        .await
        .map_err(|error| from_sftp(&location, error))?
        .attrs;
    let link = found.is_symlink();
    // SFTP sets both times: the access time stays.
    let times = modified.map(|modified| (found.atime.unwrap_or(modified), modified));
    let mode = mode.map(|mode| mode & 0o7777);
    if conn.lsetstat {
        let data = request(&uri.path, mode, times).ok_or(VfsError::Unsupported)?;
        match lsetstat(conn, data).await {
            Ok(()) => return Ok(()),
            Err(SftpError::Status(status))
                if matches!(
                    status.status_code,
                    StatusCode::Failure | StatusCode::OpUnsupported
                ) =>
            {
                if link {
                    return Err(VfsError::Unsupported);
                }
            }
            Err(error) => return Err(from_sftp(&location, error)),
        }
    } else if link {
        return Err(VfsError::Unsupported);
    }
    let attrs = FileAttributes {
        permissions: mode,
        atime: times.map(|(accessed, _)| accessed),
        mtime: times.map(|(_, modified)| modified),
        ..FileAttributes::empty()
    };
    conn.sftp
        .setstat(path, attrs)
        .await
        .map(|_| ())
        .map_err(|error| from_sftp(&location, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_holds_the_path_and_the_given_attributes() {
        assert_eq!(
            request(b"/a", Some(0o640), None).unwrap(),
            [0, 0, 0, 2, b'/', b'a', 0, 0, 0, 4, 0, 0, 1, 0xA0]
        );
        assert_eq!(
            request(b"/a", None, Some((1, 2))).unwrap(),
            [0, 0, 0, 2, b'/', b'a', 0, 0, 0, 8, 0, 0, 0, 1, 0, 0, 0, 2]
        );
    }
}
