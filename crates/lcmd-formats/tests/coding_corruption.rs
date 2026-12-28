//! Corruption tests of the text decoders (`lcmd_formats::coding`): encoded
//! files of every format, flipped, cut and repeated, and hostile inputs (huge
//! lines, huge declared sizes, many parts, deep MIME nesting) are decoded
//! with a cap on the memory allocated at the same time and on the time
//! taken. A case fails on a panic, on an allocation beyond the cap (the test
//! process aborts with "memory allocation of N bytes failed") or on running
//! too long.
//!
//! `LCMD_CORRUPTION_CASES=N` runs more cases than the default.
#![allow(clippy::cast_possible_truncation)]

use std::alloc::System;
use std::io::{self, BufReader, Cursor, Read};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cap::Cap;
use lcmd_formats::coding::{
    Base64Encoder, Damage, DecodeSink, FileStart, MAX_LINE, MimeEncoder, Problem, UuAlphabet,
    UuEncoder, YencEncoder, YencPartSpec, decode,
};
use proptest::prelude::*;

/// Most bytes that may be allocated at the same time while a case runs: the
/// line limit and the buffers, with room to spare.
const MAX_BYTES: usize = 16 << 20;
/// The longest a case may take.
const MAX_SECONDS: u64 = 60;

#[global_allocator]
static ALLOCATOR: Cap<System> = Cap::new(System, usize::MAX);

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bounded<T>(body: impl FnOnce() -> T) -> T {
    let base = ALLOCATOR.allocated();
    ALLOCATOR.set_limit(base + MAX_BYTES).unwrap();
    let started = Instant::now();
    let result = body();
    ALLOCATOR.set_limit(usize::MAX).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(MAX_SECONDS),
        "took {:?}",
        started.elapsed()
    );
    result
}

/// Counts what is decoded, keeps nothing.
#[derive(Default)]
struct Count {
    files: usize,
    bytes: u64,
    open: bool,
    problems: usize,
}

impl DecodeSink for Count {
    fn start(&mut self, _: &FileStart) -> io::Result<bool> {
        assert!(!self.open, "a file started while another was open");
        self.files += 1;
        self.open = true;
        Ok(true)
    }
    fn data(&mut self, bytes: &[u8]) -> io::Result<()> {
        assert!(self.open, "data outside a file");
        self.bytes += bytes.len() as u64;
        Ok(())
    }
    fn finish(&mut self, damage: &[Damage]) -> io::Result<()> {
        assert!(self.open, "finish outside a file");
        assert!(damage.len() <= lcmd_formats::coding::MAX_DAMAGE + 1);
        self.open = false;
        Ok(())
    }
    fn problem(&mut self, _: Problem) {
        self.problems += 1;
    }
}

/// An input that is generated as it is read (big inputs without holding them).
struct Generated<F: FnMut(&mut Vec<u8>) -> bool> {
    next: F,
    chunk: Vec<u8>,
    position: usize,
}

