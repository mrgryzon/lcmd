//! GNU long-name/long-link and PAX headers for tar archives read with
//! `tar::Entries::raw(true)`.
//!
//! The `tar` crate can apply these headers itself, but it reads each one
//! into memory whatever its declared size, so a crafted archive could make
//! it allocate gigabytes. Here every extension header is limited to
//! [`MAX_HEADER_BYTES`] before anything is read.

use std::cell::Cell;
use std::io::{self, Read};
use std::rc::Rc;

use tar::{Entry, EntryType, Header};

/// The largest GNU long-name/long-link or PAX header accepted.
pub const MAX_HEADER_BYTES: u64 = 64 * 1024;

/// The largest map of a sparse file behind its header that is stepped over
/// (GNU tar has no limit; this is one of some 680,000 pieces).
const MAX_SPARSE_MAP: u64 = 16 * 1024 * 1024;

const BLOCK: usize = 512;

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
#[derive(Clone)]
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

/// Whether blocks with more of the map of a sparse file follow `header`. Its
/// size does not count them, so a reader of raw entries looks for the next
/// member too early: at data of this one ([`WithoutSparseMaps`]).
pub fn has_sparse_blocks(header: &Header) -> bool {
    const IS_EXTENDED: usize = 482;
    header.entry_type().is_gnu_sparse() && header.as_bytes()[IS_EXTENDED] != 0
}

/// A TAR stream without the blocks that go on with the map of a sparse file
/// ([`has_sparse_blocks`]), so that `tar::Entries::raw(true)` finds the members
/// after it. The data of the sparse file is then not to be used, and the
/// stream not to be copied into another archive.
pub struct WithoutSparseMaps<R> {
    inner: R,
    at: At,
    block: [u8; BLOCK],
    left_out: Rc<Cell<u64>>,
}

/// What a [`WithoutSparseMaps`] reads next.
#[derive(Clone, Copy)]
enum At {
    /// A header, of which this much is in `block`.
    Header(usize),
    /// The rest of `block`, from here to there; then the data of the member,
    /// or the [`At::End`].
    Block(usize, usize, Option<u64>),
    /// Data of a member and its padding.
    Data(u64),
    /// What follows the last member.
    End,
}

impl<R: Read> WithoutSparseMaps<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            at: At::Header(0),
            block: [0; BLOCK],
            left_out: Rc::default(),
        }
    }

    /// The bytes left out so far: the data of the member just read starts this
    /// much later in the real stream than `tar` says.
    pub fn left_out(&self) -> Rc<Cell<u64>> {
        self.left_out.clone()
    }

    /// The size of the data after `header`, with its padding, counted as
    /// `tar` counts it. `None` where `tar` stops: at the end of the archive, or
    /// at a size it refuses.
    fn data_size(header: &Header) -> Option<u64> {
        if header.as_bytes().iter().all(|byte| *byte == 0) {
            return None;
        }
        let size = header.entry_size().ok()?;
        size.checked_next_multiple_of(BLOCK as u64)
    }

    fn skip_map(&mut self) -> io::Result<()> {
        const IS_EXTENDED: usize = 504;
        let mut map = [0; BLOCK];
        let mut size = 0;
        loop {
            size += BLOCK as u64;
            if size > MAX_SPARSE_MAP {
                return Err(bad(crate::n_!("archive metadata is too large")));
            }
            self.inner.read_exact(&mut map).map_err(|error| {
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    bad(crate::n_!("truncated archive metadata"))
                } else {
                    error
                }
            })?;
            self.left_out.set(self.left_out.get() + BLOCK as u64);
            if map[IS_EXTENDED] == 0 {
                return Ok(());
            }
        }
    }
}

