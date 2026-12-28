#!/usr/bin/env python3
"""Builds the chunk store of a volume deduplicated by Windows Server (Data
Deduplication), for the NTFS deduplication fixture (`ntfs_tree.py dedup`).

No Linux tool writes deduplicated files and there is no public specification.
The layout is the one a volume deduplicated by Windows Server 2025 holds
(`ntfs-dedup-win.img` is a part of such a volume, see `dedup_win.py`), as
crates/lcmd-core/src/vfs/archive/vdisk/ntfs/dedup/mod.rs documents. All
numbers are little-endian.

The chunk store `System Volume Information/Dedup/ChunkStore/{GUID}.ddp` holds
data containers (`Data/IIIIIIII.GGGGGGGG.ccc`: number and generation in hex)
and stream containers (`Stream/…`).

    reference   chunk number (from 1, u32), container number (u32), offset
                of the chunk in the container (u32), container generation
                (u32)
    container   "Cthr" header at 0 (copies at 0x1000 and 0x2000): version,
                sequence number, 4 reserved bytes, number, generation, chunk
                count, next chunk number (u32 each); "Rrtl" redirection
                tables at 0x3000 and 0x4000: version, entries (u32), entry
                length (u32, 8), 16 bytes, then (chunk number, offset) pairs
                (u32 each) by number; chunks from 0x5000
    chunk       "Ckhr", version, number, stored length (u32 each), kind
                (u16: 1 data, 2 stream map), length of the kind's part (u16),
                three u32 8s, the kind's part, a 16-byte checksum (not
                checked by lcmd: filled with a pattern), the stored bytes,
                padded to 8 bytes. Data part (0x28 bytes): compression (two
                u32s: 0, 0 stored; 2, 2 plain LZ77 of [MS-XCA] 2.3), hash of
                the data (the first 32 bytes of its SHA-512). Stream map part
                (0x38 bytes): the first 16 bytes of the hash of the map at
                0x18 (Windows' hash of a map is not known; this one is the
                SHA-512 of the map)
    stream map  a chunk of a stream container, stored: "Smap", version, then
                64 bytes per chunk of the file: its reference, where it ends
                in the file (u64), its hash (32), its stored length (u64)
    reparse     IO_REPARSE_TAG_DEDUP (0x80000013) data: version (u16,
                0x0103), its length (u16), the record "FeRp" and the CRC-32
                of all before it. A record: magic, CRC-32 of the rest of it,
                its length (u32), 2 reserved bytes, number of fields (u16),
                per field a type (u16), a length (u16) and an offset in the
                record (u32), then the values. "FeRp": u32 1, u32 0, the
                chunk store GUID (type 0x0C), a time (0x0B), the file size
                (type 6), u32 1, u32 0, the records "RbRp" and "DdRp" (type
                0x0D). "DdRp": u32 1, the map's number and container (type
                0x0E), and 64 bytes (type 0x0D): the map's reference, u32 1,
                a u32, the map's stored length (u32), 4 reserved bytes, the
                first 16 bytes of the map's hash, the file size (u64), 8
                reserved bytes
"""
import hashlib
import struct
import zlib

# The chunk store GUID {12345678-9ABC-DEF0-0123-456789ABCDEF}, as stored.
GUID_TEXT = "{12345678-9ABC-DEF0-0123-456789ABCDEF}"
GUID = bytes.fromhex("78563412bc9af0de0123456789abcdef")
CHUNKS = 0x5000
# The stream container (Windows numbers stream containers from 0x10000).
MAPS = (0x10000, 0x10000)
# The lengths chunks are cut into, in turn (Windows makes chunks of 32 to
# 128 KiB).
CUTS = [40000, 70000, 32768, 100000, 5000]


def chunk_hash(data):
    return hashlib.sha512(data).digest()[:32]


