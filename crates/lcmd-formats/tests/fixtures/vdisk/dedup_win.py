#!/usr/bin/env python3
"""Takes the parts the fixture `ntfs-dedup-win.img` needs out of a volume
deduplicated by Windows Server 2025 (the sample `dedup.vhdx`,
optimized with `Start-DedupJob -Type Optimization`, then garbage collected).

Usage: dedup_win.py PARTITION OUT NAME...

PARTITION is the NTFS partition of the sample (`qemu-img convert -O raw`,
then `7z e` of its "Basic data partition"). For the deduplicated files NAME
(in the root folder) it writes, byte for byte as Windows wrote them:

    OUT/reparse/NAME            the reparse point of the file
                                (REPARSE_DATA_BUFFER)
    OUT/sizes                   "NAME SIZE" per file
    OUT/store/GUID              the name of the chunk store folder
    OUT/store/Stream/…          the stream containers, whole
    OUT/store/Data/…            the data containers, cut after the last
                                chunk the files use (the containers of the
                                sample hold 22 MB of other files' chunks)

The chunks of the files are found by reading their stream maps (layout:
crates/lcmd-core/src/vfs/archive/vdisk/ntfs/dedup/mod.rs); nothing is
decompressed or changed. A small NTFS reader (boot sector, `$MFT` runs,
file records with their fixups, non-resident attributes; no attribute lists)
finds the files.
"""
import os
import struct
import sys

STORE = ("System Volume Information", "Dedup", "ChunkStore")