impl<R: Read> Read for WithoutSparseMaps<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            match self.at {
                At::Header(BLOCK) => {
                    let header = Header::from_byte_slice(&self.block);
                    let size = Self::data_size(header);
                    if size.is_some() && has_sparse_blocks(header) {
                        self.skip_map()?;
                    }
                    self.at = At::Block(0, BLOCK, size);
                }
                At::Header(filled) => {
                    let count = self.inner.read(&mut self.block[filled..])?;
                    self.at = if count == 0 {
                        At::Block(0, filled, None)
                    } else {
                        At::Header(filled + count)
                    };
                }
                At::Block(from, to, size) if from == to => {
                    self.at = size.map_or(At::End, At::Data);
                }
                At::Block(from, to, size) => {
                    let count = buffer.len().min(to - from);
                    buffer[..count].copy_from_slice(&self.block[from..from + count]);
                    self.at = At::Block(from + count, to, size);
                    return Ok(count);
                }
                At::Data(0) => self.at = At::Header(0),
                At::Data(left) => {
                    let wanted = buffer
                        .len()
                        .min(usize::try_from(left).unwrap_or(usize::MAX));
                    let count = self.inner.read(&mut buffer[..wanted])?;
                    self.at = At::Data(left - count as u64);
                    return Ok(count);
                }
                At::End => return self.inner.read(buffer),
            }
        }
    }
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

    /// The headers read since the last member: at the end of an archive the
    /// global ones that nothing follows.
    pub fn into_headers(self) -> Vec<RawHeader> {
        self.headers
    }

    /// Fails if the archive ended right after extension headers.
    pub fn finish(&self) -> io::Result<()> {
        if self.long_name.is_some() || self.long_link.is_some() || self.pax.is_some() {
            return Err(bad(crate::n_!("orphan archive metadata")));
        }
        Ok(())
    }
}

/// The key and value of the first PAX record in `data`, and the length of the
/// whole record.
fn first_record(data: &[u8]) -> Option<(&[u8], &[u8], usize)> {
    let space = data.iter().position(|b| *b == b' ')?;
    let len: usize = std::str::from_utf8(&data[..space]).ok()?.parse().ok()?;
    if len <= space + 2 || len > data.len() || data[len - 1] != b'\n' {
        return None;
    }
    let record = &data[space + 1..len - 1];
    let eq = record.iter().position(|b| *b == b'=')?;
    Some((&record[..eq], &record[eq + 1..], len))
}

/// `key` and `value` as a PAX record.
fn pax_record(key: &str, value: &[u8]) -> Vec<u8> {
    // A space, `=` and a newline, and the digits of the length itself.
    let rest = key.len() + value.len() + 3;
    let mut len = rest + 1;
    while len.to_string().len() + rest != len {
        len = len.to_string().len() + rest;
    }
    [format!("{len} {key}=").as_bytes(), value, b"\n"].concat()
}

/// The two names a member has, which its own header holds only when they are
/// short.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameField {
    Path,
    /// What a link leads to.
    Link,
}

impl NameField {
    fn pax_key(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Link => "linkpath",
        }
    }

    fn gnu_type(self) -> EntryType {
        match self {
            Self::Path => EntryType::GNULongName,
            Self::Link => EntryType::GNULongLink,
        }
    }
}

/// An extension header made here, called `name` as the tools call theirs.
fn made_header(mut header: Header, name: &[u8], kind: EntryType, data: Vec<u8>) -> RawHeader {
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_entry_type(kind);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(data.len() as u64);
    header.set_cksum();
    RawHeader {
        header,
        data,
        global: false,
    }
}

/// The records of the PAX header data `data` but those of `key`.
fn records_without(data: &[u8], key: &str) -> io::Result<Vec<u8>> {
    let mut kept = Vec::with_capacity(data.len());
    let mut rest = data;
    while !rest.is_empty() {
        let (found, _, len) =
            first_record(rest).ok_or_else(|| bad(crate::n_!("invalid PAX metadata")))?;
        if found != key.as_bytes() {
            kept.extend_from_slice(&rest[..len]);
        }
        rest = &rest[len..];
    }
    Ok(kept)
}

