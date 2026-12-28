//! A bounded read-ahead cache between an image file and the readers of the
//! disk inside it.
//!
//! Disk image readers ask for small pieces (a 4 KiB inode or folder block, a
//! table entry): on a network share every one of them is a round trip, and
//! scanning a partition makes tens of thousands. [`ReadAhead`] answers small
//! reads from aligned chunks of [`CHUNK`] bytes kept in a least recently
//! used cache of at most [`CACHE_BYTES`]. A chunk that follows the one
//! fetched last (a sequential scan of an inode table) is fetched together
//! with the next ones, in one read of up to [`MAX_RUN`] chunks; any other
//! chunk is fetched alone, so scattered reads cost at most [`CHUNK`] bytes
//! each. Reads of [`CHUNK`] bytes or more go straight to the image file.
//!
//! The cache belongs to one reader of one operation (listing a partition,
//! opening a file) and is only filled by reads: nothing is written through
//! it, so there is nothing to invalidate. Writers read and write the image
//! file itself.
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};

use crate::vfs::ReadSeek;

/// The unit of the cache: reads of the image file are aligned to it.
pub const CHUNK: usize = 64 * 1024;
/// The most the cache keeps (bytes); the memory it can use per reader.
pub const CACHE_BYTES: usize = 16 * 1024 * 1024;
/// The most chunks one read of the image file fetches.
pub const MAX_RUN: u64 = 8;
const CAPACITY: usize = CACHE_BYTES / CHUNK;

/// `reader` behind a [`ReadAhead`] cache.
pub fn wrap(reader: Box<dyn ReadSeek + Send>) -> Box<dyn ReadSeek + Send> {
    Box::new(ReadAhead::new(reader))
}

/// `Read + Seek` over `R` that answers small reads from cached chunks.
pub struct ReadAhead<R> {
    inner: R,
    /// The position of this reader.
    position: u64,
    /// Where `inner` is, if known.
    inner_position: Option<u64>,
    /// The chunks (by index), each [`CHUNK`] bytes long except one at the end
    /// of the image.
    chunks: HashMap<u64, Box<[u8]>>,
    /// The chunk indexes, least recently used first.
    order: VecDeque<u64>,
    /// The chunk after the last run fetched: a miss there is sequential.
    next: u64,
    /// The chunks of the last run fetched.
    run: u64,
}

impl<R: Read + Seek> ReadAhead<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            position: 0,
            inner_position: None,
            chunks: HashMap::new(),
            order: VecDeque::new(),
            next: u64::MAX,
            run: 0,
        }
    }

    /// Makes `inner` read from `offset`.
    fn place(&mut self, offset: u64) -> io::Result<()> {
        if self.inner_position != Some(offset) {
            self.inner_position = None;
            self.inner.seek(SeekFrom::Start(offset))?;
            self.inner_position = Some(offset);
        }
        Ok(())
    }

    fn touch(&mut self, index: u64) {
        if self.order.back() != Some(&index) {
            if let Some(at) = self.order.iter().position(|cached| *cached == index) {
                self.order.remove(at);
            }
            self.order.push_back(index);
        }
    }

    /// Fetches the chunk `index` (and the ones after it when the access is
    /// sequential) from the image file.
    fn fetch(&mut self, index: u64) -> io::Result<()> {
        let run = if index == self.next {
            (self.run * 2).clamp(2, MAX_RUN)
        } else {
            1
        };
        // Not over chunks already cached.
        let mut run = run;
        for ahead in 1..run {
            if self.chunks.contains_key(&(index + ahead)) {
                run = ahead;
                break;
            }
        }
        let wanted = usize::try_from(run).unwrap_or(1) * CHUNK;
        let mut data = vec![0_u8; wanted];
        let start = index
            .checked_mul(CHUNK as u64)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.place(start)?;
        let mut filled = 0;
        while filled < wanted {
            match self.inner.read(&mut data[filled..]) {
                Ok(0) => break,
                Ok(count) => {
                    filled += count;
                    self.inner_position = self
                        .inner_position
                        .map(|at| at.saturating_add(count as u64));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    self.inner_position = None;
                    return Err(error);
                }
            }
        }
        data.truncate(filled);
        self.next = index.saturating_add(run);
        self.run = run;
        for (at, piece) in data.chunks(CHUNK).enumerate() {
            let number = index.saturating_add(at as u64);
            while self.chunks.len() >= CAPACITY {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.chunks.remove(&oldest);
            }
            self.chunks.insert(number, piece.into());
            self.touch(number);
        }
        Ok(())
    }
}

