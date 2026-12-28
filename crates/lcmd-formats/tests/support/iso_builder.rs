//! A minimal ISO 9660 image writer for tests: a primary volume with optional Rock
//! Ridge (`SP`/`ER`, `PX`, `NM`, `SL`, `TF`, optionally in `CE` continuation
//! areas), an optional Joliet tree, multi-extent files and a system area (to
//! simulate hybrid images). It records where it put every directory record, so
//! tests can corrupt specific fields. Path tables are not written (readers walk
//! the directory records).
//!
//! Only std is used: the file is included by the core unit tests, the core
//! integration tests and the app's GUI tests.
#![allow(dead_code, clippy::pedantic)]

use std::collections::BTreeMap;

pub const SECTOR: usize = 2048;
/// 2024-01-02 03:04:05 UTC, the default modification time.
pub const DEFAULT_MTIME: i64 = 1_704_164_645;

#[derive(Clone, Debug)]
pub enum Kind {
    Dir,
    File(Vec<u8>),
    Symlink(String),
}

#[derive(Clone, Debug)]
struct Node {
    kind: Kind,
    mode: Option<u32>,
    uid: u32,
    gid: u32,
    mtime: i64,
    /// Plain ISO 9660 identifier (without `;1`), derived from the name unless set.
    iso_name: Option<String>,
}

/// Where a directory record of the primary tree was written.
#[derive(Clone, Copy, Debug)]
pub struct RecordAt {
    /// Byte offset of the record in the image.
    pub offset: usize,
    /// Byte offset of the System Use area of the record.
    pub system_use: usize,
    /// Byte offset of the continuation area holding the rest of its entries.
    pub continuation: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct Built {
    pub bytes: Vec<u8>,
    /// Records of the primary tree by path (`""` is the root's `.` record).
    pub records: BTreeMap<String, RecordAt>,
    /// Directory extents of the primary tree by path: (byte offset, length).
    pub directories: BTreeMap<String, (usize, usize)>,
    /// The sector number of the first extent of each file's data by path.
    pub data: BTreeMap<String, usize>,
}

impl Built {
    /// The sector number of the directory `path` in the primary tree.
    pub fn directory_sector(&self, path: &str) -> u32 {
        (self.directories[path].0 / SECTOR) as u32
    }

    /// Overwrites both-endian u32 field at `offset` of the record of `path`.
    pub fn set_record_u32(&mut self, path: &str, field: usize, value: u32) {
        let at = self.records[path].offset + field;
        put_both_u32(&mut self.bytes, at, value);
    }
}

#[derive(Clone, Debug)]
pub struct IsoBuilder {
    label: String,
    joliet: bool,
    rock_ridge: bool,
    continuation: bool,
    max_extent: usize,
    extent_gap: bool,
    system_area: Vec<u8>,
    udf_bridge: bool,
    nodes: BTreeMap<String, Node>,
}

fn put_both_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    bytes[at + 4..at + 8].copy_from_slice(&value.to_be_bytes());
}

