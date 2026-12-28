//! Encrypted volumes of disk images: the decrypting (and, for unlocked QCOW2
//! LUKS and VDI images, encrypting) layer and the
//! plug-in point for encryption formats ([`EncryptedVolume`], registered in
//! [`ENCRYPTIONS`]): LUKS1 and LUKS2 ([`luks`]) and `BitLocker` ([`bitlocker`]).
//!
//! # The decrypting layer
//!
//! A [`SectorCipher`] decrypts one encryption sector in place given the number
//! its IV is made from. [`Decryption`] adds the layout: the sector size (512
//! to 4096 bytes), the bytes one IV number stands for (512, or the sector size
//! for dm-crypt's "large IV" sectors) and an IV offset; it decrypts any
//! sector-aligned run of bytes (LUKS counts IVs in 512-byte units whatever
//! the sector size, as dm-crypt does). It is used at two levels:
//!
//! - above a partition (LUKS, BitLocker): [`DecryptingReader`] is a
//!   `Read + Seek` over the encrypted payload of a volume whose offset 0 is the
//!   first decrypted byte, so the decrypted volume feeds the file-system
//!   drivers ([`super::FsDriver`]) unchanged. A cipher may also say where
//!   each sector is stored ([`SectorCipher::placement`]): `BitLocker` reads its
//!   first sectors from where it moved them, shows its metadata as zeros and
//!   leaves the part it has not encrypted yet in plain;
//!   Unlocked LUKS and `BitLocker` volumes are written through an
//!   [`encrypting::EncryptingDevice`] ([`EncryptedVolume::writes`];
//!   `BitLocker` writes honour the same placement, and a volume may still
//!   refuse writes: [`SectorCipher::write_refusal`]);
//! - inside a container (QCOW2 encryption): a container whose image is
//!   encrypted returns its disk locked ([`super::Disk::locked`] with a
//!   [`LockedImage`]: the container unlock hook); once unlocked
//!   ([`super::Disk::unlocked`]) the [`super::DiskReader`] decrypts every
//!   byte read from the image (`Backing::Image` extents) with IV numbers
//!   counted from the start of the logical disk or of the image file
//!   ([`IvNumbers`]), while unallocated ranges still read as zeros. Extents
//!   of such a disk must cover whole encryption sectors (clusters do).
//!
//! # Encryption formats
//!
//! An [`EncryptedVolume`] recognises its header from the first bytes of a
//! volume ([`EncryptedVolume::identify`], cheap: it runs for every partition)
//! and, when the volume is entered, reads and checks the header
//! ([`EncryptedVolume::open`]) into a [`LockedVolume`] that unlocks with a
//! password ([`LockedVolume::unlock`]: [`UnlockError::WrongPassword`] when no
//! keyslot accepts it) into the [`Decryption`] of its payload
//! ([`LockedVolume::payload`]); a volume that opens without a password
//! (`BitLocker` with a clear key, suspended) says so
//! ([`LockedVolume::needs_password`]) and is never asked for one. Adding a
//! format (VDI and QCOW2 use the container hook, [`LockedImage`], instead) is
//! one new file in this folder implementing both traits and one entry in
//! [`ENCRYPTIONS`]. The crates every planned
//! format needs are dependencies already: `aes`, `xts-mode`, `cbc` (AES-XTS,
//! AES-CBC), `ccm` (AES-CCM: `BitLocker` key protectors), `hmac`, `pbkdf2`,
//! `sha1`/`sha2` (PBKDF2, the SHA-256 key stretching), `argon2`,
//! `serde_json` (LUKS2 metadata), `zeroize`; plain AES block encryption (ECB,
//! the Elephant diffuser's sector keys) is the `aes` crate itself.
//!
//! # Security
//!
//! Keys live in AES key schedules and [`Zeroizing`] buffers, zeroized when
//! dropped; `Debug` of ciphers, KDF parameters and locked volumes never shows
//! key material, and no error text holds any. Passwords are never stored by
//! this module: unlocked keys are kept in memory only, in the [`KeyCache`] of
//! the archive file system, until the program ends or the user forgets the
//! archive passwords. Key derivation is bounded ([`kdf::KdfLimits`]): PBKDF2
//! rounds (and cancellable while running), Argon2 memory and passes (Argon2
//! cannot be interrupted once started). Headers are hostile input: sizes and
//! counts are bounded before anything is allocated, and failures are errors,
//! never panics.
use crate::i18n::gettext;
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use zeroize::Zeroizing;