impl<R: Read + Seek> Read for ReadAhead<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if buffer.len() >= CHUNK {
            // A big read: no reason to go through the cache.
            self.place(self.position)?;
            let count = self.inner.read(buffer)?;
            self.position = self.position.saturating_add(count as u64);
            self.inner_position = self
                .inner_position
                .map(|at| at.saturating_add(count as u64));
            return Ok(count);
        }
        let index = self.position / CHUNK as u64;
        if self.chunks.contains_key(&index) {
            self.touch(index);
        } else {
            self.fetch(index)?;
        }
        let Some(chunk) = self.chunks.get(&index) else {
            return Ok(0);
        };
        // Less than CHUNK: within the chunk.
        let within = usize::try_from(self.position % CHUNK as u64).unwrap_or(0);
        let Some(available) = chunk.get(within..).filter(|rest| !rest.is_empty()) else {
            return Ok(0);
        };
        let count = available.len().min(buffer.len());
        buffer[..count].copy_from_slice(&available[..count]);
        self.position = self.position.saturating_add(count as u64);
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for ReadAhead<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => offset,
            SeekFrom::Current(delta) => self
                .position
                .checked_add_signed(delta)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?,
            SeekFrom::End(_) => {
                self.inner_position = None;
                self.inner.seek(from)?
            }
        };
        self.position = target;
        Ok(target)
    }
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
mod tests {
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::rc::Rc;

    use proptest::prelude::*;

    use super::*;

    /// A cursor that counts its reads.
    struct Counting {
        inner: Cursor<Vec<u8>>,
        reads: Rc<RefCell<(u64, u64)>>,
        /// The most bytes one read returns.
        limit: usize,
    }

