//! fscrypt in ext4 (the `encrypt` feature): the encryption context of an
//! inode (extended attribute index 9, name `c`), encrypted link targets, and
//! the reader of encrypted files (whole blocks decrypted by data unit, holes
//! and unwritten extents as zeros). The cryptography is in
//! [`crate::archive::vdisk::crypt::fscrypt`].
use std::io::{self, Read, Seek};
use std::sync::Arc;

use zeroize::Zeroizing;

use super::super::crypt::fscrypt::{
    CONTEXT_V2_LEN, Context, FileCipher, FolderKey, MIN_NAME, Use, nokey_name,
};
use super::super::{DiskError, invalid, le16};
use super::blocks::Blocks;
use super::file::io_error;
use super::inode::{ENCRYPT_FL, INLINE_DATA_FL, Inode};
use super::map::{Mapping, map};
use super::superblock::Superblock;
use super::xattr;

/// The name index of the encryption context.
const CONTEXT_INDEX: u8 = 9;

fn damaged() -> DiskError {
    invalid(crate::n_!(
        "the encryption policy of an encrypted folder is damaged"
    ))
}

/// The encryption context of `inode`, if it is encrypted (an encrypted inode
/// without one is damaged).
pub(super) fn context<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
) -> Result<Option<Context>, DiskError> {
    if !inode.has(ENCRYPT_FL) {
        return Ok(None);
    }
    let value = xattr::find_value(sb, blocks, inode, CONTEXT_INDEX, b"c", CONTEXT_V2_LEN)?
        .ok_or_else(damaged)?;
    Context::parse(&value).map(Some)
}

/// The size of a data unit of `context` on `sb`: the block size, or the
/// smaller size a v2 context sets.
fn data_unit(sb: &Superblock, context: &Context) -> Result<u64, DiskError> {
    let log2 = context.policy.log2_data_unit;
    if log2 == 0 {
        return Ok(sb.block_size);
    }
    let size = 1_u64.checked_shl(u32::from(log2)).ok_or_else(damaged)?;
    if !(16..=sb.block_size).contains(&size) {
        return Err(damaged());
    }
    Ok(size)
}

/// The stored (encrypted) target of the encrypted link `stored`: its length
/// (16 bits) and that many bytes, at least an AES block.
pub(super) fn link_ciphertext(stored: &[u8]) -> Result<&[u8], DiskError> {
    if stored.len() < 2 {
        return Err(damaged());
    }
    let len = usize::from(le16(stored, 0));
    let ciphertext = stored.get(2..2 + len).ok_or_else(damaged)?;
    if ciphertext.len() < MIN_NAME {
        return Err(damaged());
    }
    Ok(ciphertext)
}

/// The target of the encrypted link `inode` (number `number`, context
/// `context`) stored as `stored`: decrypted with `key`, or its no-key name.
pub(super) fn link_target(
    sb: &Superblock,
    stored: &[u8],
    number: u32,
    context: &Context,
    key: Option<&FolderKey>,
) -> Result<Vec<u8>, DiskError> {
    let ciphertext = link_ciphertext(stored)?;
    match key {
        Some(key) => {
            let cipher = key.cipher(Use::Names, &context.nonce, number, &sb.uuid)?;
            let target = cipher.decrypt_name(ciphertext)?;
            if target.is_empty() {
                return Err(damaged());
            }
            Ok(target)
        }
        // The kernel passes no folder hash for link targets.
        None => Ok(nokey_name(0, 0, ciphertext).into_bytes()),
    }
}

/// An encrypted file of an ext volume, streamed decrypted.
pub(super) struct DecryptingReader<R> {
    sb: Arc<Superblock>,
    blocks: Blocks<R>,
    inode: Inode,
    cipher: FileCipher,
    unit: u64,
    /// The decrypted block `current`.
    buffer: Zeroizing<Vec<u8>>,
    current: Option<u64>,
    /// The last mapping: the logical block it starts at and where it lies.
    run: Option<(u64, Mapping)>,
    position: u64,
}

impl<R: Read + Seek> DecryptingReader<R> {
    /// The reader of the encrypted file `inode` (number `number`, context
    /// `context`) with `key`.
    pub fn new(
        sb: Arc<Superblock>,
        blocks: Blocks<R>,
        inode: Inode,
        number: u32,
        context: &Context,
        key: &FolderKey,
    ) -> Result<Self, DiskError> {
        if inode.has(INLINE_DATA_FL) {
            return Err(damaged());
        }
        let unit = data_unit(&sb, context)?;
        let cipher = key.cipher(Use::Contents, &context.nonce, number, &sb.uuid)?;
        let size = usize::try_from(sb.block_size).map_err(|_| damaged())?;
        Ok(Self {
            sb,
            blocks,
            inode,
            cipher,
            unit,
            buffer: Zeroizing::new(vec![0; size]),
            current: None,
            run: None,
            position: 0,
        })
    }

    /// Reads and decrypts the logical block `logical` into the buffer.
    fn load(&mut self, logical: u64) -> Result<(), DiskError> {
        let mapping = match self.run {
            Some((start, mapping)) if logical >= start && logical - start < mapping.len() => {
                (start, mapping)
            }
            _ => {
                let mapping = map(&self.sb, &mut self.blocks, &self.inode, logical)?;
                self.run = Some((logical, mapping));
                (logical, mapping)
            }
        };
        match mapping {
            (_, Mapping::Zeros { .. }) => self.buffer.fill(0),
            (start, Mapping::Data { physical, .. }) => {
                let at = physical.checked_add(logical - start).ok_or_else(damaged)?;
                self.blocks.read(at, &mut self.buffer)?;
                let unit = usize::try_from(self.unit).map_err(|_| damaged())?;
                let first = logical
                    .checked_mul(self.sb.block_size / self.unit)
                    .ok_or_else(damaged)?;
                for (index, data) in (first..).zip(self.buffer.chunks_exact_mut(unit)) {
                    self.cipher.decrypt_unit(index, data)?;
                }
            }
        }
        self.current = Some(logical);
        Ok(())
    }
}

impl<R: Read + Seek> Read for DecryptingReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let left = self.inode.size.saturating_sub(self.position);
        if left == 0 || out.is_empty() {
            return Ok(0);
        }
        let size = self.sb.block_size;
        let logical = self.position / size;
        if self.current != Some(logical) {
            self.load(logical).map_err(io_error)?;
        }
        let within = self.position % size;
        let count = (size - within).min(left).min(out.len() as u64);
        // At most a block: fits usize.
        let (within, count) = (
            usize::try_from(within).unwrap_or(0),
            usize::try_from(count).unwrap_or(0),
        );
        out[..count].copy_from_slice(&self.buffer[within..within + count]);
        self.position += count as u64;
        Ok(count)
    }
}
