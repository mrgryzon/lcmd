#!/usr/bin/env python3
"""Spreads a Btrfs volume of one device over several device images with a
RAID profile, for test fixtures.

mkfs.btrfs --rootdir puts files only on file systems of one device, and the
dev container cannot mount, so a file system of several devices with content
is made from a single-device one (`mkfs.btrfs -m single -d single --rootdir`)
by laying its chunks out again, as the Btrfs documentation and the btrfs-progs
sources describe the on-disk format (kernel-shared/volumes.c: the stripe math
of each profile; ctree.h: items), independently of lcmd's reader.
generate.sh checks the result with `btrfs inspect-internal dump-tree --noscan`
over all the devices, which reads every tree through the new chunk items.

Usage: btrfs_raid_make.py SOURCE DATA METADATA SIZE OUT...

SOURCE is the single-device volume (its chunks must have the SINGLE profile;
CRC-32C checksums; the chunk tree, device tree and extent tree each one
leaf). DATA and METADATA are profiles (single, dup, raid0, raid1, raid1c3,
raid1c4, raid10, raid5, raid6) for data chunks and for metadata and system
chunks. SIZE is
the size of each device image in MiB; OUT... the device images (devid 1, 2,
... in this order), written sparse.

What changes:

- every chunk gets its stripes on the new devices: device extents are
  allocated from 1 MiB on each device, in chunk order; the bytes of each
  chunk are copied to every place the profile puts them (RAID0 and RAID10
  stripe units of `stripe_len` bytes round-robin over the stripes or stripe
  pairs; RAID1, RAID1C3, RAID1C4 and DUP a whole copy per stripe; RAID5 and
  RAID6 rows of `devices - 1` or `devices - 2` data units, rotating by one
  stripe per row (kernel volumes.c, btrfs_map_block: data unit i of row r on
  stripe (r + i) % stripes, P after the data, Q after P), whose P (XOR) and
  Q (the Linux raid6 syndrome, GF(2^8) with the polynomial 0x11d, data unit
  i weighted 2^i) are written once every other byte is in place);
- the chunk tree leaf is written again with one DEV_ITEM per device and the
  new CHUNK_ITEMs; the device tree leaf with one DEV_STATS item and the
  DEV_EXTENT items of each device; the extent tree's BLOCK_GROUP_ITEMs get the
  new profile bits; each of these leaves gets its checksum again and is
  written to every copy of its address;
- each device gets the superblock (at 64 KiB, and at 64 MiB when the device is
  larger) with its own DEV_ITEM, the number of devices, the total size, the
  new system chunk in `sys_chunk_array`, and its checksum.

The device UUIDs derive from the file system UUID and the devid (stable
output).
"""
import hashlib
import struct
import sys

SUPER_AT = 0x10000
MIRROR_AT = 0x4000000
SUPER_SIZE = 4096
HEADER = 101
ITEM = 25
MIB = 1 << 20

DEV_ITEM_KEY = 216
CHUNK_ITEM_KEY = 228
DEV_EXTENT_KEY = 204
PERSISTENT_ITEM_KEY = 249
BLOCK_GROUP_ITEM_KEY = 192
DEV_STATS_OBJECTID = 0
DEV_ITEMS_OBJECTID = 1
FIRST_CHUNK_TREE_OBJECTID = 256
CHUNK_TREE_OBJECTID = 3
EXTENT_TREE = 2
DEV_TREE = 4
ROOT_ITEM_KEY = 132

DATA, SYSTEM, METADATA = 1, 2, 4
PROFILE_BITS = {
    "single": 0,
    "raid0": 1 << 3,
    "raid1": 1 << 4,
    "dup": 1 << 5,
    "raid10": 1 << 6,
    "raid1c3": 1 << 9,
    "raid1c4": 1 << 10,
    "raid5": 1 << 7,
    "raid6": 1 << 8,
}
PARITY = {"raid5": 1, "raid6": 2}
INCOMPAT_RAID56 = 1 << 7
PROFILE_MASK = sum(PROFILE_BITS.values()) | (1 << 7) | (1 << 8)


