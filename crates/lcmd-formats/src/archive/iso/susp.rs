//! System Use Sharing Protocol (SUSP) entries of a directory record and the Rock
//! Ridge (RRIP) entries among them: `NM` names, `PX` modes and owners, `SL`
//! symbolic links, `TF` times, `CL`/`RE` relocation, `ZF` compression, and `CE`
//! continuation areas, which are followed with the limits of [`super::Image`].
use std::collections::HashSet;
use std::io::{Read, Seek};
use std::time::SystemTime;

use super::{
    IsoError, MAX_CONTINUATIONS, MAX_NAME_BYTES, SECTOR, invalid, long_time, record_time, u32_le,
};

const NAME_CONTINUE: u8 = 0x01;
const NAME_CURRENT: u8 = 0x02;
const NAME_PARENT: u8 = 0x04;

const COMPONENT_CONTINUE: u8 = 0x01;
const COMPONENT_CURRENT: u8 = 0x02;
const COMPONENT_PARENT: u8 = 0x04;
const COMPONENT_ROOT: u8 = 0x08;
const COMPONENT_VOLUME_ROOT: u8 = 0x10;
const COMPONENT_HOST: u8 = 0x20;

const TIME_MODIFY: u8 = 0x02;
const TIME_LONG_FORM: u8 = 0x80;

/// Longest symbolic link target accepted, in bytes.
const MAX_TARGET_BYTES: usize = 4096;

/// What the System Use area of one directory record says.
#[derive(Debug, Default)]
pub(super) struct SystemUse {
    /// The record has Rock Ridge entries, or an `ER` announcing Rock Ridge.
    pub(super) rock_ridge: bool,
    /// The `NM` name, its pieces joined.
    pub(super) name: Option<Vec<u8>>,
    pub(super) mode: Option<u32>,
    pub(super) uid: Option<u32>,
    pub(super) gid: Option<u32>,
    pub(super) modified: Option<SystemTime>,
    pub(super) symlink: Option<String>,
    /// `RE`: a relocated directory, shown where its `CL` placeholder is.
    pub(super) relocated: bool,
    /// `CL`: the sector of the relocated directory this placeholder stands for.
    pub(super) child_link: Option<u64>,
    /// `ZF`: zisofs-compressed data.
    pub(super) zisofs: bool,
}

/// A symbolic link target being assembled from `SL` component records.
#[derive(Default)]
struct Target {
    absolute: bool,
    parts: Vec<String>,
    /// A component continued in the next component record.
    open: Option<Vec<u8>>,
    bytes: usize,
}

impl Target {
    fn add(&mut self, flags: u8, content: &[u8]) -> Result<(), IsoError> {
        self.bytes += content.len() + 1;
        if self.bytes > MAX_TARGET_BYTES {
            return Err(invalid(crate::n_!(
                "symbolic link target in disc image is too long"
            )));
        }
        if flags & (COMPONENT_ROOT | COMPONENT_VOLUME_ROOT | COMPONENT_HOST) != 0 {
            // A link to the root of this or another file system: absolute.
            self.absolute = true;
            return Ok(());
        }
        let piece: &[u8] = if flags & COMPONENT_CURRENT != 0 {
            b"."
        } else if flags & COMPONENT_PARENT != 0 {
            b".."
        } else {
            content
        };
        let open = self.open.get_or_insert_with(Vec::new);
        open.extend_from_slice(piece);
        if flags & COMPONENT_CONTINUE == 0
            && let Some(done) = self.open.take()
        {
            self.parts.push(String::from_utf8_lossy(&done).into_owned());
        }
        Ok(())
    }

    fn finish(mut self) -> Result<String, IsoError> {
        if let Some(done) = self.open.take() {
            self.parts.push(String::from_utf8_lossy(&done).into_owned());
        }
        let mut target = if self.absolute {
            String::from("/")
        } else {
            String::new()
        };
        target.push_str(&self.parts.join("/"));
        if target.is_empty() || target.contains('\0') {
            return Err(invalid(crate::n_!("malformed symbolic link in disc image")));
        }
        Ok(target)
    }
}

impl SystemUse {
    /// Parses a System Use area (without the record's `LEN_SKP` prefix; continuation
    /// areas have none) and the continuation areas it points to.
    pub(super) fn parse<R: Read + Seek + ?Sized>(
        image: &mut super::Image<'_, R>,
        area: &[u8],
    ) -> Result<Self, IsoError> {
        let mut result = Self::default();
        let mut name: Option<Vec<u8>> = None;
        let mut name_open = false;
        let mut target: Option<Target> = None;
        let mut seen = HashSet::new();
        let mut current = area.to_vec();
        let mut continuations = 0;
        loop {
            let next = result.entries(&current, &mut name, &mut name_open, &mut target)?;
            let Some((sector, offset, length)) = next else {
                break;
            };
            continuations += 1;
            if continuations > MAX_CONTINUATIONS {
                return Err(invalid(crate::n_!(
                    "too many Rock Ridge continuation areas"
                )));
            }
            let start = sector
                .checked_mul(SECTOR)
                .and_then(|start| start.checked_add(offset))
                .ok_or(invalid(crate::n_!(
                    "Rock Ridge continuation lies outside the image"
                )))?;
            if length > SECTOR || !image.contains(start, length) {
                return Err(invalid(crate::n_!(
                    "Rock Ridge continuation lies outside the image"
                )));
            }
            if !seen.insert(start) {
                return Err(invalid(crate::n_!("Rock Ridge continuation loop")));
            }
            image.continuation_budget =
                image
                    .continuation_budget
                    .checked_sub(length)
                    .ok_or(invalid(crate::n_!(
                        "Rock Ridge continuations exceed the image size"
                    )))?;
            image.check_cancelled()?;
            let length =
                usize::try_from(length).map_err(|_| invalid(crate::n_!("disc image too large")))?;
            current = vec![0; length];
            image.read_at(start, &mut current)?;
        }
        result.name = name;
        if let Some(target) = target {
            result.symlink = Some(target.finish()?);
        }
        Ok(result)
    }