def lz77(data):
    """`data` in plain LZ77 ([MS-XCA] 2.3): greedy matches of 3 bytes and
    more, at most 8192 bytes back; the flag word of the last items filled
    with ones, as Windows ends its output."""
    out = bytearray(4)
    flags_at, flags, count, half = 0, 0, 0, None
    heads = {}

    def flag(bit):
        nonlocal flags, count, flags_at
        flags = (flags << 1) | bit
        count += 1
        if count == 32:
            out[flags_at:flags_at + 4] = struct.pack("<I", flags)
            flags_at = len(out)
            out.extend(b"\0" * 4)
            flags, count = 0, 0

    at = 0
    while at < len(data):
        best, offset = 0, 0
        for candidate in reversed(heads.get(data[at:at + 3], [])[-32:]):
            if at - candidate > 8192:
                break
            length = 0
            limit = min(len(data) - at, 0xFFFF + 3)
            while length < limit and data[at + length] == data[candidate + length]:
                length += 1
            if length > best:
                best, offset = length, at - candidate
        if best >= 3:
            extra = best - 3
            out.extend(struct.pack("<H", ((offset - 1) << 3) | min(extra, 7)))
            if extra >= 7:
                nibble = min(extra - 7, 15)
                if half is None:
                    half = len(out)
                    out.append(nibble)
                else:
                    out[half] |= nibble << 4
                    half = None
                if extra - 7 >= 15:
                    if extra - 22 < 255:
                        out.append(extra - 22)
                    else:
                        out.append(255)
                        out.extend(struct.pack("<H", extra))
            flag(1)
            step = best
        else:
            out.append(data[at])
            flag(0)
            step = 1
        for skip in range(step):
            heads.setdefault(data[at + skip:at + skip + 3], []).append(at + skip)
        at += step
    left = 32 - count
    last = 0xFFFFFFFF if left == 32 else ((flags << left) | ((1 << left) - 1))
    out[flags_at:flags_at + 4] = struct.pack("<I", last)
    return bytes(out)


def unlz77(data, size):
    """Plain LZ77 decompression, to check `lz77`."""
    out, at, flags, count, half = bytearray(), 0, 0, 0, None
    while len(out) < size:
        if count == 0:
            flags, = struct.unpack_from("<I", data, at)
            at, count = at + 4, 32
        count -= 1
        if not flags >> count & 1:
            out.append(data[at])
            at += 1
            continue
        word, = struct.unpack_from("<H", data, at)
        at += 2
        offset, length = (word >> 3) + 1, word & 7
        if length == 7:
            if half is None:
                half, length = at, data[at] & 15
                at += 1
            else:
                length, half = data[half] >> 4, None
            if length == 15:
                length = data[at]
                at += 1
                if length == 255:
                    length, = struct.unpack_from("<H", data, at)
                    at += 2
                    length -= 22
                length += 15
            length += 7
        for _ in range(length + 3):
            out.append(out[-offset])
    return bytes(out)


def pad8(data):
    return data + b"\0" * (-len(data) % 8)


def chunk(number, kind, part, stored):
    """A chunk: header, stored bytes, padded to 8 bytes."""
    header = b"Ckhr" + struct.pack("<IIIHHIII", 0x01030301, number, len(stored), kind,
                                   len(part), 8, 8, 8)
    return pad8(header + part + b"\x77" * 16 + stored)


def data_chunk(number, data, compressed):
    """A data chunk, compressed when asked and the data shrinks."""
    code, stored = 0, data
    if compressed:
        packed = lz77(data)
        assert unlz77(packed, len(data)) == data
        if len(packed) < len(data):
            code, stored = 2, packed
    return chunk(number, 1, struct.pack("<II", code, code) + chunk_hash(data), stored)


def map_chunk(number, smap):
    """A stream map chunk, and the start of the hash of the map."""
    digest = hashlib.sha512(smap).digest()[:16]
    return chunk(number, 2, b"\0" * 0x18 + digest + b"\0" * 16, smap), digest


def container(number, generation, chunks, count, redirects=()):
    """A container: headers, redirection tables, `chunks` from 0x5000."""
    out = bytearray(CHUNKS)
    header = b"Cthr" + struct.pack("<IIIIIII", 0x01040401, 1, 0, number, generation, count,
                                   count + 1)
    for at in (0, 0x1000, 0x2000):
        out[at:at + len(header)] = header
    table = b"Rrtl" + struct.pack("<III", 0x01030301, len(redirects), 8) + b"\xff" * 16
    table += b"".join(struct.pack("<II", n, at) for n, at in sorted(redirects))
    for at in (0x3000, 0x4000):
        out[at:at + len(table)] = table
    return bytes(out) + chunks


def record(magic, fields):
    """A record of tagged fields: (type, value) pairs."""
    start = 16 + 8 * len(fields)
    table, values = b"", b""
    for kind, value in fields:
        table += struct.pack("<HHI", kind, len(value), start + len(values))
        values += value + b"\0" * (-len(value) % 4)
    rest = struct.pack("<IHH", start + len(values), 0, len(fields)) + table + values
    return magic + struct.pack("<I", zlib.crc32(rest)) + rest


