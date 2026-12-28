#!/usr/bin/env python3
"""Lists the ext volumes of a raw disk image as e2fsprogs sees them.

Usage: ext_listing.py [--replay] IMAGE

For every ext volume of IMAGE (each partition of an MBR or GPT disk, or the
whole image when it has no partition table), prints a section header
`[partition N]` (`[volume]` for a bare volume) and one line per entry, tab
separated:

    path  kind  mode  uid  gid  size  mtime  atime  ctime  crtime  data

kind is f, d, l, c, b, p or s; mode the full octal i_mode; times
`seconds.nanoseconds` (`-` when the inode does not hold that time); data
the SHA-256 of a file's contents as `debugfs rdump` wrote them (cut to the
inode's size: rdump writes the whole `i_block` of inline files), a link's
target, a device's `major:minor`, else `-`. Then, for every regular file
with extended attributes, one line each:

    path  xattr  name  sha256

with the SHA-256 of the value as `debugfs ea_get` reads it (the inline data,
`system.data`, is file data and left out). `ea_get` gives POSIX ACLs in the
`getxattr` form but with id 0 where the kernel writes -1 (owner, group, mask,
others): those ids are written as -1, as `getfattr` shows them. Folders are
walked with `debugfs ls -p`, inodes read with `debugfs stat`. The tests of
lcmd's ext reader (`tests/vdisk_ext.rs`) compare what lcmd lists and reads
with this.

With --replay, the journal of each volume is first replayed by
`e2fsck -E journal_only` (on a copy): lcmd replays it in memory and must show
the same.
"""
import hashlib
import os
import re
import struct
import subprocess
import sys
import tempfile


def partitions(image):
    """(number, offset, length) of each partition, or [(0, 0, size)]."""
    with open(image, "rb") as disk:
        head = disk.read(512)
        gpt = disk.read(512)
        size = disk.seek(0, os.SEEK_END)
        if head[510:512] != b"\x55\xaa":
            return [(0, 0, size)]
        if gpt[:8] == b"EFI PART":
            entries_lba, count, entry_size = struct.unpack_from("<QII", gpt, 72)
            found = []
            for index in range(count):
                disk.seek(entries_lba * 512 + index * entry_size)
                entry = disk.read(entry_size)
                first, last = struct.unpack_from("<QQ", entry, 32)
                if entry[:16] != bytes(16):
                    found.append((index + 1, first * 512, (last - first + 1) * 512))
            return found
        found = []
        for index in range(4):
            entry = head[446 + 16 * index : 462 + 16 * index]
            start, sectors = struct.unpack_from("<II", entry, 8)
            if entry[4] != 0 and sectors:
                found.append((index + 1, start * 512, sectors * 512))
        return found


def debugfs(volume, commands):
    """The output of each debugfs command, in order."""
    script = "".join(command + "\n" for command in commands)
    output = subprocess.run(
        ["debugfs", "-f", "-", volume],
        input=script.encode(),
        capture_output=True,
        check=True,
    ).stdout
    parts = re.split(rb"^debugfs: .*\n", output, flags=re.M)
    return parts[1:]


def time(raw, extra):
    seconds = int(raw, 16)
    if seconds >= 1 << 31:
        seconds -= 1 << 32
    nanos = 0
    if extra is not None:
        extra = int(extra, 16)
        seconds += (extra & 3) << 32
        nanos = extra >> 2
    return f"{seconds}.{nanos:09d}"


KINDS = {0o04: "d", 0o10: "f", 0o12: "l", 0o02: "c", 0o06: "b", 0o01: "p", 0o14: "s"}