    /// Handles the entries of one area; returns the continuation area (`CE`:
    /// sector, offset, length) to read next, if any.
    fn entries(
        &mut self,
        area: &[u8],
        name: &mut Option<Vec<u8>>,
        name_open: &mut bool,
        target: &mut Option<Target>,
    ) -> Result<Option<(u64, u64, u64)>, IsoError> {
        let mut continuation = None;
        let mut position = 0;
        while position + 4 <= area.len() {
            let signature = [area[position], area[position + 1]];
            if signature[0] == 0 {
                // Zero padding after the last entry.
                break;
            }
            let len = usize::from(area[position + 2]);
            if len < 4 || position + len > area.len() {
                return Err(invalid(crate::n_!(
                    "malformed Rock Ridge entry in disc image"
                )));
            }
            let entry = &area[position..position + len];
            position += len;
            match &signature {
                b"ST" => break,
                b"CE" if len >= 28 => {
                    continuation = Some((
                        u64::from(u32_le(entry, 4)),
                        u64::from(u32_le(entry, 12)),
                        u64::from(u32_le(entry, 20)),
                    ));
                }
                b"ER" if len >= 8 => {
                    let id_len = usize::from(entry[4]);
                    let id = entry.get(8..8 + id_len).unwrap_or(&[]);
                    if matches!(id, b"RRIP_1991A" | b"IEEE_P1282" | b"IEEE_1282") {
                        self.rock_ridge = true;
                    }
                }
                b"RR" => self.rock_ridge = true,
                b"PX" if len >= 36 => {
                    self.rock_ridge = true;
                    self.mode = Some(u32_le(entry, 4));
                    self.uid = Some(u32_le(entry, 20));
                    self.gid = Some(u32_le(entry, 28));
                }
                b"NM" if len >= 5 => {
                    self.rock_ridge = true;
                    let flags = entry[4];
                    let piece: &[u8] = if flags & NAME_CURRENT != 0 {
                        b"."
                    } else if flags & NAME_PARENT != 0 {
                        b".."
                    } else {
                        &entry[5..]
                    };
                    let joined = match name.take() {
                        Some(mut previous) if *name_open => {
                            previous.extend_from_slice(piece);
                            previous
                        }
                        // A new name replaces a finished one.
                        _ => piece.to_vec(),
                    };
                    if joined.len() > MAX_NAME_BYTES {
                        return Err(invalid(crate::n_!(
                            "Rock Ridge name in disc image is too long"
                        )));
                    }
                    *name = Some(joined);
                    *name_open = flags & NAME_CONTINUE != 0;
                }
                b"SL" if len >= 5 => {
                    self.rock_ridge = true;
                    let link = target.get_or_insert_with(Target::default);
                    let mut at = 5;
                    while at < len {
                        if at + 2 > len {
                            return Err(invalid(crate::n_!(
                                "malformed symbolic link in disc image"
                            )));
                        }
                        let flags = entry[at];
                        let size = usize::from(entry[at + 1]);
                        let content = entry
                            .get(at + 2..at + 2 + size)
                            .ok_or(invalid(crate::n_!("malformed symbolic link in disc image")))?;
                        link.add(flags, content)?;
                        at += 2 + size;
                    }
                }
                b"TF" if len >= 5 => {
                    self.rock_ridge = true;
                    let flags = entry[4];
                    let size = if flags & TIME_LONG_FORM != 0 { 17 } else { 7 };
                    let mut at = 5;
                    for bit in 0..7 {
                        let flag = 1 << bit;
                        if flags & flag == 0 {
                            continue;
                        }
                        let Some(stamp) = entry.get(at..at + size) else {
                            break;
                        };
                        if flag == TIME_MODIFY {
                            self.modified = if size == 17 {
                                long_time(stamp)
                            } else {
                                let mut short = [0; 7];
                                short.copy_from_slice(stamp);
                                record_time(short)
                            };
                        }
                        at += size;
                    }
                }
                b"CL" if len >= 12 => {
                    self.rock_ridge = true;
                    self.child_link = Some(u64::from(u32_le(entry, 4)));
                }
                b"RE" => {
                    self.rock_ridge = true;
                    self.relocated = true;
                }
                b"ZF" => self.zisofs = true,
                _ => {}
            }
        }
        Ok(continuation)
    }
}
