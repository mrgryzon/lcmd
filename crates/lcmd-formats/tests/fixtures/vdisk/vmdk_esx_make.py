#!/usr/bin/env python3
"""Writes ESXi snapshot extents (vmfsSparse/COWD and seSparse) of a delta
VMDK, for test fixtures.

No tool in the dev container creates them (qemu-img reads both but writes
neither), so this writes the on-disk layout as qemu's block/vmdk.c reads it,
independently of lcmd's reader. generate.sh reads every extent back through
its descriptor with `qemu-img convert -O raw` and compares the result with
the disk this script expects.

Usage: vmdk_esx_make.py KIND PARENT.raw EXTENT EXPECTED.raw [OP ...]

KIND is `vmfssparse` or `sesparse`. PARENT.raw is the disk the delta lies
over (its size is the capacity); EXTENT is the extent file written;
EXPECTED.raw is the disk the chain reads as afterwards. Each OP changes the
disk, in the order given (grains are allocated in that order, so the grain
area is not in disk order):

  write:OFFSET:LENGTH:BYTE   bytes of value BYTE (a partial grain keeps the
                             rest of the grain from the parent)
  zero:OFFSET:LENGTH         zero grains (seSparse; whole grains)
  unmap:OFFSET:LENGTH        unmapped grains, which read as zeros (seSparse;
                             whole grains)

OFFSET and LENGTH are bytes (decimal, or with a K or M suffix).

vmfsSparse (COWD): a 2048-byte header (magic `COWD`, version 1, flags 3,
capacity in sectors, grain size 1 sector, grain directory sector, its entry
count, the next free sector; the parent file name field left empty), the
grain directory at sector 4 (32-bit sectors of grain tables, 0 for none),
grain tables of 4096 32-bit grain sectors (0: unallocated, read from the
parent), then 512-byte grains.

seSparse: the constant header in sector 0 (magic 0xcafebabe, version
0x0000000200000001, capacity, grain size 8 sectors, grain table size 64
sectors, then offset and size in sectors of the volatile header, journal
header, journal, grain directory, grain tables, free bitmap, backmap and
grain area), the volatile header in sector 1 (magic 0xcafecafe, free grain
table number, next transaction number, replay-journal flag 0). Grain
directory entries are 0 (no table) or 0x1000000000000000 | table index;
grain table entries (4096 of 64 bits) are 0 (unallocated: the parent),
0x1 << 60 (unmapped), 0x2 << 60 (zero) or 0x3 << 60 with the grain index
split: its low 12 bits in bits 48 to 59, the rest in bits 0 to 47. Grain i
lies at the grain area start + i * 8 sectors.
"""
import struct
import sys

SECTOR = 512
COWD_GRAIN = 1
COWD_GT_ENTRIES = 4096
COWD_GD_AT = 4
SE_GRAIN = 8
SE_GT_ENTRIES = 4096
SE_GT_SECTORS = SE_GT_ENTRIES * 8 // SECTOR
CONST_MAGIC = 0xCAFEBABE
VOLATILE_MAGIC = 0xCAFECAFE
SE_VERSION = 0x0000000200000001


def number(text):
    scale = {"K": 1 << 10, "M": 1 << 20}.get(text[-1:].upper(), 1)
    return int(text[:-1] if scale > 1 else text) * scale


