#!/usr/bin/env python3
"""Leaves an NTFS volume as Windows leaves it when it stops without unmounting
(a crash, a power cut, hibernation or fast startup): changes that are in the
`$LogFile` journal but not yet (all) on the disk.

Usage: ntfs_log_make.py VOLUME VERSION

VOLUME is a volume made by mkntfs and filled by `ntfs_tree.py VOLUME STAMP
log`; VERSION is the log version Windows writes: 1.1 (Windows 7 and older, and
every Windows after a clean shutdown) or 2.0 (Windows 8 and later while the
volume is mounted, so after a crash or with fast startup).

No Linux tool writes an NTFS log, so this script writes one from the layout
ntfs-3g's `ntfsrecover` reads (its source, and ntfs-3g's `logfile.h`, document
it): two restart pages (the restart area with one client, "NTFS", whose oldest
LSN is where the replay starts), then log record pages, each with an update
sequence array, holding log records that may run across pages. The last page
being written also lies in the tail pages before the first log page (pages 2
and 3 for 1.1, 2 to 33 for 2.0), and only there: its place in the log still
holds an older version of it. The log starts in the last page of the file and
wraps around to the first log page, as a log does once it filled its file.

The transactions (all committed, ending with a ForgetTransaction record, but
the last one), in the folders Logged and Moved:

- flushed.txt grows (UpdateResidentValue); this change is on the disk
  already, so its file record has the LSN of the log record: the replay must
  not apply it again;
- created.txt is created in a free file record (InitializeFileRecordSegment
  with the whole record, in Moved, its name added to the index with
  AddIndexEntryRoot, its bit set in the bitmap of the master file table);
- existing.txt gets new data of the same size, grow.txt grows and shrink.txt
  shrinks (UpdateResidentValue);
- old name.txt is renamed to renamed.txt (DeleteAttribute and CreateAttribute
  of its $FILE_NAME, DeleteIndexEntryRoot and AddIndexEntryRoot in Moved);
- deleted.txt is deleted (DeleteIndexEntryRoot, DeallocateFileRecordSegment,
  its bit cleared in the bitmap of the master file table);
- big.bin grows by 4 KiB written to free clusters (SetBitsInNonResidentBitMap
  on $Bitmap, SetNewAttributeSizes, UpdateMappingPairs), and its first
  cluster gets new bytes through UpdateNonResidentValue (its attribute named
  by an OpenNonResidentAttribute record);
- a last transaction that changes existing.txt again is not committed (no
  ForgetTransaction): the replay must leave it out.

Noop records fill the log so that records run across pages.

The volume's dirty flag is set in $Volume, as Windows leaves it.
"""
import struct
import sys

PAGE = 4096
SECTOR = 512
HEADER = 0x30
# Log record types and operations (ntfsrecover.h).
STANDARD, CHECKPOINT = 1, 2
NOOP, CLR, INIT_RECORD, DEALLOCATE_RECORD = 0, 1, 2, 3
CREATE_ATTRIBUTE, DELETE_ATTRIBUTE, UPDATE_RESIDENT, UPDATE_NONRESIDENT = 5, 6, 7, 8
UPDATE_MAPPING, SET_SIZES = 9, 11
ADD_INDEX_ROOT, DELETE_INDEX_ROOT = 12, 13
SET_BITS, CLEAR_BITS = 21, 22
FORGET, OPEN_ATTRIBUTE = 27, 28
ACTS_ON_MFT = 2
# Attribute types.
AT_FILE_NAME, AT_DATA, AT_INDEX_ROOT, AT_BITMAP, AT_END = 0x30, 0x80, 0x90, 0xB0, 0xFFFFFFFF
AT_VOLUME_INFORMATION = 0x70


def le16(data, at):
    return struct.unpack_from("<H", data, at)[0]


def le32(data, at):
    return struct.unpack_from("<I", data, at)[0]


def le64(data, at):
    return struct.unpack_from("<Q", data, at)[0]


def align8(n):
    return (n + 7) & ~7


