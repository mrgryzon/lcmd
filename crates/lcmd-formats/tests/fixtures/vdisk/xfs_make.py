"""Helpers for the XFS fixtures of generate.sh (python3 -I xfs_make.py ...).

mkfs.xfs fills a volume from a protofile without mounting it, but it takes
its times from the clock, and nothing but a mounted volume leaves changes in
the log. Commands:

  tree FOLDER small|forms    writes the source files into FOLDER/files, the
                             protofile FOLDER/proto and FOLDER/sha256 (what
                             the volume holds, as `sha256sum` prints it)
  many FOLDER COUNT          the same for COUNT small files in folders of 1000
  times IMAGE INODE...       sets the four times of the inodes to 2024-01-02
                             03:04:06.123456789 UTC (checked with xfs_db)
  dirty IMAGE BLOCK          appends a transaction to the log that repeats the
                             first 128 bytes of the metadata at the 512-byte
                             block BLOCK, as if the volume had not been
                             unmounted (checked with xfs_logprint, xfs_repair)

After "XFS Algorithms & Data Structures"; no code of xfsprogs or the kernel.
"""

import hashlib
import os
import struct
import sys

STAMP = 1704164646
NANOS = 123456789


def crc_table():
    table = []
    for value in range(256):
        for _ in range(8):
            value = value >> 1 ^ (0x82F63B78 if value & 1 else 0)
        table.append(value)
    return table


CRC = crc_table()


def crc32c(*parts):
    crc = 0xFFFFFFFF
    for part in parts:
        for byte in part:
            crc = crc >> 8 ^ CRC[(crc ^ byte) & 0xFF]
    return crc ^ 0xFFFFFFFF


class Tree:
    """A source tree: its protofile lines, files and checksums."""

    def __init__(self, folder):
        self.files = os.path.join(folder, "files")
        os.makedirs(self.files)
        self.lines = ["/", "0 0", "d--755 0 0"]
        self.sums = []
        self.path = []
        self.stored = {}

    def full(self, name):
        return "/".join(["."] + self.path + [name])

    def add(self, name, kind, extra=""):
        # Spaces are written as slashes (slashes_are_spaces).
        self.lines.append(f"{name.replace(' ', '/')} {kind}{extra}")

    def file(self, name, data, mode="---644", owner="1000 100", pieces=None):
        """`pieces`: (offset, bytes) of a sparse file of len(data) bytes."""
        key = hashlib.sha256(data).hexdigest()
        path = self.stored.get(key)
        if path is None:
            path = os.path.join(self.files, str(len(self.stored)))
            self.stored[key] = path
            with open(path, "wb") as out:
                if pieces is None:
                    out.write(data)
                else:
                    out.truncate(len(data))
                    for offset, piece in pieces:
                        out.seek(offset)
                        out.write(piece)
        self.add(name, f"{mode} {owner}", " " + path)
        self.sums.append((self.full(name), key))

    def sparse(self, name, size, pieces):
        data = bytearray(size)
        for offset, piece in pieces:
            data[offset:offset + len(piece)] = piece
        self.file(name, bytes(data), pieces=pieces)

    def enter(self, name, mode="d--755", owner="1000 100"):
        self.add(name, f"{mode} {owner}")
        self.path.append(name)

    def leave(self):
        self.lines.append("$")
        self.path.pop()

    def save(self, folder):
        self.lines.append("$")
        with open(os.path.join(folder, "proto"), "w", encoding="utf-8") as out:
            out.write("\n".join(self.lines) + "\n")
        with open(os.path.join(folder, "sha256"), "w", encoding="utf-8") as out:
            for path, key in sorted(self.sums):
                out.write(f"{key}  {path}\n")


NUMBERS = b"".join(b"%05d %s\n" % (n, b"." * 60) for n in range(1, 1101))


def small(tree):
    tree.file("README.TXT", b"hello from mkfs.xfs\n", "---600")
    tree.file("Grüße – ünïcödé.txt", "grüße\n".encode())
    tree.file("empty", b"")
    tree.file("script.sh", b"#!/bin/sh\necho hi\n", "---755")
    tree.enter("Docs")
    tree.file("Long file name.txt", b"a long name\n")
    tree.file("Numbers.txt", NUMBERS)
    tree.enter("Deep")
    tree.enter("Deeper")
    tree.file("leaf.txt", b"deep\n")
    tree.leave()
    tree.leave()
    tree.add("up", "l--777 1000 100", " ../README.TXT")
    tree.add("escape", "l--777 1000 100", " ../../outside")
    tree.leave()
    tree.enter("Empty folder", "d--700")
    tree.leave()
    tree.enter("dev", owner="0 0")
    tree.add("null", "c--666 0 0", " 1 3")
    tree.add("disk", "b--660 0 6", " 8 300")
    tree.add("pipe", "p--644 0 0")
    tree.leave()
    tree.add("link", "l--777 1000 100", " README.TXT")
    # Longer than any inode: in a block of its own.
    tree.add("long-link", "l--777 1000 100", " Docs/" + "./" * 470 + "Numbers.txt")
    tree.add("absolute", "l--777 1000 100", " /etc/passwd")
    tree.sparse("sparse.bin", 1200000, [(0, b"start"), (524288, b"middle"), (1199996, b"end!")])