use super::filesystem::VolumeProbe;
use super::{DiskError, invalid};
use crate::archive::fat::Region;
use crate::n_;
use crate::vfs::{CancelToken, ReadSeek};

// Used by the readers that follow (VDI); kept as a dependency so that adding
// them changes no lock file.
use pbkdf2 as _;

pub mod bitlocker;
pub mod cipher;
pub mod efs;
pub mod encrypting;
pub mod fscrypt;
pub mod kdf;
pub mod luks;

pub use cipher::CipherSpec;
pub use kdf::{Hash, Kdf, KdfLimits};

/// The encryption formats, asked in this order.
pub static ENCRYPTIONS: &[&dyn EncryptedVolume] = &[&luks::Luks, &bitlocker::BitLocker];

/// Most bytes of one encryption sector.
pub const MAX_SECTOR: u32 = 4096;
/// Most bytes [`DecryptingReader`] and [`Decryption::read_at`] decrypt per read.
pub const MAX_READ: usize = 1 << 20;

/// Why data cannot be written with a cipher that only decrypts.
pub const ENCRYPT_UNSUPPORTED: &str = n_!("this encryption cannot be written");

/// Refused: a header the reader does not understand.
pub const DAMAGED_HEADER: &str = n_!("the header of this encrypted volume is damaged");

/// An encrypted volume that cannot be opened for `reason` (a message id),
/// with any password: refused as encrypted, for the diagnosis page.
pub(crate) fn refused(reason: &'static str) -> DiskError {
    refused_with(gettext(reason))
}

/// [`refused`] with a translated `message`.
pub(crate) fn refused_with(message: String) -> DiskError {
    DiskError::Refused(Box::new(super::Refusal {
        category: super::Category::Encrypted,
        message,
        items: Vec::new(),
        facts: Vec::new(),
    }))
}

pub(crate) fn invalid_header() -> DiskError {
    invalid(DAMAGED_HEADER)
}

/// Decrypts (and, for writers, encrypts) the sectors of an encrypted volume
/// or disk.
pub trait SectorCipher: Send + Sync + fmt::Debug {
    /// Decrypts `data` (one encryption sector, a multiple of 16 bytes) in
    /// place; `sector` is the number its IV is made from.
    fn decrypt(&self, sector: u64, data: &mut [u8]);

    /// Whether [`SectorCipher::encrypt`] works: writers refuse ciphers that
    /// cannot encrypt before they change anything.
    fn can_encrypt(&self) -> bool {
        false
    }

    /// Encrypts `data` (one encryption sector, a multiple of 16 bytes) in
    /// place with the IV of `sector`, the inverse of
    /// [`SectorCipher::decrypt`]. `false` (and `data` left as it may be:
    /// never write it) when the cipher cannot encrypt or `data` is not whole
    /// AES blocks.
    fn encrypt(&self, sector: u64, data: &mut [u8]) -> bool {
        let _ = (sector, data);
        false
    }

    /// Why the volume this cipher belongs to must not be written although
    /// it can encrypt (a message id): a `BitLocker` volume that is suspended
    /// or whose conversion is not complete. Writers refuse it before they
    /// change anything; `None` by default.
    fn write_refusal(&self) -> Option<&'static str> {
        None
    }

    /// Why the `len` bytes at `offset` of the decrypted volume must not be
    /// written (a message id), for ciphers that move sectors
    /// ([`SectorCipher::placement`]): a range that holds a sector reading as
    /// zeros (metadata) or stored in plain. A write is checked whole before
    /// any of it is written; `None` by default.
    fn range_refusal(&self, offset: u64, len: u64) -> Option<&'static str> {
        let _ = (offset, len);
        None
    }

    /// Whether [`SectorCipher::placement`] ever puts a sector elsewhere than
    /// encrypted in place (readers then look at every sector).
    fn moves_sectors(&self) -> bool {
        false
    }

    /// How the sector at byte `offset` of the encrypted range is stored (a
    /// multiple of the sector size): encrypted in place, by default. Only
    /// [`DecryptingReader`] honours it ([`Decryption::read_at`], used inside
    /// containers, does not).
    fn placement(&self, offset: u64) -> Placement {
        Placement::Encrypted(offset)
    }
}

