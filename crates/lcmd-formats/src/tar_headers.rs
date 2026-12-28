//! GNU long-name/long-link and PAX headers for tar archives read with
//! `tar::Entries::raw(true)`.
//!
//! The `tar` crate can apply these headers itself, but it reads each one
//! into memory whatever its declared size, so a crafted archive could make
//! it allocate gigabytes. Here every extension header is limited to
//! [`MAX_HEADER_BYTES`] before anything is read.

use std::io::{self, Read};

use tar::{Entry, EntryType, Header};

/// The largest GNU long-name/long-link or PAX header accepted.
pub const MAX_HEADER_BYTES: u64 = 64 * 1024;

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

/// The values a PAX header can override that matter here.
#[derive(Debug, Default)]
struct Pax {
    path: Option<Vec<u8>>,
    link: Option<Vec<u8>>,
    size: Option<u64>,
}

/// An extension header as it was read, so that an archive rewrite can copy
/// it along with its member (or drop both).
pub struct RawHeader {
    pub header: Header,
    pub data: Vec<u8>,
    /// A PAX global header: it belongs to the archive, not to the next member.
    pub global: bool,
}

/// A real member's name and link target after its extension headers.
pub struct Resolved {
    pub path: Vec<u8>,
    pub link: Option<Vec<u8>>,
    /// The extension headers that came before this member, in order.
    pub headers: Vec<RawHeader>,
}

/// Collects the extension headers that precede each member.
#[derive(Default)]
pub struct Extensions {
    long_name: Option<Vec<u8>>,
    long_link: Option<Vec<u8>>,
    pax: Option<Pax>,
    headers: Vec<RawHeader>,
}

fn is_extension(kind: EntryType) -> bool {
    kind.is_gnu_longname()
        || kind.is_gnu_longlink()
        || kind.is_pax_local_extensions()
        || kind.is_pax_global_extensions()
}

/// Whether an entry is a GNU long-name/long-link or PAX header rather than a
/// member.
pub fn is_extension_header(header: &Header) -> bool {
    is_extension(header.entry_type())
}

fn trim_nul(mut bytes: Vec<u8>) -> Vec<u8> {
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    bytes
}

impl Extensions {
    /// Reads `entry` if it is an extension header and returns `true`; returns
    /// `false` for a member, which must then be passed to [`Self::resolve`].
    pub fn absorb<R: Read>(&mut self, entry: &mut Entry<'_, R>) -> io::Result<bool> {
        let kind = entry.header().entry_type();
        if !is_extension(kind) {
            return Ok(false);
        }
        let size = entry.header().size()?;
        if size > MAX_HEADER_BYTES {
            return Err(bad(crate::n_!("archive metadata is too large")));
        }
        let mut data = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        Read::take(&mut *entry, size).read_to_end(&mut data)?;
        if data.len() as u64 != size {
            return Err(bad(crate::n_!("truncated archive metadata")));
        }
        if kind.is_gnu_longname() {
            if self.long_name.replace(trim_nul(data.clone())).is_some() {
                return Err(bad(crate::n_!("duplicate long name")));
            }
        } else if kind.is_gnu_longlink() {
            if self.long_link.replace(trim_nul(data.clone())).is_some() {
                return Err(bad(crate::n_!("duplicate long link name")));
            }
        } else if kind.is_pax_local_extensions() {
            if self.pax.replace(parse_pax(&data)?).is_some() {
                return Err(bad(crate::n_!("duplicate PAX metadata")));
            }
        } else {
            // A global header: only checked, its defaults are not applied
            // (as with the `tar` crate). It must not hide sparse files.
            parse_pax(&data)?;
        }
        self.headers.push(RawHeader {
            header: entry.header().clone(),
            data,
            global: kind.is_pax_global_extensions(),
        });
        Ok(true)
    }