    impl Read for Counting {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let len = buffer.len().min(self.limit);
            let count = self.inner.read(&mut buffer[..len])?;
            let mut reads = self.reads.borrow_mut();
            reads.0 += 1;
            reads.1 += count as u64;
            Ok(count)
        }
    }

    impl Seek for Counting {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            self.inner.seek(from)
        }
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len)
            .map(|at| u8::try_from((at * 7 + at / 251) % 256).unwrap_or(0))
            .collect()
    }

    fn counting(len: usize, limit: usize) -> (Counting, Rc<RefCell<(u64, u64)>>) {
        let reads = Rc::new(RefCell::new((0, 0)));
        (
            Counting {
                inner: Cursor::new(data(len)),
                reads: reads.clone(),
                limit,
            },
            reads,
        )
    }

    #[test]
    fn sequential_small_reads_become_few_large_ones() {
        let len = 4 * 1024 * 1024;
        let (file, reads) = counting(len, usize::MAX);
        let mut cached = ReadAhead::new(file);
        let mut seen = Vec::new();
        let mut block = [0_u8; 4096];
        loop {
            let count = cached.read(&mut block).unwrap();
            if count == 0 {
                break;
            }
            seen.extend_from_slice(&block[..count]);
        }
        assert_eq!(seen, data(len));
        // 1 + 2 + 4 + 8 + 8... chunks (a short read at the end of the image
        // is followed by one that returns nothing): far fewer than 1024
        // reads of 4 KiB.
        assert!(reads.borrow().0 <= 14, "{:?}", reads.borrow());
        assert_eq!(reads.borrow().1, len as u64);
    }

    #[test]
    fn scattered_reads_fetch_one_chunk_each() {
        let len = 8 * 1024 * 1024;
        let (file, reads) = counting(len, usize::MAX);
        let mut cached = ReadAhead::new(file);
        let mut block = [0_u8; 4096];
        for step in 0..20_u64 {
            let at = (step * 7919 % 100) * 4096 * 13 % (len as u64 - 4096);
            cached.seek(SeekFrom::Start(at)).unwrap();
            cached.read_exact(&mut block).unwrap();
            assert_eq!(block[..], data(len)[at as usize..at as usize + 4096]);
        }
        let (count, bytes) = *reads.borrow();
        assert!(count <= 20);
        assert!(bytes <= 20 * CHUNK as u64, "{bytes}");
    }

    #[test]
    fn big_reads_bypass_the_cache() {
        let (file, reads) = counting(1 << 20, usize::MAX);
        let mut cached = ReadAhead::new(file);
        let mut big = vec![0_u8; 512 * 1024];
        cached.seek(SeekFrom::Start(1000)).unwrap();
        cached.read_exact(&mut big).unwrap();
        assert_eq!(big[..], data(1 << 20)[1000..1000 + 512 * 1024]);
        assert_eq!(reads.borrow().0, 1);
        assert_eq!(reads.borrow().1, 512 * 1024);
    }

    #[test]
    fn reads_end_at_the_end_of_the_image() {
        let len = CHUNK + 100;
        let (file, _) = counting(len, usize::MAX);
        let mut cached = ReadAhead::new(file);
        assert_eq!(cached.seek(SeekFrom::End(-10)).unwrap(), len as u64 - 10);
        let mut tail = Vec::new();
        cached.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data(len)[len - 10..]);
        assert_eq!(cached.read(&mut [0_u8; 8]).unwrap(), 0);
        cached.seek(SeekFrom::Start(len as u64 + 5)).unwrap();
        assert_eq!(cached.read(&mut [0_u8; 8]).unwrap(), 0);
    }

    #[test]
    fn short_reads_of_the_image_are_completed() {
        let len = 3 * CHUNK;
        let (file, _) = counting(len, 1000);
        let mut cached = ReadAhead::new(file);
        let mut all = vec![0_u8; 100];
        cached.seek(SeekFrom::Start(CHUNK as u64 - 50)).unwrap();
        cached.read_exact(&mut all).unwrap();
        assert_eq!(all, data(len)[CHUNK - 50..CHUNK + 50]);
    }

    #[test]
    fn the_cache_is_bounded() {
        let len = CACHE_BYTES * 3;
        let (file, _) = counting(len, usize::MAX);
        let mut cached = ReadAhead::new(file);
        let mut block = [0_u8; 100];
        for chunk in 0..(len / CHUNK) as u64 {
            cached.seek(SeekFrom::Start(chunk * CHUNK as u64)).unwrap();
            cached.read_exact(&mut block).unwrap();
            assert!(cached.chunks.len() <= CAPACITY);
            assert_eq!(cached.chunks.len(), cached.order.len());
        }
    }

    proptest! {
        /// Whatever is read and sought, the bytes are those of the image.
        #[test]
        fn reads_equal_the_image(
            len in 0_usize..400_000,
            steps in proptest::collection::vec((0_u8..4, 0_usize..450_000, 1_usize..200_000), 1..40),
            limit in 1_usize..100_000,
        ) {
            let image = data(len);
            let (file, _) = counting(len, limit);
            let mut cached = ReadAhead::new(file);
            let mut plain = Cursor::new(image);
            for (kind, at, size) in steps {
                let from = match kind {
                    0 => SeekFrom::Start(at as u64),
                    1 => SeekFrom::Current(at as i64 % 5000 - 2500),
                    2 => SeekFrom::End(-(at as i64 % 5000)),
                    _ => SeekFrom::Current(0),
                };
                let a = cached.seek(from);
                let b = plain.seek(from);
                prop_assert_eq!(a.is_ok(), b.is_ok());
                if let (Ok(a), Ok(b)) = (a, b) {
                    prop_assert_eq!(a, b);
                }
                let mut left = vec![0_u8; size];
                let mut right = vec![0_u8; size];
                let first = cached.read(&mut left).unwrap();
                let second = plain.read(&mut right).unwrap();
                // A read may return fewer bytes; they are the same bytes.
                let count = first.min(second);
                prop_assert_eq!(&left[..count], &right[..count]);
                if first == 0 {
                    prop_assert_eq!(second, 0);
                }
                // Keep both at the same position.
                let to = cached.stream_position().unwrap();
                plain.seek(SeekFrom::Start(to)).unwrap();
            }
        }
    }
}