/// Where the bytes of a sector come from ([`SectorCipher::placement`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Encrypted, at this byte of the encrypted range (the IV comes from it).
    Encrypted(u64),
    /// In plain, at this byte of the encrypted range.
    Plain(u64),
    /// Reads as zeros (metadata hidden from the decrypted volume).
    Zero,
}

/// A [`SectorCipher`] with its sector layout. Cheap to clone; `Debug` shows
/// the layout and the cipher's name only.
#[derive(Clone, Debug)]
pub struct Decryption {
    pub cipher: Arc<dyn SectorCipher>,
    /// Bytes per encryption sector: a power of two from 512 to [`MAX_SECTOR`].
    pub sector_size: u32,
    /// Bytes one IV number stands for: 512 (dm-crypt's default, LUKS1 and
    /// LUKS2), or `sector_size` ("large IV" sectors).
    pub iv_unit: u32,
    /// Added to every IV number (LUKS2 `iv_tweak`).
    pub iv_offset: u64,
}

impl Decryption {
    /// Whether the layout is one this module can decrypt.
    pub fn is_valid(&self) -> bool {
        self.sector_size.is_power_of_two()
            && (512..=MAX_SECTOR).contains(&self.sector_size)
            && (self.iv_unit == 512 || self.iv_unit == self.sector_size)
    }

    /// Decrypts `data` in place: whole sectors starting at byte `offset` of
    /// the encrypted range (a multiple of the sector size).
    pub fn decrypt_at(&self, offset: u64, data: &mut [u8]) {
        let size = self.sector_size as usize;
        for (index, sector) in (0_u64..).zip(data.chunks_exact_mut(size)) {
            let byte = offset + index * u64::from(self.sector_size);
            let number = self
                .iv_offset
                .wrapping_add(byte / u64::from(self.iv_unit.max(1)));
            self.cipher.decrypt(number, sector);
        }
    }

    /// Encrypts `data` in place: whole sectors starting at byte `offset` of
    /// the encrypted range (a multiple of the sector size), the inverse of
    /// [`Decryption::decrypt_at`]. Fails, with `data` not to be written, when
    /// the cipher cannot encrypt or `offset` and `data` are not whole
    /// sectors.
    pub fn encrypt_at(&self, offset: u64, data: &mut [u8]) -> io::Result<()> {
        let size = self.sector_size;
        if !self.is_valid()
            || !offset.is_multiple_of(u64::from(size))
            || !data.len().is_multiple_of(size as usize)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::i18n::gettext("encrypted data must be written in whole sectors"),
            ));
        }
        for (index, sector) in (0_u64..).zip(data.chunks_exact_mut(size as usize)) {
            let byte = offset + index * u64::from(size);
            let number = self
                .iv_offset
                .wrapping_add(byte / u64::from(self.iv_unit.max(1)));
            if !self.cipher.encrypt(number, sector) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    crate::i18n::gettext(ENCRYPT_UNSUPPORTED),
                ));
            }
        }
        Ok(())
    }

    /// Whether writers can encrypt with it ([`Decryption::encrypt_at`]).
    pub fn can_encrypt(&self) -> bool {
        self.is_valid() && self.cipher.can_encrypt()
    }

    /// Reads decrypted bytes of the encrypted range at `position` into
    /// `buffer` from `file`, where the sector holding `position` starts at
    /// `file` offset `at - position % sector_size`. Returns how many bytes
    /// it read (at least one for a non-empty buffer; whole sectors are read
    /// from `file`, so the extent holding `position` must cover them).
    pub fn read_at(
        &self,
        file: &mut dyn ReadSeek,
        at: u64,
        position: u64,
        buffer: &mut [u8],
    ) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let size = u64::from(self.sector_size);
        let head = position % size;
        let start = at
            .checked_sub(head)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad encrypted extent"))?;
        let wanted = (buffer.len() as u64).min(MAX_READ as u64);
        let sectors = (head + wanted).div_ceil(size);
        // At most MAX_READ plus a sector.
        let len = usize::try_from(sectors * size).unwrap_or(MAX_READ);
        let mut sectors = Zeroizing::new(vec![0; len]);
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut sectors)?;
        self.decrypt_at(position - head, &mut sectors);
        let head = usize::try_from(head).unwrap_or(0);
        let count = usize::try_from(wanted).unwrap_or(0);
        buffer[..count].copy_from_slice(&sectors[head..head + count]);
        Ok(count)
    }
}