def unprotect(record):
    """The record with its update sequence array applied."""
    record = bytearray(record)
    usa, count = le16(record, 4), le16(record, 6)
    for i in range(1, count):
        end = i * SECTOR
        assert record[end - 2:end] == record[usa:usa + 2], "torn record"
        record[end - 2:end] = record[usa + 2 * i:usa + 2 * i + 2]
    return record


def protect(record):
    """The record with a new update sequence number, as ntfs-3g writes it."""
    record = bytearray(record)
    usa, count = le16(record, 4), le16(record, 6)
    usn = le16(record, usa) + 1
    if usn in (0, 0xFFFF):
        usn = 1
    struct.pack_into("<H", record, usa, usn)
    for i in range(1, count):
        end = i * SECTOR
        record[usa + 2 * i:usa + 2 * i + 2] = record[end - 2:end]
        struct.pack_into("<H", record, end - 2, usn)
    return record


def attributes(record):
    """(offset, type, length) of each attribute of an unprotected record."""
    at = le16(record, 0x14)
    while le32(record, at) != AT_END:
        length = le32(record, at + 4)
        yield at, le32(record, at), length
        at += length


def runs(pairs):
    """The (lcn, length) runs of mapping pairs."""
    out, lcn, at = [], 0, 0
    while pairs[at]:
        header = pairs[at]
        size, offset = header & 15, header >> 4
        length = int.from_bytes(pairs[at + 1:at + 1 + size], "little")
        delta = int.from_bytes(pairs[at + 1 + size:at + 1 + size + offset], "little", signed=True)
        lcn += delta
        out.append((lcn, length))
        at += 1 + size + offset
    return out


def encode_runs(extents):
    """Mapping pairs of (lcn, length) runs, with the terminating zero."""
    out, previous = bytearray(), 0
    for lcn, length in extents:
        size = (length.bit_length() + 8) // 8
        delta = lcn - previous
        offset = (delta.bit_length() + 8) // 8
        out.append(size | offset << 4)
        out += length.to_bytes(size, "little")
        out += delta.to_bytes(offset, "little", signed=True)
        previous = lcn
    return out + b"\0"


