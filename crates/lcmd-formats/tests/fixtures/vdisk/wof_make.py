#!/usr/bin/env python3
"""Compresses data as Windows' WOF (`compact /exe:…`) stores it, for the NTFS
WOF fixture (`ntfs_tree.py wof`), and checks the result with 7-Zip.

No Linux tool writes WOF-compressed files, so this module is the reference
encoder. A WOF file keeps its unnamed data stream sparse (its size is the size
of the file) and its data in the named stream `WofCompressedData`: a chunk
offset table (one entry for each chunk but the first: where the chunk starts,
counted from the end of the table; 4-byte entries, 8 bytes for files over
4 GiB), then the chunks, each compressed on its own. A chunk that does not
shrink is stored as it is. Chunks are 4, 8 or 16 KiB for XPRESS (the XPRESS
Huffman format of [MS-XCA] 2.1) and 32 KiB for LZX (as WIM files use it: no
E8 header bit, E8 translation with the file size 12000000).

This is the layout of a compressed resource of a WIM file, so `check()`
verifies every stream with an independent decoder: it wraps the streams in a
minimal WIM image (header, lookup table, metadata with one file per stream)
whose chunk size is the stream's and has 7-Zip extract them.

Usage: wof_make.py check     (round trip of sample data through 7-Zip)
       wof_make.py verify ALGORITHM PLAIN STREAM
                                (7-Zip decodes the WofCompressedData stream
                                STREAM, as ntfscat read it from a volume, to
                                the file PLAIN)
"""
import hashlib
import heapq
import os
import struct
import subprocess
import sys
import tempfile

XPRESS4K, LZX, XPRESS8K, XPRESS16K = 0, 1, 2, 3
STREAM = "WofCompressedData"
CHUNK_SIZES = {XPRESS4K: 4096, LZX: 32768, XPRESS8K: 8192, XPRESS16K: 16384}
NAMES = {XPRESS4K: "XPRESS4K", LZX: "LZX", XPRESS8K: "XPRESS8K", XPRESS16K: "XPRESS16K"}


# --- Huffman codes ---------------------------------------------------------


def huffman_lengths(freqs, limit):
    """Code lengths (at most `limit`) for the symbol frequencies `freqs`: a
    Huffman code, with the frequencies flattened until it fits. Every code has
    at least two symbols, so it is complete."""
    freqs = list(freqs)
    used = [index for index, freq in enumerate(freqs) if freq]
    for index in range(len(freqs)):
        if len(used) >= 2:
            break
        if index not in used:
            freqs[index] = 1
            used.append(index)
    while True:
        heap = [(freqs[index], index, [index]) for index in used]
        heapq.heapify(heap)
        lens = [0] * len(freqs)
        tie = len(freqs)
        while len(heap) > 1:
            f1, _, s1 = heapq.heappop(heap)
            f2, _, s2 = heapq.heappop(heap)
            for symbol in s1 + s2:
                lens[symbol] += 1
            heapq.heappush(heap, (f1 + f2, tie, s1 + s2))
            tie += 1
        if max(lens) <= limit:
            return lens
        freqs = [(freq >> 1) | 1 if freq else 0 for freq in freqs]


def canonical_codes(lens):
    """The canonical codes of the lengths `lens` (shorter codes first, then
    by symbol), as in DEFLATE."""
    max_len = max(lens)
    count = [0] * (max_len + 1)
    for length in lens:
        if length:
            count[length] += 1
    code, next_code = 0, [0] * (max_len + 2)
    for length in range(1, max_len + 1):
        code = (code + count[length - 1]) << 1 if length > 1 else 0
        next_code[length] = code
    codes = [0] * len(lens)
    for symbol, length in enumerate(lens):
        if length:
            codes[symbol] = next_code[length]
            next_code[length] += 1
    return codes


# --- Matching --------------------------------------------------------------