class Ntfs:
    def __init__(self, path):
        self.file = open(path, "rb")
        boot = self.file.read(512)
        self.sector = struct.unpack_from("<H", boot, 11)[0]
        self.cluster = self.sector * boot[13]
        clusters = struct.unpack_from("<b", boot, 0x40)[0]
        self.record_size = self.cluster * clusters if clusters > 0 else 1 << -clusters
        mft = struct.unpack_from("<Q", boot, 0x30)[0] * self.cluster
        self.file.seek(mft)
        first = self.fixup(self.file.read(self.record_size))
        self.mft = self.data(first, 0x80)

    def fixup(self, record):
        record = bytearray(record)
        offset, count = struct.unpack_from("<HH", record, 4)
        for index in range(1, count):
            end = index * self.sector
            record[end - 2:end] = record[offset + 2 * index:offset + 2 * index + 2]
        return bytes(record)

    @staticmethod
    def attributes(record):
        at = struct.unpack_from("<H", record, 0x14)[0]
        while at + 8 <= len(record):
            kind, length = struct.unpack_from("<II", record, at)
            if kind == 0xFFFFFFFF or length == 0:
                return
            if kind == 0x20:
                sys.exit("dedup_win.py: attribute lists are not supported")
            yield kind, record[at:at + length]
            at += length

    def value(self, attribute):
        """The value of a resident or non-resident attribute."""
        if attribute[8] == 0:
            length, offset = struct.unpack_from("<IH", attribute, 0x10)
            return attribute[offset:offset + length]
        size = struct.unpack_from("<Q", attribute, 0x30)[0]
        at = struct.unpack_from("<H", attribute, 0x20)[0]
        lcn, out = 0, bytearray()
        while attribute[at]:
            header = attribute[at]
            count_len, offset_len = header & 15, header >> 4
            at += 1
            count = int.from_bytes(attribute[at:at + count_len], "little")
            at += count_len
            if offset_len == 0:
                out += bytes(count * self.cluster)
                continue
            lcn += int.from_bytes(attribute[at:at + offset_len], "little", signed=True)
            at += offset_len
            self.file.seek(lcn * self.cluster)
            out += self.file.read(count * self.cluster)
        return bytes(out[:size])

    def data(self, record, kind):
        return next(self.value(attribute) for found, attribute in self.attributes(record)
                    if found == kind and attribute[9] == 0)

    def records(self):
        """(number, parent, name, record) of every file record in use."""
        for number in range(len(self.mft) // self.record_size):
            record = self.mft[number * self.record_size:(number + 1) * self.record_size]
            if record[:4] != b"FILE" or not struct.unpack_from("<H", record, 0x16)[0] & 1:
                continue
            record = self.fixup(record)
            for kind, attribute in self.attributes(record):
                if kind != 0x30:
                    continue
                name = self.value(attribute)
                if name[0x41] == 2:
                    continue
                parent = struct.unpack_from("<Q", name, 0)[0] & 0xFFFFFFFFFFFF
                length = name[0x40]
                yield number, parent, name[0x42:0x42 + 2 * length].decode("utf-16-le"), record

    def tree(self):
        """{(parent, name): (number, record)} with names folded to lower
        case."""
        return {(parent, name.lower()): (number, record)
                for number, parent, name, record in self.records()}


def children(tree, folder):
    return {name: entry for (parent, name), entry in tree.items() if parent == folder}


def main():
    partition, out, names = sys.argv[1], sys.argv[2], sys.argv[3:]
    ntfs = Ntfs(partition)
    tree = ntfs.tree()
    folder = 5
    for name in STORE:
        folder = tree[(folder, name.lower())][0]
    stores = [name for name in children(tree, folder) if name.endswith(".ddp")]
    if len(stores) != 1:
        sys.exit(f"dedup_win.py: {len(stores)} chunk stores")
    store = tree[(folder, stores[0])][0]
    containers = {}
    for kind in ("data", "stream"):
        for name, (_, record) in children(tree, tree[(store, kind)][0]).items():
            if name.endswith(".ccc"):
                containers[(kind, int(name[:8], 16), int(name[9:17], 16))] = (
                    name.upper().replace(".CCC", ".ccc"), ntfs.data(record, 0x80))
    os.makedirs(os.path.join(out, "reparse"), exist_ok=True)
    used = {}
    sizes = []
    for name in names:
        record = tree[(5, name.lower())][1]
        point = ntfs.data(record, 0xC0)
        with open(os.path.join(out, "reparse", name), "wb") as target:
            target.write(point)
        body = point[8:]
        # DdRp: the stream map's reference, stored length and the file size.
        at = body.index(b"DdRp")
        dd = body[at:at + struct.unpack_from("<I", body, at + 8)[0]]
        fields = struct.unpack_from("<H", dd, 14)[0]
        where = next(dd[offset:offset + length] for kind, length, offset in
                     (struct.unpack_from("<HHI", dd, 16 + 8 * index) for index in range(fields))
                     if kind == 0x0D and length >= 0x40)
        number, cont, offset, gen = struct.unpack_from("<IIII", where, 0)
        size = struct.unpack_from("<Q", where, 0x30)[0]
        sizes.append(f"{name} {size}\n")
        smap = containers[("stream", cont, gen)][1]
        assert smap[offset:offset + 4] == b"Ckhr" and struct.unpack_from("<I", smap, offset + 8)[0] == number
        stored, _, part = struct.unpack_from("<IHH", smap, offset + 0x0C)
        body_at = offset + 0x30 + part
        entries = smap[body_at + 8:body_at + stored]
        for index in range(len(entries) // 64):
            number, cont, offset, gen = struct.unpack_from("<IIII", entries, 64 * index)
            data = containers[("data", cont, gen)][1]
            assert data[offset:offset + 4] == b"Ckhr" and struct.unpack_from("<I", data, offset + 8)[0] == number
            stored, _, part = struct.unpack_from("<IHH", data, offset + 0x0C)
            end = offset + 0x30 + part + stored
            used[(cont, gen)] = max(used.get((cont, gen), 0), end)
    with open(os.path.join(out, "sizes"), "w") as target:
        target.writelines(sizes)
    os.makedirs(os.path.join(out, "store", "Data"), exist_ok=True)
    os.makedirs(os.path.join(out, "store", "Stream"), exist_ok=True)
    with open(os.path.join(out, "store", "GUID"), "w") as target:
        target.write(tree_name(ntfs, store, folder) + "\n")
    for (kind, cont, gen), (name, data) in containers.items():
        if kind == "data":
            if (cont, gen) not in used:
                continue
            data = data[:(used[(cont, gen)] + 7) // 8 * 8]
        with open(os.path.join(out, "store", kind.capitalize(), name), "wb") as target:
            target.write(data)


def tree_name(ntfs, number, parent):
    """The name of the record `number` in the folder `parent`, as stored."""
    for found, folder, name, _ in ntfs.records():
        if found == number and folder == parent:
            return name
    sys.exit("dedup_win.py: no chunk store name")


if __name__ == "__main__":
    main()