def div_ceil(a, b):
    return -(-a // b)


def apply_ops(disk, grain_bytes, ops, sesparse):
    """Applies OPs to `disk` (a bytearray); returns the grains in order of
    allocation with their state: ("data", bytes) / ("zero",) / ("unmap",)."""
    states = {}
    order = []
    for op in ops:
        kind, *args = op.split(":")
        offset, length = number(args[0]), number(args[1])
        if kind != "write" and (not sesparse or offset % grain_bytes or length % grain_bytes):
            sys.exit(f"vmdk_esx_make.py: bad op {op}")
        if kind == "write":
            disk[offset:offset + length] = bytes([int(args[2], 0)]) * length
        elif kind in ("zero", "unmap"):
            disk[offset:offset + length] = bytes(length)
        else:
            sys.exit(f"vmdk_esx_make.py: unknown op {op}")
        for grain in range(offset // grain_bytes, div_ceil(offset + length, grain_bytes)):
            if grain not in states:
                order.append(grain)
            states[grain] = "data" if kind == "write" else kind
    return [(grain, states[grain]) for grain in order]


def vmfssparse(disk, grains):
    capacity = len(disk) // SECTOR
    tables = div_ceil(capacity, COWD_GRAIN * COWD_GT_ENTRIES)
    gd_sectors = div_ceil(tables * 4, SECTOR)
    gd = [0] * tables
    gts = {}
    out = bytearray(SECTOR * (COWD_GD_AT + gd_sectors))
    gt_bytes = COWD_GT_ENTRIES * 4
    for grain, _ in grains:
        table = grain // COWD_GT_ENTRIES
        if table not in gts:
            gd[table] = len(out) // SECTOR
            gts[table] = len(out)
            out += bytes(gt_bytes)
    for grain, _ in grains:
        table, index = divmod(grain, COWD_GT_ENTRIES)
        at = len(out)
        out += disk[grain * SECTOR:(grain + 1) * SECTOR]
        struct.pack_into("<I", out, gts[table] + index * 4, at // SECTOR)
    for index, sector in enumerate(gd):
        struct.pack_into("<I", out, COWD_GD_AT * SECTOR + index * 4, sector)
    header = struct.pack(
        "<4sIIIIIII", b"COWD", 1, 3, capacity, COWD_GRAIN, COWD_GD_AT, tables, len(out) // SECTOR
    )
    out[:len(header)] = header
    return out


def sesparse(disk, grains):
    capacity = len(disk) // SECTOR
    tables = div_ceil(capacity, SE_GRAIN * SE_GT_ENTRIES)
    gd_at, gd_size = 4096, div_ceil(tables * 8, SECTOR)
    gt_at, gt_size = gd_at + gd_size, tables * SE_GT_SECTORS
    bitmap_at, bitmap_size = gt_at + gt_size, max(1, div_ceil(tables, SECTOR * 8))
    backmap_at, backmap_size = bitmap_at + bitmap_size, div_ceil(capacity // SE_GRAIN * 8, SECTOR)
    grains_at = div_ceil(backmap_at + backmap_size, 2048) * 2048
    grains_size = capacity
    out = bytearray(SECTOR * grains_at)
    gd = [0] * tables
    next_table = 0
    data_grains = 0
    for grain, state in grains:
        table, index = divmod(grain, SE_GT_ENTRIES)
        if not gd[table]:
            gd[table] = 0x1000000000000000 | next_table
            next_table += 1
        if state == "data":
            entry = 0x3000000000000000 | ((data_grains & 0xFFF) << 48) | (data_grains >> 12)
            out += disk[grain * SE_GRAIN * SECTOR:(grain + 1) * SE_GRAIN * SECTOR]
            data_grains += 1
        else:
            entry = (0x2 if state == "zero" else 0x1) << 60
        table_at = (gt_at + (gd[table] & 0xFFFFFFFF) * SE_GT_SECTORS) * SECTOR
        struct.pack_into("<Q", out, table_at + index * 8, entry)
    for index, entry in enumerate(gd):
        struct.pack_into("<Q", out, gd_at * SECTOR + index * 8, entry)
    const = struct.pack(
        "<26Q", CONST_MAGIC, SE_VERSION, capacity, SE_GRAIN, SE_GT_SECTORS, 0, 0, 0, 0, 0,
        1, 1, 2, 2, 2048, 2048, gd_at, gd_size, gt_at, gt_size, bitmap_at, bitmap_size,
        backmap_at, backmap_size, grains_at, grains_size,
    )
    out[:len(const)] = const
    out[SECTOR:SECTOR + 32] = struct.pack("<4Q", VOLATILE_MAGIC, next_table, 1, 0)
    return out


def main():
    if len(sys.argv) < 5 or sys.argv[1] not in ("vmfssparse", "sesparse"):
        sys.exit(__doc__)
    kind, parent, extent, expected, ops = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5:]
    with open(parent, "rb") as file:
        disk = bytearray(file.read())
    if len(disk) % (SE_GRAIN * SECTOR):
        sys.exit("vmdk_esx_make.py: the parent is not a whole number of 4 KiB grains")
    is_se = kind == "sesparse"
    grain_bytes = (SE_GRAIN if is_se else COWD_GRAIN) * SECTOR
    grains = apply_ops(disk, grain_bytes, ops, is_se)
    out = sesparse(disk, grains) if is_se else vmfssparse(disk, grains)
    with open(extent, "wb") as file:
        file.write(out)
    with open(expected, "wb") as file:
        file.write(disk)


if __name__ == "__main__":
    main()