/// `Read + Seek` over the decrypted bytes of an encrypted range of `inner`
/// (offset 0 is the first byte of the range, `len` bytes, whole sectors).
pub struct DecryptingReader<R> {
    inner: R,
    /// Where the encrypted range starts in `inner`.
    start: u64,
    len: u64,
    decryption: Decryption,
    position: u64,
}

impl<R> fmt::Debug for DecryptingReader<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DecryptingReader")
            .field("start", &self.start)
            .field("len", &self.len)
            .field("decryption", &self.decryption)
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek> DecryptingReader<R> {
    /// The decrypted bytes of `region` of `inner` (cut to whole sectors).
    pub fn new(inner: R, region: Region, decryption: Decryption) -> Self {
        let size = u64::from(decryption.sector_size.max(1));
        Self {
            inner,
            start: region.offset,
            len: region.len - region.len % size,
            decryption,
            position: 0,
        }
    }

    /// The decrypted size.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// `inner` as a [`ReadSeek`] (for [`Decryption::read_at`]).
struct Plain<'a, R>(&'a mut R);

impl<R: Read> Read for Plain<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl<R: Seek> Seek for Plain<'_, R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.0.seek(from)
    }
}

impl<R: Read + Seek> DecryptingReader<R> {
    /// Reads whole sectors from `position` into `buffer` (at most
    /// [`MAX_READ`] bytes), each as [`SectorCipher::placement`] says.
    fn read_placed(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad encrypted volume");
        let size = u64::from(self.decryption.sector_size);
        let head = self.position % size;
        let first = self.position - head;
        let wanted = (buffer.len() as u64).min(MAX_READ as u64);
        let count = (head + wanted).div_ceil(size);
        let len = usize::try_from(count * size).map_err(|_| bad())?;
        let mut sectors = Zeroizing::new(vec![0; len]);
        let start = self.start.checked_add(first).ok_or_else(bad)?;
        self.inner.seek(SeekFrom::Start(start))?;
        self.inner.read_exact(&mut sectors)?;
        let unit = usize::try_from(size).map_err(|_| bad())?;
        for (index, sector) in (0_u64..).zip(sectors.chunks_exact_mut(unit)) {
            let offset = first + index * size;
            let placement = self.decryption.cipher.placement(offset);
            let at = match placement {
                Placement::Zero => {
                    sector.fill(0);
                    continue;
                }
                Placement::Encrypted(at) | Placement::Plain(at) => at,
            };
            if at != offset {
                // Stored elsewhere in the range (whole sectors inside it).
                if at % size != 0 || at.checked_add(size).is_none_or(|end| end > self.len) {
                    return Err(bad());
                }
                let from = self.start.checked_add(at).ok_or_else(bad)?;
                self.inner.seek(SeekFrom::Start(from))?;
                self.inner.read_exact(sector)?;
            }
            if let Placement::Encrypted(at) = placement {
                self.decryption.decrypt_at(at, sector);
            }
        }
        let head = usize::try_from(head).map_err(|_| bad())?;
        let count = usize::try_from(wanted).map_err(|_| bad())?;
        buffer[..count].copy_from_slice(&sectors[head..head + count]);
        Ok(count)
    }
}

impl<R: Read + Seek> Read for DecryptingReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.len {
            return Ok(0);
        }
        let left = usize::try_from(self.len - self.position).unwrap_or(usize::MAX);
        let len = buffer.len().min(left);
        if self.decryption.cipher.moves_sectors() {
            let count = self.read_placed(&mut buffer[..len])?;
            self.position += count as u64;
            return Ok(count);
        }
        let at = self
            .start
            .checked_add(self.position)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad encrypted volume"))?;
        let count = self.decryption.read_at(
            &mut Plain(&mut self.inner),
            at,
            self.position,
            &mut buffer[..len],
        )?;
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for DecryptingReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        let target =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        self.position = target;
        Ok(target)
    }
}