class Volume:
    def __init__(self, path):
        self.path = path
        self.data = bytearray(open(path, "rb").read())
        boot = self.data[:SECTOR]
        self.cluster = le16(boot, 0x0B) * boot[0x0D]
        per = struct.unpack_from("<b", boot, 0x40)[0]
        self.record_size = self.cluster * per if per > 0 else 1 << -per
        mft = self.record(0, raw=True)
        data = [a for a in attributes(mft) if a[1] == AT_DATA][0]
        self.mft_runs = runs(mft[data[0] + le16(mft, data[0] + 0x20):])
        self.mft_records = le64(mft, data[0] + 0x30) // self.record_size
        bitmap = [a for a in attributes(mft) if a[1] == AT_BITMAP][0]
        assert mft[bitmap[0] + 8], "the MFT bitmap is resident"
        self.mft_bitmap_lcn = runs(mft[bitmap[0] + le16(mft, bitmap[0] + 0x20):])[0][0]

    def record_at(self, number):
        """The byte offset of record `number` (the MFT lies in one run here)."""
        lcn, length = self.mft_runs[0]
        at = number * self.record_size
        assert at + self.record_size <= length * self.cluster, "the MFT is fragmented"
        return lcn * self.cluster + at

    def record(self, number, raw=False):
        if number == 0 and raw:
            boot = self.data[:SECTOR]
            at = le64(boot, 0x30) * self.cluster
        else:
            at = self.record_at(number)
        return unprotect(self.data[at:at + self.record_size])

    def put_record(self, number, record):
        at = self.record_at(number)
        record = protect(record)
        self.data[at:at + self.record_size] = record
        if number < 4:
            # And in $MFTMirr, which holds the first four records.
            mirror = self.record(1)
            data = [a for a in attributes(mirror) if a[1] == AT_DATA][0][0]
            lcn = runs(mirror[data + le16(mirror, data + 0x20):])[0][0]
            at = lcn * self.cluster + number * self.record_size
            self.data[at:at + self.record_size] = record

    def address(self, number):
        """target_vcn, cluster_index and the LCNs of record `number`."""
        at = number * self.record_size
        vcn = at // self.cluster
        index = (at % self.cluster) // SECTOR
        count = max(1, self.record_size // self.cluster)
        first = self.mft_runs[0][0] + vcn
        return vcn, index, list(range(first, first + count))

    def find(self, name):
        """The record of the file `name` (in any folder)."""
        for number in range(16, self.mft_records):
            record = self.record(number)
            if record[:4] != b"FILE" or not le16(record, 0x16) & 1:
                continue
            for at, kind, _ in attributes(record):
                if kind == AT_FILE_NAME:
                    value = at + le16(record, at + 0x14)
                    length = record[value + 0x40]
                    if record[value + 0x42:value + 0x42 + 2 * length].decode("utf-16-le") == name:
                        return number
        raise SystemExit(f"ntfs_log_make.py: {name} not found")

    def free_clusters(self, count):
        """The first run of `count` free clusters (by $Bitmap)."""
        record = self.record(6)
        data = [a for a in attributes(record) if a[1] == AT_DATA][0]
        lcn = runs(record[data[0] + le16(record, data[0] + 0x20):])[0][0]
        bitmap = self.data[lcn * self.cluster:]
        total = le64(self.data, 0x28) * le16(self.data, 0x0B) // self.cluster
        for start in range(total // 2, total - count):
            if all(not bitmap[c // 8] >> (c % 8) & 1 for c in range(start, start + count)):
                return lcn, start
        raise SystemExit("ntfs_log_make.py: no free clusters")

    def save(self):
        open(self.path, "wb").write(self.data)


class Log:
    """Log records laid out in pages, with their LSNs."""

    def __init__(self, size, version, sequence):
        self.size = size
        self.version = version
        self.first = 4 if version == (1, 1) else 34
        self.pages = size // PAGE
        self.seq_bits = 67 - size.bit_length()
        self.sequence = sequence
        # The log starts in the last page and wraps around.
        self.page = self.pages - 1
        self.at = 0x40
        self.records = []
        self.previous = 0
        self.transactions = {}

    def lsn(self, page, at):
        return self.sequence << (64 - self.seq_bits) | (page * PAGE + at) >> 3

    def _advance(self, count):
        """Moves `count` bytes of record data forward, across pages."""
        while count:
            room = PAGE - self.at
            step = min(room, count)
            self.at += step
            count -= step
            if self.at == PAGE:
                self._next_page()

    def _next_page(self):
        self.page += 1
        self.at = 0x40
        if self.page == self.pages:
            self.page = self.first
            self.sequence += 1

    def add(self, body, kind=STANDARD, transaction=0):
        """Adds a record with `body` (from offset 0x30), returns its LSN."""
        assert len(body) % 8 == 0
        if PAGE - self.at < HEADER:
            self._next_page()
        lsn = self.lsn(self.page, self.at)
        undo_next = self.transactions.get(transaction, 0)
        header = struct.pack(
            "<QQQIHHIIH6x", lsn, self.previous, undo_next, len(body), 0, 0, kind,
            transaction, 0,
        )
        self.records.append((lsn, self.page, self.at, header + body))
        self._advance(HEADER + len(body))
        self.previous = lsn
        if transaction:
            self.transactions[transaction] = lsn
        return lsn

    def action(self, transaction, redo_op, undo_op, redo=b"", undo=b"", lcns=(), vcn=0,
               index=0, record_offset=0, attribute_offset=0, target=0, flags=0):
        lcn_list = b"".join(struct.pack("<q", lcn) for lcn in lcns)
        # Offsets from 0x30 with LCNs, from 0x28 without (as ntfsrecover reads them).
        base = 0x20 + len(lcn_list) + (0 if lcns else 8)
        redo_offset = base
        undo_offset = base + align8(len(redo)) if redo else base
        if not redo and not undo:
            redo_offset = undo_offset = base
        body = struct.pack(
            "<HHHHHHHHHHHHq", redo_op, undo_op, redo_offset, len(redo), undo_offset,
            len(undo), target, len(lcns), record_offset, attribute_offset, index, flags, vcn,
        ) + lcn_list
        body += redo + bytes(align8(len(redo)) - len(redo))
        body += undo + bytes(align8(len(undo)) - len(undo))
        return self.add(body, STANDARD, transaction)

    def layout(self, records):
        """The content of every page `records` touch: its bytes, the LSNs of
        the records starting and ending in it, the last record touching it and
        where the last record ending in it ends."""
        pages = {}
        for lsn, page, at, data in records:
            offset = 0
            while offset < len(data):
                content = pages.setdefault(page, {"data": bytearray(PAGE), "starts": [],
                                                  "ends": [], "end": 0})
                if offset == 0:
                    content["starts"].append(lsn)
                step = min(PAGE - at, len(data) - offset)
                content["data"][at:at + step] = data[offset:offset + step]
                offset += step
                at += step
                content["spans"] = lsn
                if offset == len(data):
                    content["ends"].append(lsn)
                    content["end"] = at
                if at == PAGE and offset < len(data):
                    page = page + 1 if page + 1 < self.pages else self.first
                    at = 0x40
        return pages

    def page_bytes(self, content, file_offset=None):
        data = bytearray(content["data"])
        last = content["starts"][-1] if content["starts"] else content["spans"]
        last_end = content["ends"][-1] if content["ends"] else 0
        flags = 1 if content["ends"] else 0
        copy = last if file_offset is None else file_offset
        struct.pack_into("<4sHHQIHHH6xQ", data, 0, b"RCRD", 0x28, PAGE // SECTOR + 1, copy,
                         flags, 1, 1, content["end"] if content["ends"] else 0, last_end)
        return protect(data)

    def restart(self, oldest, restart_lsn, current, current_length):
        page = bytearray(b"\0" * PAGE)
        struct.pack_into("<4sHHQIIHhh", page, 0, b"RSTR", 0x1E, PAGE // SECTOR + 1, 0, PAGE,
                         PAGE, 0x30, self.version[1], self.version[0])
        # The restart area: one client in use, not clean.
        struct.pack_into("<QHHHHIHHqIHHII", page, 0x30, current, 1, 0xFFFF, 0, 0,
                         self.seq_bits, 0x40 + 0xA0, 0x40, self.size, current_length, 0x30,
                         0x40, 0x5EED, 0)
        struct.pack_into("<QQHHH6xI", page, 0x70, oldest, restart_lsn, 0xFFFF, 0xFFFF, 0, 8)
        page[0x90:0x98] = "NTFS".encode("utf-16-le")
        return protect(page)


def file_name_value(parent, name, size, stamp):
    encoded = name.encode("utf-16-le")
    return struct.pack("<Q4QQQIIBB", parent, stamp, stamp, stamp, stamp, align8(size), size,
                       0x20, 0, len(encoded) // 2, 1) + encoded


def resident(kind, value, instance, indexed=0):
    length = align8(0x18 + len(value))
    head = struct.pack("<IIBBHHHIHBB", kind, length, 0, 0, 0x18, 0, instance, len(value), 0x18,
                       indexed, 0)
    return head + value + bytes(length - 0x18 - len(value))


def index_entry(reference, value):
    length = align8(0x10 + len(value))
    return struct.pack("<QHHI", reference, length, len(value), 0) + value + bytes(
        length - 0x10 - len(value))


def entries(record):
    """The INDEX_ROOT attribute offset of a folder record and its entries:
    (offset in the attribute, entry bytes)."""
    root = [a for a in attributes(record) if a[1] == AT_INDEX_ROOT][0][0]
    value = root + le16(record, root + 0x14)
    header = value + 0x10
    at = header + le32(record, header)
    out = []
    while True:
        length = le16(record, at + 8)
        flags = le16(record, at + 0xC)
        out.append((at - root, bytes(record[at:at + length]), flags))
        if flags & 2:
            return root, out
        at += length


def name_of(entry):
    return entry[0x52:0x52 + 2 * entry[0x50]].decode("utf-16-le")


def main():
    path, version = sys.argv[1], tuple(int(n) for n in sys.argv[2].split("."))
    volume = Volume(path)
    numbers = {name: volume.find(name) for name in (
        "Moved", "existing.txt", "grow.txt", "shrink.txt", "flushed.txt", "old name.txt",
        "deleted.txt", "big.bin")}
    logged = numbers["Moved"]
    log_record = volume.record(2)
    data = [a for a in attributes(log_record) if a[1] == AT_DATA][0]
    log_runs = runs(log_record[data[0] + le16(log_record, data[0] + 0x20):])
    assert len(log_runs) == 1, "the log is fragmented"
    log_at = log_runs[0][0] * volume.cluster
    log_size = log_runs[0][1] * volume.cluster
    log_start = 0x2A
    log = Log(log_size, version, log_start)
    mft_target = 0x18

    def mft_action(transaction, number, redo_op, undo_op, redo=b"", undo=b"", record_offset=0,
                   attribute_offset=0):
        vcn, index, lcns = volume.address(number)
        return log.action(transaction, redo_op, undo_op, redo, undo, lcns, vcn, index,
                          record_offset, attribute_offset, mft_target, ACTS_ON_MFT)

    checkpoint = log.add(bytes(0x68), CHECKPOINT)

    def resident_update(number, transaction, new, flush=False):
        """Replaces the unnamed data value of `number` with `new`."""
        record = volume.record(number)
        at = [a for a in attributes(record) if a[1] == AT_DATA][0][0]
        offset, length = le16(record, at + 0x14), le32(record, at + 0x10)
        old = bytes(record[at + offset:at + offset + length])
        lsn = mft_action(transaction, number, UPDATE_RESIDENT, UPDATE_RESIDENT, new, old, at,
                         offset)
        if flush:
            # What the replay does, on the disk already.
            old_length = le32(record, at + 4)
            new_length = align8(offset + len(new))
            attribute = record[at:at + offset] + new + bytes(new_length - offset - len(new))
            struct.pack_into("<I", attribute, 4, new_length)
            struct.pack_into("<I", attribute, 0x10, len(new))
            used = le32(record, 0x18)
            rest = record[at + old_length:used]
            record[at:] = (attribute + rest).ljust(len(record) - at, b"\0")
            struct.pack_into("<I", record, 0x18, used + new_length - old_length)
            struct.pack_into("<Q", record, 8, lsn)
            volume.put_record(number, record)
        return lsn

    def forget(transaction):
        log.action(transaction, FORGET, NOOP)

    def noops(count, transaction=0x08):
        for n in range(count):
            log.action(transaction, NOOP, NOOP, b"padding record %03d......" % n)

    # Already on the disk.
    resident_update(numbers["flushed.txt"], 0x10, b"flushed, and grown by the log\n", True)
    forget(0x10)
    noops(20)

    # created.txt in a free record.
    created = 40
    stamp = 133_488_000_000_000_000
    free = volume.record(created)
    assert not le16(free, 0x16) & 1
    sequence = le16(free, 0x10) or 1
    record = bytearray(volume.record_size)
    struct.pack_into("<4sHHQHHHHIIQHHI", record, 0, b"FILE", 0x30,
                     volume.record_size // SECTOR + 1, 0, sequence, 1, 0x38, 1, 0,
                     volume.record_size, 0, 3, 0, created)
    struct.pack_into("<H", record, 0x30, le16(free, le16(free, 4)))
    content = b"created by the log\n"
    reference = logged | le16(volume.record(logged), 0x10) << 48
    name = file_name_value(reference, "created.txt", len(content), stamp)
    attrs = (resident(0x10, struct.pack("<4QIIIIIIQQ", stamp, stamp, stamp, stamp, 0x20, 0, 0,
                                       0, 0, 0, 0, 0), 0)
             + resident(AT_FILE_NAME, name, 1, 1) + resident(AT_DATA, content, 2))
    record[0x38:0x38 + len(attrs)] = attrs
    end = 0x38 + len(attrs)
    struct.pack_into("<II", record, end, AT_END, 0)
    struct.pack_into("<I", record, 0x18, end + 8)
    mft_action(0x20, created, INIT_RECORD, NOOP, bytes(record[:end + 8]))
    root, listed = entries(volume.record(logged))
    first_entry = listed[0][0]
    # The entries of Moved (but the last, empty one) as the log leaves them.
    index = [entry for at, entry, flags in listed if not flags & 2]

    def index_offset(name):
        """Where the entry of `name` lies (or goes) in the index root."""
        offset = first_entry
        for entry in index:
            if name_of(entry).upper() >= name.upper():
                break
            offset += len(entry)
        return offset

    def add_entry(transaction, entry):
        offset = index_offset(name_of(entry))
        mft_action(transaction, logged, ADD_INDEX_ROOT, DELETE_INDEX_ROOT, entry, b"", root,
                   offset)
        index.append(entry)
        index.sort(key=lambda e: name_of(e).upper())

    def delete_entry(transaction, name):
        entry = [e for e in index if name_of(e) == name][0]
        mft_action(transaction, logged, DELETE_INDEX_ROOT, ADD_INDEX_ROOT, b"", entry, root,
                   index_offset(name))
        index.remove(entry)

    add_entry(0x20, index_entry(created | sequence << 48, name))
    log.action(0x20, SET_BITS, CLEAR_BITS, struct.pack("<II", created, 1),
               struct.pack("<II", created, 1), [volume.mft_bitmap_lcn], target=0x20)
    forget(0x20)

    resident_update(numbers["existing.txt"], 0x28, b"EXISTING, after the log!\n")
    forget(0x28)
    resident_update(numbers["grow.txt"], 0x30, b"grown by the log to a longer text\n")
    forget(0x30)
    resident_update(numbers["shrink.txt"], 0x38, b"cut!!!!\n")
    forget(0x38)
    noops(12)

    # Rename.
    number = numbers["old name.txt"]
    record = volume.record(number)
    at = [a for a in attributes(record) if a[1] == AT_FILE_NAME][0]
    old_attribute = bytes(record[at[0]:at[0] + at[2]])
    value = old_attribute[0x18:0x18 + le32(old_attribute, 0x10)]
    renamed = value[:0x40] + bytes([len("renamed.txt"), value[0x41]]) + "renamed.txt".encode(
        "utf-16-le")
    instance = le16(record, 0x28)
    new_attribute = resident(AT_FILE_NAME, renamed, instance, 1)
    mft_action(0x40, number, DELETE_ATTRIBUTE, CREATE_ATTRIBUTE, b"", old_attribute, at[0])
    mft_action(0x40, number, CREATE_ATTRIBUTE, DELETE_ATTRIBUTE, new_attribute, b"", at[0])
    delete_entry(0x40, "old name.txt")
    add_entry(0x40, index_entry(number | le16(record, 0x10) << 48, renamed))
    forget(0x40)

    # Delete.
    number = numbers["deleted.txt"]
    record = volume.record(number)
    delete_entry(0x50, "deleted.txt")
    mft_action(0x50, number, DEALLOCATE_RECORD, INIT_RECORD, b"",
               bytes(record[:le32(record, 0x18)]))
    log.action(0x50, CLEAR_BITS, SET_BITS, struct.pack("<II", number, 1),
               struct.pack("<II", number, 1), [volume.mft_bitmap_lcn], target=0x20)
    forget(0x50)

    # big.bin grows into free clusters written directly (data is not logged).
    number = numbers["big.bin"]
    record = volume.record(number)
    at = [a for a in attributes(record) if a[1] == AT_DATA][0][0]
    pairs_at = le16(record, at + 0x20)
    old_pairs = bytes(record[at + pairs_at:at + le32(record, at + 4)])
    extents = runs(old_pairs)
    grow = 4096
    count = grow // volume.cluster
    bitmap_lcn, start = volume.free_clusters(count)
    tail = b"".join(b"big.bin grown by the log, line %03d\n" % n for n in range(200))[:grow]
    volume.data[start * volume.cluster:start * volume.cluster + grow] = tail
    old_size = le64(record, at + 0x30)
    allocated = le64(record, at + 0x28)
    new_pairs = encode_runs(extents + [(start, count)])
    new_pairs += bytes(align8(pairs_at + len(new_pairs)) - pairs_at - len(new_pairs))
    if len(new_pairs) < len(old_pairs):
        new_pairs += bytes(len(old_pairs) - len(new_pairs))
    first_bit = start % (volume.cluster * 8)
    log.action(0x60, SET_BITS, CLEAR_BITS, struct.pack("<II", first_bit, count),
               struct.pack("<II", first_bit, count),
               [bitmap_lcn + start // (volume.cluster * 8)], target=0x28)
    new_size = old_size + grow
    sizes_value = struct.pack("<3Q", allocated + count * volume.cluster, new_size, new_size)
    mft_action(0x60, number, SET_SIZES, SET_SIZES, sizes_value,
               bytes(record[at + 0x28:at + 0x40]), at, 0)
    # After the sizes: ntfs-3g checks the runs against the allocated size.
    mft_action(0x60, number, UPDATE_MAPPING, UPDATE_MAPPING, new_pairs, old_pairs, at, pairs_at)
    # Its attribute in the open attribute table (the Windows 10 layout).
    log.action(0x60, OPEN_ATTRIBUTE, NOOP,
               struct.pack("<QQIIQQ", 0, 0, AT_DATA, 0, number | le16(record, 0x10) << 48, 0),
               target=0x30)
    first = extents[0][0]
    patch = b"PATCHED BY THE LOG, NOT BY WINDOWS DATA WRITES\n\0"
    old = bytes(volume.data[first * volume.cluster + 64:first * volume.cluster + 64 + len(patch)])
    log.action(0x60, UPDATE_NONRESIDENT, UPDATE_NONRESIDENT, patch, old, [first], vcn=0,
               attribute_offset=64, target=0x30)
    forget(0x60)
    noops(30)

    # Not committed.
    resident_update(numbers["existing.txt"], 0x70, b"not committed, not shown\n")

    last_lsn, last_page, _, _ = log.records[-1]
    assert sum(1 for r in log.records if r[1] == last_page) >= 2, "the last page needs two records"
    # The restart area was written at the checkpoint; the log went on.
    restart = log.restart(checkpoint, checkpoint, checkpoint, 0x68)
    region = bytearray(b"\xff" * log_size)
    region[0:PAGE] = restart
    region[PAGE:2 * PAGE] = restart
    pages = log.layout(log.records)
    # The pages the log has not reached in this lap hold the previous lap:
    # one stale record each (a sequence number lower by one).
    for page in range(log.first, log.pages):
        lsn = (log_start - 1) << (64 - log.seq_bits) | (page * PAGE + 0x40) >> 3
        body = struct.pack("<HHHHHHHHHHHHq", NOOP, NOOP, 0x28, 0, 0x28, 0, 0, 0, 0, 0, 0, 0, 0)
        body += bytes(PAGE - 8 - 0x40 - HEADER - len(body))
        record = struct.pack("<QQQIHHIIH6x", lsn, 0, 0, len(body), 0, 0, STANDARD, 8, 0)
        stale = bytearray(PAGE)
        stale[0x40:0x40 + HEADER + len(body)] = record + body
        content = {"data": stale, "starts": [lsn], "ends": [lsn], "end": PAGE - 8,
                   "spans": lsn}
        region[page * PAGE:(page + 1) * PAGE] = log.page_bytes(content)
    for page, content in pages.items():
        region[page * PAGE:(page + 1) * PAGE] = log.page_bytes(content)
    # The last page is only in a tail page: its own place holds it as it was
    # before its last record was written.
    older = log.layout(log.records[:-1])[last_page]
    region[last_page * PAGE:(last_page + 1) * PAGE] = log.page_bytes(older)
    if version == (1, 1):
        region[2 * PAGE:3 * PAGE] = log.page_bytes(pages[last_page], last_page * PAGE)
        # Page 3: an older tail copy.
        region[3 * PAGE:4 * PAGE] = log.page_bytes(older, last_page * PAGE)
    else:
        region[2 * PAGE:3 * PAGE] = log.page_bytes(pages[last_page])
    volume.data[log_at:log_at + log_size] = region

    # $Volume: dirty.
    record = volume.record(3)
    at = [a for a in attributes(record) if a[1] == AT_VOLUME_INFORMATION][0][0]
    value = at + le16(record, at + 0x14)
    struct.pack_into("<H", record, value + 10, le16(record, value + 10) | 1)
    volume.put_record(3, record)
    volume.save()


if __name__ == "__main__":
    main()