/// Gives a member another name (or link target): changes its `header` and the
/// extension `headers` before it, of which everything that does not hold this
/// name stays as it is. A name too long for the header goes into a PAX record
/// in a POSIX archive and into a GNU header in others.
pub fn set_name(
    header: &mut Header,
    headers: &mut Vec<RawHeader>,
    field: NameField,
    value: &[u8],
) -> io::Result<()> {
    let old = header.as_old_mut();
    let stored = match field {
        NameField::Path => &mut old.name,
        NameField::Link => &mut old.linkname,
    };
    let short = value.len().min(stored.len());
    stored.fill(0);
    stored[..short].copy_from_slice(&value[..short]);
    let posix = header.as_ustar().is_some();
    if field == NameField::Path
        && let Some(ustar) = header.as_ustar_mut()
    {
        ustar.prefix.fill(0);
    }
    header.set_cksum();
    let long = short < value.len();
    let mut record = (long && posix).then(|| pax_record(field.pax_key(), value));

    let is_pax = |raw: &RawHeader| raw.header.entry_type().is_pax_local_extensions();
    headers.retain(|raw| raw.header.entry_type() != field.gnu_type());
    for raw in headers.iter_mut().filter(|raw| is_pax(raw)) {
        let mut data = records_without(&raw.data, field.pax_key())?;
        data.extend(record.take().unwrap_or_default());
        if data != raw.data {
            raw.header.set_size(data.len() as u64);
            raw.header.set_cksum();
            raw.data = data;
        }
    }
    headers.retain(|raw| !is_pax(raw) || !raw.data.is_empty());
    if let Some(record) = record {
        headers.push(made_header(
            Header::new_ustar(),
            b"././@PaxHeader",
            EntryType::XHeader,
            record,
        ));
    } else if long && !posix {
        headers.push(made_header(
            Header::new_gnu(),
            b"././@LongLink",
            field.gnu_type(),
            [value, &[0]].concat(),
        ));
    }
    Ok(())
}

