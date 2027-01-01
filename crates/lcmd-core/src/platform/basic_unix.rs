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

/// A field of the mount tables with its escapes decoded: `\` and three octal
/// digits up to `\377` are that byte. Which bytes the kernel writes so depends
/// on its version; a backslash that starts no such escape stays as it is.
pub(crate) fn unescape(field: &[u8]) -> OsString {
    let mut result = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        if let (b'\\', [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', tail @ ..]) =
            (byte, after)
        {
            result.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            rest = tail;
        } else {
            result.push(byte);
            rest = after;
        }
    }
    OsString::from_vec(result)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// One line of mountinfo. One space ends a field, so an empty mount source
/// (`mount -t tmpfs "" /mnt`) leaves two of them next to each other.
fn parse_line(line: &[u8]) -> io::Result<MountInfo> {
    let fields: Vec<_> = line.split(|&byte| byte == b' ').collect();
    let separator = fields
        .iter()
        .position(|field| *field == b"-")
        .ok_or_else(|| invalid("missing separator".to_owned()))?;
    if separator < 6
        || fields.len() != separator + 4
        || [fields[3], fields[4], fields[separator + 1]]
            .iter()
            .any(|field| field.is_empty())
    {
        return Err(invalid(crate::i18n::gettext("invalid mountinfo fields")));
    }
    for id in &fields[..2] {
        if id.is_empty() || !id.iter().all(u8::is_ascii_digit) {
            return Err(invalid(crate::i18n::gettext("invalid mount ID")));
        }
    }
    let device = fields[2].split(|&byte| byte == b':').collect::<Vec<_>>();
    if device.len() != 2
        || device
            .iter()
            .any(|part| part.is_empty() || !part.iter().all(u8::is_ascii_digit))
    {
        return Err(invalid(crate::i18n::gettext("invalid device ID")));
    }
    Ok(MountInfo {
        root: unescape(fields[3]).into(),
        mount_point: unescape(fields[4]).into(),
        // A FUSE file system chooses its subtype: it need not be UTF-8.
        filesystem: String::from_utf8_lossy(fields[separator + 1]).into_owned(),
        source: unescape(fields[separator + 2]),
    })
}

fn parse_lines(input: &[u8]) -> impl Iterator<Item = io::Result<MountInfo>> {
    input
        .split(|&byte| byte == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
        .map(|(number, line)| {
            parse_line(line).map_err(|e| {
                io::Error::new(e.kind(), format!("mountinfo line {}: {e}", number + 1))
            })
        })
}

/// Parse Linux mountinfo bytes, preserving non-UTF-8 paths. A line that cannot
/// be read is left out, so that it does not hide the other mounts.
#[must_use]
pub fn parse_mountinfo(input: &[u8]) -> Vec<MountInfo> {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    parse_lines(input)
        .filter_map(|mount| {
            mount
                .inspect_err(|error| {
                    // Once: the table is read again and again.
                    LOGGED.call_once(|| eprintln!("lcmd: a mount is left out: {error}"));
                })
                .ok()
        })
        .collect()
}

fn read_table() -> Result<Vec<u8>, VfsError> {
    let path = "/proc/self/mountinfo";
    std::fs::read(path).map_err(|e| VfsError::from_io(&path, e))
}

/// The mounts of this process.
pub(crate) fn mounts() -> Result<Vec<MountInfo>, VfsError> {
    Ok(parse_mountinfo(&read_table()?))
}

/// [`mounts`] for the trash, which must know of every mount: a folder with an
/// unnoticed mount inside would be moved to the trash together with it. A line
/// that cannot be read is an error.
pub(crate) fn every_mount() -> Result<Vec<MountInfo>, VfsError> {
    parse_lines(&read_table()?)
        .collect::<io::Result<_>>()
        .map_err(|e| VfsError::from_io(&"/proc/self/mountinfo", e))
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
        let mounts = parse_mountinfo(input);
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].mount_point, Path::new("/"));
        assert_eq!(mounts[1].root, Path::new("/a b"));
        assert_eq!(mounts[1].mount_point, Path::new("/media/My Disk"));
        assert_eq!(mounts[1].source, OsString::from("server\\share"));
        assert_eq!(mounts[1].filesystem, "fuse.foo");
    }

    #[test]
    fn handles_non_utf8_and_leaves_out_malformed_lines() {
        let mounts = parse_mountinfo(b"1 0 0:1 / /x\xff\\011\\012 rw - tmpfs tmpfs rw\n");
        assert_eq!(mounts[0].mount_point.as_os_str().as_bytes(), b"/x\xff\t\n");
        for line in [
            b"1 0 0:1 / /x rw - tmpfs\n".as_slice(),
            b"1 0 0:1 /  rw - tmpfs tmpfs rw\n",
            b"1 0 x:1 / / rw - tmpfs tmpfs rw\n",
        ] {
            assert_eq!(parse_mountinfo(line), []);
            let mut table = b"1 0 0:1 / /a rw - tmpfs tmpfs rw\n".to_vec();
            table.extend_from_slice(line);
            table.extend_from_slice(b"3 0 0:3 / /c rw - tmpfs tmpfs rw\n");
            let points: Vec<_> = parse_mountinfo(&table)
                .into_iter()
                .map(|mount| mount.mount_point)
                .collect();
            assert_eq!(points, [Path::new("/a"), Path::new("/c")]);
            // The trash must hear of it.
            let error = parse_lines(&table)
                .collect::<io::Result<Vec<_>>>()
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains("line 2"), "{error}");
        }
    }

    #[test]
    fn decodes_every_octal_escape() {
        // Newer kernels write `#` as `\043`.
        let mounts = parse_mountinfo(
            b"1 0 0:1 / /mnt/a\\043b rw - cifs //host/share\\043\\0401 rw\n\
              2 0 0:2 / /mnt/plain rw - tmpfs tmpfs rw\n",
        );
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].mount_point, Path::new("/mnt/a#b"));
        assert_eq!(mounts[0].source, OsString::from("//host/share# 1"));
        for (field, expected) in [
            (r"\001\101\134\377", b"\x01A\\\xff".as_slice()),
            (r"\134043", br"\043"),
            (r"\400\999\04", br"\400\999\04"),
            (r"\+12\", br"\+12\"),
        ] {
            assert_eq!(unescape(field.as_bytes()).as_bytes(), expected, "{field}");
        }
    }

    #[test]
    fn an_empty_source_and_a_foreign_subtype_are_read() {
        let mounts = parse_mountinfo(b"1 0 0:1 / /mnt/x rw - fuse.\xff  rw\n");
        assert_eq!(mounts[0].source, OsString::new());
        assert_eq!(mounts[0].filesystem, "fuse.\u{fffd}");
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
