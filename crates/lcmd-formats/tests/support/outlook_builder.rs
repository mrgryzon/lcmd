//! Makes messages as Outlook saves them: compound files (MS-CFB) with MAPI properties
//! (MS-OXMSG). Written from the specifications and apart from the code under test.
#![allow(dead_code)] // Each test uses a part of it.

const END: u32 = 0xFFFF_FFFE;
const FREE: u32 = 0xFFFF_FFFF;

/// What is in a compound file.
#[derive(Clone)]
pub enum Node {
    Stream(String, Vec<u8>),
    Storage(String, Vec<Node>),
}

struct Entry {
    name: String,
    kind: u8,
    right: u32,
    child: u32,
    start: u32,
    len: u64,
}

/// A compound file with sectors of `sector` bytes (512 or 4096): first the streams, then the
/// mini stream, the directory and the allocation tables.
pub fn compound(nodes: &[Node], sector: usize) -> Vec<u8> {
    let mut out = Writer {
        sector,
        data: Vec::new(),
        fat: Vec::new(),
        mini: Vec::new(),
        mini_fat: Vec::new(),
        entries: vec![Entry {
            name: "Root Entry".into(),
            kind: 5,
            right: FREE,
            child: FREE,
            start: END,
            len: 0,
        }],
    };
    out.entries[0].child = out.add(nodes);
    out.finish()
}

struct Writer {
    sector: usize,
    data: Vec<u8>,
    fat: Vec<u32>,
    mini: Vec<u8>,
    mini_fat: Vec<u32>,
    entries: Vec<Entry>,
}

fn number(value: usize) -> u32 {
    u32::try_from(value).unwrap()
}

fn chain(table: &mut Vec<u32>, count: usize) -> u32 {
    let start = number(table.len());
    for step in 1..count {
        table.push(start + number(step));
    }
    table.push(END);
    start
}

impl Writer {
    /// Each entry has the next one to its right.
    fn add(&mut self, nodes: &[Node]) -> u32 {
        let mut first = FREE;
        let mut before: Option<usize> = None;
        for node in nodes {
            let index = self.entries.len();
            let (name, kind) = match node {
                Node::Stream(name, _) => (name, 2),
                Node::Storage(name, _) => (name, 1),
            };
            self.entries.push(Entry {
                name: name.clone(),
                kind,
                right: FREE,
                child: FREE,
                start: 0,
                len: 0,
            });
            match before {
                Some(before) => self.entries[before].right = number(index),
                None => first = number(index),
            }
            before = Some(index);
            match node {
                Node::Stream(_, data) => {
                    self.entries[index].len = data.len() as u64;
                    self.entries[index].start = self.stream(data);
                }
                Node::Storage(_, nodes) => {
                    let child = self.add(nodes);
                    self.entries[index].child = child;
                }
            }
        }
        first
    }

    fn stream(&mut self, data: &[u8]) -> u32 {
        if data.is_empty() {
            END
        } else if data.len() < 4096 {
            self.mini.extend_from_slice(data);
            self.mini.resize(self.mini.len().next_multiple_of(64), 0);
            chain(&mut self.mini_fat, data.len().div_ceil(64))
        } else {
            self.sectors(data)
        }
    }

    fn sectors(&mut self, data: &[u8]) -> u32 {
        self.data.extend_from_slice(data);
        self.data
            .resize(self.data.len().next_multiple_of(self.sector), 0);
        chain(&mut self.fat, data.len().div_ceil(self.sector))
    }

