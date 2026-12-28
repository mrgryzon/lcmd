//! Writes small `SquashFS` 4.0 images for tests: nothing compressed, inodes
//! and folders exactly as told, so that also damaged and hostile images can be
//! made. Images with real compressors come from `mksquashfs` (the fixtures).
#![allow(dead_code)]
#![allow(clippy::cast_possible_truncation)]

/// Payload of a metadata block.
const BLOCK: usize = 8192;
/// No fragment, no extended attributes.
pub const NONE: u32 = u32::MAX;

/// Inode types of directory entries.
pub const DIR: u16 = 1;
pub const FILE: u16 = 2;
pub const SYMLINK: u16 = 3;

/// The reference of the byte `at` of a metadata chain of full uncompressed
/// blocks.
pub fn reference(at: usize) -> u64 {
    (((at / BLOCK * (BLOCK + 2)) as u64) << 16) | (at % BLOCK) as u64
}

/// `payload` as a chain of uncompressed metadata blocks.
pub fn metadata(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in payload.chunks(BLOCK) {
        out.extend((chunk.len() as u16 | 0x8000).to_le_bytes());
        out.extend(chunk);
    }
    out
}

/// An image being made. Data blocks, inodes and folders are added in any
/// order; [`SquashBuilder::finish`] lays them out.
pub struct SquashBuilder {
    pub block_size: usize,
    /// `s_compression` (gzip unless changed).
    pub compression: u16,
    data: Vec<u8>,
    inodes: Vec<u8>,
    dirs: Vec<u8>,
    /// (start, size field) of the fragment blocks.
    pub fragments: Vec<(u64, u32)>,
    pub ids: Vec<u32>,
}

impl SquashBuilder {
    pub fn new(block_size: usize) -> Self {
        Self {
            block_size,
            compression: 1,
            data: vec![0; 96],
            inodes: Vec::new(),
            dirs: Vec::new(),
            fragments: Vec::new(),
            ids: vec![1000, 100],
        }
    }

    /// The reference the next inode gets.
    pub fn next_inode(&self) -> u64 {
        reference(self.inodes.len())
    }

    /// Adds `bytes` to the data and gives their place in the image.
    pub fn raw_data(&mut self, bytes: &[u8]) -> u64 {
        let at = self.data.len() as u64;
        self.data.extend(bytes);
        at
    }

    fn header(kind: u16, mode: u16) -> Vec<u8> {
        let mut out = Vec::new();
        for value in [kind, mode, 0, 1] {
            out.extend(value.to_le_bytes());
        }
        out.extend(1_704_164_646_u32.to_le_bytes());
        out.extend(1_u32.to_le_bytes());
        out
    }

    /// Adds an inode of type `kind` with the bytes `fields` after the common
    /// header.
    pub fn raw_inode(&mut self, kind: u16, mode: u16, fields: &[u8]) -> u64 {
        let at = self.next_inode();
        self.inodes.extend(Self::header(kind, mode));
        self.inodes.extend(fields);
        at
    }

    /// A file of `size` bytes whose blocks (size fields) start at `start`.
    pub fn file_inode(
        &mut self,
        start: u64,
        size: u32,
        fragment: (u32, u32),
        blocks: &[u32],
    ) -> u64 {
        let mut fields = Vec::new();
        for value in [start as u32, fragment.0, fragment.1, size]
            .iter()
            .chain(blocks)
        {
            fields.extend(value.to_le_bytes());
        }
        self.raw_inode(2, 0o644, &fields)
    }

    /// A file holding `content`, stored uncompressed, without a fragment.
    pub fn file(&mut self, content: &[u8]) -> u64 {
        let start = self.raw_data(content);
        let blocks: Vec<u32> = content
            .chunks(self.block_size)
            .map(|chunk| chunk.len() as u32 | 1 << 24)
            .collect();
        self.file_inode(start, content.len() as u32, (NONE, 0), &blocks)
    }

    pub fn symlink(&mut self, target: &[u8]) -> u64 {
        let mut fields = 1_u32.to_le_bytes().to_vec();
        fields.extend((target.len() as u32).to_le_bytes());
        fields.extend(target);
        self.raw_inode(3, 0o777, &fields)
    }