def crc32c_table():
    table = []
    for byte in range(256):
        crc = byte
        for _ in range(8):
            crc = (crc >> 1) ^ 0x82F63B78 if crc & 1 else crc >> 1
        table.append(crc)
    return table


TABLE = crc32c_table()

# Multiplication by 2 in GF(2^8) with the polynomial 0x11d, for bytes.translate.
TIMES_TWO = bytes(((value << 1) ^ (0x11D if value & 0x80 else 0)) & 0xFF for value in range(256))


def crc32c(data):
    crc = 0xFFFFFFFF
    for byte in data:
        crc = TABLE[(crc ^ byte) & 0xFF] ^ (crc >> 8)
    return crc ^ 0xFFFFFFFF


def u64(data, at):
    return struct.unpack_from("<Q", data, at)[0]


def u32(data, at):
    return struct.unpack_from("<I", data, at)[0]


def u16(data, at):
    return struct.unpack_from("<H", data, at)[0]


def checksum(block):
    """Writes the CRC-32C of block[32:] into its first bytes."""
    block[0:32] = struct.pack("<I", crc32c(bytes(block[32:]))) + bytes(28)


class Source:
    def __init__(self, path):
        with open(path, "rb") as file:
            self.data = bytearray(file.read())
        sb = self.data[SUPER_AT : SUPER_AT + SUPER_SIZE]
        if sb[0x40:0x48] != b"_BHRfS_M":
            sys.exit("not a Btrfs volume")
        if u16(sb, 0xC4) != 0:
            sys.exit("only CRC-32C volumes are supported")
        if u64(sb, 0x88) != 1:
            sys.exit("the source must have one device")
        self.sb = sb
        self.fsid = bytes(sb[0x20:0x30])
        self.nodesize = u32(sb, 0x94)
        self.sectorsize = u32(sb, 0x90)
        self.chunks = []  # (logical, item bytes) from the bootstrap array
        self.chunk_root = u64(sb, 0x58)
        if sb[0xC7] != 0:
            sys.exit("the chunk tree must be one leaf")
        array = sb[0x32B : 0x32B + u32(sb, 0xA0)]
        boot = []
        while array:
            logical = u64(array, 9)
            count = u16(array, 17 + 44)
            size = 48 + 32 * count
            boot.append((logical, bytes(array[17 : 17 + size])))
            array = array[17 + size :]
        self.map = {}
        for logical, item in boot:
            self.add_chunk(logical, item)
        leaf = self.node(self.chunk_root)
        self.chunk_header = bytes(leaf[:HEADER])
        for key, item in items(leaf):
            if key[1] == CHUNK_ITEM_KEY:
                self.add_chunk(key[2], item)
            elif key[1] == DEV_ITEM_KEY:
                self.dev_item = item

    def add_chunk(self, logical, item):
        if logical in self.map:
            return
        kind = u64(item, 24)
        if kind & PROFILE_MASK:
            sys.exit("the source chunks must have the SINGLE profile")
        self.map[logical] = (u64(item, 0), kind, u64(item, 48 + 8), item)

    def physical(self, logical):
        for start, (length, _, offset, _) in self.map.items():
            if start <= logical < start + length:
                return offset + logical - start
        sys.exit(f"address {logical} is outside the chunks")

    def node(self, logical):
        at = self.physical(logical)
        return bytearray(self.data[at : at + self.nodesize])

    def root_of(self, tree):
        sb = self.sb
        root = self.node(u64(sb, 0x50))
        if root[100] != 0:
            sys.exit("the root tree must be one leaf")
        for key, item in items(root):
            if key == (tree, ROOT_ITEM_KEY, 0):
                bytenr = u64(item, 176)
                level = item[238]
                if level != 0:
                    sys.exit(f"tree {tree} must be one leaf")
                return bytenr
        sys.exit(f"tree {tree} is missing")