def forms(tree):
    """The small tree, and folders and files of every form."""
    small(tree)
    # One folder block; several with one index block; several index blocks.
    for name, count in ("Block", 40), ("Leaf", 300), ("Node", 1500):
        tree.enter(name)
        for index in range(count):
            tree.file(f"{name.lower()} {index:04}.txt", b"" if index % 100 else b"%d\n" % index)
        tree.leave()
    # Each file takes a block next to the last folder block: a folder in more
    # pieces than an inode has room for.
    tree.enter("Tree")
    for index in range(2500):
        tree.file(f"scattered {index:04}.txt", b"%d\n" % (index % 7))
    tree.leave()
    # Pieces of 4 KiB (the block size of the folder this is written to, or
    # mkfs.xfs finds no holes) every 8 KiB: a tree of two levels with blocks
    # of 1 KiB.
    pieces = [(index * 8192, b"%07d\n" % index * 512) for index in range(1300)]
    tree.sparse("pieces.bin", 1300 * 8192, pieces)
    tree.file("shared.bin", b"shared blocks\n" * 200)
    tree.file("attributes.txt", b"extended attributes in blocks\n")
    tree.file("many-attributes.txt", b"extended attributes behind an index\n")
    tree.file("unwritten.bin", b"\xAA" * 65536)


def many(tree, count):
    for first in range(0, count, 1000):
        tree.enter(f"folder {first // 1000:03}")
        for index in range(first, min(first + 1000, count)):
            tree.file(f"file number {index:06}.txt", b"%d\n" % (index % 10))
        tree.leave()


class Image:
    """A bare volume opened for changes."""

    def __init__(self, path):
        self.file = open(path, "r+b")
        self.sb = self.read(0, 512)
        self.block, = struct.unpack_from(">I", self.sb, 4)
        self.ag_blocks, = struct.unpack_from(">I", self.sb, 84)
        self.inode_size, = struct.unpack_from(">H", self.sb, 104)
        self.inode_log = self.sb[123]
        self.ag_log = self.sb[124]
        self.v5 = self.sb[101] & 15 == 5

    def read(self, at, size):
        self.file.seek(at)
        return bytearray(self.file.read(size))

    def write(self, at, data):
        self.file.seek(at)
        self.file.write(data)

    def bytes_at(self, group, block):
        return (group * self.ag_blocks + block) * self.block

    def times(self, number):
        group = number >> (self.ag_log + self.inode_log)
        block = number >> self.inode_log & (1 << self.ag_log) - 1
        at = self.bytes_at(group, block) + (number & (1 << self.inode_log) - 1) * self.inode_size
        inode = self.read(at, self.inode_size)
        assert inode[:2] == b"IN", number
        big = inode[4] == 3 and struct.unpack_from(">Q", inode, 120)[0] & 8
        stamp = struct.pack(">Q", (STAMP + 2**31) * 10**9 + NANOS) if big else struct.pack(
            ">II", STAMP, NANOS)
        inode[32:56] = stamp * 3
        if inode[4] == 3:
            inode[144:152] = stamp
            inode[100:104] = bytes(4)
            inode[100:104] = struct.pack("<I", crc32c(inode))
        self.write(at, inode)

    def dirty(self, sector):
        start, = struct.unpack_from(">Q", self.sb, 48)
        log = self.bytes_at(start >> self.ag_log, start & (1 << self.ag_log) - 1)
        head = self.read(log, 512)
        magic, cycle, version, length = struct.unpack_from(">4I", head)
        assert magic == 0xFEEDBABE and cycle == 1
        after = 1 + (length + 511) // 512
        assert not any(self.read(log + after * 512, 512))
        tid = 0x1C3D

        def op(data, flags, client=0x69):
            return struct.pack(">IIBBH", tid, len(data), client, flags, 0) + data

        # Log items are in the byte order of the machine that wrote them.
        operations = [
            op(b"", 1),
            op(struct.pack("<4sIiI", b"NART", 40, tid, 1), 0),
            op(struct.pack("<HHHHqII", 0x123C, 2, 0, self.block // 512, sector, 1, 1), 0),
            op(bytes(self.read(sector * 512, 128)), 0),
            op(b"", 2),
        ]
        body = bytearray(b"".join(operations))
        body += bytes(-len(body) % 512)
        cycles = []
        for at in range(0, len(body), 512):
            cycles.append(bytes(body[at:at + 4]))
            body[at:at + 4] = struct.pack(">I", cycle)
        record = bytearray(512)
        struct.pack_into(">4IQQIII", record, 0, magic, cycle, version, len(body),
                         cycle << 32 | after, cycle << 32 | after, 0, 0, len(operations))
        record[44:44 + 4 * len(cycles)] = b"".join(cycles)
        # The format, UUID and buffer size of the first record.
        record[300:324] = head[300:324]
        record[32:36] = struct.pack("<I", crc32c(record[:328], body))
        self.write(log + after * 512, record + body)


def main():
    command, *arguments = sys.argv[1:]
    if command in ("tree", "many"):
        folder, what = arguments
        tree = Tree(folder)
        if command == "many":
            many(tree, int(what))
        else:
            {"small": small, "forms": forms}[what](tree)
        tree.save(folder)
    elif command == "times":
        image = Image(arguments[0])
        for number in arguments[1:]:
            image.times(int(number))
    elif command == "dirty":
        Image(arguments[0]).dirty(int(arguments[1]))
    else:
        sys.exit(__doc__)


main()