    /// The listing of `entries` (name, type, inode reference), each run
    /// behind its header.
    pub fn listing(entries: &[(&[u8], u16, u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut rest = entries;
        while let Some((_, _, first)) = rest.first() {
            let block = first >> 16;
            let count = rest
                .iter()
                .take(256)
                .take_while(|(_, _, inode)| inode >> 16 == block)
                .count();
            out.extend((count as u32 - 1).to_le_bytes());
            out.extend((block as u32).to_le_bytes());
            out.extend(1_u32.to_le_bytes());
            for (name, kind, inode) in &rest[..count] {
                for value in [*inode as u16, 0, *kind, name.len() as u16 - 1] {
                    out.extend(value.to_le_bytes());
                }
                out.extend(*name);
            }
            rest = &rest[count..];
        }
        out
    }

    /// A folder with `entries`.
    pub fn dir(&mut self, entries: &[(&[u8], u16, u64)]) -> u64 {
        let listing = Self::listing(entries);
        let size = listing.len() as u32 + 3;
        self.raw_dir(&listing, size)
    }

    /// A folder whose listing is `listing` and whose inode says `size`.
    pub fn raw_dir(&mut self, listing: &[u8], size: u32) -> u64 {
        let place = reference(self.dirs.len());
        self.dirs.extend(listing);
        // An extended folder inode: links, size, block, parent, index count,
        // offset, xattrs.
        let mut fields = 2_u32.to_le_bytes().to_vec();
        fields.extend(size.to_le_bytes());
        fields.extend(((place >> 16) as u32).to_le_bytes());
        fields.extend(1_u32.to_le_bytes());
        fields.extend(0_u16.to_le_bytes());
        fields.extend((place as u16).to_le_bytes());
        fields.extend(NONE.to_le_bytes());
        self.raw_inode(8, 0o755, &fields)
    }

    /// The image with the root folder `root`.
    pub fn finish(&self, root: u64) -> Vec<u8> {
        let mut image = self.data.clone();
        let inode_table = image.len() as u64;
        image.extend(metadata(&self.inodes));
        let directory_table = image.len() as u64;
        // Never empty: a table has at least one block.
        let mut dirs = self.dirs.clone();
        if dirs.is_empty() {
            dirs.push(0);
        }
        image.extend(metadata(&dirs));
        let mut table = |payload: Vec<u8>| {
            let blocks = payload.len().div_ceil(BLOCK);
            let start = image.len();
            image.extend(metadata(&payload));
            let index = image.len() as u64;
            for block in 0..blocks {
                image.extend(((start + block * (BLOCK + 2)) as u64).to_le_bytes());
            }
            index
        };
        let mut entries = Vec::new();
        for (start, size) in &self.fragments {
            entries.extend(start.to_le_bytes());
            entries.extend(size.to_le_bytes());
            entries.extend([0; 4]);
        }
        let fragment_table = if entries.is_empty() {
            u64::MAX
        } else {
            table(entries)
        };
        let id_table = table(self.ids.iter().flat_map(|id| id.to_le_bytes()).collect());
        let mut head = b"hsqs".to_vec();
        head.extend(10_u32.to_le_bytes());
        head.extend(1_704_164_646_u32.to_le_bytes());
        head.extend((self.block_size as u32).to_le_bytes());
        head.extend((self.fragments.len() as u32).to_le_bytes());
        for value in [
            self.compression,
            self.block_size.trailing_zeros() as u16,
            0,
            self.ids.len() as u16,
            4,
            0,
        ] {
            head.extend(value.to_le_bytes());
        }
        for value in [
            root,
            image.len() as u64,
            id_table,
            u64::MAX,
            inode_table,
            directory_table,
            fragment_table,
            u64::MAX,
        ] {
            head.extend(value.to_le_bytes());
        }
        image[..96].copy_from_slice(&head);
        image
    }
}

/// An image with `readme.txt` and `docs/leaf.txt`.
pub fn sample() -> Vec<u8> {
    let mut image = SquashBuilder::new(4096);
    let readme = image.file(b"hello from the builder\n");
    let leaf = image.file(b"leaf\n");
    let docs = image.dir(&[(b"leaf.txt", FILE, leaf)]);
    let root = image.dir(&[(b"docs", DIR, docs), (b"readme.txt", FILE, readme)]);
    image.finish(root)
}