def pointer(size, place, number, stored, digest):
    """The reparse point (REPARSE_DATA_BUFFER) of a deduplicated file whose
    stream map is the chunk `number` at `place` (container number,
    generation, offset) of the stream container."""
    cont, gen, offset = place
    ident = struct.pack("<II", number, cont)
    where = struct.pack("<IIIIIIII", number, cont, offset, gen, 1, 0x1000, stored, 0)
    where += digest + struct.pack("<QQ", size, 0)
    dd = record(b"DdRp", [(0x0A, struct.pack("<I", 1)), (0x0E, ident), (0x0D, where)])
    rb = record(b"RbRp", [(0x0A, struct.pack("<I", 1)), (0x09, struct.pack("<I", 12)),
                          (0x09, struct.pack("<I", 0)), (0x06, bytes(8)), (0x06, ident),
                          (0x0C, b"\x5a" * 16)])
    fe = record(b"FeRp", [(0x0A, struct.pack("<I", 1)), (0x0A, struct.pack("<I", 0)),
                          (0x0C, GUID), (0x0B, bytes.fromhex("0050a9b6e43ada01")),
                          (0x06, struct.pack("<Q", size)), (0x05, struct.pack("<I", 1)),
                          (0x09, struct.pack("<I", 0)), (0x0D, rb), (0x0D, dd)])
    body = struct.pack("<HH", 0x0103, 4 + len(fe) + 4) + fe
    body += struct.pack("<I", zlib.crc32(body))
    return struct.pack("<IHH", 0x80000013, len(body), 0) + body


def build(files, moved=()):
    """The chunk store of `files` (a list of (name, data)): each chunk once,
    in data containers of at most two chunks; chunks compressed in turns
    (every third one stored). The chunks of the files named in `moved` go
    to a container of their own, compacted to a later generation: each
    moved behind the others, its old place overwritten, the redirection
    tables saying where it went, the stream map still naming the old
    generation and places. Returns the containers ({(folder, file name):
    bytes}) and the reparse point of each file ({name: bytes})."""
    out = {}
    known = {}
    chunks, number, in_container, count = b"", 1, 0, 0
    maps = []

    def flush():
        nonlocal chunks
        if chunks:
            out[("Data", f"{number:08X}.00000001.ccc")] = container(number, 1, chunks,
                                                                    in_container)
        chunks = b""

    for name, data in files:
        entries = []
        if name in moved:
            flush()
            number += 1
            pieces, at = [], 0
            while at < len(data):
                pieces.append(data[at:at + CUTS[len(pieces) % len(CUTS)]])
                at += len(pieces[-1])
            records = [data_chunk(index + 1, piece, True) for index, piece in enumerate(pieces)]
            old = b"".join(records)
            # Written at CHUNKS in generation 1; in generation 2 the old
            # places are overwritten and each chunk lies behind them.
            redirects, offset, end = [], CHUNKS, 0
            for index, (piece, rec) in enumerate(zip(pieces, records)):
                redirects.append((index + 1, offset + len(old)))
                end += len(piece)
                entries.append((number, 1, index + 1, offset, end, piece, rec))
                offset += len(rec)
            out[("Data", f"{number:08X}.00000002.ccc")] = container(
                number, 2, b"\xee" * len(old) + old, len(records), redirects)
            number += 1
            in_container = 0
            maps.append((name, data, entries))
            continue
        at, cut = 0, 0
        while at < len(data):
            piece = data[at:at + CUTS[cut % len(CUTS)]]
            cut += 1
            digest = chunk_hash(piece)
            if digest not in known:
                if in_container == 2:
                    flush()
                    number += 1
                    in_container = 0
                in_container += 1
                count += 1
                rec = data_chunk(in_container, piece, count % 3 != 0)
                known[digest] = (number, in_container, CHUNKS + len(chunks), rec)
                chunks += rec
            cont, index, offset, rec = known[digest]
            at += len(piece)
            entries.append((cont, 1, index, offset, at, piece, rec))
        maps.append((name, data, entries))
    flush()
    stream, points = b"", {}
    for index, (name, data, entries) in enumerate(maps):
        smap = b"Smap" + struct.pack("<I", 0x01040401)
        for cont, gen, chunk_number, offset, end, piece, rec in entries:
            stored, = struct.unpack_from("<I", rec, 0x0C)
            smap += struct.pack("<IIIIQ", chunk_number, cont, offset, gen, end)
            smap += chunk_hash(piece) + struct.pack("<Q", stored)
        offset = CHUNKS + len(stream)
        rec, digest = map_chunk(index + 1, smap)
        stream += rec
        points[name] = pointer(len(data), (MAPS[0], MAPS[1], offset), index + 1, len(smap),
                               digest)
    out[("Stream", f"{MAPS[0]:08X}.{MAPS[1]:08X}.ccc")] = container(
        MAPS[0], MAPS[1], stream, len(maps))
    return out, points
