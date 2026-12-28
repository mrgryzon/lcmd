use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    Local(PathBuf),
    Archive {
        container: Box<Location>,
        inner: ArchivePath,
    },
    Remote {
        uri: String,
    },
    Virtual {
        id: VirtualId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArchivePath(pub PathBuf);

pub type VirtualId = String;

impl Location {
    pub fn local(path: impl Into<PathBuf>) -> Self {
        Self::Local(path.into())
    }
}

impl fmt::Display for Location {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(path) => path.display().fmt(formatter),
            Self::Archive { container, inner } => {
                write!(formatter, "{container}!{}", inner.0.display())
            }
            Self::Remote { uri } => formatter.write_str(uri),
            Self::Virtual { id } => write!(formatter, "virtual://{id}"),
        }
    }
}

/// Decodes the `%XX` escapes of a URI segment (invalid escapes stay as they are, invalid UTF-8 is replaced).
pub fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |byte: u8| char::from(byte).to_digit(16);
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(hex),
                bytes.get(index + 2).copied().and_then(hex),
            )
            && let Ok(byte) = u8::try_from(high * 16 + low)
        {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The last name of `location` (a file, archive member, URI or virtual id).
pub fn location_name(location: &Location) -> Option<OsString> {
    match location {
        Location::Local(path) => path.file_name().map(OsString::from),
        Location::Archive { inner, .. } => inner.0.file_name().map(OsString::from),
        Location::Remote { uri } => uri
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .map(OsString::from),
        Location::Virtual { id } => Some(OsString::from(id)),
    }
}