    fn finish(mut self) -> Vec<u8> {
        let mut mini_fat_at = (END, 0);
        if !self.mini.is_empty() {
            let mini = std::mem::take(&mut self.mini);
            self.entries[0].len = mini.len() as u64;
            self.entries[0].start = self.sectors(&mini);
            let mut table: Vec<u8> = self.mini_fat.iter().flat_map(|n| n.to_le_bytes()).collect();
            table.resize(table.len().next_multiple_of(self.sector), 0xFF);
            mini_fat_at = (self.sectors(&table), table.len() / self.sector);
        }
        let mut directory = Vec::new();
        for entry in &self.entries {
            let mut name: Vec<u16> = entry.name.encode_utf16().collect();
            name.push(0);
            let len = u16::try_from(name.len() * 2).unwrap();
            name.resize(32, 0);
            directory.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
            directory.extend(len.to_le_bytes());
            directory.extend([entry.kind, 1]);
            for link in [FREE, entry.right, entry.child] {
                directory.extend(link.to_le_bytes());
            }
            directory.extend([0; 36]);
            directory.extend(entry.start.to_le_bytes());
            directory.extend(entry.len.to_le_bytes());
        }
        directory.resize(directory.len().next_multiple_of(self.sector), 0);
        let directory_sectors = directory.len() / self.sector;
        let directory_at = self.sectors(&directory);

        let in_sector = self.sector / 4;
        let (mut tables, mut lists) = (0, 0);
        while (self.fat.len() + tables + lists).div_ceil(in_sector) > tables
            || tables > 109 + lists * (in_sector - 1)
        {
            tables = (self.fat.len() + tables + lists).div_ceil(in_sector);
            lists = tables.saturating_sub(109).div_ceil(in_sector - 1);
        }
        let first_table = self.fat.len();
        self.fat.extend(vec![0xFFFF_FFFD; tables]);
        let first_list = self.fat.len();
        self.fat.extend(vec![0xFFFF_FFFC; lists]);
        self.fat.resize(tables * in_sector, FREE);
        self.data
            .extend(self.fat.iter().flat_map(|n| n.to_le_bytes()));
        let mut places: Vec<u32> = (0..tables)
            .map(|table| number(first_table + table))
            .collect();
        places.resize(109 + lists * (in_sector - 1), FREE);
        for list in 0..lists {
            let from = 109 + list * (in_sector - 1);
            for place in &places[from..from + in_sector - 1] {
                self.data.extend(place.to_le_bytes());
            }
            let next = if list + 1 == lists {
                END
            } else {
                number(first_list + list + 1)
            };
            self.data.extend(next.to_le_bytes());
        }

        let large = self.sector == 4096;
        let mut file = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        file.extend([0; 16]);
        file.extend([0x3E, 0, if large { 4 } else { 3 }, 0, 0xFE, 0xFF]);
        file.extend([if large { 12 } else { 9 }, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
        for value in [
            if large { number(directory_sectors) } else { 0 },
            number(tables),
            directory_at,
            0,
            4096,
            mini_fat_at.0,
            number(mini_fat_at.1),
            if lists > 0 { number(first_list) } else { END },
            number(lists),
        ] {
            file.extend(value.to_le_bytes());
        }
        file.extend(places[..109].iter().flat_map(|n| n.to_le_bytes()));
        file.resize(self.sector, 0);
        file.extend(self.data);
        file
    }
}

/// The properties of a message, a recipient or an attachment.
#[derive(Clone, Default)]
pub struct Mapi {
    fixed: Vec<u8>,
    pub nodes: Vec<Node>,
}

impl Mapi {
    fn property(&mut self, id: u16, kind: u16, value: u64) {
        self.fixed.extend(kind.to_le_bytes());
        self.fixed.extend(id.to_le_bytes());
        self.fixed.extend(6_u32.to_le_bytes());
        self.fixed.extend(value.to_le_bytes());
    }

    fn stream(mut self, id: u16, kind: u16, data: Vec<u8>) -> Self {
        self.property(id, kind, data.len() as u64);
        self.nodes.push(Node::Stream(
            format!("__substg1.0_{id:04X}{kind:04X}"),
            data,
        ));
        self
    }

    pub fn text(self, id: u16, text: &str) -> Self {
        let data = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        self.stream(id, 0x1F, data)
    }

    pub fn old_text(self, id: u16, text: &[u8]) -> Self {
        self.stream(id, 0x1E, text.to_vec())
    }

    pub fn binary(self, id: u16, data: &[u8]) -> Self {
        self.stream(id, 0x102, data.to_vec())
    }

    pub fn integer(mut self, id: u16, value: u32) -> Self {
        self.property(id, 3, value.into());
        self
    }

    /// `unix`: seconds since 1970.
    pub fn time(mut self, id: u16, unix: u64) -> Self {
        self.property(id, 0x40, (unix + 11_644_473_600) * 10_000_000);
        self
    }

    /// An attachment that is `storage` itself.
    pub fn object(mut self, storage: Vec<Node>) -> Self {
        self.property(0x3701, 0x0D, 0xFFFF_FFFF);
        self.nodes
            .push(Node::Storage("__substg1.0_3701000D".into(), storage));
        self
    }

    pub fn recipient(self, recipient: Mapi) -> Self {
        self.storage("__recip_version1.0_#", recipient)
    }

    pub fn attachment(self, attachment: Mapi) -> Self {
        self.storage("__attach_version1.0_#", attachment)
    }

    fn storage(mut self, prefix: &str, mapi: Mapi) -> Self {
        let number = self
            .nodes
            .iter()
            .filter(|node| matches!(node, Node::Storage(name, _) if name.starts_with(prefix)))
            .count();
        self.nodes.push(Node::Storage(
            format!("{prefix}{number:08X}"),
            mapi.with_header(8),
        ));
        self
    }

    /// Everything in its storage; the header of the properties has `len` bytes.
    fn with_header(mut self, len: usize) -> Vec<Node> {
        let mut properties = vec![0; len];
        properties.append(&mut self.fixed);
        self.nodes
            .push(Node::Stream("__properties_version1.0".into(), properties));
        self.nodes
    }

    /// As an attached message.
    pub fn inner(self) -> Vec<Node> {
        self.with_header(24)
    }

    /// As what is in a file.
    pub fn outer(self) -> Vec<Node> {
        let mut nodes = vec![Node::Storage(
            "__nameid_version1.0".into(),
            vec![Node::Stream("__substg1.0_00020102".into(), vec![7; 32])],
        )];
        nodes.extend(self.with_header(32));
        nodes
    }

    pub fn file(self) -> Vec<u8> {
        compound(&self.outer(), 512)
    }
}

/// `rtf` as `PidTagRtfCompressed` without anything to repeat.
pub fn compressed_rtf(rtf: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    for piece in rtf.chunks(8) {
        if piece.len() == 8 {
            data.push(0);
            data.extend(piece);
        } else {
            data.push(1 << piece.len());
            data.extend(piece);
        }
    }
    if rtf.len().is_multiple_of(8) {
        data.push(1);
    }
    // The end is a piece that starts where the next byte goes.
    let at = u16::try_from((207 + rtf.len()) % 4096).unwrap();
    data.extend((at << 4).to_be_bytes());
    let mut out = (number(data.len()) + 12).to_le_bytes().to_vec();
    out.extend(number(rtf.len()).to_le_bytes());
    out.extend(b"LZFu\0\0\0\0");
    out.extend(data);
    out
}

pub const DATE: u64 = 1_700_000_000;
pub const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The attached message of [`message`].
pub fn attached() -> Mapi {
    Mapi::default()
        .text(0x37, "Re: inner")
        .text(0x1000, "A secret word")
        .attachment(
            Mapi::default()
                .integer(0x3705, 1)
                .text(0x3707, "deep.bin")
                .binary(0x3701, &[7; 9000]),
        )
}

/// A message with one of everything: a recipient, plain text in Windows-1250, a web page
/// in Windows-1252, a file named like the text, a picture, a large file and a message.
pub fn message() -> Mapi {
    Mapi::default()
        .text(0x37, "Grüße")
        .integer(0x3FFD, 1250)
        .integer(0x3FDE, 1252)
        .time(0x39, DATE)
        .text(0x0C1A, "Ann")
        .text(0x5D01, "ann@example.org")
        .old_text(0x1000, b"Za\xbf\xf3\xb3\xe6")
        .binary(0x1013, b"<meta charset=windows-1252>\xfc")
        .recipient(
            Mapi::default()
                .integer(0x0C15, 1)
                .text(0x3001, "Bob")
                .text(0x39FE, "bob@example.org"),
        )
        .attachment(
            Mapi::default()
                .integer(0x3705, 1)
                .text(0x3704, "MESSAG~1.TXT")
                .text(0x3707, "message.txt")
                .binary(0x3701, &[0, 1, 255]),
        )
        .attachment(
            Mapi::default()
                .integer(0x3705, 1)
                .text(0x370E, "image/png")
                .text(0x3712, "p1@example.org")
                .text(0x3707, "żółw.png")
                .binary(0x3701, PICTURE),
        )
        .attachment(
            Mapi::default()
                .integer(0x3705, 1)
                .text(0x3707, "large.bin")
                .binary(0x3701, &large()),
        )
        .attachment(
            Mapi::default()
                .integer(0x3705, 5)
                .object(attached().inner()),
        )
}

/// Larger than what goes into the mini stream.
pub fn large() -> Vec<u8> {
    (0..20_000_u32).flat_map(u32::to_le_bytes).collect()
}

/// The names of what is in [`message`], sorted.
pub const NAMES: [&str; 7] = [
    "Re_ inner.msg",
    "headers.txt",
    "large.bin",
    "message (2).txt",
    "message.html",
    "message.txt",
    "żółw.png",
];
