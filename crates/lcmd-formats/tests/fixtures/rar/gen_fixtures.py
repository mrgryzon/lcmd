#!/usr/bin/env python3
"""Generates the tiny hand-assembled RAR fixtures (stored, no compression) used by the tests.

The `rar` tool is not available, so the container formats are written directly:
RAR 4.x (marker + MAIN/FILE/END blocks, CRC16 header checks) and RAR 5 (vint blocks, CRC32).
Encrypted fixtures only set the "encrypted" flags and carry random bytes as data: they exist
to exercise listing and the "passwords are not supported" refusal, not decryption.
Also the RAR 4 volume sets vol4.part1.rar … vol4.part3.rar and old4.rar, old4.r00, old4.r01
(RAR 7 no longer writes RAR 4; the RAR 5 volume set comes from make_volumes.sh).
Run once: python3 gen_fixtures.py   (output goes next to this script).
"""
import io, os, struct, sys, zipfile, zlib

OUT = os.path.dirname(os.path.abspath(__file__))
DOS_TIME = (2024 - 1980) << 25 | 3 << 21 | 14 << 16 | 12 << 11 | 30 << 5 | 10  # 2024-03-14 12:30:20
UNIX_TIME = 1710419420


def crc(b):
    return zlib.crc32(b) & 0xFFFFFFFF


# ---------------------------------------------------------------- RAR 4
def r4_name(name):
    raw = name.encode("utf-8")
    if all(c < 128 for c in raw):
        return raw, 0
    ascii_part = bytes(c if c < 128 else ord("?") for c in name.encode("utf-16-le")[::2])
    enc = bytearray([0])  # high byte
    wide = name.encode("utf-16-le")
    chars = [wide[i] | wide[i + 1] << 8 for i in range(0, len(wide), 2)]
    for i in range(0, len(chars), 4):
        group = chars[i : i + 4]
        flags = 0
        for j in range(4):
            flags = flags << 2 | (2 if j < len(group) else 0)
        enc.append(flags)
        for c in group:
            enc += struct.pack("<H", c)
    return ascii_part + b"\0" + bytes(enc), 0x200


def r4_block(btype, flags, body):
    size = 7 + len(body)
    head = struct.pack("<BHH", btype, flags, size) + body
    return struct.pack("<H", crc(head) & 0xFFFF) + head


def r4_file(name, data=b"", is_dir=False, encrypted=False, unp_size=None, split=0, file_crc=None):
    nm, uflag = r4_name(name)
    flags = 0x8000 | uflag | split
    if is_dir:
        flags |= 0xE0
    if encrypted:
        flags |= 0x04 | 0x400
    unp = len(data) if unp_size is None else unp_size
    data_crc = crc(data) if file_crc is None else file_crc
    body = struct.pack("<IIBIIBBHI", len(data), unp, 2, data_crc, DOS_TIME, 29, 0x30, len(nm), 0x10 if is_dir else 0x20)
    body += nm
    if encrypted:
        body += b"\x01\x02\x03\x04\x05\x06\x07\x08"
    return r4_block(0x74, flags, body) + data


def rar4(entries):
    out = b"Rar!\x1a\x07\x00" + r4_block(0x73, 0, b"\0\0\0\0\0\0")
    for e in entries:
        out += r4_file(**e)
    return out + r4_block(0x7B, 0x4000, b"")


def rar4_volumes(new_numbering):
    """A RAR 4 volume set (stored): readme.txt and docs/ in the first volume, docs/guide.txt
    split over all three. `new_numbering`: name.partN.rar naming, else name.rar, name.r00, ...
    Every part of a split file has a header of its own (split before/after flags); the CRC of
    a part that is continued is the CRC of its data, the last part's that of the whole file."""
    readme = b"hello world\n"
    guide = b"".join(b"guide line %03d\n" % i for i in range(1, 151))
    parts = [guide[:800], guide[800:1600], guide[1600:]]
    volumes = []
    for i, part in enumerate(parts):
        last = i == len(parts) - 1
        main = 0x0001 | (0x0010 if new_numbering else 0) | (0x0100 if i == 0 else 0)
        out = b"Rar!\x1a\x07\x00" + r4_block(0x73, main, b"\0\0\0\0\0\0")
        if i == 0:
            out += r4_file(name="readme.txt", data=readme)
            out += r4_file(name="docs", is_dir=True)
        split = (0x01 if i > 0 else 0) | (0 if last else 0x02)
        out += r4_file(name="docs/guide.txt", data=part, unp_size=len(guide), split=split,
                       file_crc=crc(guide) if last else crc(part))
        out += r4_block(0x7B, 0x4000 | (0 if last else 0x0001), b"")
        volumes.append(out)
    return volumes


