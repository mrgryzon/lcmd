//! Writing into an unlocked encrypted volume (LUKS1, LUKS2, `BitLocker`): an
//! [`EncryptingDevice`] is the decrypted payload of the volume as a device of
//! its own, over the device the volume lies on (a partition, a logical
//! volume, a bare image: [`super::super::filesystem::VolumeDevice`]), so the
//! file-system writers change it unchanged.
//!
//! Reads decrypt whole sectors ([`Decryption::read_at`]). Writes are whole
//! encryption sectors (512 to 4096 bytes): the sectors a write covers only in
//! part are read and decrypted, the new bytes merged in, every sector
//! encrypted again with its own IV and written back in place
//! ([`super::super::device::write_sealed`], with a [`Zeroizing`] buffer). A
//! write is checked whole before any of it is written: it must end inside the
//! payload, so the header and keyslots (before the payload) and whatever
//! follows the volume are never written. A torn write spoils at worst the
//! encryption sectors it was writing, as dm-crypt's would.
//!
//! Ciphers that store sectors elsewhere than in place (`BitLocker`:
//! [`super::SectorCipher::moves_sectors`]) are read and written where
//! [`super::SectorCipher::placement`] puts each sector, with the IVs of that
//! place, as [`super::DecryptingReader`] reads them; a write that touches a
//! sector not stored encrypted (metadata, a part in plain:
//! [`super::SectorCipher::range_refusal`]) is refused whole before anything
//! is written. A volume whose cipher refuses writes
//! ([`super::SectorCipher::write_refusal`]: a suspended `BitLocker` volume, or
//! one whose conversion is not complete) gets no device.
//!
//! The key stays in the [`Decryption`]'s cipher (zeroized when the last
//! clone is dropped); `Debug` shows the layout only.
//!
//! [`Zeroizing`]: zeroize::Zeroizing
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};

use super::super::device::{ImageFile, Sealed, write_sealed};
use super::super::filesystem::VolumeDevice;
use super::{DecryptingReader, Decryption, ENCRYPT_UNSUPPORTED, MAX_READ, Placement};
use crate::archive::fat::Region;
use crate::i18n::gettext;

/// Refused: a write that would leave the encrypted payload.
const OUTSIDE_MESSAGE: &str = crate::n_!("write outside the encrypted volume");

/// The decrypted payload `region` of the device `inner` (offset 0 is its
/// first decrypted byte; it is cut to whole sectors), written encrypted.
pub struct EncryptingDevice {
    inner: Box<dyn VolumeDevice>,
    /// Where the payload starts in `inner`.
    start: u64,
    /// Its size: whole sectors.
    len: u64,
    decryption: Decryption,
    position: u64,
}

impl fmt::Debug for EncryptingDevice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EncryptingDevice")
            .field("start", &self.start)
            .field("len", &self.len)
            .field("decryption", &self.decryption)
            .finish_non_exhaustive()
    }
}