fn put_both_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    bytes[at + 2..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn both_u32(value: u32) -> [u8; 8] {
    let mut out = [0; 8];
    put_both_u32(&mut out, 0, value);
    out
}

/// The 7-byte directory record time of `seconds` since the epoch (UTC).
pub fn record_time(seconds: i64) -> [u8; 7] {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    [
        (year - 1900) as u8,
        month,
        day,
        (rest / 3600) as u8,
        (rest / 60 % 60) as u8,
        (rest % 60) as u8,
        0,
    ]
}

fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn iso_identifier(name: &str, is_dir: bool) -> String {
    // At most 30 characters (ISO 9660 level 2); tests keep these unique.
    let mut id: String = name
        .chars()
        .take(30)
        .map(|c| {
            let c = c.to_ascii_uppercase();
            if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !is_dir {
        if !id.contains('.') {
            id.push('.');
        }
        id.push_str(";1");
    }
    id
}

fn joliet_identifier(name: &str, is_dir: bool) -> Vec<u8> {
    let mut text = name.to_owned();
    if !is_dir {
        text.push_str(";1");
    }
    text.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

fn susp(signature: &[u8; 2], data: &[u8]) -> Vec<u8> {
    let mut entry = vec![signature[0], signature[1], (4 + data.len()) as u8, 1];
    entry.extend_from_slice(data);
    entry
}

/// A layout item: one directory of one tree.
struct Dir {
    path: String,
    children: Vec<String>,
}

impl IsoBuilder {
    pub fn new(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            joliet: true,
            rock_ridge: true,
            continuation: false,
            max_extent: usize::MAX,
            extent_gap: false,
            system_area: Vec::new(),
            udf_bridge: false,
            nodes: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn joliet(mut self, on: bool) -> Self {
        self.joliet = on;
        self
    }

    #[must_use]
    pub fn rock_ridge(mut self, on: bool) -> Self {
        self.rock_ridge = on;
        self
    }

    /// Puts each record's `NM`, `SL` and `TF` entries in a continuation area.
    #[must_use]
    pub fn continuation_areas(mut self, on: bool) -> Self {
        self.continuation = on;
        self
    }

    /// Splits files larger than `bytes` (a multiple of 2048) into several extents,
    /// with an unused sector between them when `gap` is set.
    #[must_use]
    pub fn max_extent(mut self, bytes: usize, gap: bool) -> Self {
        assert_eq!(bytes % SECTOR, 0);
        self.max_extent = bytes;
        self.extent_gap = gap;
        self
    }

    /// Adds a UDF volume recognition sequence (`BEA01`, `NSR02`, `TEA01`) after
    /// the ISO 9660 descriptors, as on a UDF bridge disc (no UDF file system:
    /// enough for detection, not to be read).
    #[must_use]
    pub fn udf_bridge(mut self, on: bool) -> Self {
        self.udf_bridge = on;
        self
    }

    /// Fills the start of the 32 KiB system area (e.g. with an MBR).
    #[must_use]
    pub fn system_area(mut self, bytes: &[u8]) -> Self {
        assert!(bytes.len() <= 16 * SECTOR);
        self.system_area = bytes.to_vec();
        self
    }

    fn add(&mut self, path: &str, kind: Kind, mode: Option<u32>) {
        let path = path.trim_matches('/').to_owned();
        let mut parent = String::new();
        for component in path.split('/').take(path.split('/').count() - 1) {
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(component);
            self.nodes.entry(parent.clone()).or_insert(Node {
                kind: Kind::Dir,
                mode: None,
                uid: 0,
                gid: 0,
                mtime: DEFAULT_MTIME,
                iso_name: None,
            });
        }
        self.nodes.insert(
            path,
            Node {
                kind,
                mode,
                uid: 0,
                gid: 0,
                mtime: DEFAULT_MTIME,
                iso_name: None,
            },
        );
    }

    #[must_use]
    pub fn dir(mut self, path: &str) -> Self {
        self.add(path, Kind::Dir, None);
        self
    }

    /// A folder with Rock Ridge permission bits; add it before its contents.
    #[must_use]
    pub fn dir_with(mut self, path: &str, mode: u32) -> Self {
        self.add(path, Kind::Dir, Some(mode));
        self
    }

    #[must_use]
    pub fn file(mut self, path: &str, data: &[u8]) -> Self {
        self.add(path, Kind::File(data.to_vec()), None);
        self
    }

    /// A file with Rock Ridge permission bits (`0o755`, ...) and owner.
    #[must_use]
    pub fn file_with(mut self, path: &str, data: &[u8], mode: u32, uid: u32, gid: u32) -> Self {
        self.add(path, Kind::File(data.to_vec()), Some(mode));
        let node = self.nodes.get_mut(path).unwrap();
        node.uid = uid;
        node.gid = gid;
        self
    }

    #[must_use]
    pub fn symlink(mut self, path: &str, target: &str) -> Self {
        self.add(path, Kind::Symlink(target.to_owned()), Some(0o777));
        self
    }

    /// Sets the modification time of `path`.
    #[must_use]
    pub fn mtime(mut self, path: &str, seconds: i64) -> Self {
        self.nodes.get_mut(path).unwrap().mtime = seconds;
        self
    }

    /// Sets the plain ISO 9660 identifier (without `;1`) of `path`.
    #[must_use]
    pub fn iso_name(mut self, path: &str, identifier: &str) -> Self {
        self.nodes.get_mut(path).unwrap().iso_name = Some(identifier.to_owned());
        self
    }

    fn children(&self, dir: &str) -> Vec<String> {
        self.nodes
            .keys()
            .filter(|path| {
                let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
                parent == dir && !path.is_empty()
            })
            .cloned()
            .collect()
    }

    fn name(path: &str) -> &str {
        path.rsplit_once('/').map_or(path, |(_, name)| name)
    }

    fn rock_ridge_entries(&self, path: &str, node: &Node) -> (Vec<u8>, Vec<u8>) {
        // (entries in the record, entries in the continuation area)
        let is_dir = matches!(node.kind, Kind::Dir);
        let kind_bits = match node.kind {
            Kind::Dir => 0o040_000,
            Kind::File(_) => 0o100_000,
            Kind::Symlink(_) => 0o120_000,
        };
        let mode = node.mode.unwrap_or(if is_dir { 0o755 } else { 0o644 }) | kind_bits;
        let mut px = Vec::new();
        px.extend_from_slice(&both_u32(mode));
        px.extend_from_slice(&both_u32(1));
        px.extend_from_slice(&both_u32(node.uid));
        px.extend_from_slice(&both_u32(node.gid));
        px.extend_from_slice(&both_u32(0));
        let mut fixed = susp(b"PX", &px);
        let mut rest = Vec::new();
        let mut nm = vec![0];
        nm.extend_from_slice(Self::name(path).as_bytes());
        rest.extend(susp(b"NM", &nm));
        if let Kind::Symlink(target) = &node.kind {
            let mut sl = vec![0];
            let mut components: Vec<&str> = target.split('/').collect();
            if target.starts_with('/') {
                sl.extend_from_slice(&[0x08, 0]);
                components.remove(0);
            }
            for component in components {
                match component {
                    "." => sl.extend_from_slice(&[0x02, 0]),
                    ".." => sl.extend_from_slice(&[0x04, 0]),
                    other => {
                        sl.push(0);
                        sl.push(other.len() as u8);
                        sl.extend_from_slice(other.as_bytes());
                    }
                }
            }
            rest.extend(susp(b"SL", &sl));
        }
        let mut tf = vec![0x02];
        tf.extend_from_slice(&record_time(node.mtime));
        rest.extend(susp(b"TF", &tf));
        if self.continuation {
            (fixed, rest)
        } else {
            fixed.extend(rest);
            (fixed, Vec::new())
        }
    }

    fn root_dot_entries(&self) -> Vec<u8> {
        let mut entries = susp(b"SP", &[0xBE, 0xEF, 0]);
        let mut er = vec![10, 0, 0, 1];
        er.extend_from_slice(b"RRIP_1991A");
        entries.extend(susp(b"ER", &er));
        let root = Node {
            kind: Kind::Dir,
            mode: Some(0o755),
            uid: 0,
            gid: 0,
            mtime: DEFAULT_MTIME,
            iso_name: None,
        };
        let mut px = Vec::new();
        px.extend_from_slice(&both_u32(0o040_755));
        px.extend_from_slice(&both_u32(1));
        px.extend_from_slice(&both_u32(root.uid));
        px.extend_from_slice(&both_u32(root.gid));
        px.extend_from_slice(&both_u32(0));
        entries.extend(susp(b"PX", &px));
        entries
    }

    /// The bytes of one directory record.
    #[allow(clippy::too_many_arguments)]
    fn record(
        sector: u32,
        len: u32,
        flags: u8,
        mtime: i64,
        identifier: &[u8],
        system_use: &[u8],
    ) -> Vec<u8> {
        let mut record = vec![0; 33];
        record[2..10].copy_from_slice(&both_u32(sector));
        record[10..18].copy_from_slice(&both_u32(len));
        record[18..25].copy_from_slice(&record_time(mtime));
        record[25] = flags;
        put_both_u16(&mut record, 28, 1);
        record[32] = identifier.len() as u8;
        record.extend_from_slice(identifier);
        if identifier.len().is_multiple_of(2) {
            record.push(0);
        }
        record.extend_from_slice(system_use);
        if record.len() % 2 == 1 {
            record.push(0);
        }
        assert!(record.len() <= 255, "directory record too long");
        record[0] = record.len() as u8;
        record
    }

    #[allow(clippy::too_many_lines)]
    pub fn build(&self) -> Built {
        let mut nodes = self.nodes.clone();
        nodes.insert(
            String::new(),
            Node {
                kind: Kind::Dir,
                mode: Some(0o755),
                uid: 0,
                gid: 0,
                mtime: DEFAULT_MTIME,
                iso_name: None,
            },
        );
        let dirs: Vec<Dir> = nodes
            .iter()
            .filter(|(_, node)| matches!(node.kind, Kind::Dir))
            .map(|(path, _)| Dir {
                path: path.clone(),
                children: self.children(path),
            })
            .collect();
        let descriptors = 2 + usize::from(self.joliet) + 3 * usize::from(self.udf_bridge);
        let mut next = 16 + descriptors;

        // Record sizes do not depend on sector numbers: lay out with zeros first.
        let primary_records = |dir: &Dir, builder: &Self| -> Vec<(String, Vec<u8>, Vec<u8>)> {
            let mut records = Vec::new();
            let dot_su = if builder.rock_ridge && dir.path.is_empty() {
                builder.root_dot_entries()
            } else {
                Vec::new()
            };
            records.push((
                String::from("."),
                Self::record(0, 0, 2, 0, &[0], &dot_su),
                Vec::new(),
            ));
            records.push((
                String::from(".."),
                Self::record(0, 0, 2, 0, &[1], &[]),
                Vec::new(),
            ));
            for child in &dir.children {
                let node = &nodes[child];
                let is_dir = matches!(node.kind, Kind::Dir);
                let id = node
                    .iso_name
                    .clone()
                    .map(|name| if is_dir { name } else { format!("{name};1") })
                    .unwrap_or_else(|| iso_identifier(Self::name(child), is_dir));
                let (fixed, rest) = if builder.rock_ridge {
                    let (mut fixed, rest) = builder.rock_ridge_entries(child, node);
                    if !rest.is_empty() {
                        fixed.extend(susp(b"CE", &[0; 24]));
                    }
                    (fixed, rest)
                } else {
                    (Vec::new(), Vec::new())
                };
                let sections = match &node.kind {
                    Kind::File(data) if data.len() > builder.max_extent => {
                        data.len().div_ceil(builder.max_extent)
                    }
                    _ => 1,
                };
                for index in 0..sections {
                    let flags =
                        if is_dir { 2 } else { 0 } | if index + 1 < sections { 0x80 } else { 0 };
                    let su = if index == 0 {
                        fixed.clone()
                    } else {
                        Vec::new()
                    };
                    let rest = if index == 0 { rest.clone() } else { Vec::new() };
                    records.push((
                        child.clone(),
                        Self::record(0, 0, flags, node.mtime, id.as_bytes(), &su),
                        rest,
                    ));
                }
            }
            records
        };
        let sectors_for = |records: &[(String, Vec<u8>, Vec<u8>)]| -> usize {
            let mut sectors = 1;
            let mut used = 0;
            for (_, record, _) in records {
                if used + record.len() > SECTOR {
                    sectors += 1;
                    used = 0;
                }
                used += record.len();
            }
            sectors
        };
        let mut primary_sector = BTreeMap::new();
        let mut primary_layout = Vec::new();
        for dir in &dirs {
            let records = primary_records(dir, self);
            let sectors = sectors_for(&records);
            primary_sector.insert(dir.path.clone(), (next, sectors));
            next += sectors;
            primary_layout.push((dir.path.clone(), records));
        }
        let joliet_records = |dir: &Dir| -> Vec<(String, Vec<u8>)> {
            let mut records = vec![
                (String::from("."), Self::record(0, 0, 2, 0, &[0], &[])),
                (String::from(".."), Self::record(0, 0, 2, 0, &[1], &[])),
            ];
            for child in &dir.children {
                let node = &nodes[child];
                if matches!(node.kind, Kind::Symlink(_)) {
                    continue;
                }
                let is_dir = matches!(node.kind, Kind::Dir);
                let sections = match &node.kind {
                    Kind::File(data) if data.len() > self.max_extent => {
                        data.len().div_ceil(self.max_extent)
                    }
                    _ => 1,
                };
                for index in 0..sections {
                    let flags =
                        if is_dir { 2 } else { 0 } | if index + 1 < sections { 0x80 } else { 0 };
                    records.push((
                        child.clone(),
                        Self::record(
                            0,
                            0,
                            flags,
                            node.mtime,
                            &joliet_identifier(Self::name(child), is_dir),
                            &[],
                        ),
                    ));
                }
            }
            records
        };
        let mut joliet_sector = BTreeMap::new();
        if self.joliet {
            for dir in &dirs {
                let with_rest: Vec<_> = joliet_records(dir)
                    .into_iter()
                    .map(|(p, r)| (p, r, Vec::new()))
                    .collect();
                let sectors = sectors_for(&with_rest);
                joliet_sector.insert(dir.path.clone(), (next, sectors));
                next += sectors;
            }
        }
        // Continuation areas: one sector per record that needs one.
        let mut continuation_sector = BTreeMap::new();
        for (_, records) in &primary_layout {
            for (path, _, rest) in records {
                if !rest.is_empty() {
                    continuation_sector.insert(path.clone(), next);
                    next += 1;
                }
            }
        }
        // File data: each section in its own run of sectors.
        let mut file_extents: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        for (path, node) in &nodes {
            if let Kind::File(data) = &node.kind {
                let mut extents = Vec::new();
                if data.is_empty() {
                    extents.push((0, 0));
                }
                for chunk in data.chunks(self.max_extent.min(data.len().max(1))) {
                    extents.push((next, chunk.len()));
                    next += chunk.len().div_ceil(SECTOR);
                    if self.extent_gap {
                        next += 1;
                    }
                }
                file_extents.insert(path.clone(), extents);
            }
        }
        let total = next;
        let mut bytes = vec![0; total * SECTOR];
        bytes[..self.system_area.len()].copy_from_slice(&self.system_area);

        let mut built = Built {
            bytes: Vec::new(),
            records: BTreeMap::new(),
            directories: BTreeMap::new(),
            data: BTreeMap::new(),
        };
        let extent_of = |path: &str, joliet: bool| -> (u32, u32) {
            let (sector, sectors) = if joliet {
                joliet_sector[path]
            } else {
                primary_sector[path]
            };
            (sector as u32, (sectors * SECTOR) as u32)
        };
        let parent_of = |path: &str| path.rsplit_once('/').map_or("", |(p, _)| p).to_owned();
        // Primary tree.
        for (path, records) in &primary_layout {
            let (start, _) = primary_sector[path];
            let mut offset = start * SECTOR;
            let mut used = 0;
            let mut section: BTreeMap<String, usize> = BTreeMap::new();
            for (child, template, rest) in records {
                if used + template.len() > SECTOR {
                    offset += SECTOR - used;
                    used = 0;
                }
                let mut record = template.clone();
                let (sector, len) = match child.as_str() {
                    "." => extent_of(path, false),
                    ".." => extent_of(&parent_of(path), false),
                    other => match &nodes[other].kind {
                        Kind::Dir => extent_of(other, false),
                        Kind::File(_) => {
                            let index = section.entry(other.to_owned()).or_insert(0);
                            let (sector, len) = file_extents[other][*index];
                            *index += 1;
                            (sector as u32, len as u32)
                        }
                        Kind::Symlink(_) => (0, 0),
                    },
                };
                record[2..10].copy_from_slice(&both_u32(sector));
                record[10..18].copy_from_slice(&both_u32(len));
                let name_len = usize::from(record[32]);
                let su_offset = 33 + name_len + usize::from(name_len % 2 == 0);
                let mut continuation = None;
                if !rest.is_empty() {
                    let ce_sector = continuation_sector[child];
                    // The CE entry ends the System Use area: the identifier is
                    // padded to an even offset and every entry has an even length,
                    // so there is no trailing padding byte.
                    let ce_at = record.len() - 28;
                    assert_eq!(&record[ce_at..ce_at + 2], b"CE");
                    let mut data = Vec::new();
                    data.extend_from_slice(&both_u32(ce_sector as u32));
                    data.extend_from_slice(&both_u32(0));
                    data.extend_from_slice(&both_u32(rest.len() as u32));
                    record[ce_at + 4..ce_at + 28].copy_from_slice(&data);
                    let area = ce_sector * SECTOR;
                    bytes[area..area + rest.len()].copy_from_slice(rest);
                    continuation = Some(area);
                }
                bytes[offset..offset + record.len()].copy_from_slice(&record);
                let key = if child == "." {
                    path.clone()
                } else {
                    child.clone()
                };
                if child != ".." && (child == "." && path.is_empty() || child != ".") {
                    built.records.entry(key).or_insert(RecordAt {
                        offset,
                        system_use: offset + su_offset,
                        continuation,
                    });
                }
                offset += record.len();
                used += record.len();
            }
            built.directories.insert(
                path.clone(),
                (start * SECTOR, primary_sector[path].1 * SECTOR),
            );
        }
        // Joliet tree.
        if self.joliet {
            for dir in &dirs {
                let (start, _) = joliet_sector[&dir.path];
                let mut offset = start * SECTOR;
                let mut used = 0;
                let mut section: BTreeMap<String, usize> = BTreeMap::new();
                for (child, template) in joliet_records(dir) {
                    if used + template.len() > SECTOR {
                        offset += SECTOR - used;
                        used = 0;
                    }
                    let mut record = template;
                    let (sector, len) = match child.as_str() {
                        "." => extent_of(&dir.path, true),
                        ".." => extent_of(&parent_of(&dir.path), true),
                        other => match &nodes[other].kind {
                            Kind::Dir => extent_of(other, true),
                            Kind::File(_) => {
                                let index = section.entry(other.to_owned()).or_insert(0);
                                let (sector, len) = file_extents[other][*index];
                                *index += 1;
                                (sector as u32, len as u32)
                            }
                            Kind::Symlink(_) => (0, 0),
                        },
                    };
                    record[2..10].copy_from_slice(&both_u32(sector));
                    record[10..18].copy_from_slice(&both_u32(len));
                    bytes[offset..offset + record.len()].copy_from_slice(&record);
                    offset += record.len();
                    used += record.len();
                }
            }
        }
        // File data.
        for (path, node) in &nodes {
            if let Kind::File(data) = &node.kind {
                let mut chunks = data.chunks(self.max_extent.min(data.len().max(1)));
                for &(sector, len) in &file_extents[path] {
                    if len == 0 {
                        continue;
                    }
                    let chunk = chunks.next().unwrap();
                    let at = sector * SECTOR;
                    bytes[at..at + len].copy_from_slice(chunk);
                }
                built.data.insert(path.clone(), file_extents[path][0].0);
            }
        }
        // Volume descriptors.
        let root_record = |joliet: bool| {
            let (sector, len) = extent_of("", joliet);
            Self::record(sector, len, 2, DEFAULT_MTIME, &[0], &[])
        };
        let descriptor = |kind: u8, joliet: bool| {
            let mut d = vec![0; SECTOR];
            d[0] = kind;
            d[1..6].copy_from_slice(b"CD001");
            d[6] = 1;
            d[8..40].fill(b' ');
            let label = &mut d[40..72];
            label.fill(if joliet { 0 } else { b' ' });
            if joliet {
                let units: Vec<u8> = self
                    .label
                    .encode_utf16()
                    .flat_map(u16::to_be_bytes)
                    .take(32)
                    .collect();
                label[..units.len()].copy_from_slice(&units);
                for pair in label[units.len()..].as_chunks_mut::<2>().0 {
                    *pair = [0, b' '];
                }
                d[88..91].copy_from_slice(b"%/E");
            } else {
                let upper = self.label.to_ascii_uppercase();
                let text = upper.as_bytes();
                let len = text.len().min(32);
                label[..len].copy_from_slice(&text[..len]);
            }
            put_both_u32(&mut d, 80, total as u32);
            put_both_u16(&mut d, 120, 1);
            put_both_u16(&mut d, 124, 1);
            put_both_u16(&mut d, 128, SECTOR as u16);
            let root = root_record(joliet);
            d[156..156 + 34].copy_from_slice(&root[..34]);
            d[881] = 1;
            d
        };
        bytes[16 * SECTOR..17 * SECTOR].copy_from_slice(&descriptor(1, false));
        let mut at = 17;
        if self.joliet {
            bytes[at * SECTOR..(at + 1) * SECTOR].copy_from_slice(&descriptor(2, true));
            at += 1;
        }
        let terminator = &mut bytes[at * SECTOR..(at + 1) * SECTOR];
        terminator[0] = 255;
        terminator[1..6].copy_from_slice(b"CD001");
        terminator[6] = 1;
        if self.udf_bridge {
            for (index, id) in [b"BEA01", b"NSR02", b"TEA01"].iter().enumerate() {
                let sector = &mut bytes[(at + 1 + index) * SECTOR..(at + 2 + index) * SECTOR];
                sector[1..6].copy_from_slice(*id);
                sector[6] = 1;
            }
        }
        built.bytes = bytes;
        built
    }
}

/// A pure UDF "image": only the volume recognition sequence (`BEA01`, `NSR02`,
/// `TEA01`) at sector 16, enough to be recognised (not to be read).
pub fn udf_recognition_only() -> Vec<u8> {
    let mut bytes = vec![0; 20 * SECTOR];
    for (index, id) in [b"BEA01", b"NSR02", b"TEA01"].iter().enumerate() {
        let at = (16 + index) * SECTOR;
        bytes[at + 1..at + 6].copy_from_slice(*id);
        bytes[at + 6] = 1;
    }
    bytes
}
