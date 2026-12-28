//! The headers of a packer plugin as members for lcmd.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use lcmd_plugin::archive::Member;

use crate::native::system::local_time;
use crate::native::wcx::Header;
use crate::text::{Text, dos_time};

const DOS_FOLDER: u32 = 0x10;
const UNIX_KIND: u32 = 0o170_000;
const UNIX_FOLDER: u32 = 0o040_000;

/// Larger sizes are what a plugin writes for "unknown", or nonsense.
const MAX_SIZE: u64 = i64::MAX.cast_unsigned();
/// No format needs more bytes for an empty file.
const MAX_PACKED_EMPTY: u64 = 64;
/// What the user reads about a file whose size cannot be found out.
pub const UNKNOWN_SIZE: &str =
    "The plugin does not say how large this encrypted file is, so it cannot be read.";

/// The size of the file, if the plugin knows it. Some say 0 when they do not, which
/// would look like an empty file.
pub fn size(header: &Header) -> Option<u64> {
    let empty_but_packed =
        header.size == 0 && (MAX_PACKED_EMPTY + 1..=MAX_SIZE).contains(&header.packed);
    (header.size <= MAX_SIZE && !empty_but_packed).then_some(header.size)
}

/// The member with this header, whose id is its place in the archive. `None` for one
/// without a name.
///
/// Names stay as they are, with `/` between folders: lcmd deals with those that would
/// lead out of the archive and those that occur twice, as in any archive. The
/// checksum is left out, as plugins disagree about what it is.
pub fn member(place: u64, header: &Header) -> Option<Member> {
    let attributes = header.attributes.cast_unsigned();
    let kind = attributes & UNIX_KIND;
    // Plugins for Linux give the mode of Unix there. DOS has no attributes that high
    // that say anything here.
    let is_mode = cfg!(unix) && kind != 0;
    let (name, name_base64, ends_as_folder) = name(&header.name)?;
    let folder = ends_as_folder
        || if is_mode {
            kind == UNIX_FOLDER
        } else {
            attributes & DOS_FOLDER != 0
        };
    #[allow(clippy::cast_precision_loss)] // seconds
    let modified = time(header.time).map(|seconds| seconds as f64);
    let common = Member {
        name,
        name_base64,
        modified,
        mode: is_mode.then_some(attributes & 0o7777),
        attributes: (!is_mode).then_some(attributes & 0x27),
        ..Member::default()
    };
    if folder {
        return Some(Member {
            folder: true,
            ..common
        });
    }
    let size = size(header);
    Some(Member {
        id: Some(place.to_string()),
        // Usually replaced by the true size. If not, reading must fail; lcmd would take
        // 0 for an empty file and not ask the plugin.
        size: Some(size.unwrap_or(1)),
        // 0 is what a plugin writes that does not know.
        packed: Some(header.packed).filter(|size| (1..=MAX_SIZE).contains(size)),
        // Without a size it cannot be read, so there is nothing to ask a password for.
        encrypted: Some(header.encrypted && size.is_some()),
        ..common
    })
}

/// The name as Unicode or as Base64, and whether it ends like that of a folder.
fn name(name: &Text) -> Option<(Option<String>, Option<String>, bool)> {
    match name {
        Text::Unicode(name) => {
            let name = name.replace('\\', "/");
            let path = name.trim_end_matches('/');
            (!path.is_empty()).then(|| (Some(path.to_owned()), None, path.len() < name.len()))
        }
        Text::Bytes(bytes) => {
            let mut path: Vec<u8> = bytes
                .iter()
                .map(|byte| if *byte == b'\\' { b'/' } else { *byte })
                .collect();
            while path.last() == Some(&b'/') {
                path.pop();
            }
            let ends_as_folder = path.len() < bytes.len();
            (!path.is_empty()).then(|| (None, Some(BASE64.encode(path)), ends_as_folder))
        }
    }
}

/// Seconds since 1970. Plugins for Linux give those; plugins for Windows give the
/// local time as DOS writes it. 0 is no time.
fn time(time: i32) -> Option<i64> {
    let time = time.cast_unsigned();
    if time == 0 {
        None
    } else if cfg!(windows) {
        let (date, time) = dos_time(time);
        local_time(date, time)
    } else {
        Some(time.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str) -> Header {
        Header {
            name: Text::Unicode(name.into()),
            size: 5,
            packed: 3,
            time: 0,
            attributes: 0x20,
            encrypted: false,
        }
    }

    #[test]
    fn names_get_slashes_and_nothing_else_changes() {
        for (name, expected) in [
            ("a\\b.txt", "a/b.txt"),
            ("..\\..\\x", "../../x"),
            ("C:\\x", "C:/x"),
            ("/abs", "/abs"),
        ] {
            let member = member(7, &header(name)).unwrap();
            assert_eq!(member.name.as_deref(), Some(expected));
            assert_eq!(member.id.as_deref(), Some("7"));
            assert!(!member.folder);
        }
        for name in ["", "/", "\\\\"] {
            assert_eq!(member(1, &header(name)), None);
        }
        let mut raw = header("");
        raw.name = Text::Bytes(b"a\\\xff".to_vec());
        let member = member(1, &raw).unwrap();
        assert_eq!(member.name_base64, Some(BASE64.encode(b"a/\xff")));
        assert_eq!(member.name, None);
    }

    #[test]
    fn folders_are_told_by_attribute_or_name() {
        let mut dos = header("a");
        dos.attributes = 0x10;
        assert!(member(1, &dos).unwrap().folder);
        let named = member(1, &header("a\\")).unwrap();
        assert!(named.folder && named.id.is_none());
        assert_eq!(named.name.as_deref(), Some("a"));
        #[cfg(unix)]
        {
            dos.attributes = 0o040_755;
            let found = member(1, &dos).unwrap();
            assert!(found.folder);
            assert_eq!((found.mode, found.attributes), (Some(0o755), None));
            // A mode has the bit of a DOS folder by chance.
            dos.attributes = 0o100_020;
            assert!(!member(1, &dos).unwrap().folder);
        }
    }

    #[test]
    fn absurd_numbers_become_nothing() {
        let mut odd = header("a");
        odd.size = u64::MAX;
        odd.packed = 1 << 63;
        // Everything but a folder.
        odd.attributes = if cfg!(windows) { !0x10 } else { -1 };
        odd.time = -1;
        let member = member(1, &odd).unwrap();
        assert_eq!((member.size, member.packed), (Some(1), None));
        let mut empty = header("a");
        for (packed, expected) in [(0, Some(0)), (28, Some(0)), (65, None), (1 << 63, Some(0))] {
            (empty.size, empty.packed) = (0, packed);
            assert_eq!(size(&empty), expected);
        }
        assert_eq!(time(0), None);
        #[cfg(windows)]
        assert_eq!(member.modified, None);
    }
}