impl EncryptingDevice {
    /// The payload `region` of `inner`, encrypted with `decryption`. Fails
    /// when the cipher cannot encrypt or refuses writes
    /// ([`super::SectorCipher::write_refusal`]), when the layout is invalid,
    /// or when `region` does not lie inside `inner`.
    pub fn new(
        mut inner: Box<dyn VolumeDevice>,
        region: Region,
        decryption: Decryption,
    ) -> io::Result<Self> {
        if !decryption.can_encrypt() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                gettext(ENCRYPT_UNSUPPORTED),
            ));
        }
        if let Some(reason) = decryption.cipher.write_refusal() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, gettext(reason)));
        }
        let size = inner.seek(SeekFrom::End(0))?;
        if region
            .offset
            .checked_add(region.len)
            .is_none_or(|end| end > size)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                gettext(OUTSIDE_MESSAGE),
            ));
        }
        let sector = u64::from(decryption.sector_size);
        Ok(Self {
            inner,
            start: region.offset,
            len: region.len - region.len % sector,
            decryption,
            position: 0,
        })
    }

    /// The decrypted size.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads from `position` as [`DecryptingReader`] does (each sector where
    /// the cipher placed it).
    fn read_placed(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let region = Region {
            offset: self.start,
            len: self.len,
        };
        let mut reader = DecryptingReader::new(&mut self.inner, region, self.decryption.clone());
        reader.seek(SeekFrom::Start(self.position))?;
        reader.read(buffer)
    }

    /// Writes the start of `buffer` at `position` (checked to be stored
    /// encrypted): the sectors from the one holding `position` on whose
    /// places follow each other, at most [`MAX_READ`] bytes, re-encrypted
    /// where they are stored. Returns how many bytes of `buffer` it wrote.
    fn write_placed(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, gettext(super::DAMAGED_HEADER));
        let cipher = &self.decryption.cipher;
        let size = u64::from(self.decryption.sector_size);
        let head = self.position % size;
        let first = self.position - head;
        let Placement::Encrypted(at) = cipher.placement(first) else {
            return Err(bad());
        };
        // The sectors stored one after the other from `at` on.
        let wanted = (head + buffer.len() as u64).min(MAX_READ as u64);
        let mut run = size;
        while run < wanted
            && let (Some(next), Some(stored)) = (first.checked_add(run), at.checked_add(run))
            && cipher.placement(next) == Placement::Encrypted(stored)
        {
            run += size;
        }
        if at % size != 0 || at.checked_add(run).is_none_or(|end| end > self.len) {
            return Err(bad());
        }
        let count = usize::try_from((run - head).min(buffer.len() as u64)).map_err(|_| bad())?;
        let place = Sealed {
            at: at + head,
            position: at + head,
            extent: run - head,
        };
        let mut payload = Payload {
            inner: &mut self.inner,
            start: self.start,
        };
        write_sealed(&mut payload, &self.decryption, place, &buffer[..count])
    }
}

/// The payload of `inner` from `start` on, as the "image" of
/// [`write_sealed`] (offsets relative to the payload, so encryption sectors
/// start at multiples of the sector size whatever the volume's alignment).
struct Payload<'a> {
    inner: &'a mut Box<dyn VolumeDevice>,
    start: u64,
}

impl Read for Payload<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buffer)
    }
}

impl Write for Payload<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for Payload<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(offset) = from else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"));
        };
        let at = self
            .start
            .checked_add(offset)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        self.inner.seek(SeekFrom::Start(at))?;
        Ok(offset)
    }
}

impl ImageFile for Payload<'_> {
    fn sync(&mut self) -> io::Result<()> {
        self.inner.sync()
    }
}

impl Read for EncryptingDevice {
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
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        let count =
            self.decryption
                .read_at(&mut self.inner, at, self.position, &mut buffer[..len])?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Write for EncryptingDevice {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // Nothing outside the payload, not even part of a write.
        if self
            .position
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                gettext(OUTSIDE_MESSAGE),
            ));
        }
        if self.decryption.cipher.moves_sectors() {
            // Every byte of the write stored encrypted, or none written.
            if let Some(reason) = self
                .decryption
                .cipher
                .range_refusal(self.position, buffer.len() as u64)
            {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, gettext(reason)));
            }
            let count = self.write_placed(buffer)?;
            self.position += count as u64;
            return Ok(count);
        }
        let len = buffer.len().min(MAX_READ);
        let place = Sealed {
            at: self.position,
            position: self.position,
            extent: self.len - self.position,
        };
        let mut payload = Payload {
            inner: &mut self.inner,
            start: self.start,
        };
        let count = write_sealed(&mut payload, &self.decryption, place, &buffer[..len])?;
        self.position += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for EncryptingDevice {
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

impl VolumeDevice for EncryptingDevice {
    fn sync(&mut self) -> io::Result<()> {
        self.inner.sync()
    }
}

#[cfg(test)]
#[path = "encrypting_tests.rs"]
mod tests;