/// Why unlocking failed.
#[derive(Debug, thiserror::Error)]
pub enum UnlockError {
    /// No keyslot opens with the password.
    #[error("{}", crate::i18n::gettext("wrong password"))]
    WrongPassword,
    /// The volume cannot be unlocked at all (damaged, unsupported, above the
    /// KDF limits, cancelled, unreadable).
    #[error(transparent)]
    Disk(#[from] DiskError),
}

impl From<io::Error> for UnlockError {
    fn from(error: io::Error) -> Self {
        Self::Disk(DiskError::Io(error))
    }
}

/// An encryption format.
pub trait EncryptedVolume: Send + Sync {
    /// Stable id (`luks`).
    fn id(&self) -> &'static str;
    /// The format among the recognised file systems (its facts for a
    /// diagnosis).
    fn recognised(&self) -> super::Recognised;
    /// The display name of the format in the volume (`LUKS2`), or `None`
    /// when it is not this format. Reads [`VolumeProbe::head`] only (or a few
    /// small ranges).
    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>>;
    /// Whether an image whose first bytes are `head` (up to
    /// [`super::HEAD_BYTES`]) is one whole encrypted volume of this format
    /// without a partition table (a bare LUKS image).
    fn bare_volume(&self, head: &[u8], len: u64) -> bool;
    /// Reads and checks the header of the volume `volume` of `len` bytes
    /// (no password yet).
    fn open(&self, volume: &mut dyn ReadSeek, len: u64)
    -> Result<Box<dyn LockedVolume>, DiskError>;

    /// What the header says (version, cipher, key protectors), for previews
    /// and diagnoses: never asks for a password, reads a few small ranges.
    /// Damaged headers give fewer facts, not an error.
    fn facts(&self, _probe: &mut VolumeProbe<'_>) -> io::Result<Vec<super::Fact>> {
        Ok(Vec::new())
    }
    /// Whether the files of an unlocked volume of this format can be changed
    /// (through an [`encrypting::EncryptingDevice`]): `false` by default.
    fn writes(&self) -> bool {
        false
    }
}

/// The checked header of an encrypted volume.
pub trait LockedVolume: Send + Sync + fmt::Debug {
    /// Where the encrypted payload lies in the volume.
    fn payload(&self) -> Region;
    /// A digest of everything in the header that unlocking depends on (for
    /// [`KeyCache`]: a changed header unlocks again).
    fn header_digest(&self) -> [u8; 32];
    /// Whether unlocking needs a password: `false` for a volume whose key is
    /// stored in the clear (it unlocks with any password, an empty one too).
    fn needs_password(&self) -> bool {
        true
    }
    /// Unlocks with `password`: tries every keyslot it may open (bounded
    /// key derivation, honouring `cancel` between keyslots and inside
    /// PBKDF2), reading key material from `volume`.
    fn unlock(
        &self,
        volume: &mut dyn ReadSeek,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Decryption, UnlockError>;
}

/// How the IV numbers of an encrypted disk image are counted
/// ([`super::Disk::unlocked`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IvNumbers {
    /// From the start of the logical disk (QCOW2 legacy AES).
    Logical,
    /// From the start of the image file: the encrypted bytes' own offset
    /// (QCOW2 LUKS: QEMU's "physical offsets").
    Image,
}

/// The encryption of a whole disk image (container-level encryption: QCOW2,
/// VDI), found by the container while opening the image and
/// attached to its disk ([`super::Disk::locked`]). The partition table
/// cannot be read before the image is unlocked: [`LockedImage::unlock`]
/// turns a password into the [`Decryption`] that [`super::Disk::unlocked`]
/// applies to every byte read from the image. `Debug` never shows key
/// material.
pub trait LockedImage: Send + Sync + fmt::Debug {
    /// The encryption format, for display (`LUKS1`, `AES`; not translated).
    fn name(&self) -> &'static str;
    /// A digest of everything unlocking depends on (for [`KeyCache`]: a
    /// changed header unlocks again).
    fn header_digest(&self) -> [u8; 32];
    /// How IV numbers are counted.
    fn iv_numbers(&self) -> IvNumbers;
    /// What the header says (cipher, key derivation), for diagnoses.
    fn facts(&self) -> Vec<super::Fact> {
        Vec::new()
    }
    /// A flag for previews ("Encrypted (AES-XTS-256)", marked with `n_!`)
    /// when the container's header does not say it itself (a VDI image).
    fn note(&self) -> Option<&'static str> {
        None
    }
    /// Unlocks with `password`, reading key material from `image` (image
    /// file 0); `disk` is the locked disk (formats without a key check read
    /// it decrypted to tell a wrong password: [`looks_decrypted`]).
    /// [`UnlockError::WrongPassword`] when the password does not open it.
    fn unlock(
        &self,
        disk: &super::Disk,
        image: &mut dyn ReadSeek,
        password: &[u8],
        cancel: &CancelToken,
    ) -> Result<Decryption, UnlockError>;
}

