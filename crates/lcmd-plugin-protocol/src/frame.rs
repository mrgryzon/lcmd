//! Frames: a header of [`HEADER_LEN`] bytes (payload length, kind, request id;
//! numbers little endian), then the payload. A header is checked before memory
//! for its payload is allocated.

use std::fmt;
use std::io::{self, Read, Write};

/// Length of a frame header.
pub const HEADER_LEN: usize = 9;
/// The longest JSON message.
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// The longest data chunk, and the longest `partial` message.
pub const MAX_DATA: usize = 256 * 1024;

/// What a frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// A JSON [`crate::Message`].
    Message,
    /// A chunk of a data stream.
    Data,
    /// The end of a data stream.
    End,
}

impl FrameKind {
    fn code(self) -> u8 {
        match self {
            Self::Message => 1,
            Self::Data => 2,
            Self::End => 3,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Message),
            2 => Some(Self::Data),
            3 => Some(Self::End),
            _ => None,
        }
    }

    /// Whether a payload of `length` bytes is allowed.
    fn allows(self, length: usize) -> bool {
        match self {
            Self::Message => (1..=MAX_MESSAGE).contains(&length),
            Self::Data => (1..=MAX_DATA).contains(&length),
            Self::End => length == 0,
        }
    }
}

/// One frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub id: u32,
    pub payload: Vec<u8>,
}

/// Why no frame could be read or made.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    /// The stream ended inside a frame.
    Truncated,
    /// The bytes are no frame header: an unknown kind, or a length the kind
    /// does not allow. Holds the bytes, which often are text a program printed
    /// by mistake.
    BadHeader([u8; HEADER_LEN]),
    /// A frame to send is longer than its kind allows (or an empty data frame).
    BadLength(usize),
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Truncated => formatter.write_str("the stream ended inside a frame"),
            Self::BadHeader(header) => write!(
                formatter,
                "not a frame header: \"{}\" (was something printed to standard output?)",
                header.escape_ascii()
            ),
            Self::BadLength(length) => {
                write!(formatter, "a frame of {length} bytes is not allowed")
            }
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The header of a frame, checked.
pub fn header(kind: FrameKind, id: u32, length: usize) -> Result<[u8; HEADER_LEN], FrameError> {
    let size = u32::try_from(length)
        .ok()
        .filter(|_| kind.allows(length))
        .ok_or(FrameError::BadLength(length))?;
    let mut header = [0; HEADER_LEN];
    header[..4].copy_from_slice(&size.to_le_bytes());
    header[4] = kind.code();
    header[5..].copy_from_slice(&id.to_le_bytes());
    Ok(header)
}

/// Kind, request id and payload length of a header.
pub fn parse_header(header: [u8; HEADER_LEN]) -> Result<(FrameKind, u32, usize), FrameError> {
    let number = |at: usize| {
        u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    let length = usize::try_from(number(0)).unwrap_or(usize::MAX);
    match FrameKind::from_code(header[4]) {
        Some(kind) if kind.allows(length) => Ok((kind, number(5), length)),
        _ => Err(FrameError::BadHeader(header)),
    }
}

/// Fills `buffer`; the number of bytes read is smaller only at the end of the
/// stream.
fn read_full(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Reads the next frame; `None` when the stream ended before it.
pub fn read_frame(reader: &mut impl Read) -> Result<Option<Frame>, FrameError> {
    let mut bytes = [0; HEADER_LEN];
    match read_full(reader, &mut bytes)? {
        0 => return Ok(None),
        HEADER_LEN => {}
        _ => return Err(FrameError::Truncated),
    }
    let (kind, id, length) = parse_header(bytes)?;
    let mut payload = vec![0; length];
    if read_full(reader, &mut payload)? != length {
        return Err(FrameError::Truncated);
    }
    Ok(Some(Frame { kind, id, payload }))
}

/// Writes a frame and flushes `writer`.
pub fn write_frame(
    writer: &mut impl Write,
    kind: FrameKind,
    id: u32,
    payload: &[u8],
) -> Result<(), FrameError> {
    writer.write_all(&header(kind, id, payload.len())?)?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_have_the_documented_layout() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, FrameKind::Data, 0x0102_0304, b"abc").unwrap();
        assert_eq!(bytes, [3, 0, 0, 0, 2, 4, 3, 2, 1, b'a', b'b', b'c']);
        let mut reader = bytes.as_slice();
        assert_eq!(
            read_frame(&mut reader).unwrap(),
            Some(Frame {
                kind: FrameKind::Data,
                id: 0x0102_0304,
                payload: b"abc".to_vec()
            })
        );
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn limits_hold_when_reading_and_writing() {
        for (kind, code, max) in [
            (FrameKind::Message, 1, MAX_MESSAGE),
            (FrameKind::Data, 2, MAX_DATA),
            (FrameKind::End, 3, 0),
        ] {
            assert!(header(kind, 1, max).is_ok());
            assert!(matches!(
                header(kind, 1, max + 1),
                Err(FrameError::BadLength(_))
            ));
            let mut bytes = u32::try_from(max + 1).unwrap().to_le_bytes().to_vec();
            bytes.extend([code, 1, 0, 0, 0]);
            // The payload is missing: the length is refused before it is read.
            assert!(matches!(
                read_frame(&mut bytes.as_slice()),
                Err(FrameError::BadHeader(_))
            ));
        }
        assert!(header(FrameKind::Data, 1, 0).is_err());
        assert!(header(FrameKind::Message, 1, 0).is_err());
    }

    #[test]
    fn a_cut_frame_and_printed_text_are_named() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, FrameKind::Message, 7, b"{}").unwrap();
        for length in 1..bytes.len() {
            assert!(matches!(
                read_frame(&mut &bytes[..length]),
                Err(FrameError::Truncated)
            ));
        }
        let error = read_frame(&mut b"Loading plugin\n".as_slice()).unwrap_err();
        assert!(error.to_string().contains("Loading p"), "{error}");
    }
}