def find_matches(data, start, end, max_offset, min_len, max_len, recent=(), depth=48):
    """Greedy LZ77 parse of data[start:end] (back-references may reach before
    `start`): a list of literals (ints) and (length, offset) pairs. Offsets in
    `recent` are preferred when they match nearly as long."""
    heads = {}
    tokens = []

    def insert(at):
        if at + 3 <= len(data):
            heads.setdefault(data[at:at + 3], []).append(at)

    for at in range(max(0, start - max_offset), start):
        insert(at)
    at = start
    while at < end:
        limit = min(max_len, end - at)
        best_len, best_off = 0, 0
        if limit >= min_len:
            for candidate in reversed(heads.get(data[at:at + 3], [])[-depth:]):
                offset = at - candidate
                if offset > max_offset:
                    break
                length = 0
                while length < limit and data[at + length] == data[at + length - offset]:
                    length += 1
                if length > best_len:
                    best_len, best_off = length, offset
            for offset in recent:
                if 0 < offset <= at:
                    length = 0
                    while length < limit and data[at + length] == data[at + length - offset]:
                        length += 1
                    if length >= min_len and length + 1 >= best_len:
                        best_len, best_off = length, offset
                        break
        if best_len >= min_len:
            tokens.append((best_len, best_off))
            for skip in range(best_len):
                insert(at + skip)
            at += best_len
        else:
            tokens.append(data[at])
            insert(at)
            at += 1
    return tokens


# --- XPRESS Huffman ([MS-XCA] 2.1, 2.2) ------------------------------------


class XpressWriter:
    """The XPRESS bit stream: 16-bit little-endian words read most significant
    bit first, two words ahead of the bytes (extra length bytes) written
    between them, as the decoder of [MS-XCA] 2.2.4 reads them."""

    def __init__(self):
        self.out = bytearray(4)
        self.next_bits, self.next_bits2 = 0, 2
        self.buf, self.count = 0, 0

    def bits(self, value, count):
        self.buf = (self.buf << count) | value
        self.count += count
        if self.count > 16:
            self.count -= 16
            word = (self.buf >> self.count) & 0xFFFF
            self.out[self.next_bits:self.next_bits + 2] = struct.pack("<H", word)
            self.next_bits, self.next_bits2 = self.next_bits2, len(self.out)
            self.out += b"\0\0"
            self.buf &= (1 << self.count) - 1

    def byte(self, value):
        self.out.append(value)

    def finish(self):
        word = (self.buf << (16 - self.count)) & 0xFFFF
        self.out[self.next_bits:self.next_bits + 2] = struct.pack("<H", word)
        return bytes(self.out)


def xpress_compress(chunk, end=True):
    """One chunk (at most 64 KiB) in the XPRESS Huffman format: 256 bytes of
    4-bit code lengths of the 512 symbols, then the bit stream, then the
    end-of-data symbol (256) that Windows' decoder expects (`end`; left out
    in all but the last block of longer data, see dedup_make.py)."""
    tokens = find_matches(chunk, 0, len(chunk), 65535, 3, len(chunk))
    freqs = [0] * 512
    items = []
    for token in tokens:
        if isinstance(token, int):
            freqs[token] += 1
            items.append((token, None))
            continue
        length, offset = token
        offset_bits = offset.bit_length() - 1
        symbol = 256 + (offset_bits << 4) + min(length - 3, 15)
        freqs[symbol] += 1
        items.append((symbol, (length, offset, offset_bits)))
    if end:
        freqs[256] += 1
    lens = huffman_lengths(freqs, 15)
    codes = canonical_codes(lens)
    table = bytes(lens[2 * i] | lens[2 * i + 1] << 4 for i in range(256))
    writer = XpressWriter()
    for symbol, match in items:
        writer.bits(codes[symbol], lens[symbol])
        if match is None:
            continue
        length, offset, offset_bits = match
        if length - 3 >= 15:
            extra = length - 3 - 15
            if extra < 255:
                writer.byte(extra)
            else:
                writer.byte(255)
                writer.byte((length - 3) & 0xFF)
                writer.byte((length - 3) >> 8)
        writer.bits(offset - (1 << offset_bits), offset_bits)
    if end:
        writer.bits(codes[256], lens[256])
    return table + writer.finish()


# --- LZX as WIM uses it ----------------------------------------------------