# ---------------------------------------------------------------- RAR 5
def vint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def r5_block(btype, bflags, fields, extra=b"", data=b""):
    body = vint(btype) + vint(bflags | (1 if extra else 0) | (2 if data else 0))
    if extra:
        body += vint(len(extra))
    if data:
        body += vint(len(data))
    body += fields + extra
    head = vint(len(body)) + body
    return struct.pack("<I", crc(head)) + head + data


def r5_file(name, data=b"", is_dir=False, encrypted=False, unp_size=None):
    nm = name.encode("utf-8")
    ff = (1 if is_dir else 0) | 0x02 | (0 if is_dir else 0x04)
    unp = len(data) if unp_size is None else unp_size
    fields = vint(ff) + vint(unp) + vint(0x10 if is_dir else 0x20) + struct.pack("<I", UNIX_TIME)
    if not is_dir:
        fields += struct.pack("<I", crc(data))
    fields += vint(0) + vint(0) + vint(len(nm)) + nm
    extra = b""
    if encrypted:
        rec = vint(0) + vint(0) + bytes([15]) + bytes(range(16)) + bytes(range(16, 32))
        extra = vint(len(rec) + 1) + vint(1) + rec
    return r5_block(2, 0, fields, extra, data)


def rar5(entries):
    out = b"Rar!\x1a\x07\x01\x00" + r5_block(1, 0, vint(0))
    for e in entries:
        out += r5_file(**e)
    return out + r5_block(5, 0, vint(0))


def inner_zip():
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("inside.txt", "inside the zip\n")
    return buf.getvalue()


def tree():
    return [
        dict(name="readme.txt", data=b"hello rar\n"),
        dict(name="docs", is_dir=True),
        dict(name="docs/guide.txt", data=b"guide text\n"),
        dict(name="docs/deep", is_dir=True),
        dict(name="docs/deep/nested.txt", data=b"nested file\n"),
        dict(name="docs/zażółć.txt", data=b"unicode name\n"),
        dict(name="empty", is_dir=True),
        dict(name="inner.zip", data=inner_zip()),
    ]


def twins():
    """Names that `unrar` for Windows takes for one (tests/rar_case.rs): pairs of different and
    of the same size, a file and a folder of one name, names equal in ways other than case."""
    return [
        dict(name="a.txt", data=b"lower\n"),
        dict(name="A.txt", data=b"UPPER!!\n"),
        dict(name="Dir/x", data=b"Dir x\n"),
        dict(name="dir/x", data=b"dir x, longer\n"),
        dict(name="same/b.txt", data=b"first\n"),
        dict(name="same/B.txt", data=b"SECOND"),
        dict(name="c/in", data=b"in c\n"),
        dict(name="C", data=b"file C, longer\n"),
        dict(name="e/in", data=b"in e\n"),
        dict(name="E", data=b"FILE\n"),
        dict(name="n/stra\u00dfe", data=b"sharp s 1"),
        dict(name="n/strasse", data=b"double s2"),
        dict(name="n/\u00e9", data=b"composed"),
        dict(name="n/e\u0301", data=b"decomposed"),
        dict(name="n/zero", data=b""),
        dict(name="n/ZERO", data=b"not empty\n"),
        dict(name="single.txt", data=b"only one\n"),
    ]


def main():
    files = {
        "rar4-twins.rar": rar4(twins()),
        "rar5-twins.rar": rar5(twins()),
        "rar4.rar": rar4(tree()),
        "rar5.rar": rar5(tree()),
        "rar4-encrypted.rar": rar4([dict(name="plain.txt", data=b"plain\n"), dict(name="secret.txt", data=bytes(range(16)), encrypted=True)]),
        "rar5-encrypted.rar": rar5([dict(name="plain.txt", data=b"plain\n"), dict(name="secret.txt", data=bytes(range(16)), encrypted=True)]),
        "rar4-traversal.rar": rar4([dict(name="ok.txt", data=b"ok\n"), dict(name="../evil.txt", data=b"evil\n")]),
        "rar5-traversal.rar": rar5([dict(name="ok.txt", data=b"ok\n"), dict(name="sub/../../evil.txt", data=b"evil\n"), dict(name="/abs.txt", data=b"abs\n")]),
        "rar5-bomb.rar": rar5([dict(name="big.bin", data=b"x" * 16, unp_size=1 << 40)]),
    }
    vol4 = rar4_volumes(True)
    old4 = rar4_volumes(False)
    for i, data in enumerate(vol4):
        files["vol4.part%d.rar" % (i + 1)] = data
    for name, data in zip(["old4.rar", "old4.r00", "old4.r01"], old4):
        files[name] = data
    for name, data in files.items():
        with open(os.path.join(OUT, name), "wb") as f:
            f.write(data)
        print(name, len(data))


if __name__ == "__main__":
    main()
