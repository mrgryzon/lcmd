#!/usr/bin/env python3
"""Writes LVM2 physical volumes, their metadata and logical volume data into a
raw image, for test fixtures.

pvcreate, vgcreate and lvcreate need root and the device mapper, which the dev
container lacks, so this writes the on-disk format as the lvm2 sources
describe it (lib/label/label.c, lib/format_text/layout.h, format-text.c,
export.c; lib/misc/crc.c) and lvm.conf(5) for the metadata grammar,
independently of lcmd's reader. generate.sh checks every physical volume
with `pvck --dump headers` and `pvck --dump metadata`.

Usage: lvm_make.py LAYOUT.json

The layout (JSON) names the image and describes one volume group:

  {
    "image": "disk.img",            # written in place (must exist, large enough)
    "vg": "vg0",
    "seed": "vg0",                  # UUIDs derive from it (stable output)
    "extent_size": 128,             # sectors of 512 bytes
    "mda_size": 61440,              # bytes of each metadata area (at 4096)
    "pe_start": 128,                # sectors: where extents start in each PV
    "wrap": false,                  # newest metadata wraps around the buffer end
    "pvs": [{"name": "pv0", "offset": 1048576, "size": 2097152}],
    "lvs": [{
      "name": "root",
      "visible": true,              # default true
      "data": "root.ext4",          # optional: written through the LV map
      "segments": [{
        "start": 0, "count": 16,    # logical extents
        "type": "striped",          # default; other types are written as is
        "stripe_size": 32,          # sectors (striped with 2 or more stripes)
        "stripes": [["pv0", 0]]     # (PV name, first physical extent) pairs
      }]
    }]
  }

Other segment types (lvm2 lib/raid, lib/mirror, lib/thin, lib/snapshot and
their text export; the kernel's dm-raid, dm-mirror, dm-thin and dm-snapshot
for the data) take their settings from the segment:

  {"type": "raid5_ls", "stripe_size": 8,          # sectors
   "raids": [["lv_rmeta_0", "lv_rimage_0"], ...]} # or plain names (raid0,
                                                  # written as raid0_lvs)
  {"type": "raid10", "data_copies": 2, ...}
  {"type": "mirror", "mirrors": [["lv_mimage_0", 0], ...],
   "mirror_log": "lv_mlog", "region_size": 16}
  {"type": "thin-pool", "metadata": "pool_tmeta", "pool": "pool_tdata",
   "chunk_size": 128}
  {"type": "thin", "thin_pool": "pool", "device_id": 1}
  {"type": "snapshot", "origin": "base", "cow_store": "snap", "chunk_size": 8}
  {"type": "zero"}

and the LV's "data" (or "pattern": true, see pattern()) is written the way
the kernel lays it out: RAID legs (`_rimage`) with md's chunk layouts, P
parity and the raid6 Q syndrome over GF(2^8) (polynomial 0x11d) in md's
syndrome order, and a dm-raid superblock (in sync) in each `_rmeta`; every
mirror leg with a disk log marking all regions in sync; thin volumes as
blocks of the pool's data volume (only blocks that are not all zeros, equal
blocks shared), their metadata written by `thin_restore` (thin-provisioning-
tools) from an XML description into the `_tmeta` volume; an old-style
snapshot (the visible volume `snapshotN` of type snapshot, whose
"snapshot_data" is the origin as the snapshot shows it; its `cow_store` is
the hidden volume with the name the user gave the snapshot, as lvcreate -s
leaves them) as a persistent COW store: header `SnAp`, one exception area and
the old chunks.

On disk, per PV (offsets from the PV start): the label in sector 1
(`LABELONE`, its sector number, CRC of bytes 20..512 seeded 0xf597a6cf,
offset 32, `LVM2 001`), the PV header (32-character UUID, device size, the
data area list {pe_start, 0} and the metadata area list {4096, mda_size},
each ending in a zero entry, then the version 2 extension: flags
PV_EXT_USED, no bootloader areas); the metadata area header at 4096 (CRC of
bytes 4..512, magic " LVM2 x[5A%r0N*>", version 1, start, size, the raw
location of the current metadata text: offset from the area start, size,
CRC of the text); the text in the circular buffer after the 512-byte header.
An older copy (seqno one less) is left in the buffer as lvm2 leaves it; with
"wrap" the newest copy starts 1024 bytes before the end of the area and
continues after its header (the older one lies in the middle).
"""
import hashlib
import json
import os
import struct
import subprocess
import sys
import tempfile
import zlib