fn parse_pax(mut data: &[u8]) -> io::Result<Pax> {
    let invalid = || bad(crate::n_!("invalid PAX metadata"));
    let mut pax = Pax::default();
    while !data.is_empty() {
        let (key, value, len) = first_record(data).ok_or_else(invalid)?;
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
    use proptest::prelude::*;

    fn record(key: &str, value: &str) -> Vec<u8> {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        while format!("{len}{body}").len() != len {
            len += 1;
        }
        format!("{len}{body}").into_bytes()
    }

    /// A member with this much data after a map of `maps` blocks.
    fn member(kind: u8, maps: usize, size: usize) -> [Vec<u8>; 3] {
        let mut header = Header::new_gnu();
        header.set_path("member").unwrap();
        header.set_entry_type(EntryType::new(kind));
        header.set_size(size as u64);
        header.as_gnu_mut().unwrap().set_is_extended(maps > 0);
        header.set_cksum();
        let mut map = vec![b'7'; maps * BLOCK];
        if maps > 0 {
            map[(maps - 1) * BLOCK + 504] = 0;
        }
        let padded = size.next_multiple_of(BLOCK);
        [header.as_bytes().to_vec(), map, vec![b'S'; padded]]
    }

    /// Reads `stream`, this many bytes at a time.
    fn without_maps(stream: &[u8], step: usize) -> (Vec<u8>, io::Result<()>) {
        let mut reader = WithoutSparseMaps::new(stream);
        let mut read = Vec::new();
        let mut buffer = vec![0; step];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => return (read, Ok(())),
                Ok(count) => read.extend(&buffer[..count]),
                Err(error) => return (read, Err(error)),
            }
        }
    }

    proptest! {
        #[test]
        fn only_the_maps_of_sparse_files_are_left_out(
            members in proptest::collection::vec(
                (prop_oneof![Just(b'0'), Just(b'S'), Just(b'L')], 0_usize..4, 0_usize..1500), 0..6),
            tail in proptest::collection::vec(any::<u8>(), 0..700),
            step in 1_usize..1200,
            cut in any::<proptest::sample::Index>(),
        ) {
            let (mut stream, mut expected) = (Vec::new(), Vec::new());
            for (kind, maps, size) in members {
                let maps = if kind == b'S' { maps } else { 0 };
                let [header, map, data] = member(kind, maps, size);
                stream.extend([&header[..], &map, &data].concat());
                expected.extend([header, data].concat());
            }
            // The end of the archive, and anything after it.
            for whole in [&mut stream, &mut expected] {
                whole.extend([0; BLOCK]);
                whole.extend(&tail);
            }
            let (read, result) = without_maps(&stream, step);
            prop_assert!(result.is_ok() && read == expected);
            let (read, _) = without_maps(&stream[..cut.index(stream.len())], step);
            prop_assert!(expected.starts_with(&read));
        }

        #[test]
        fn any_bytes_are_read_to_the_end(
            stream in proptest::collection::vec(any::<u8>(), 0..3000),
            step in 1_usize..1200,
        ) {
            let (read, _) = without_maps(&stream, step);
            prop_assert!(read.len() <= stream.len());
        }
    }

    #[test]
    fn a_map_that_is_cut_or_has_no_end_is_refused() {
        let [header, map, _] = member(b'S', 2, 0);
        let (read, result) = without_maps(&[&header[..], &map[..700]].concat(), 512);
        assert!(read.is_empty() && result.is_err());
        let mut endless = WithoutSparseMaps::new(header.as_slice().chain(io::repeat(1)));
        let left_out = endless.left_out();
        assert!(endless.read(&mut [0; 512]).is_err());
        assert_eq!(left_out.get(), MAX_SPARSE_MAP);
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

    /// The name, link target and headers of the only member of `archive`.
    fn read_back(headers: &[RawHeader], header: &Header) -> Resolved {
        let mut builder = tar::Builder::new(Vec::new());
        for raw in headers {
            builder.append(&raw.header, &raw.data[..]).unwrap();
        }
        builder.append(header, io::empty()).unwrap();
        let bytes = builder.into_inner().unwrap();
        let mut archive = tar::Archive::new(&bytes[..]);
        let mut extensions = Extensions::default();
        for entry in archive.entries().unwrap().raw(true) {
            let mut entry = entry.unwrap();
            if !extensions.absorb(&mut entry).unwrap() {
                return extensions.resolve(&entry).unwrap();
            }
        }
        panic!("no member");
    }

    /// Every name in every kind of header, and back, with other records kept.
    #[test]
    fn a_name_set_in_a_header_is_the_one_read() {
        let short = b"dir/short".to_vec();
        let edge = vec![b'e'; 100];
        let long = [&b"d/"[..], &[b'l'; 250]].concat();
        for new in [Header::new_gnu, Header::new_ustar, Header::new_old] {
            for field in [NameField::Path, NameField::Link] {
                let mut header = new();
                header.set_entry_type(EntryType::Link);
                header.set_path("before").unwrap();
                header.set_link_name("target").unwrap();
                header.set_size(0);
                let other = record("mtime", "1700000000.5");
                let data = [other.clone(), record(field.pax_key(), "older")].concat();
                let made = made_header(Header::new_ustar(), b"x", EntryType::XHeader, data);
                let mut headers = vec![made];
                for value in [&short, &edge, &long, &short, &long, &long] {
                    set_name(&mut header, &mut headers, field, value).unwrap();
                    let resolved = read_back(&headers, &header);
                    let (path, link) = match field {
                        NameField::Path => (&value[..], &b"target"[..]),
                        NameField::Link => (&b"before"[..], &value[..]),
                    };
                    assert_eq!(resolved.path, path, "{field:?}");
                    assert_eq!(resolved.link.as_deref(), Some(link), "{field:?}");
                    assert!(resolved.headers[0].data.starts_with(&other));
                }
                // A header that held nothing but the name goes with it.
                let mut headers = Vec::new();
                set_name(&mut header, &mut headers, field, &long).unwrap();
                assert_eq!(headers.len(), 1);
                set_name(&mut header, &mut headers, field, &short).unwrap();
                assert!(headers.is_empty());
            }
        }
    }

    #[test]
    fn pax_records_count_their_own_length() {
        for len in 0..1200 {
            let value = "v".repeat(len);
            assert_eq!(pax_record("path", value.as_bytes()), record("path", &value));
        }
    }
}