/// Refused: an encrypted disk image read without its password (never shown
/// when the image is opened in a panel, which asks for it).
pub const LOCKED_IMAGE_MESSAGE: &str = n_!("the disk image is encrypted: a password is needed");
/// Why an encrypted disk image is read-only while it is locked (or its
/// encryption cannot be written).
pub const IMAGE_WRITE_MESSAGE: &str =
    // Translators: shown for the files inside an encrypted disk image.
    n_!("Encrypted disk images cannot be changed yet");

/// The refusal of the locked image `lock` read without a password.
pub fn locked_refusal(lock: &dyn LockedImage) -> DiskError {
    DiskError::Refused(Box::new(super::Refusal {
        category: super::Category::Encrypted,
        message: gettext(LOCKED_IMAGE_MESSAGE),
        items: vec![super::Item::new("encryption", lock.name())],
        facts: lock.facts(),
    }))
}

/// Whether the unlocked `disk` (read from `image`) starts with something the
/// reader recognises: a partition table, a boot sector signature or a file
/// system. Formats without a key check tell a wrong password so; first bytes
/// that are all zeros (unallocated: zeros whatever the key) count as
/// recognised.
pub fn looks_decrypted(disk: &super::Disk, image: &mut dyn ReadSeek) -> Result<bool, UnlockError> {
    if disk.size == 0 {
        return Ok(true);
    }
    let mut reader = disk.reader(image);
    let len = usize::try_from(disk.size.min(super::HEAD_BYTES as u64)).unwrap_or(0);
    let mut head = vec![0; len];
    reader.read_exact(&mut head)?;
    if head.iter().all(|byte| *byte == 0)
        || super::partition::is_mbr(&head, disk.size)
        || head.get(510..512) == Some(&[0x55, 0xAA])
    {
        return Ok(true);
    }
    let file_system = super::identify(&mut reader, Region::whole(disk.size))?;
    Ok(file_system != super::FileSystem::Unknown)
}

/// The format whose header is in the volume, if any: the format and the name
/// it gave.
pub fn identify(
    probe: &mut VolumeProbe<'_>,
) -> io::Result<Option<(&'static dyn EncryptedVolume, &'static str)>> {
    for format in ENCRYPTIONS {
        if let Some(name) = format.identify(probe)? {
            return Ok(Some((*format, name)));
        }
    }
    Ok(None)
}

/// Whether an image starting with `head` is a bare encrypted volume.
pub fn is_bare_volume(head: &[u8], len: u64) -> bool {
    ENCRYPTIONS
        .iter()
        .any(|format| format.bare_volume(head, len))
}

/// The id of an unlocked volume in the [`KeyCache`]: the image, the volume
/// and its header.
pub fn key_id(location: &crate::Location, region: Region, header: &[u8; 32]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(location.to_string().as_bytes());
    hasher.update([0]);
    hasher.update(region.offset.to_le_bytes());
    hasher.update(region.len.to_le_bytes());
    hasher.update(header);
    hasher.finalize().into()
}

/// The most unlocked keys a [`KeyCache`] keeps.
pub const MAX_KEYS: usize = 32;

/// Unlocked volumes of the running program, by an id the caller makes from
/// the image, the volume and [`LockedVolume::header_digest`]: in memory only
/// (keys zeroized when the last reader drops them), bounded, cleared when
/// the user forgets the archive passwords.
#[derive(Default)]
pub struct KeyCache {
    keys: Mutex<VecDeque<([u8; 32], Decryption)>>,
}

impl fmt::Debug for KeyCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.keys.lock().map_or(0, |keys| keys.len());
        formatter
            .debug_struct("KeyCache")
            .field("keys", &count)
            .finish()
    }
}

impl KeyCache {
    pub fn get(&self, id: &[u8; 32]) -> Option<Decryption> {
        let keys = self.keys.lock().ok()?;
        keys.iter()
            .find(|(key, _)| key == id)
            .map(|(_, decryption)| decryption.clone())
    }

    pub fn insert(&self, id: [u8; 32], decryption: Decryption) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.retain(|(key, _)| *key != id);
            keys.push_front((id, decryption));
            keys.truncate(MAX_KEYS);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.clear();
        }
    }
}

#[cfg(test)]
mod tests;