SECTOR = 512
INITIAL_CRC = 0xF597A6CF
MDA_MAGIC = b" LVM2 x[5A%r0N*>"
MDA_HEADER = 512
ALPHABET = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ!#"[:62]


def crc(data):
    """lvm2's calc_crc: the reflected CRC-32 seeded with INITIAL_CRC, no
    final inversion (zlib inverts before and after)."""
    return (~zlib.crc32(data, (~INITIAL_CRC) & 0xFFFFFFFF)) & 0xFFFFFFFF


def uuid(seed, label):
    """A 32-character LVM UUID derived from the seed."""
    digest = hashlib.sha256(f"{seed}/{label}".encode()).digest()
    return "".join(ALPHABET[byte % 62] for byte in digest[:32])


def dashed(raw):
    """The UUID as metadata shows it: 6-4-4-4-4-4-6 characters."""
    parts, at = [], 0
    for length in (6, 4, 4, 4, 4, 4, 6):
        parts.append(raw[at : at + length])
        at += length
    return "-".join(parts)


def quoted(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def metadata(layout, seqno, pv_uuids):
    """The metadata text of the volume group, as lvm2 exports it."""
    seed = layout["seed"]
    extent = layout["extent_size"]
    lines = [
        f"{layout['vg']} {{",
        f"id = {quoted(dashed(uuid(seed, 'vg')))}",
        f"seqno = {seqno}",
        'format = "lvm2"',
        'status = ["RESIZEABLE", "READ", "WRITE"]',
        "flags = []",
        f"extent_size = {extent}",
        "max_lv = 0",
        "max_pv = 0",
        "metadata_copies = 0",
        "",
        "physical_volumes {",
        "",
    ]
    for pv in layout["pvs"]:
        pe_count = (pv["size"] // SECTOR - layout["pe_start"]) // extent
        lines += [
            f"{pv['name']} {{",
            f"id = {quoted(dashed(pv_uuids[pv['name']]))}",
            f'device = "/dev/loop{layout["pvs"].index(pv)}"\t# Hint only',
            "",
            'status = ["ALLOCATABLE"]',
            "flags = []",
            f"dev_size = {pv['size'] // SECTOR}",
            f"pe_start = {layout['pe_start']}",
            f"pe_count = {pe_count}",
            "}",
            "",
        ]
    lines += ["}", "", "logical_volumes {", ""]
    for lv in layout["lvs"]:
        status = ["READ", "WRITE"] + (["VISIBLE"] if lv.get("visible", True) else [])
        status += lv.get("status", [])
        lines += [
            f"{lv['name']} {{",
            f"id = {quoted(dashed(uuid(seed, 'lv/' + lv['name'])))}",
            "status = [" + ", ".join(quoted(flag) for flag in status) + "]",
            "flags = []",
            "creation_time = 1704164646\t# 2024-01-02 03:04:06 +0000",
            'creation_host = "fixture"',
            f"segment_count = {len(lv['segments'])}",
            "",
        ]
        for number, segment in enumerate(lv["segments"], 1):
            kind = segment.get("type", "striped")
            lines += [
                f"segment{number} {{",
                f"start_extent = {segment['start']}",
                f"extent_count = {segment['count']}",
                "",
                f"type = {quoted(kind)}",
            ]
            stripes = segment.get("stripes", [])
            if kind == "striped":
                lines.append(
                    f"stripe_count = {len(stripes)}"
                    + ("\t# linear" if len(stripes) == 1 else "")
                )
                if len(stripes) > 1:
                    lines.append(f"stripe_size = {segment['stripe_size']}")
                lines += ["", "stripes = ["]
                pairs = [f"{quoted(name)}, {first}" for name, first in stripes]
                lines.append(",\n".join(pairs))
                lines.append("]")
            else:
                lines += segment_settings(segment)
            for key, value in segment.get("extra", {}).items():
                lines.append(f"{key} = {value}")
            lines += ["}", ""]
        lines += ["}", ""]
    lines += [
        "}",
        "}",
        "# Generated by lvm_make.py (lcmd test fixtures)",
        "",
        'contents = "Text Format Volume Group"',
        "version = 1",
        "",
        'description = ""',
        "",
        'creation_host = "fixture"\t# Linux fixture',
        "creation_time = 1704164646\t# 2024-01-02 03:04:06 +0000",
        "",
    ]
    # lvm2 stores the text with its terminating NUL.
    return ("\n".join(lines)).encode() + b"\0"


def value_text(value):
    """A metadata value: strings quoted, lists as arrays."""
    if isinstance(value, str):
        return quoted(value)
    if isinstance(value, list):
        flat = []
        for item in value:
            flat += item if isinstance(item, list) else [item]
        return "[" + ", ".join(value_text(item) for item in flat) + "]"
    return str(value)


def segment_settings(segment):
    """The settings of a segment of a type other than striped, in the order
    lvm2 exports them."""
    kind = segment["type"]
    lines = []
    if kind.startswith("raid"):
        raids = segment["raids"]
        if kind in ("raid0", "raid0_meta"):
            # lvm2 (lib/raid/raid.c) writes a stripe count and no region
            # size for striping, and plain raid0 lists its images in
            # `raid0_lvs` (raid0_meta its pairs in `raids`).
            lines.append(f"stripe_count = {len(raids)}")
        else:
            lines.append(f"device_count = {len(raids)}")
            if "data_copies" in segment:
                lines.append(f"data_copies = {segment['data_copies']}")
            lines.append(f"region_size = {segment.get('region_size', 1024)}")
        if kind != "raid1":
            lines.append(f"stripe_size = {segment['stripe_size']}")
        key = "raid0_lvs" if kind == "raid0" else "raids"
        lines += ["", f"{key} = {value_text(raids)}"]
    elif kind == "mirror":
        lines.append(f"mirror_count = {len(segment['mirrors'])}")
        if "mirror_log" in segment:
            lines.append(f"mirror_log = {quoted(segment['mirror_log'])}")
        lines.append(f"region_size = {segment.get('region_size', 1024)}")
        lines += ["", f"mirrors = {value_text(segment['mirrors'])}"]
    elif kind == "thin-pool":
        lines += [
            f"metadata = {quoted(segment['metadata'])}",
            f"pool = {quoted(segment['pool'])}",
            f"transaction_id = {segment.get('transaction_id', 0)}",
            f"chunk_size = {segment['chunk_size']}",
            'discards = "passdown"',
            "zero_new_blocks = 1",
        ]
    elif kind == "thin":
        lines += [
            f"thin_pool = {quoted(segment['thin_pool'])}",
            f"transaction_id = {segment.get('transaction_id', 0)}",
            f"device_id = {segment['device_id']}",
        ]
    elif kind == "snapshot":
        lines += [
            f"chunk_size = {segment['chunk_size']}",
            f"origin = {quoted(segment['origin'])}",
            f"cow_store = {quoted(segment['cow_store'])}",
        ]
    return lines


def pattern(name, length):
    """The contents of a "pattern" LV: 4096-byte units, each starting with
    "<name> <unit>\\n" and filled with byte (unit * 37 + 11) % 251 + 1."""
    out = bytearray()
    unit = 0
    while len(out) < length:
        head = f"{name} {unit}\n".encode()
        out += head + bytes([(unit * 37 + 11) % 251 + 1]) * (4096 - len(head))
        unit += 1
    return bytes(out[:length])


# GF(2^8) with the polynomial 0x11d (Linux md's raid6), generator 2.
GF_EXP = [0] * 512
GF_LOG = [0] * 256
_value = 1
for _power in range(255):
    GF_EXP[_power] = GF_EXP[_power + 255] = _value
    GF_LOG[_value] = _power
    _value <<= 1
    if _value & 0x100:
        _value ^= 0x11D


def gf_mul(a, b):
    return 0 if a == 0 or b == 0 else GF_EXP[GF_LOG[a] + GF_LOG[b]]


# md algorithm numbers (include/linux/raid/pq.h, drivers/md/raid5.h) and the
# layouts of lvm2's segment types (dm-raid's raid_types).
ALGORITHMS = {
    "left_asymmetric": 0, "right_asymmetric": 1, "left_symmetric": 2,
    "right_symmetric": 3, "parity_0": 4, "parity_n": 5,
    "rotating_zero_restart": 8, "rotating_n_restart": 9,
    "rotating_n_continue": 10, "left_asymmetric_6": 16,
    "right_asymmetric_6": 17, "left_symmetric_6": 18, "right_symmetric_6": 19,
}
RAID_TYPES = {
    "raid4": (5, 1, "parity_0"), "raid5_n": (5, 1, "parity_n"),
    "raid5_ls": (5, 1, "left_symmetric"), "raid5_rs": (5, 1, "right_symmetric"),
    "raid5_la": (5, 1, "left_asymmetric"), "raid5_ra": (5, 1, "right_asymmetric"),
    "raid6_zr": (6, 2, "rotating_zero_restart"), "raid6_nr": (6, 2, "rotating_n_restart"),
    "raid6_nc": (6, 2, "rotating_n_continue"), "raid6_n_6": (6, 2, "parity_n"),
    "raid6_ls_6": (6, 2, "left_symmetric_6"), "raid6_rs_6": (6, 2, "right_symmetric_6"),
    "raid6_la_6": (6, 2, "left_asymmetric_6"), "raid6_ra_6": (6, 2, "right_asymmetric_6"),
}


def compute_sector(algorithm, disks, parity, chunk):
    """md's raid5_compute_sector for one chunk number: (data disk, stripe,
    P disk, Q disk or None, DDF layout)."""
    data_disks = disks - parity
    stripe, dd = divmod(chunk, data_disks)
    pd, qd, ddf = None, None, False
    if parity == 1:
        if algorithm == "left_asymmetric":
            pd = data_disks - stripe % disks
            dd += dd >= pd
        elif algorithm == "right_asymmetric":
            pd = stripe % disks
            dd += dd >= pd
        elif algorithm == "left_symmetric":
            pd = data_disks - stripe % disks
            dd = (pd + 1 + dd) % disks
        elif algorithm == "right_symmetric":
            pd = stripe % disks
            dd = (pd + 1 + dd) % disks
        elif algorithm == "parity_0":
            pd = 0
            dd += 1
        elif algorithm == "parity_n":
            pd = data_disks
        return dd, stripe, pd, None, False
    if algorithm in ("rotating_zero_restart", "rotating_n_restart"):
        turn = stripe % disks if algorithm == "rotating_zero_restart" else (stripe + 1) % disks
        pd = turn if algorithm == "rotating_zero_restart" else disks - 1 - turn
        qd = pd + 1
        if pd == disks - 1:
            dd += 1
            qd = 0
        elif dd >= pd:
            dd += 2
        ddf = True
    elif algorithm == "rotating_n_continue":
        pd = disks - 1 - stripe % disks
        qd = (pd + disks - 1) % disks
        dd = (pd + 1 + dd) % disks
        ddf = True
    elif algorithm == "parity_n":
        pd, qd = data_disks, data_disks + 1
    else:
        left = algorithm.startswith("left")
        pd = data_disks - stripe % (disks - 1) if left else stripe % (disks - 1)
        if "asymmetric" in algorithm:
            dd += dd >= pd
        else:
            dd = (pd + 1 + dd) % (disks - 1)
        qd = disks - 1
    return dd, stripe, pd, qd, ddf


def syndrome_slots(disks, pd, qd, ddf):
    """The power of 2 each data disk is weighted with in Q (md's
    set_syndrome_sources: from the disk after Q, or from disk 0 for DDF
    layouts, counting P and Q there)."""
    slots = {}
    first = 0 if ddf or qd == disks - 1 else qd + 1
    count = 0
    disk = first
    while True:
        if ddf:
            if disk not in (pd, qd):
                slots[disk] = count
            count += 1
        elif disk not in (pd, qd):
            slots[disk] = count
            count += 1
        disk = (disk + 1) % disks
        if disk == first:
            return slots


def raid_legs(kind, data, legs, stripe, copies=2):
    """The bytes of each leg of a RAID segment holding `data`."""
    count = len(legs)
    if kind == "raid1":
        return [data] * count
    chunks = [data[at : at + stripe] for at in range(0, len(data), stripe)]
    if kind in ("raid0", "raid0_meta"):
        out = [bytearray() for _ in range(count)]
        for number, chunk in enumerate(chunks):
            out[number % count] += chunk
        return [bytes(leg) for leg in out]
    if kind == "raid10":
        rows = len(chunks) * copies // count
        out = [bytearray(rows * stripe) for _ in range(count)]
        for number, chunk in enumerate(chunks):
            for copy in range(copies):
                place = number * copies + copy
                row, leg = divmod(place, count)
                out[leg][row * stripe : (row + 1) * stripe] = chunk
        return [bytes(leg) for leg in out]
    _, parity, algorithm = RAID_TYPES[kind]
    data_disks = count - parity
    rows = len(chunks) // data_disks
    out = [bytearray(rows * stripe) for _ in range(count)]
    for row in range(rows):
        p = bytearray(stripe)
        q = bytearray(stripe)
        for index in range(data_disks):
            chunk = chunks[row * data_disks + index]
            dd, stripe_number, pd, qd, ddf = compute_sector(
                algorithm, count, parity, row * data_disks + index
            )
            assert stripe_number == row
            out[dd][row * stripe : (row + 1) * stripe] = chunk
            for at, byte in enumerate(chunk):
                p[at] ^= byte
            if parity == 2:
                weight = GF_EXP[syndrome_slots(count, pd, qd, ddf)[dd]]
                for at, byte in enumerate(chunk):
                    q[at] ^= gf_mul(byte, weight)
        out[pd][row * stripe : (row + 1) * stripe] = p
        if parity == 2:
            out[qd][row * stripe : (row + 1) * stripe] = q
    return [bytes(leg) for leg in out]


def raid_superblock(kind, segment, position, count, leg_sectors, array_sectors):
    """A dm-raid superblock (drivers/md/dm-raid.c, packed, v1.9.0) of a leg
    in sync."""
    if kind in RAID_TYPES:
        level, _, algorithm = RAID_TYPES[kind]
        layout = ALGORITHMS[algorithm]
    else:
        level = {"raid0": 0, "raid0_meta": 0, "raid1": 1, "raid10": 10}[kind]
        layout = (1 << 8) | segment.get("data_copies", 2) if kind == "raid10" else 0
    stripe = segment.get("stripe_size", 0) if kind != "raid1" else 0
    every = 0xFFFFFFFFFFFFFFFF
    body = struct.pack("<IIIIQQQQIIIIQIIIIQQQQ", 0x64526D44, 1, count, position,
                       5, 0, every, every, level, layout, stripe, 0, every,
                       level, layout, stripe, 0, array_sectors, 0, 0, leg_sectors)
    return body + bytes(512 - len(body))


def cow_store(old, current, chunk, size):
    """A persistent snapshot COW store of `size` bytes in which the chunks of
    `old` that differ from `current` are kept (dm-snap-persistent.c)."""
    per_area = chunk // 16
    store = bytearray(size)
    store[0:16] = struct.pack("<IIII", 0x70416E53, 1, 1, chunk // SECTOR)
    changed = [
        number for number in range(len(old) // chunk)
        if old[number * chunk : (number + 1) * chunk]
        != current[number * chunk : (number + 1) * chunk]
    ]
    if len(changed) > per_area or (2 + len(changed)) * chunk > size:
        sys.exit("lvm_make.py: the COW store is too small")
    for index, number in enumerate(changed):
        new = 2 + index
        store[chunk + index * 16 : chunk + index * 16 + 16] = struct.pack("<QQ", number, new)
        store[new * chunk : (new + 1) * chunk] = old[number * chunk : (number + 1) * chunk]
    return bytes(store)


def label(pv_uuid, size, layout):
    """Sector 1 of a PV: label header, PV header and extension."""
    pe_start = layout["pe_start"] * SECTOR
    body = pv_uuid.encode() + struct.pack("<Q", size)
    body += struct.pack("<QQ", pe_start, 0) + struct.pack("<QQ", 0, 0)
    body += struct.pack("<QQ", 4096, layout["mda_size"]) + struct.pack("<QQ", 0, 0)
    body += struct.pack("<II", 2, 1) + struct.pack("<QQ", 0, 0)
    sector = bytearray(SECTOR)
    sector[32 : 32 + len(body)] = body
    sector[0:8] = b"LABELONE"
    sector[8:16] = struct.pack("<Q", 1)
    sector[20:24] = struct.pack("<I", 32)
    sector[24:32] = b"LVM2 001"
    sector[16:20] = struct.pack("<I", crc(bytes(sector[20:])))
    return bytes(sector)


def metadata_area(layout, texts):
    """The metadata area: header and circular buffer holding `texts` (older
    first; the last is current)."""
    size = layout["mda_size"]
    area = bytearray(size)
    ring = size - MDA_HEADER
    current = None
    for index, text in enumerate(texts):
        newest = index == len(texts) - 1
        middle = (MDA_HEADER + ring // 2) // SECTOR * SECTOR
        if layout.get("wrap"):
            offset = size - 1024 if newest else middle
        else:
            offset = middle if newest else MDA_HEADER
        if len(text) > ring:
            sys.exit("lvm_make.py: metadata larger than its area")
        first = min(len(text), size - offset)
        area[offset : offset + first] = text[:first]
        area[MDA_HEADER : MDA_HEADER + len(text) - first] = text[first:]
        current = (offset, len(text), crc(text))
    header = bytearray(MDA_HEADER)
    header[4:20] = MDA_MAGIC
    header[20:24] = struct.pack("<I", 1)
    header[24:40] = struct.pack("<QQ", 4096, size)
    header[40:64] = struct.pack("<QQII", current[0], current[1], current[2], 0)
    header[0:4] = struct.pack("<I", crc(bytes(header[4:])))
    area[:MDA_HEADER] = header
    return bytes(area)


def physical(layout, mapping, logical):
    """Where logical byte `logical` of the LV with segments `mapping` lies:
    (pv name, byte offset in the PV) and how many bytes follow there."""
    extent = layout["extent_size"] * SECTOR
    for segment in mapping:
        start = segment["start"] * extent
        length = segment["count"] * extent
        if not start <= logical < start + length:
            continue
        inside = logical - start
        stripes = segment["stripes"]
        if len(stripes) == 1:
            name, first = stripes[0]
            return name, first * extent + inside, length - inside
        chunk = segment["stripe_size"] * SECTOR
        number, within = divmod(inside, chunk)
        row, stripe = divmod(number, len(stripes))
        name, first = stripes[stripe]
        return name, first * extent + row * chunk + within, chunk - within
    sys.exit(f"lvm_make.py: byte {logical} lies outside the logical volume")


def main():
    with open(sys.argv[1]) as file:
        layout = json.load(file)
    seed = layout["seed"]
    pvs = {pv["name"]: pv for pv in layout["pvs"]}
    pv_uuids = {name: uuid(seed, "pv/" + name) for name in pvs}
    texts = [metadata(layout, 1, pv_uuids), metadata(layout, 2, pv_uuids)]
    pe_start = layout["pe_start"] * SECTOR
    with open(layout["image"], "r+b") as image:
        for pv in layout["pvs"]:
            image.seek(pv["offset"] + SECTOR)
            image.write(label(pv_uuids[pv["name"]], pv["size"], layout))
            image.seek(pv["offset"] + 4096)
            image.write(metadata_area(layout, texts))
        write_volumes(image, layout, pvs)

def write_volumes(image, layout, pvs):
    """Writes the data of every LV through its segments."""
    extent = layout["extent_size"] * SECTOR
    pe_start = layout["pe_start"] * SECTOR
    lvs = {lv["name"]: lv for lv in layout["lvs"]}

    def size(name):
        return sum(segment["count"] for segment in lvs[name]["segments"]) * extent

    def write(name, offset, data):
        """Writes `data` at `offset` of the striped LV `name`."""
        segments = lvs[name]["segments"]
        at = 0
        while at < len(data):
            pv_name, inside, run = physical(layout, segments, offset + at)
            run = min(run, len(data) - at)
            pv = pvs[pv_name]
            if pe_start + inside + run > pv["size"]:
                sys.exit(f"lvm_make.py: {name} does not fit in {pv_name}")
            image.seek(pv["offset"] + pe_start + inside)
            image.write(data[at : at + run])
            at += run

    def contents(lv):
        """What the LV holds, padded to its size."""
        length = size(lv["name"])
        if lv.get("pattern"):
            return pattern(lv["name"], length)
        if "data" not in lv:
            return None
        with open(lv["data"], "rb") as source:
            data = source.read()
        if len(data) > length:
            sys.exit(f"lvm_make.py: the data of {lv['name']} is larger than it")
        return data + bytes(length - len(data))

    for lv in layout["lvs"]:
        segment = lv["segments"][0]
        kind = segment.get("type", "striped")
        if kind == "striped":
            data = contents(lv)
            if data is not None and "data" in lv:
                write(lv["name"], 0, data[: os.path.getsize(lv["data"])])
            elif data is not None:
                write(lv["name"], 0, data)
        elif kind.startswith("raid"):
            data = contents(lv)
            raids = segment["raids"]
            pairs = [pair if isinstance(pair, list) else [None, pair] for pair in raids]
            stripe = segment.get("stripe_size", 0) * SECTOR
            legs = raid_legs(kind, data, pairs, stripe, segment.get("data_copies", 2))
            for position, ((meta, leg_name), leg) in enumerate(zip(pairs, legs)):
                if len(leg) != size(leg_name):
                    sys.exit(f"lvm_make.py: {leg_name} is not the size of its leg")
                write(leg_name, 0, leg)
                if meta:
                    write(meta, 0, raid_superblock(kind, segment, position, len(pairs),
                                                    len(leg) // SECTOR, len(data) // SECTOR))
        elif kind == "mirror":
            data = contents(lv)
            for leg_name, first in segment["mirrors"]:
                write(leg_name, first * extent, data)
            if "mirror_log" in segment:
                region = segment.get("region_size", 1024) * SECTOR
                regions = -(-len(data) // region)
                log = struct.pack("<IIQ", 0x4D695272, 2, regions)
                log += bytes(1024 - len(log)) + b"\xff" * (regions // 8)
                if regions % 8:
                    log += bytes([(1 << (regions % 8)) - 1])
                write(segment["mirror_log"], 0, log)
        elif kind == "snapshot":
            origin = contents(lvs[segment["origin"]])
            with open(lv["snapshot_data"], "rb") as source:
                old = source.read()
            old += bytes(len(origin) - len(old))
            cow = segment["cow_store"]
            write(cow, 0, cow_store(old, origin, segment["chunk_size"] * SECTOR, size(cow)))
        elif kind == "thin-pool":
            write_pool(lv, layout, lvs, write, size, contents)


def write_pool(pool, layout, lvs, write, size, contents):
    """The data and metadata volumes of a thin pool and its thin volumes."""
    segment = pool["segments"][0]
    block = segment["chunk_size"] * SECTOR
    data_len = size(segment["pool"])
    thins = sorted(
        (lv for lv in layout["lvs"]
         if lv["segments"][0].get("type") == "thin"
         and lv["segments"][0]["thin_pool"] == pool["name"]),
        key=lambda lv: lv["segments"][0]["device_id"],
    )
    blocks = {}
    data = bytearray(data_len)
    xml = [f'<superblock uuid="" time="1" transaction="{segment.get("transaction_id", 0)}" '
           f'flags="0" version="2" data_block_size="{block // SECTOR}" '
           f'nr_data_blocks="{data_len // block}">']
    for lv in thins:
        content = contents(lv) or b""
        mappings = []
        for number in range(len(content) // block):
            piece = content[number * block : (number + 1) * block]
            if not any(piece):
                continue
            if piece not in blocks:
                blocks[piece] = len(blocks)
                if (len(blocks)) * block > data_len:
                    sys.exit("lvm_make.py: the thin pool is too small")
                data[blocks[piece] * block : (blocks[piece] + 1) * block] = piece
            mappings.append((number, blocks[piece]))
        device = lv["segments"][0]["device_id"]
        xml.append(f'  <device dev_id="{device}" mapped_blocks="{len(mappings)}" '
                   f'transaction="0" creation_time="0" snap_time="1">')
        for virtual, physical_block in mappings:
            xml.append(f'    <single_mapping origin_block="{virtual}" '
                       f'data_block="{physical_block}" time="0"/>')
        xml.append("  </device>")
    xml.append("</superblock>")
    write(segment["pool"], 0, bytes(data))
    with tempfile.TemporaryDirectory() as work:
        description = os.path.join(work, "pool.xml")
        metadata = os.path.join(work, "pool.meta")
        with open(description, "w") as file:
            file.write("\n".join(xml) + "\n")
        with open(metadata, "wb") as file:
            file.truncate(size(segment["metadata"]))
        subprocess.run(["thin_restore", "-q", "-i", description, "-o", metadata], check=True)
        with open(metadata, "rb") as file:
            write(segment["metadata"], 0, file.read())


if __name__ == "__main__":
    main()