impl<F: FnMut(&mut Vec<u8>) -> bool> Read for Generated<F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.position == self.chunk.len() {
            self.chunk.clear();
            self.position = 0;
            if !(self.next)(&mut self.chunk) {
                return Ok(0);
            }
        }
        let count = buffer.len().min(self.chunk.len() - self.position);
        buffer[..count].copy_from_slice(&self.chunk[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

fn run(input: impl Read) -> Count {
    let mut sink = Count::default();
    let mut reader = BufReader::with_capacity(64 * 1024, input);
    let _ = decode(&mut reader, &mut sink);
    assert!(!sink.open, "a file was left open");
    sink
}

fn samples(data: &[u8]) -> Vec<Vec<u8>> {
    let mut base64 = b"begin-base64 644 a\n".to_vec();
    let mut encoder = Base64Encoder::new(Some(76), b"\n");
    encoder.data(data, &mut base64).unwrap();
    encoder.finish(&mut base64).unwrap();
    base64.extend_from_slice(b"====\n");
    let mut plain = Vec::new();
    let mut encoder = Base64Encoder::new(None, b"\n");
    encoder.data(data, &mut plain).unwrap();
    encoder.finish(&mut plain).unwrap();
    let mut uue = Vec::new();
    let mut encoder = UuEncoder::new(UuAlphabet::Uu);
    encoder.begin("a", &mut uue).unwrap();
    encoder.data(data, &mut uue).unwrap();
    encoder.finish(&mut uue).unwrap();
    let mut xxe = Vec::new();
    let mut encoder = UuEncoder::new(UuAlphabet::Xx);
    encoder.begin("a", &mut xxe).unwrap();
    encoder.data(data, &mut xxe).unwrap();
    encoder.finish(&mut xxe).unwrap();
    let mut yenc = Vec::new();
    let spec = YencPartSpec {
        part_size: 700,
        file_size: data.len() as u64,
    };
    let mut encoder = YencEncoder::new("a", data.len() as u64, 128, Some(spec));
    encoder.data(data, &mut yenc).unwrap();
    encoder.finish(&mut yenc).unwrap();
    let mut mime = Vec::new();
    let mut encoder = MimeEncoder::new(76);
    encoder.begin(&mut mime).unwrap();
    for name in ["a", "€ b"] {
        encoder.begin_file(name, &mut mime).unwrap();
        encoder.data(data, &mut mime).unwrap();
        encoder.end_file(&mut mime).unwrap();
    }
    encoder.finish(&mut mime).unwrap();
    vec![base64, plain, uue, xxe, yenc, mime]
}

fn cases() -> u32 {
    std::env::var("LCMD_CORRUPTION_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(48)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    #[test]
    fn damaged_encodings_are_contained(
        data in proptest::collection::vec(any::<u8>(), 0..4000),
        flips in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..16),
        cut in any::<prop::sample::Index>(),
        repeat in 1_usize..4,
    ) {
        let _serial = serial();
        for sample in samples(&data) {
            let mut damaged = sample.clone();
            for (index, byte) in &flips {
                if !damaged.is_empty() {
                    let at = index.index(damaged.len());
                    damaged[at] = *byte;
                }
            }
            let end = cut.index(damaged.len() + 1);
            let input = damaged[..end].repeat(repeat);
            bounded(|| run(Cursor::new(input)));
        }
    }
}

#[test]
fn a_line_without_end_is_refused_in_bounded_memory() {
    let _serial = serial();
    for start in [
        &b"begin 644 a\n"[..],
        b"=ybegin line=128 size=1 name=a\n",
        b"MIME-Version: 1.0\nContent-Type: text/plain; name=a\n\n",
    ] {
        let mut sent = 0_usize;
        let total = 64 << 20;
        let mut first = true;
        let input = Generated {
            next: |chunk: &mut Vec<u8>| {
                if first {
                    first = false;
                    chunk.extend_from_slice(start);
                    return true;
                }
                if sent >= total {
                    return false;
                }
                chunk.resize(1 << 20, b'M');
                sent += chunk.len();
                true
            },
            chunk: Vec::new(),
            position: 0,
        };
        let sink = bounded(|| run(input));
        assert_eq!(sink.files, 1);
        assert!(sink.bytes <= MAX_LINE as u64);
    }
}

#[test]
fn unwrapped_base64_streams_in_bounded_memory() {
    let _serial = serial();
    let total = 64 << 20;
    let mut sent = 0_usize;
    let input = Generated {
        next: |chunk: &mut Vec<u8>| {
            if sent >= total {
                return false;
            }
            chunk.resize(1 << 20, b'A');
            sent += chunk.len();
            true
        },
        chunk: Vec::new(),
        position: 0,
    };
    let sink = bounded(|| run(input));
    assert_eq!(sink.files, 1);
    assert_eq!(sink.bytes, (64 << 20) / 4 * 3);
}

#[test]
fn many_parts_and_problems_stay_bounded() {
    let _serial = serial();
    // 200,000 orphan yEnc parts, then 200,000 MIME parts with names.
    let mut count = 0;
    let input = Generated {
        next: |chunk: &mut Vec<u8>| {
            count += 1;
            if count > 200_000 {
                return false;
            }
            chunk.extend_from_slice(
                format!("=ybegin part={} total=999999 line=128 size=9 name=x\n=ypart begin=1 end=1\nk\n=yend size=1 part=1\n", count + 1)
                    .as_bytes(),
            );
            true
        },
        chunk: Vec::new(),
        position: 0,
    };
    let sink = bounded(|| run(input));
    assert_eq!(sink.files, 0);
    assert!(sink.problems <= lcmd_formats::coding::MAX_PROBLEMS);

    let mut count = 0;
    let input = Generated {
        next: |chunk: &mut Vec<u8>| {
            count += 1;
            if count == 1 {
                chunk.extend_from_slice(
                    b"MIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=x\n\n",
                );
                return true;
            }
            if count > 200_000 {
                return false;
            }
            chunk.extend_from_slice(b"--x\nContent-Type: text/plain; name=f\n\nbody\n");
            true
        },
        chunk: Vec::new(),
        position: 0,
    };
    let sink = bounded(|| run(input));
    assert_eq!(sink.files, lcmd_formats::coding::MAX_FILES);
}

#[test]
fn deep_mime_nesting_stays_bounded() {
    let _serial = serial();
    let mut text = String::from("MIME-Version: 1.0\n");
    for level in 0..100_000 {
        text.push_str("Content-Type: multipart/mixed; boundary=b");
        text.push_str(&level.to_string());
        text.push_str("\n\n--b");
        text.push_str(&level.to_string());
        text.push('\n');
    }
    text.push_str("Content-Type: text/plain; name=deep\n\nx\n");
    let sink = bounded(|| run(Cursor::new(text.into_bytes())));
    assert_eq!(sink.files, 0);
    // Too deep, and the multiparts are never closed.
    assert_eq!(sink.problems, 2);
}