def items(leaf):
    count = u32(leaf, 96)
    out = []
    for index in range(count):
        at = HEADER + index * ITEM
        key = (u64(leaf, at), leaf[at + 8], u64(leaf, at + 9))
        offset = u32(leaf, at + 17)
        size = u32(leaf, at + 21)
        out.append((key, bytes(leaf[HEADER + offset : HEADER + offset + size])))
    return out


def build_leaf(header, entries, nodesize):
    """A leaf with the header `header` and the items `entries` (sorted)."""
    leaf = bytearray(nodesize)
    leaf[:HEADER] = header
    struct.pack_into("<I", leaf, 96, len(entries))
    leaf[100] = 0
    end = nodesize - HEADER
    for index, (key, data) in enumerate(entries):
        end -= len(data)
        at = HEADER + index * ITEM
        if at + ITEM > HEADER + end:
            sys.exit("the items do not fit in one leaf")
        struct.pack_into("<QBQII", leaf, at, key[0], key[1], key[2], end, len(data))
        leaf[HEADER + end : HEADER + end + len(data)] = data
    checksum(leaf)
    return leaf


def device_uuid(fsid, devid):
    return hashlib.sha256(fsid + struct.pack("<Q", devid)).digest()[:16]


class Layout:
    """The new chunks: per chunk its stripes and how bytes map to them."""

    def __init__(self, source, data, metadata, devices, size):
        self.devices = devices
        self.size = size
        self.next = {devid: MIB for devid in range(1, devices + 1)}
        self.chunks = {}  # logical -> dict
        for logical in sorted(source.map):
            length, kind, _, item = source.map[logical]
            profile = data if kind & DATA else metadata
            self.chunks[logical] = self.place(logical, length, kind, profile, item)

    def place(self, logical, length, kind, profile, item):
        stripe_len = u64(item, 16)
        if profile == "single":
            devids, sub, per_device = [1], 1, length
        elif profile == "dup":
            devids, sub, per_device = [1, 1], 1, length
        elif profile in ("raid1", "raid1c3", "raid1c4"):
            copies = {"raid1": 2, "raid1c3": 3, "raid1c4": 4}[profile]
            devids, sub, per_device = list(range(1, copies + 1)), 1, length
        elif profile == "raid0":
            devids, sub = list(range(1, self.devices + 1)), 1
            per_device = length // self.devices
        elif profile == "raid10":
            devids, sub = list(range(1, self.devices + 1)), 2
            per_device = length // (self.devices // 2)
        elif profile in PARITY:
            devids, sub = list(range(1, self.devices + 1)), 1
            data = self.devices - PARITY[profile]
            if data < 1:
                sys.exit(f"{profile} needs more devices")
            per_device = length // data
            if per_device * data != length:
                sys.exit(f"a chunk of {length} bytes does not divide over the stripes")
        else:
            sys.exit(f"unknown profile {profile}")
        if len(devids) > self.devices:
            sys.exit(f"{profile} needs {len(devids)} devices")
        if profile in ("raid0", "raid10") and per_device * (len(devids) // sub) != length:
            sys.exit(f"a chunk of {length} bytes does not divide over the stripes")
        if per_device % stripe_len:
            sys.exit("a device extent is not a whole number of stripe units")
        stripes = []
        for devid in devids:
            offset = self.next[devid]
            self.next[devid] = offset + per_device
            if self.next[devid] > min(self.size, MIRROR_AT):
                sys.exit("the devices are too small")
            stripes.append((devid, offset))
        return {
            "length": length,
            "type": (kind & ~PROFILE_MASK) | PROFILE_BITS[profile],
            "profile": profile,
            "stripe_len": stripe_len,
            "sub_stripes": sub,
            "stripes": stripes,
            "per_device": per_device,
            "item": item,
        }

    def targets(self, logical):
        """Where the byte run at `logical` goes: (devid, offset) list and the
        run's length (to the end of its stripe unit)."""
        for start, chunk in self.chunks.items():
            if start <= logical < start + chunk["length"]:
                break
        else:
            sys.exit(f"address {logical} is outside the chunks")
        inside = logical - start
        stripe_len = chunk["stripe_len"]
        stripes = chunk["stripes"]
        profile = chunk["profile"]
        if profile in ("raid0", "raid10"):
            unit, within = divmod(inside, stripe_len)
            factor = len(stripes) // chunk["sub_stripes"]
            index = (unit % factor) * chunk["sub_stripes"]
            at = (unit // factor) * stripe_len + within
            chosen = stripes[index : index + chunk["sub_stripes"]]
            run = stripe_len - within
        elif profile in PARITY:
            unit, within = divmod(inside, stripe_len)
            data = len(stripes) - PARITY[profile]
            row, index = divmod(unit, data)
            at = row * stripe_len + within
            chosen = [stripes[(row + index) % len(stripes)]]
            run = stripe_len - within
        else:
            at = inside
            chosen = stripes if profile != "single" else stripes[:1]
            run = chunk["length"] - inside
        return [(devid, offset + at) for devid, offset in chosen], run

    def fill_parity(self, images):
        """Writes P (and Q) of every row of the RAID5 and RAID6 chunks."""
        for chunk in self.chunks.values():
            if chunk["profile"] not in PARITY:
                continue
            stripes = chunk["stripes"]
            count = len(stripes)
            data = count - PARITY[chunk["profile"]]
            unit = chunk["stripe_len"]
            for row in range(chunk["per_device"] // unit):

                def place(index):
                    devid, offset = stripes[(row + index) % count]
                    return devid, offset + row * unit

                units = []
                for index in range(data):
                    devid, at = place(index)
                    units.append(bytes(images[devid][at : at + unit]))
                if not any(any(block) for block in units):
                    continue  # zeros: P and Q are zeros, already there
                p = 0
                for block in units:
                    p ^= int.from_bytes(block, "little")
                devid, at = place(data)
                images[devid][at : at + unit] = p.to_bytes(unit, "little")
                if PARITY[chunk["profile"]] == 2:
                    # Horner's rule from the last data unit: Q = Q·2 ^ D.
                    q = bytes(units[-1])
                    for block in reversed(units[:-1]):
                        q = bytes(
                            a ^ b for a, b in zip(q.translate(TIMES_TWO), block)
                        )
                    devid, at = place(data + 1)
                    images[devid][at : at + unit] = q

    def chunk_item(self, chunk, fsid):
        old = chunk["item"]
        out = bytearray(48)
        struct.pack_into(
            "<QQQQIIIHH",
            out,
            0,
            chunk["length"],
            u64(old, 8),
            chunk["stripe_len"],
            chunk["type"],
            u32(old, 32),
            u32(old, 36),
            u32(old, 40),
            len(chunk["stripes"]),
            chunk["sub_stripes"],
        )
        for devid, offset in chunk["stripes"]:
            out += struct.pack("<QQ", devid, offset) + device_uuid(fsid, devid)
        return bytes(out)


def main(argv):
    if len(argv) < 6:
        sys.exit(__doc__)
    source = Source(argv[1])
    data, metadata = argv[2], argv[3]
    size = int(argv[4]) * MIB
    outputs = argv[5:]
    devices = len(outputs)
    layout = Layout(source, data, metadata, devices, size)
    images = {devid: bytearray(size) for devid in range(1, devices + 1)}
    fsid = source.fsid

    def write(logical, block):
        """Writes `block` at the logical address `logical` (every copy)."""
        done = 0
        while done < len(block):
            targets, run = layout.targets(logical + done)
            run = min(run, len(block) - done)
            for devid, offset in targets:
                images[devid][offset : offset + run] = block[done : done + run]
            done += run

    # The bytes of every chunk.
    for logical, (length, _, offset, _) in source.map.items():
        write(logical, source.data[offset : offset + length])

    used = {devid: 0 for devid in images}
    for chunk in layout.chunks.values():
        for devid, _ in chunk["stripes"]:
            used[devid] += chunk["per_device"]

    def dev_item(devid):
        old = source.dev_item
        return (
            struct.pack("<QQQIII", devid, size, used[devid], u32(old, 24), u32(old, 28), u32(old, 32))
            + old[36:66]
            + device_uuid(fsid, devid)
            + fsid
        )

    # The chunk tree.
    entries = [((DEV_ITEMS_OBJECTID, DEV_ITEM_KEY, devid), dev_item(devid)) for devid in images]
    for logical, chunk in sorted(layout.chunks.items()):
        entries.append(((FIRST_CHUNK_TREE_OBJECTID, CHUNK_ITEM_KEY, logical), layout.chunk_item(chunk, fsid)))
    write(source.chunk_root, build_leaf(source.chunk_header, entries, source.nodesize))

    # The device tree.
    dev_root = source.root_of(DEV_TREE)
    leaf = source.node(dev_root)
    chunk_tree_uuid = bytes(leaf[64:80])
    entries = [((DEV_STATS_OBJECTID, PERSISTENT_ITEM_KEY, devid), bytes(40)) for devid in images]
    extents = []
    for logical, chunk in layout.chunks.items():
        for devid, offset in chunk["stripes"]:
            extents.append(
                (
                    (devid, DEV_EXTENT_KEY, offset),
                    struct.pack("<QQQQ", CHUNK_TREE_OBJECTID, FIRST_CHUNK_TREE_OBJECTID, logical, chunk["per_device"])
                    + chunk_tree_uuid,
                )
            )
    entries += sorted(extents)
    write(dev_root, build_leaf(bytes(leaf[:HEADER]), entries, source.nodesize))

    # The block groups of the extent tree.
    extent_root = source.root_of(EXTENT_TREE)
    leaf = source.node(extent_root)
    changed = []
    for key, item in items(leaf):
        if key[1] == BLOCK_GROUP_ITEM_KEY:
            item = item[:16] + struct.pack("<Q", layout.chunks[key[0]]["type"])
        changed.append((key, item))
    write(extent_root, build_leaf(bytes(leaf[:HEADER]), changed, source.nodesize))

    # P and Q of the RAID5 and RAID6 rows, now that every byte is in place.
    layout.fill_parity(images)

    # The superblocks.
    raid56 = any(chunk["profile"] in PARITY for chunk in layout.chunks.values())
    system = [(logical, chunk) for logical, chunk in layout.chunks.items() if chunk["type"] & SYSTEM]
    array = b""
    for logical, chunk in system:
        array += struct.pack("<QBQ", FIRST_CHUNK_TREE_OBJECTID, CHUNK_ITEM_KEY, logical)
        array += layout.chunk_item(chunk, fsid)
    if len(array) > 2048:
        sys.exit("the system chunks do not fit in the superblock")
    for devid, image in images.items():
        for at in (SUPER_AT, MIRROR_AT):
            if at + SUPER_SIZE > size:
                continue
            sb = bytearray(source.sb)
            struct.pack_into("<Q", sb, 0x30, at)
            struct.pack_into("<Q", sb, 0x70, size * devices)
            struct.pack_into("<Q", sb, 0x88, devices)
            if raid56:
                struct.pack_into("<Q", sb, 0xBC, u64(sb, 0xBC) | INCOMPAT_RAID56)
            struct.pack_into("<I", sb, 0xA0, len(array))
            sb[0xC9 : 0xC9 + 98] = dev_item(devid)
            sb[0x32B : 0x32B + 2048] = array + bytes(2048 - len(array))
            for backup in range(4):
                base = 0xB2B + backup * 168
                struct.pack_into("<QQ", sb, base + 96, size * devices, u64(sb, base + 104))
                struct.pack_into("<Q", sb, base + 112, devices)
            checksum(sb)
            image[at : at + SUPER_SIZE] = sb

    for devid, path in enumerate(outputs, start=1):
        image = images[devid]
        with open(path, "wb") as file:
            for at in range(0, size, 65536):
                block = image[at : at + 65536]
                if any(block):
                    file.seek(at)
                    file.write(block)
            file.truncate(size)


if __name__ == "__main__":
    main(sys.argv)