    /// The name and link target of a member, from the extension headers
    /// before it (PAX first, then GNU) or from its own header.
    pub fn resolve<R: Read>(&mut self, entry: &Entry<'_, R>) -> io::Result<Resolved> {
        let pax = self.pax.take().unwrap_or_default();
        let long_name = self.long_name.take();
        let long_link = self.long_link.take();
        let headers = std::mem::take(&mut self.headers);
        let header = entry.header();
        if pax
            .size
            .is_some_and(|size| Some(size) != header.size().ok())
        {
            return Err(bad(crate::n_!("conflicting PAX size")));
        }
        let path = match pax.path.or(long_name) {
            Some(path) => path,
            None => header.path_bytes().into_owned(),
        };
        let kind = header.entry_type();
        let link = pax
            .link
            .or(long_link)
            .or_else(|| header.link_name_bytes().map(std::borrow::Cow::into_owned));
        if link.is_some() && !kind.is_symlink() && !kind.is_hard_link() {
            return Err(bad(crate::n_!(
                "link name on an archive member that is not a link"
            )));
        }
        Ok(Resolved {
            path,
            link,
            headers,
        })
    }

    /// Fails if the archive ended right after extension headers.
    pub fn finish(&self) -> io::Result<()> {
        if self.long_name.is_some() || self.long_link.is_some() || self.pax.is_some() {
            return Err(bad(crate::n_!("orphan archive metadata")));
        }
        Ok(())
    }
}

fn parse_pax(mut data: &[u8]) -> io::Result<Pax> {
    let invalid = || bad(crate::n_!("invalid PAX metadata"));
    let mut pax = Pax::default();
    while !data.is_empty() {
        let space = data.iter().position(|b| *b == b' ').ok_or_else(invalid)?;
        let len: usize = std::str::from_utf8(&data[..space])
            .map_err(|_| invalid())?
            .parse()
            .map_err(|_| invalid())?;
        if len <= space + 2 || len > data.len() || data[len - 1] != b'\n' {
            return Err(invalid());
        }
        let record = &data[space + 1..len - 1];
        let eq = record.iter().position(|b| *b == b'=').ok_or_else(invalid)?;
        let (key, value) = (&record[..eq], &record[eq + 1..]);
        match key {
            b"path" => {
                if pax.path.replace(value.to_vec()).is_some() {
                    return Err(invalid());
                }
            }
            b"linkpath" => {
                if pax.link.replace(value.to_vec()).is_some() {
                    return Err(invalid());
                }
            }
            b"size" => {
                let size = std::str::from_utf8(value)
                    .map_err(|_| invalid())?
                    .parse()
                    .map_err(|_| invalid())?;
                if pax.size.replace(size).is_some() {
                    return Err(invalid());
                }
            }
            _ if key.starts_with(b"GNU.sparse.") => return Err(invalid()),
            _ => {}
        }
        data = &data[len..];
    }
    Ok(pax)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(key: &str, value: &str) -> Vec<u8> {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        while format!("{len}{body}").len() != len {
            len += 1;
        }
        format!("{len}{body}").into_bytes()
    }

    #[test]
    fn pax_records_parse_and_reject_malformed_input() {
        let data = [
            record("path", "a/b"),
            record("linkpath", "../x"),
            record("size", "5"),
            record("mtime", "1700000000.5"),
        ]
        .concat();
        let pax = parse_pax(&data).unwrap();
        assert_eq!(pax.path.as_deref(), Some(&b"a/b"[..]));
        assert_eq!(pax.link.as_deref(), Some(&b"../x"[..]));
        assert_eq!(pax.size, Some(5));
        let mut short = record("path", "a/b");
        short[1] -= 1;
        assert!(parse_pax(&short).is_err());
        assert!(parse_pax(&[record("path", "a"), record("path", "b")].concat()).is_err());
        assert!(parse_pax(&record("GNU.sparse.size", "10")).is_err());
        assert!(parse_pax(b"x path=a\n").is_err());
    }
}