LZX_CHUNK = 32768
NUM_SLOTS = 30
MAIN_SYMBOLS = 256 + 8 * NUM_SLOTS
LENGTH_SYMBOLS = 249
FOOTER = [0, 0, 0, 0] + [n // 2 for n in range(2, 28)]
BASE = []
for _slot in range(NUM_SLOTS):
    BASE.append(0 if _slot == 0 else BASE[-1] + (1 << FOOTER[_slot - 1]))
E8_SIZE = 12000000
VERBATIM, ALIGNED, UNCOMPRESSED = 1, 2, 3


class LzxWriter:
    """The LZX bit stream: 16-bit little-endian words, most significant bit
    first."""

    def __init__(self):
        self.out = bytearray()
        self.buf, self.count = 0, 0

    def bits(self, value, count):
        self.buf = (self.buf << count) | value
        self.count += count
        while self.count >= 16:
            self.count -= 16
            self.out += struct.pack("<H", (self.buf >> self.count) & 0xFFFF)
        self.buf &= (1 << self.count) - 1

    def align(self):
        """Pads to the next 16-bit boundary before an uncompressed block: 1 to
        16 bits (16 when already aligned)."""
        self.bits(0, 16 - self.count)

    def finish(self):
        if self.count:
            self.bits(0, 16 - self.count)
        return bytes(self.out)


def e8_translate(chunk):
    """The E8 preprocessing of LZX in WIM files: the 32-bit operand after each
    0xE8 byte (x86 CALL) before the last 10 bytes becomes absolute."""
    data = bytearray(chunk)
    at = 0
    while at < len(data) - 10:
        if data[at] != 0xE8:
            at += 1
            continue
        rel = struct.unpack_from("<i", data, at + 1)[0]
        if -at <= rel < E8_SIZE:
            target = rel + at if rel < E8_SIZE - at else rel - E8_SIZE
            struct.pack_into("<i", data, at + 1, target)
        at += 5
    return bytes(data)


def write_lengths(writer, new, old):
    """The code lengths `new` coded against `old` with a pretree: deltas, runs
    of zeros (17, 18) and runs of one value (19)."""
    symbols = []
    at = 0
    while at < len(new):
        run = 1
        while at + run < len(new) and new[at + run] == new[at]:
            run += 1
        if new[at] == 0 and run >= 20:
            run = min(run, 51)
            symbols.append((18, run - 20, 5))
        elif new[at] == 0 and run >= 4:
            run = min(run, 19)
            symbols.append((17, run - 4, 4))
        elif run >= 4:
            run = min(run, 5)
            symbols.append((19, run - 4, 1))
            symbols.append(((old[at] - new[at]) % 17, None, 0))
        else:
            run = 1
            symbols.append(((old[at] - new[at]) % 17, None, 0))
        at += run
    freqs = [0] * 20
    for symbol, _, _ in symbols:
        freqs[symbol] += 1
    lens = huffman_lengths(freqs, 15)
    codes = canonical_codes(lens)
    for length in lens:
        writer.bits(length, 4)
    for symbol, extra, count in symbols:
        writer.bits(codes[symbol], lens[symbol])
        if extra is not None:
            writer.bits(extra, count)


def lzx_compress(chunk, plan=None):
    """One chunk (at most 32 KiB) in LZX: blocks of the types and sizes of
    `plan` (default: one verbatim block), over the E8-translated chunk."""
    data = e8_translate(chunk)
    plan = plan or [(VERBATIM, len(data))]
    assert sum(size for _, size in plan) == len(data)
    writer = LzxWriter()
    recent = [1, 1, 1]
    main_old, length_old = [0] * MAIN_SYMBOLS, [0] * LENGTH_SYMBOLS
    start = 0
    for kind, size in plan:
        end = start + size
        writer.bits(kind, 3)
        if size == LZX_CHUNK:
            writer.bits(1, 1)
        else:
            writer.bits(0, 1)
            writer.bits(size, 16)
        if kind == UNCOMPRESSED:
            writer.align()
            out = writer.finish()
            writer = LzxWriter()
            writer.out = bytearray(out)
            for offset in recent:
                writer.out += struct.pack("<I", offset)
            writer.out += data[start:end]
            if size & 1:
                writer.out.append(0)
            start = end
            continue
        tokens = find_matches(data, start, end, LZX_CHUNK - 3, 2, 257, recent)
        items = []
        main_freqs, length_freqs, aligned_freqs = [0] * MAIN_SYMBOLS, [0] * LENGTH_SYMBOLS, [0] * 8
        for token in tokens:
            if isinstance(token, int):
                main_freqs[token] += 1
                items.append((token, None))
                continue
            length, offset = token
            if offset == recent[0]:
                slot = 0
            elif offset == recent[1]:
                slot = 1
                recent[0], recent[1] = recent[1], recent[0]
            elif offset == recent[2]:
                slot = 2
                recent[0], recent[2] = recent[2], recent[0]
            else:
                formatted = offset + 2
                slot = max(s for s in range(NUM_SLOTS) if BASE[s] <= formatted)
                recent = [offset, recent[0], recent[1]]
            header = min(length - 2, 7)
            symbol = 256 + slot * 8 + header
            main_freqs[symbol] += 1
            long_length = length - 9 if header == 7 else None
            if long_length is not None:
                length_freqs[long_length] += 1
            footer = None
            if slot >= 3:
                footer = (FOOTER[slot], offset + 2 - BASE[slot])
                if kind == ALIGNED and FOOTER[slot] >= 3:
                    aligned_freqs[footer[1] & 7] += 1
            items.append((symbol, (long_length, footer)))
        main_lens = huffman_lengths(main_freqs, 16)
        length_lens = huffman_lengths(length_freqs, 16)
        main_codes, length_codes = canonical_codes(main_lens), canonical_codes(length_lens)
        if kind == ALIGNED:
            aligned_lens = huffman_lengths(aligned_freqs, 7)
            aligned_codes = canonical_codes(aligned_lens)
            for length in aligned_lens:
                writer.bits(length, 3)
        write_lengths(writer, main_lens[:256], main_old[:256])
        write_lengths(writer, main_lens[256:], main_old[256:])
        write_lengths(writer, length_lens, length_old)
        main_old, length_old = main_lens, length_lens
        for symbol, match in items:
            writer.bits(main_codes[symbol], main_lens[symbol])
            if match is None:
                continue
            long_length, footer = match
            if long_length is not None:
                writer.bits(length_codes[long_length], length_lens[long_length])
            if footer is None:
                continue
            count, value = footer
            if kind == ALIGNED and count >= 3:
                writer.bits(value >> 3, count - 3)
                writer.bits(aligned_codes[value & 7], aligned_lens[value & 7])
            elif count:
                writer.bits(value, count)
        start = end
    return writer.finish()


# --- WOF streams -----------------------------------------------------------


def compress_chunk(chunk, algorithm, plan=None):
    if algorithm == LZX:
        return lzx_compress(chunk, plan)
    return xpress_compress(chunk)


def wof_stream(data, algorithm, plans=None):
    """The content of `WofCompressedData` for `data`: the chunk offset table,
    then the chunks (stored as they are when they do not shrink). `plans`
    maps chunk numbers to LZX block plans."""
    size = CHUNK_SIZES[algorithm]
    chunks = []
    for number, at in enumerate(range(0, len(data), size)):
        chunk = data[at:at + size]
        packed = compress_chunk(chunk, algorithm, (plans or {}).get(number))
        chunks.append(packed if len(packed) < len(chunk) else chunk)
    entry = "<Q" if len(data) > 0xFFFFFFFF else "<I"
    table = b""
    offset = 0
    for chunk in chunks[:-1]:
        offset += len(chunk)
        table += struct.pack(entry, offset)
    return table + b"".join(chunks)


def reparse_point(algorithm):
    """The WOF reparse point of a file compressed with `algorithm`:
    WOF_EXTERNAL_INFO (version 1, provider 2: FILE) and
    FILE_PROVIDER_EXTERNAL_INFO_V1 (version 1, the algorithm, flags 0)."""
    body = struct.pack("<5I", 1, 2, 1, algorithm, 0)
    return struct.pack("<IHH", 0x80000017, len(body), 0) + body


# --- The check with 7-Zip ---------------------------------------------------

WIM_COMPRESSED = 0x04
WIM_METADATA = 0x02
WIM_FLAGS = {XPRESS4K: 0x20000, XPRESS8K: 0x20000, XPRESS16K: 0x20000, LZX: 0x40000}


def reshdr(size, flags, offset, original):
    return struct.pack("<Q", size | flags << 56) + struct.pack("<QQ", offset, original)


def dentry(name, attributes, subdir, digest):
    encoded = name.encode("utf-16-le")
    length = 102 + (len(encoded) + 2 if encoded else 0)
    length = (length + 7) & ~7
    body = struct.pack("<QIiQ16x3Q", length, attributes, -1, subdir, *([132_000_000_000_000_000] * 3))
    body += digest + struct.pack("<IQHHH", 0, 0, 0, 0, len(encoded))
    body += encoded + (b"\0\0" if encoded else b"")
    return body + bytes(length - len(body))


def wim_image(path, algorithm, files):
    """A WIM file at `path` whose resources are the WOF streams `files`
    (name, data, stream): one image, one file per stream, chunks of the
    algorithm's size."""
    out = bytearray(208)
    lookup = b""
    entries = []
    for name, data, stream in files:
        digest = hashlib.sha1(data).digest()
        flags = WIM_COMPRESSED if stream != data or len(data) > CHUNK_SIZES[algorithm] else 0
        lookup += reshdr(len(stream), flags, len(out), len(data)) + struct.pack("<HI", 1, 1) + digest
        out += stream
        entries.append((name, digest))
    # Metadata: no security descriptors, the root folder, its files.
    meta = struct.pack("<II", 8, 0)
    root_len = len(dentry("", 0x10, 0, bytes(20)))
    children = len(meta) + root_len + 8
    meta += dentry("", 0x10, children, bytes(20)) + bytes(8)
    for name, digest in entries:
        meta += dentry(name, 0x80, 0, digest)
    meta += bytes(8)
    lookup += reshdr(len(meta), WIM_METADATA, len(out), len(meta)) + struct.pack("<HI", 1, 1)
    lookup += hashlib.sha1(meta).digest()
    out += meta
    table_at = len(out)
    out += lookup
    xml = "﻿<WIM><TOTALBYTES>0</TOTALBYTES><IMAGE INDEX=\"1\"><NAME>wof</NAME></IMAGE></WIM>"
    xml = xml.encode("utf-16-le")
    xml_at = len(out)
    out += xml
    header = b"MSWIM\0\0\0" + struct.pack("<III", 208, 0x10D00, 0x2 | WIM_FLAGS[algorithm])
    header += struct.pack("<I", CHUNK_SIZES[algorithm]) + bytes(range(16))
    header += struct.pack("<HHI", 1, 1, 1)
    header += reshdr(len(lookup), 0, table_at, len(lookup))
    header += reshdr(len(xml), 0, xml_at, len(xml))
    header += reshdr(len(meta), WIM_METADATA, table_at - len(meta), len(meta))
    header += struct.pack("<I", 1) + reshdr(0, 0, 0, 0)
    out[:208] = header + bytes(208 - len(header))
    with open(path, "wb") as wim:
        wim.write(out)


def check(algorithm, files):
    """Has 7-Zip extract the WOF streams `files` (name, data, stream) of one
    algorithm from a WIM image and compares what it wrote with the data;
    exits on a difference."""
    with tempfile.TemporaryDirectory() as work:
        wim = os.path.join(work, "check.wim")
        wim_image(wim, algorithm, files)
        out = os.path.join(work, "out")
        subprocess.run(["7z", "x", "-y", "-bso0", "-bsp0", f"-o{out}", wim], check=True)
        for name, data, _ in files:
            found = None
            for folder, _, names in os.walk(out):
                if name in names:
                    found = os.path.join(folder, name)
            if found is None:
                sys.exit(f"wof_make.py: 7-Zip did not extract {name}")
            with open(found, "rb") as extracted:
                if extracted.read() != data:
                    sys.exit(f"wof_make.py: 7-Zip reads {name} ({NAMES[algorithm]}) differently")


def samples():
    text = b"".join(b"%05d the quick brown fox jumps over the lazy dog\n" % n for n in range(2000))
    noise = bytes((n * 2654435761 >> 13) & 0xFF for n in range(20000))
    calls = b"".join(b"\x55\xe8" + struct.pack("<i", n * 37 - 5000) + b"\x90" * (n % 7)
                     for n in range(4000))
    return text, noise, calls


def verify(algorithm, plain, stream):
    algorithm = {name: number for number, name in NAMES.items()}[algorithm]
    with open(plain, "rb") as data, open(stream, "rb") as packed:
        check(algorithm, [("file", data.read(), packed.read())])


def main():
    if sys.argv[1:2] == ["verify"] and len(sys.argv) == 5:
        verify(*sys.argv[2:])
        return
    if sys.argv[1:] != ["check"]:
        sys.exit(__doc__)
    text, noise, calls = samples()
    for algorithm in (XPRESS4K, XPRESS8K, XPRESS16K):
        check(algorithm, [
            ("text", text, wof_stream(text, algorithm)),
            ("noise", noise, wof_stream(noise, algorithm)),
            ("long", b"a" * 70000, wof_stream(b"a" * 70000, algorithm)),
        ])
    check(LZX, [
        ("text", text, wof_stream(text, LZX)),
        ("noise", noise, wof_stream(noise, LZX)),
        ("calls", calls, wof_stream(calls, LZX)),
        ("blocks", text[:40000], wof_stream(text[:40000], LZX, {0: [
            (ALIGNED, 10000), (UNCOMPRESSED, 1001), (VERBATIM, 9999), (UNCOMPRESSED, 1000),
            (ALIGNED, 32768 - 22000)]})),
    ])
    print("wof_make.py: 7-Zip reads every sample")


if __name__ == "__main__":
    main()