def listing(volume, out):
    entries = []  # (path, inode, mode)
    # Folders and files are named by inode number: debugfs has no escape
    # for quotes or backslashes in a quoted path.
    folders = [("", 2)]
    while folders:
        outputs = debugfs(volume, [f"ls -p <{inode}>" for _, inode in folders])
        next_folders = []
        for (prefix, _), text in zip(folders, outputs):
            for line in text.splitlines():
                fields = line.split(b"/")
                if len(fields) < 7:
                    continue
                inode, mode, name = int(fields[1]), int(fields[2], 8), fields[5]
                if name in (b".", b"..") or inode == 0:
                    continue
                path = (prefix + "/" if prefix else "") + name.decode()
                entries.append((path, inode, mode))
                if mode >> 12 == 0o04:
                    next_folders.append((path, inode))
        folders = next_folders
    inodes = sorted({inode for _, inode, _ in entries})
    stats = dict(zip(inodes, debugfs(volume, [f"stat <{inode}>" for inode in inodes])))
    with tempfile.TemporaryDirectory() as dump:
        subprocess.run(
            ["debugfs", "-R", f"rdump / {dump}", volume],
            capture_output=True,
            check=True,
        )
        for path, inode, mode in sorted(entries):
            text = stats[inode].decode(errors="replace")
            kind = KINDS[mode >> 12]
            owner = re.search(r"User:\s+(\d+)\s+Group:\s+(\d+)", text)
            size = re.search(r"Size: (\d+)", text).group(1)
            times = {}
            for match in re.finditer(r"^\s*(\w+time): 0x([0-9a-f]+)(?::([0-9a-f]+))?", text, re.M):
                times[match.group(1)] = time(match.group(2), match.group(3))
            local = os.path.join(dump, path)
            if kind == "f":
                # rdump writes all 60 bytes of i_block for a file with inline
                # data: only the inode's size is the file.
                with open(local, "rb") as data:
                    payload = hashlib.sha256(data.read()[: int(size)]).hexdigest()
            elif kind == "l":
                payload = os.readlink(local)
            elif kind in "cb":
                device = re.search(r"Device major/minor number: ([0-9a-f]+):([0-9a-f]+)", text)
                payload = f"{int(device.group(1), 16)}:{int(device.group(2), 16)}"
            else:
                payload = "-"
            row = [
                path,
                kind,
                f"{mode:o}",
                owner.group(1),
                owner.group(2),
                size,
                times.get("mtime", "-"),
                times.get("atime", "-"),
                times.get("ctime", "-"),
                times.get("crtime", "-"),
                payload,
            ]
            out.write("\t".join(row) + "\n")
    files = sorted({(path, inode) for path, inode, mode in entries if mode >> 12 == 0o10})
    lists = debugfs(volume, [f"ea_list <{inode}>" for _, inode in files])
    wanted = []
    for (path, inode), text in zip(files, lists):
        for match in re.finditer(rb"^  (\S+) \((\d+)\)", text, re.M):
            name = match.group(1).decode()
            if name != "system.data":
                wanted.append((path, inode, name))
    with tempfile.TemporaryDirectory() as values:
        commands = []
        for index, (_, inode, name) in enumerate(wanted):
            commands.append(f"ea_get -f {values}/{index} <{inode}> {name}")
        debugfs(volume, commands)
        for index, (path, _, name) in enumerate(wanted):
            with open(f"{values}/{index}", "rb") as value:
                value = value.read()
            if name.startswith("system.posix_acl_"):
                value = kernel_acl(value)
            out.write(f"{path}\txattr\t{name}\t{hashlib.sha256(value).hexdigest()}\n")


def kernel_acl(value):
    """An ACL from ea_get with the ids of entries without one set to -1."""
    out = bytearray(value[:4])
    for at in range(4, len(value), 8):
        tag, permissions, entry_id = struct.unpack_from("<HHI", value, at)
        if tag in (0x01, 0x04, 0x10, 0x20):
            entry_id = 0xFFFFFFFF
        out += struct.pack("<HHI", tag, permissions, entry_id)
    return bytes(out)


def main():
    replay = sys.argv[1] == "--replay"
    image = sys.argv[-1]
    out = sys.stdout
    for number, offset, length in partitions(image):
        with open(image, "rb") as disk, tempfile.NamedTemporaryFile() as volume:
            disk.seek(offset)
            remaining = length
            while remaining:
                chunk = disk.read(min(remaining, 1 << 20))
                if not chunk:
                    break
                volume.write(chunk)
                remaining -= len(chunk)
            volume.flush()
            volume.seek(1080)
            if volume.read(2) != b"\x53\xef":
                continue
            if replay:
                subprocess.run(
                    ["e2fsck", "-y", "-E", "journal_only", volume.name],
                    capture_output=True,
                    check=False,
                )
            out.write(f"[partition {number}]\n" if number else "[volume]\n")
            listing(volume.name, out)


if __name__ == "__main__":
    main()
