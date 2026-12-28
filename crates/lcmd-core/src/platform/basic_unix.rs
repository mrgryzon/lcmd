use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{FreeSpace, Volume};
use crate::{Location, VfsError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountInfo {
    pub root: PathBuf,
    pub mount_point: PathBuf,
    pub filesystem: String,
    pub source: OsString,
}

fn unescape(field: &[u8]) -> io::Result<OsString> {
    let mut result = Vec::with_capacity(field.len());
    let mut index = 0;
    while index < field.len() {
        if field[index] == b'\\' {
            let escape = field.get(index + 1..index + 4);
            let byte = match escape {
                Some(b"040") => b' ',
                Some(b"011") => b'\t',
                Some(b"012") => b'\n',
                Some(b"134") => b'\\',
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        crate::i18n::gettext("invalid mountinfo escape"),
                    ));
                }
            };
            result.push(byte);
            index += 4;
        } else {
            result.push(field[index]);
            index += 1;
        }
    }
    Ok(OsString::from_vec(result))
}

/// Parse Linux mountinfo bytes, preserving non-UTF-8 paths.
pub fn parse_mountinfo(input: &[u8]) -> io::Result<Vec<MountInfo>> {
    input
        .split(|&byte| byte == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
        .map(|(line_number, line)| {
            let parse = || -> io::Result<MountInfo> {
                let fields: Vec<_> = line
                    .split(|&byte| byte == b' ')
                    .filter(|field| !field.is_empty())
                    .collect();
                let separator =
                    fields
                        .iter()
                        .position(|field| *field == b"-")
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "missing separator")
                        })?;
                if separator < 6 || fields.len() != separator + 4 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        crate::i18n::gettext("invalid mountinfo fields"),
                    ));
                }
                for id in &fields[..2] {
                    if id.is_empty() || !id.iter().all(u8::is_ascii_digit) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            crate::i18n::gettext("invalid mount ID"),
                        ));
                    }
                }
                let device = fields[2].split(|&byte| byte == b':').collect::<Vec<_>>();
                if device.len() != 2
                    || device
                        .iter()
                        .any(|part| part.is_empty() || !part.iter().all(u8::is_ascii_digit))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        crate::i18n::gettext("invalid device ID"),
                    ));
                }
                let filesystem = std::str::from_utf8(fields[separator + 1])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
                    .to_owned();
                Ok(MountInfo {
                    root: unescape(fields[3])?.into(),
                    mount_point: unescape(fields[4])?.into(),
                    filesystem,
                    source: unescape(fields[separator + 2])?,
                })
            };
            parse().map_err(|e| {
                io::Error::new(e.kind(), format!("mountinfo line {}: {e}", line_number + 1))
            })
        })
        .collect()
}

/// The mounts of this process.
pub(crate) fn mounts() -> Result<Vec<MountInfo>, VfsError> {
    let path = "/proc/self/mountinfo";
    let data = std::fs::read(path).map_err(|e| VfsError::from_io(&path, e))?;
    parse_mountinfo(&data).map_err(|e| VfsError::from_io(&path, e))
}

pub(super) fn volumes() -> Result<Vec<Volume>, VfsError> {
    Ok(mounts()?
        .into_iter()
        .map(|mount| Volume {
            name: mount.mount_point.display().to_string(),
            location: Location::local(mount.mount_point),
            filesystem: Some(mount.filesystem),
            kind: super::VolumeKind::default(),
            available: true,
        })
        .collect())
}

pub(super) fn free_space(path: &Path) -> io::Result<FreeSpace> {
    let stats = rustix::fs::statvfs(path).map_err(io::Error::from)?;
    Ok(FreeSpace {
        available: stats.f_bavail.saturating_mul(stats.f_frsize),
        total: stats.f_blocks.saturating_mul(stats.f_frsize),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn parses_mountinfo_with_optional_fields_and_escaped_paths() {
        let input = b"36 25 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n37 36 0:42 /a\\040b /media/My\\040Disk rw,nosuid master:1 propagate_from:2 - fuse.foo server\\134share rw\n";
        let mounts = parse_mountinfo(input).unwrap();
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].mount_point, Path::new("/"));
        assert_eq!(mounts[1].root, Path::new("/a b"));
        assert_eq!(mounts[1].mount_point, Path::new("/media/My Disk"));
        assert_eq!(mounts[1].source, OsString::from("server\\share"));
        assert_eq!(mounts[1].filesystem, "fuse.foo");
    }

    #[test]
    fn handles_non_utf8_and_rejects_malformed_lines() {
        let mounts = parse_mountinfo(b"1 0 0:1 / /x\xff\\011\\012 rw - tmpfs tmpfs rw\n").unwrap();
        assert_eq!(mounts[0].mount_point.as_os_str().as_bytes(), b"/x\xff\t\n");
        for line in [
            b"1 0 0:1 / /x rw - tmpfs\n".as_slice(),
            b"1 0 0:1 / /bad\\999 rw - tmpfs tmpfs rw\n",
            b"1 0 x:1 / / rw - tmpfs tmpfs rw\n",
        ] {
            assert_eq!(
                parse_mountinfo(line).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn reads_current_mounts() {
        assert!(
            super::volumes()
                .unwrap()
                .iter()
                .any(|volume| volume.location == Location::local("/"))
        );
    }
}
