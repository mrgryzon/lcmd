#!/usr/bin/env python3
"""Fills an NTFS volume made by mkntfs with the tree of the NTFS fixtures.

Usage: ntfs_tree.py VOLUME STAMP [meta | wof PLAIN | dedup PLAIN | dedup-win PARTS |
                                  efs PLAIN | log]

ntfs-3g needs FUSE to mount a volume, which containers usually lack, and its
command line tools cannot make folders, links or reparse points; so this
script calls libntfs-3g (the library behind ntfs-3g, ntfscp and mkntfs)
directly through ctypes. STAMP is the time given to every entry (seconds since
1970, UTC). The tree:

    readme.txt                  "hello from ntfs-3g", also linked as
    Docs/readme link.txt        (a hard link: one file, two names)
    Docs/numbers.txt            about 70 KB (non-resident, several runs)
    Docs/Nested/deep.txt        "deep"
    Long file name.txt          with the DOS name LONGFI~1.TXT
    Zażółć gęślą jaźń.txt       a UTF-8 name
    empty.txt                   0 bytes
    sparse.bin                  1 MiB: a hole, then "tail" at the end
    hidden.txt                  hidden and archive attributes
    readonly.txt                read-only attribute
    link to numbers             a symbolic link to Docs\\numbers.txt (relative)
    Junction                    a junction (mount point) to C:\\Windows
    System Volume Information/  an ordinary folder
    Packed/packed.txt           32000 bytes, compressed (LZNT1) by ntfs-3g
                                because its folder has the compressed attribute
    Packed/text.txt             30000 bytes of text: 4 compression units (8 KiB:
                                16 clusters of 512 bytes), each compressed
    Packed/noise.bin            20000 bytes that do not compress: units stored
                                as they are (no sparse tail)
    Packed/holes.bin            48 KiB: a unit of text, three units never
                                written (sparse), a unit of text and a sparse
                                unit past the initialized size (40 KiB)
    Packed/mixed.bin            48 KiB in turns of compressible and
                                incompressible units
    Packed/one.txt, two.txt     40 KiB each of compressible text, written in
                                turns one unit at a time: their units lie in
                                turns on the disk (fragmented data runs)
    Fragments/a.bin, b.bin      200 KiB each, written in turns 512 bytes at a
                                time: hundreds of data runs, which overflow
                                their records into extension records listed by
                                an attribute list
    Links/target.txt            a file with 40 hard links (Links/link 01.txt
                                to link 40.txt): its names overflow into
                                extension records too

With `meta`, the volume gets the tree of the metadata fixture instead
(`ntfs-meta.img`):

    times.txt                   created 2023-05-06 07:08:09.1234567, modified
                                at STAMP, accessed 2025-02-03 04:05:06.5 (the
                                change time is when the script runs)
    streams.txt                 "main" with named streams: Zone.Identifier
                                (resident), big (88000 bytes, non-resident),
                                sparse (256 KiB: a hole, then "tail") and
                                empty (0 bytes)
    many streams.txt            300 small named streams: more than a file may
                                carry, in extension records
    dup.txt                     the streams dup1 and dup2 (tests rename one)
    app.exe                     an app execution alias (AppExecLink)
    Cloud/                      a cloud folder (cloud files reparse tag) with
    Cloud/online-only.txt       a placeholder whose data is not on the disk
                                (offline, sparse) and
    Cloud/local.txt             a cloud file whose data is on the disk
    socket, fifo, device        WSL special files (AF_UNIX, LX_FIFO, LX_CHR;
                                ntfs-3g refuses to set these tags, so they are
                                set with stand-in tags that patch() replaces
                                after unmounting)
    wsl link                    a WSL symbolic link to times.txt (LX_SYMLINK)
    nfs link, nfs device        an NFS symbolic link to times.txt, an NFS
                                character device 1:3
    wim.dll                     WOF backed by a WIM image (8 KiB, sparse)
    wof.dll                     WOF compressed (XPRESS4K, wof_make.py): 8 KiB
    dedup.bin                   a deduplicated file (8 KiB, no data)
    hsm.bin                     an unknown reparse tag over ordinary data
    projected.txt               a ProjFS placeholder
    Escape/up                   symbolic links that leave the volume or point
    Escape/unc                  to absolute places (..\\..\\outside, a UNC
    Escape/drive                path, a junction to C:\\Users, a relative
    Escape/rooted               link to \\etc\\passwd), and one that stays
    Escape/inside               inside (..\\times.txt)

With `wof PLAIN`, the volume gets files compressed as Windows' WOF does
(`compact /exe:…`: a WOF reparse point, a sparse unnamed data stream of the
file's size and the data in the `WofCompressedData` stream, made by
`wof_make.py`), one folder per algorithm (`ntfs-wof.img`); their data as it
should read is written to the folder PLAIN, by the same paths:

    XPRESS4K/text.txt           20000 bytes of text: 5 chunks of 4 KiB, the
                                last one short
    XPRESS4K/mixed.bin          36 KiB in turns of text and bytes that do not
                                compress: compressed and stored chunks
    XPRESS4K/streams.txt        a small file with a Zone.Identifier stream
    XPRESS8K/text.txt           30000 bytes of text
    XPRESS16K/text.txt          40000 bytes of text
    XPRESS16K/small.txt         1000 bytes: one chunk, no chunk table
    LZX/text.txt                70000 bytes of text: 3 chunks of 32 KiB
    LZX/code.bin                40000 bytes of text with x86 calls (E8
                                translation); its first chunk in aligned,
                                uncompressed and verbatim blocks, the second
                                in an aligned block
    LZX/stored.bin              a chunk of text, then 3000 bytes that do not
                                compress: a stored last chunk

With `dedup PLAIN`, the volume gets files deduplicated as Windows Server's
Data Deduplication stores them (`ntfs-dedup.img`): a dedup reparse point and
a sparse unnamed data stream of the file's size, the data in the chunk store
`System Volume Information/Dedup/ChunkStore/{GUID}.ddp` that `dedup_make.py`
builds (no Linux tool writes one). Their data as it should read is written to
the folder PLAIN, by the same paths, and the containers to PLAIN.store:

    Shared/a.txt                150000 bytes of text in 4 chunks (40000,
                                70000, 32768 and 7232 bytes; the 70000-byte
                                one compressed in two XPRESS blocks)
    Shared/b.txt                a.txt and 20000 bytes of noise: its first
                                three chunks are a.txt's
    big.txt                     247768 bytes of the same text: shares a.txt's
                                first three chunks, then 100000 and 5000
                                (every third chunk is stored, not compressed:
                                the 32768- and 100000-byte ones)
    moved.txt                   50000 bytes of other text in a container of
                                its own whose chunks were moved (redirection
                                table), their old places overwritten
    noise.bin                   9000 bytes of noise (it repeats after 5003
                                bytes): one compressed chunk
    plain.txt                   an ordinary file

With `dedup-win PARTS`, the volume gets files deduplicated by Windows Server
2025 (`ntfs-dedup-win.img`): what `dedup_win.py` took out of a volume Windows
deduplicated (the folder PARTS: the reparse points of the files, their sizes
and the containers of the chunk store, the data container cut after the last
chunk they use), written byte for byte, each file sparse with its reparse
point; and `tiny.txt` ("tiny", not deduplicated: Windows leaves files under
32 KiB alone).

With `efs PLAIN`, the volume gets files encrypted as Windows' Encrypting
File System (EFS) stores them (`ntfs-efs.img`): an `$EFS` logged utility
stream with the file's key for each user and recovery agent, and the data
encrypted in blocks of 512 bytes (`efs_make.py`; ntfs-3g writes the raw
stream and marks the file encrypted, as its `efs_raw` mode does for backup
tools). Their data as it should read is written to the folder PLAIN, by the
same paths, and the certificates (PKCS #12) to PLAIN.certs: `user.pfx`
(password "Zażółć user", 3DES as certutil writes it), `recovery.pfx`
("recovery password", AES-256) and `stranger.pfx` ("stranger password",
AES-256), whose key opens nothing the others open:

    Secret/aes.txt              9000 bytes of text, AES-256, for the user
                                and the recovery agent; written in turns with
                                3des.bin (fragmented data runs)
    Secret/3des.bin             5000 bytes, 3DES, for the user and the
                                recovery agent
    Secret/desx.txt             700 bytes, DESX, for the user
    Secret/streams.txt          AES-256 with the named stream "note" (also
                                encrypted)
    Secret/empty.txt            an encrypted file of 0 bytes
    Secret/recovery only.txt    AES-256 for the stranger and the recovery
                                agent: the user's certificate does not open it
    Secret/stranger.txt         AES-256 for the stranger alone
    Secret/damaged.txt          AES-256 for the user, its $EFS damaged (the
                                offset of its key lists points past the end)
    plain.txt                   an ordinary file

With `log`, the volume gets the files that `ntfs_log_make.py` changes through
its `$LogFile` (`ntfs-log.img`, `ntfs-log2.img`):

    Logged/existing.txt,        small (resident) files whose data the log
    grow.txt, shrink.txt,       changes, grows and shrinks (flushed.txt: also
    flushed.txt                 on the disk already)
    Logged/big.bin              6000 bytes (non-resident), extended by the log
    Logged/kept.txt             a file the log does not touch
    Moved/old name.txt          renamed by the log (Moved has few names: its
    Moved/deleted.txt           index stays in its file record), deleted by
                                the log
"""
import ctypes
import importlib.util
import os
import struct
import sys

S_IFREG = 0o100000
S_IFDIR = 0o040000
AT_DATA = 0x80
READ_ONLY, HIDDEN, ARCHIVE, COMPRESSED, OFFLINE = 0x1, 0x2, 0x20, 0x800, 0x1000
SYSTEM, SPARSE = 0x4, 0x200
# 100 ns intervals between 1601-01-01 and 1970-01-01.
EPOCH = 116444736000000000

lib = ctypes.CDLL("libntfs-3g.so.89")
lib.ntfs_mount.restype = ctypes.c_void_p
lib.ntfs_mount.argtypes = [ctypes.c_char_p, ctypes.c_ulong]
lib.ntfs_umount.argtypes = [ctypes.c_void_p, ctypes.c_int]
lib.ntfs_pathname_to_inode.restype = ctypes.c_void_p
lib.ntfs_pathname_to_inode.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p]
lib.ntfs_create.restype = ctypes.c_void_p
lib.ntfs_create.argtypes = [
    ctypes.c_void_p, ctypes.c_uint32, ctypes.c_char_p, ctypes.c_uint8, ctypes.c_uint32,
]
lib.ntfs_link.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p, ctypes.c_uint8]
lib.ntfs_inode_close.argtypes = [ctypes.c_void_p]
lib.ntfs_attr_open.restype = ctypes.c_void_p
lib.ntfs_attr_open.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_uint32]
lib.ntfs_attr_pwrite.restype = ctypes.c_int64
lib.ntfs_attr_pwrite.argtypes = [ctypes.c_void_p, ctypes.c_int64, ctypes.c_int64, ctypes.c_char_p]
lib.ntfs_attr_truncate.argtypes = [ctypes.c_void_p, ctypes.c_int64]
lib.ntfs_attr_close.argtypes = [ctypes.c_void_p]
for setter in (
    lib.ntfs_set_ntfs_attrib,
    lib.ntfs_set_ntfs_reparse_data,
    lib.ntfs_inode_set_times,
):
    setter.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int]
lib.ntfs_attr_add.argtypes = [
    ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_uint8, ctypes.c_char_p,
    ctypes.c_int64,
]
lib.ntfs_set_efs_info.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int]
lib.ntfs_set_ntfs_dos_name.argtypes = [
    ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int,
]
AT_UNNAMED = ctypes.addressof(ctypes.c_uint16.in_dll(lib, "AT_UNNAMED"))


def check(result, what):
    if not result or (isinstance(result, int) and result < 0):
        sys.exit(f"ntfs_tree.py: {what} failed")
    return result


def utf16(name):
    return name.encode("utf-16-le")


class Volume:
    def __init__(self, path, stamp):
        self.vol = check(lib.ntfs_mount(path.encode(), 0), "mount")
        self.time = struct.pack("<4Q", *([EPOCH + stamp * 10_000_000] * 4))

    def inode(self, path):
        return check(lib.ntfs_pathname_to_inode(self.vol, None, path.encode()), path)

    def create(self, folder, name, kind=S_IFREG):
        parent = self.inode(folder)
        encoded = utf16(name)
        child = check(
            lib.ntfs_create(parent, 0, encoded, len(encoded) // 2, kind), f"create {name}"
        )
        lib.ntfs_inode_close(parent)
        return child

    def write(self, inode, data, at=0, extend=True):
        attr = check(lib.ntfs_attr_open(inode, AT_DATA, AT_UNNAMED, 0), "open data")
        if at and extend:
            check(lib.ntfs_attr_truncate(attr, at) == 0, "truncate")
        check(lib.ntfs_attr_pwrite(attr, at, len(data), data) == len(data), "write")
        lib.ntfs_attr_close(attr)

    def finish(self, inode, attributes=None):
        if attributes is not None:
            value = struct.pack("<I", attributes)
            check(lib.ntfs_set_ntfs_attrib(inode, value, 4, 0) == 0, "set attributes")
        check(lib.ntfs_inode_set_times(inode, self.time, len(self.time), 0) == 0, "set times")
        lib.ntfs_inode_close(inode)

    def file(self, folder, name, data=b"", attributes=None, at=0):
        inode = self.create(folder, name)
        if data:
            self.write(inode, data, at)
        self.finish(inode, attributes)

    def folder(self, folder, name, attributes=None):
        self.finish(self.create(folder, name, S_IFDIR), attributes)

    def reparse(self, folder, name, kind, data, content=b"", attributes=None, size=0):
        """A file or folder with the reparse point `data`, the data `content`
        or `size` bytes never written (a sparse file of that size)."""
        inode = self.create(folder, name, kind)
        if content:
            self.write(inode, content)
        if size:
            attr = check(lib.ntfs_attr_open(inode, AT_DATA, AT_UNNAMED, 0), "open data")
            check(lib.ntfs_attr_truncate(attr, size) == 0, "truncate")
            lib.ntfs_attr_close(attr)
        check(lib.ntfs_set_ntfs_reparse_data(inode, data, len(data), 0) == 0, "reparse")
        self.finish(inode, attributes)

    def stream(self, inode, name, data=b"", at=0):
        """Adds the named stream `name` to `inode` and writes `data` at `at`."""
        encoded = ctypes.create_string_buffer(utf16(name))
        length = len(name.encode("utf-16-le")) // 2
        check(lib.ntfs_attr_add(inode, AT_DATA, encoded, length, None, 0) == 0, "add stream")
        if data:
            attr = check(lib.ntfs_attr_open(inode, AT_DATA, encoded, length), "open stream")
            if at:
                check(lib.ntfs_attr_truncate(attr, at) == 0, "truncate")
            check(lib.ntfs_attr_pwrite(attr, at, len(data), data) == len(data), "write")
            lib.ntfs_attr_close(attr)

    def set_times(self, inode, *stamps):
        """Sets the creation, modification and access times (100 ns units
        since 1970)."""
        value = struct.pack("<3Q", *(EPOCH + stamp for stamp in stamps))
        check(lib.ntfs_inode_set_times(inode, value, len(value), 0) == 0, "set times")
        lib.ntfs_inode_close(inode)

    def umount(self):
        check(lib.ntfs_umount(self.vol, 0) == 0, "umount")


def reparse_buffer(tag, substitute, printed, flags=None):
    """A REPARSE_DATA_BUFFER for a symbolic link (with flags) or a junction."""
    sub, prt = utf16(substitute), utf16(printed)
    # Both names are followed by a NUL, as Windows writes them.
    names = sub + b"\0\0" + prt + b"\0\0"
    header = struct.pack("<HHHH", 0, len(sub), len(sub) + 2, len(prt))
    if flags is not None:
        header += struct.pack("<I", flags)
    body = header + names
    return struct.pack("<IHH", tag, len(body), 0) + body


def plain_reparse(tag, body=b""):
    """A REPARSE_DATA_BUFFER of a Microsoft tag with `body` as its data."""
    return struct.pack("<IHH", tag, len(body), 0) + body


def utf16z(*strings):
    return b"".join(utf16(string) + b"\0\0" for string in strings)


# Tags ntfs-3g refuses to set (it makes WSL special files itself): set with
# stand-ins, replaced in the image by patch().
STAND_INS = {
    0x80007E23: 0x80000023,  # AF_UNIX
    0x80007E24: 0x80000024,  # LX_FIFO
    0x80007E25: 0x80000025,  # LX_CHR
}


def patch(path):
    """Replaces the stand-in tags of STAND_INS in the volume `path` (in the
    reparse point attributes and in the $Reparse index)."""
    with open(path, "r+b") as volume:
        data = bytearray(volume.read())
        for stand_in, tag in STAND_INS.items():
            old, new = struct.pack("<I", stand_in), struct.pack("<I", tag)
            if data.count(old) == 0:
                sys.exit(f"ntfs_tree.py: stand-in tag {stand_in:#x} not found")
            data = data.replace(old, new)
        volume.seek(0)
        volume.write(data)


def meta(volume, path, stamp):
    """The tree of the metadata fixture (see the module comment)."""
    second = 10_000_000
    inode = volume.create("/", "times.txt")
    volume.write(inode, b"times\n")
    volume.set_times(inode, 1683356889 * second + 1234567, stamp * second,
                     1738555506 * second + 5_000_000)
    inode = volume.create("/", "streams.txt")
    volume.write(inode, b"main\n")
    volume.stream(inode, "Zone.Identifier",
                  b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.org/\r\n")
    volume.stream(inode, "big", b"".join(b"%05d big stream line\n" % n for n in range(4000)))
    volume.stream(inode, "sparse", b"tail", (256 << 10) - 4)
    volume.stream(inode, "empty")
    volume.finish(inode)
    inode = volume.create("/", "many streams.txt")
    volume.write(inode, b"many\n")
    for number in range(300):
        volume.stream(inode, f"s{number:03}", b"%03d" % number)
    volume.finish(inode)
    inode = volume.create("/", "dup.txt")
    volume.write(inode, b"dup\n")
    volume.stream(inode, "dup1", b"first\n")
    volume.stream(inode, "dup2", b"second\n")
    volume.finish(inode)
    package = "Microsoft.WindowsTerminal_8wekyb3d8bbwe"
    volume.reparse("/", "app.exe", S_IFREG, plain_reparse(0x8000001B, struct.pack("<I", 3) + utf16z(
        package, package + "!App",
        "C:\\Program Files\\WindowsApps\\Microsoft.WindowsTerminal\\wt.exe", "0")))
    cloud = plain_reparse(0x9000701A, b"FeRp" + bytes(28))
    volume.reparse("/", "Cloud", S_IFDIR, cloud)
    # 64 KiB of which only the last cluster is on the disk.
    volume.reparse("/Cloud", "online-only.txt", S_IFREG, cloud, attributes=OFFLINE)
    inode = volume.inode("/Cloud/online-only.txt")
    volume.write(inode, b"x", (64 << 10) - 1)
    lib.ntfs_inode_close(inode)
    volume.reparse("/Cloud", "local.txt", S_IFREG, cloud, b"on this disk\n")
    for name, stand_in in (("socket", 0x80007E23), ("fifo", 0x80007E24), ("device", 0x80007E25)):
        volume.reparse("/", name, S_IFREG, plain_reparse(stand_in))
    volume.reparse("/", "wsl link", S_IFREG,
                   plain_reparse(0xA000001D, struct.pack("<I", 2) + b"times.txt"))
    volume.reparse("/", "nfs link", S_IFREG,
                   plain_reparse(0x80000014, struct.pack("<Q", 0x014B4E4C) + utf16("times.txt")))
    volume.reparse("/", "nfs device", S_IFREG,
                   plain_reparse(0x80000014, struct.pack("<QII", 0x524843, 1, 3)))
    volume.reparse("/", "wim.dll", S_IFREG, plain_reparse(
        0x80000017, struct.pack("<IIIIq", 1, 1, 1, 0, 7) + bytes(20)), size=8192)
    # XPRESS4K (WOF_EXTERNAL_INFO and the algorithm, without the flags of
    # FILE_PROVIDER_EXTERNAL_INFO_V1), with its data in WofCompressedData.
    inode = volume.create("/", "wof.dll")
    attr = check(lib.ntfs_attr_open(inode, AT_DATA, AT_UNNAMED, 0), "open data")
    check(lib.ntfs_attr_truncate(attr, 8192) == 0, "truncate")
    lib.ntfs_attr_close(attr)
    make = wof_make()
    volume.stream(inode, make.STREAM, make.wof_stream(WOF_DLL, make.XPRESS4K))
    point = plain_reparse(0x80000017, struct.pack("<4I", 1, 2, 1, 0))
    check(lib.ntfs_set_ntfs_reparse_data(inode, point, len(point), 0) == 0, "reparse")
    volume.finish(inode)
    volume.reparse("/", "dedup.bin", S_IFREG, plain_reparse(0x80000013, bytes(16)), size=8192)
    volume.reparse("/", "hsm.bin", S_IFREG, plain_reparse(0xC0000004, b"hsm"),
                   b"stored data\n")
    volume.reparse("/", "projected.txt", S_IFREG, plain_reparse(0x9000001C, bytes(8)))
    volume.folder("/", "Escape")
    for name, kind, target, flags in (
        ("up", 0xA000000C, "..\\..\\outside", 1),
        ("unc", 0xA000000C, "\\\\server\\share", 0),
        ("drive", 0xA0000003, "C:\\Users", None),
        ("rooted", 0xA000000C, "\\etc\\passwd", 1),
        ("inside", 0xA000000C, "..\\times.txt", 1),
    ):
        substitute = target if flags == 1 else "\\??\\" + target.replace("\\\\", "UNC\\", 1)
        volume.reparse("/Escape", name, S_IFDIR if flags is None else S_IFREG,
                       reparse_buffer(kind, substitute, target, flags))
    volume.umount()
    patch(path)


# The data of wof.dll in the meta tree.
WOF_DLL = (b"wof.dll, compressed by Windows\n" * 300)[:8192]


def wof_make():
    """The module wof_make.py beside this script (the interpreter runs
    isolated: no import by name), without leaving bytecode beside it."""
    sys.dont_write_bytecode = True
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "wof_make.py")
    spec = importlib.util.spec_from_file_location("wof_make", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def wof(volume, plain):
    """The tree of the WOF fixture (see the module comment); the data of
    each file goes to the folder `plain` too."""
    make = wof_make()
    prose = text(b"wof", 70000)
    # Calls (0xE8, then the target relative to the next instruction) to 16
    # functions: absolute after the E8 translation of LZX, which counts
    # from the start of each 32 KiB chunk.
    code = bytearray()
    for n in range(4000):
        code += b"call %04d " % n
        target = 0x1000 + (n % 16) * 0x40
        code += b"\xe8" + struct.pack("<i", target - len(code) % 32768) + b"\x90" * (n % 5)
    code = bytes(code[:40000])
    mixed = b"".join(prose[at:at + 4096] if at % 8192 == 0 else noise(4096)
                     for at in range(0, 36 << 10, 4096))
    files = [
        ("XPRESS4K", "text.txt", prose[:20000], None),
        ("XPRESS4K", "mixed.bin", mixed, None),
        ("XPRESS4K", "streams.txt", b"compressed, with a stream\n" * 200, None),
        ("XPRESS8K", "text.txt", prose[:30000], None),
        ("XPRESS16K", "text.txt", prose[:40000], None),
        ("XPRESS16K", "small.txt", prose[:1000], None),
        ("LZX", "text.txt", prose, None),
        ("LZX", "code.bin", code, {
            0: [(make.ALIGNED, 10000), (make.UNCOMPRESSED, 1001), (make.VERBATIM, 9999),
                (make.UNCOMPRESSED, 1000), (make.ALIGNED, 32768 - 22000)],
            1: [(make.ALIGNED, 40000 - 32768)]}),
        ("LZX", "stored.bin", prose[:32768] + noise(3000), None),
    ]
    for folder in ("XPRESS4K", "XPRESS8K", "XPRESS16K", "LZX"):
        volume.folder("/", folder)
        os.makedirs(os.path.join(plain, folder), exist_ok=True)
    algorithms = {name: number for number, name in make.NAMES.items()}
    for folder, name, data, plans in files:
        algorithm = algorithms[folder]
        inode = volume.create("/" + folder, name)
        attr = check(lib.ntfs_attr_open(inode, AT_DATA, AT_UNNAMED, 0), "open data")
        check(lib.ntfs_attr_truncate(attr, len(data)) == 0, "truncate")
        lib.ntfs_attr_close(attr)
        volume.stream(inode, make.STREAM, make.wof_stream(data, algorithm, plans))
        if name == "streams.txt":
            volume.stream(inode, "Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n")
        point = make.reparse_point(algorithm)
        check(lib.ntfs_set_ntfs_reparse_data(inode, point, len(point), 0) == 0, "reparse")
        volume.finish(inode)
        with open(os.path.join(plain, folder, name), "wb") as out:
            out.write(data)
    volume.umount()


def dedup_make():
    """The module dedup_make.py beside this script."""
    sys.dont_write_bytecode = True
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "dedup_make.py")
    spec = importlib.util.spec_from_file_location("dedup_make", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def dedup_text(tag, size):
    """`size` bytes of lines naming `tag` and their group of 400 lines: they
    compress to little (the fixture stays small), and no two chunks are
    alike."""
    lines = b"".join(b"%s %04d: a deduplicated file\n" % (tag, n // 400)
                     for n in range(size // 20 + 1))
    return lines[:size]


def dedup(volume, plain):
    """The tree of the deduplication fixture (see the module comment); the
    data of each file goes to the folder `plain`, the containers to
    `plain`.store."""
    make = dedup_make()
    shared = dedup_text(b"dedup", 150000)
    files = [
        ("Shared/a.txt", shared),
        ("Shared/b.txt", shared + noise(20000)),
        ("big.txt", dedup_text(b"dedup", 247768)),
        ("moved.txt", dedup_text(b"moved", 50000)),
        ("noise.bin", noise(9000)),
    ]
    containers, points = make.build(files, moved={"moved.txt"})
    store = "/System Volume Information/Dedup/ChunkStore/" + make.GUID_TEXT + ".ddp"
    volume.folder("/", "System Volume Information", HIDDEN | SYSTEM)
    folder = ""
    for name in store.strip("/").split("/")[1:] + ["Data"]:
        volume.folder("/System Volume Information" + folder, name)
        folder += "/" + name
    volume.folder(store, "Stream")
    for (kind, name), data in sorted(containers.items()):
        volume.file(store + "/" + kind, name, data)
        os.makedirs(os.path.join(plain + ".store", kind), exist_ok=True)
        with open(os.path.join(plain + ".store", kind, name), "wb") as out:
            out.write(data)
    volume.folder("/", "Shared")
    for path, data in files:
        parent, name = os.path.split("/" + path)
        volume.reparse(parent, name, S_IFREG, points[path], size=len(data),
                       attributes=ARCHIVE | SPARSE)
        os.makedirs(os.path.dirname(os.path.join(plain, path)), exist_ok=True)
        with open(os.path.join(plain, path), "wb") as out:
            out.write(data)
    volume.file("/", "plain.txt", b"not deduplicated\n")
    volume.umount()


def dedup_win(volume, parts):
    """The tree of the fixture of a volume Windows deduplicated (see the
    module comment) from the folder `parts` of `dedup_win.py`."""
    with open(os.path.join(parts, "store", "GUID")) as source:
        store = source.read().strip()
    volume.folder("/", "System Volume Information", HIDDEN | SYSTEM)
    volume.folder("/System Volume Information", "Dedup")
    volume.folder("/System Volume Information/Dedup", "ChunkStore")
    folder = "/System Volume Information/Dedup/ChunkStore"
    volume.folder(folder, store, HIDDEN | SYSTEM)
    folder += "/" + store
    for kind in ("Data", "Stream"):
        volume.folder(folder, kind, HIDDEN | SYSTEM)
        for name in sorted(os.listdir(os.path.join(parts, "store", kind))):
            with open(os.path.join(parts, "store", kind, name), "rb") as source:
                volume.file(folder + "/" + kind, name, source.read(), ARCHIVE)
    with open(os.path.join(parts, "sizes")) as source:
        sizes = [line.split() for line in source]
    for name, size in sizes:
        with open(os.path.join(parts, "reparse", name), "rb") as source:
            point = source.read()
        volume.reparse("/", name, S_IFREG, point, size=int(size), attributes=ARCHIVE | SPARSE)
    volume.file("/", "tiny.txt", b"tiny", ARCHIVE)
    volume.umount()


def efs_make():
    """The module efs_make.py beside this script."""
    sys.dont_write_bytecode = True
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "efs_make.py")
    spec = importlib.util.spec_from_file_location("efs_make", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def efs(volume, plain):
    """The tree of the EFS fixture (see the module comment); the data of each
    file goes to the folder `plain`, the certificates to `plain`.certs."""
    make = efs_make()
    user = make.User("lcmd user", "user")
    recovery = make.User("lcmd recovery agent", "recovery", recovery=True)
    stranger = make.User("lcmd stranger", "stranger")
    certs = plain + ".certs"
    os.makedirs(certs, exist_ok=True)
    for name, who, password, legacy in [
        ("user.pfx", user, "Zażółć user", True),
        ("recovery.pfx", recovery, "recovery password", False),
        ("stranger.pfx", stranger, "stranger password", False),
    ]:
        with open(os.path.join(certs, name), "wb") as out:
            out.write(who.pfx(password.encode(), legacy))
    aes, tdes, desx = make.CALG_AES_256, make.CALG_3DES, make.CALG_DESX
    files = [
        ("aes.txt", text(b"aes", 9000), aes, [user], [recovery]),
        ("3des.bin", noise(5000), tdes, [user], [recovery]),
        ("desx.txt", text(b"desx", 700), desx, [user], []),
        ("streams.txt", b"encrypted, with a stream\n" * 12, aes, [user], [recovery]),
        ("empty.txt", b"", aes, [user], [recovery]),
        ("recovery only.txt", text(b"recovery", 1500), aes, [stranger], [recovery]),
        ("stranger.txt", text(b"stranger", 600), aes, [stranger], []),
        ("damaged.txt", text(b"damaged", 600), aes, [user], []),
    ]
    volume.folder("/", "Secret")
    os.makedirs(os.path.join(plain, "Secret"), exist_ok=True)
    keys = {}
    inodes = {}
    for name, data, algorithm, _, _ in files:
        key, blob = make.fek(algorithm, name)
        keys[name] = (key, blob)
        inodes[name] = volume.create("/Secret", name)
        # The raw stream of ntfs-3g's efs_raw mode: the encrypted blocks and
        # the length of the padding of the last one (u16).
        raw = make.encrypt(algorithm, key, data)
        assert make.decrypt(algorithm, key, raw)[:len(data)] == data
        keys[name] += (raw + struct.pack("<H", len(raw) - len(data)),)
    # aes.txt and 3des.bin written in turns, 2 KiB at a time.
    pair = [(inodes[name], keys[name][2]) for name in ("aes.txt", "3des.bin")]
    for at in range(0, 10240, 2048):
        for inode, raw in pair:
            if at < len(raw):
                volume.write(inode, raw[at:at + 2048], at, extend=False)
    for name, data, algorithm, ddf, drf in files:
        inode = inodes[name]
        key, blob, raw = keys[name]
        if name not in ("aes.txt", "3des.bin"):
            volume.write(inode, raw)
        if name == "streams.txt":
            note = b"a note in a named stream of an encrypted file\n" * 3
            encrypted = make.encrypt(algorithm, key, note)
            volume.stream(inode, "note", encrypted + struct.pack("<H", len(encrypted) - len(note)))
            with open(os.path.join(plain, "Secret", name + ":note"), "wb") as out:
                out.write(note)
        stream = make.efs_stream(blob, ddf, drf, name)
        if name == "damaged.txt":
            # The offset of the DDF array, past the end of the stream.
            stream = stream[:0x40] + struct.pack("<I", len(stream) + 8) + stream[0x44:]
        check(lib.ntfs_set_efs_info(inode, stream, len(stream), 0) == 0, "set EFS info")
        volume.finish(inode)
        with open(os.path.join(plain, "Secret", name), "wb") as out:
            out.write(data)
    volume.file("/", "plain.txt", b"not encrypted\n")
    volume.umount()


def logged(volume):
    """The files of the `log` tree (see the module documentation)."""
    volume.folder("/", "Logged")
    volume.file("/Logged", "existing.txt", b"existing, before the log\n")
    volume.file("/Logged", "grow.txt", b"short\n")
    volume.file("/Logged", "shrink.txt", b"a longer text that the log cuts\n")
    volume.file("/Logged", "flushed.txt", b"flushed\n")
    volume.file("/Logged", "big.bin", text(b"big", 6000))
    volume.file("/Logged", "kept.txt", b"not in the log\n")
    volume.folder("/", "Moved")
    volume.file("/Moved", "old name.txt", b"renamed by the log\n")
    volume.file("/Moved", "deleted.txt", b"deleted by the log\n")
    volume.umount()


def fragment(which, piece):
    """512 bytes of the file `which` (0: a.bin, 1: b.bin) at piece `piece`."""
    line = b"%s %03d " % (b"ab"[which:which + 1], piece)
    return (line + b"." * (64 - len(line) - 1) + b"\n") * 8


def noise(size):
    """`size` bytes that LZNT1 cannot compress, the same every run: 5003
    pseudo-random bytes (xorshift64*) over and over. LZNT1 looks back only
    inside its 4 KiB chunks, where nothing repeats; zstd sees the repeats, so
    the fixtures stay small."""
    state = 1
    block = bytearray()
    while len(block) < 5003:
        state ^= state >> 12
        state ^= (state << 25) & 0xFFFFFFFFFFFFFFFF
        state ^= state >> 27
        block += struct.pack("<Q", (state * 0x2545F4914F6CDD1D) & 0xFFFFFFFFFFFFFFFF)
    block = bytes(block[:5003])
    return (block * (size // len(block) + 1))[:size]


def text(tag, size):
    """`size` bytes of numbered lines of text tagged `tag` (compressible)."""
    lines = b"".join(b"%s %05d the quick brown fox jumps over the lazy dog\n" % (tag, n)
                     for n in range(size // 40 + 1))
    return lines[:size]


UNIT = 8192


def units(tag, size):
    """`size` bytes of lines naming `tag` and their compression unit: each
    unit compresses to a few bytes, but no two are alike."""
    lines = [b"%s, unit %02d of a compressed file\n" % (tag, unit)
             for unit in range(size // UNIT + 1)]
    out = b"".join((line * (UNIT // len(line) + 1))[:UNIT] for line in lines)
    return out[:size]


def main():
    path, stamp = sys.argv[1], int(sys.argv[2])
    volume = Volume(path, stamp)
    if sys.argv[3:] == ["meta"]:
        meta(volume, path, stamp)
        return
    if sys.argv[3:4] == ["wof"] and len(sys.argv) == 5:
        wof(volume, sys.argv[4])
        return
    if sys.argv[3:4] == ["dedup"] and len(sys.argv) == 5:
        dedup(volume, sys.argv[4])
        return
    if sys.argv[3:4] == ["dedup-win"] and len(sys.argv) == 5:
        dedup_win(volume, sys.argv[4])
        return
    if sys.argv[3:4] == ["efs"] and len(sys.argv) == 5:
        efs(volume, sys.argv[4])
        return
    if sys.argv[3:] == ["log"]:
        logged(volume)
        return
    volume.file("/", "readme.txt", b"hello from ntfs-3g\n")
    volume.folder("/", "Docs")
    numbers = b"".join(b"%05d ....................................................\n" % n
                       for n in range(1, 1201))
    volume.file("/Docs", "numbers.txt", numbers)
    volume.folder("/Docs", "Nested")
    volume.file("/Docs/Nested", "deep.txt", b"deep\n")
    readme, docs = volume.inode("/readme.txt"), volume.inode("/Docs")
    name = utf16("readme link.txt")
    check(lib.ntfs_link(readme, docs, name, len(name) // 2) == 0, "link")
    lib.ntfs_inode_close(docs)
    volume.finish(readme)
    volume.file("/", "Long file name.txt", b"a long name\n")
    # Sets the DOS name (and closes both inodes).
    long_name, root = volume.inode("/Long file name.txt"), volume.inode("/")
    dos = b"LONGFI~1.TXT"
    check(lib.ntfs_set_ntfs_dos_name(long_name, root, dos, len(dos), 0) == 0, "DOS name")
    volume.file("/", "Zażółć gęślą jaźń.txt", "zażółć\n".encode())
    volume.file("/", "empty.txt")
    volume.file("/", "sparse.bin", b"tail", at=(1 << 20) - 4)
    volume.file("/", "hidden.txt", b"hidden\n", HIDDEN | ARCHIVE)
    volume.file("/", "readonly.txt", b"read only\n", READ_ONLY)
    volume.reparse("/", "link to numbers", S_IFREG,
                   reparse_buffer(0xA000000C, "Docs\\numbers.txt", "Docs\\numbers.txt", 1))
    volume.reparse("/", "Junction", S_IFDIR,
                   reparse_buffer(0xA0000003, "\\??\\C:\\Windows", "C:\\Windows"))
    volume.folder("/", "System Volume Information")
    volume.folder("/", "Packed", COMPRESSED)
    volume.file("/Packed", "packed.txt", b"abcdefgh" * 4000)
    volume.file("/Packed", "text.txt", text(b"text", 30000))
    volume.file("/Packed", "noise.bin", noise(20000))
    holes = volume.create("/Packed", "holes.bin")
    volume.write(holes, units(b"holes", UNIT))
    volume.write(holes, units(b"after", UNIT), 4 * UNIT)
    attr = check(lib.ntfs_attr_open(holes, AT_DATA, AT_UNNAMED, 0), "open data")
    check(lib.ntfs_attr_truncate(attr, 6 * UNIT) == 0, "truncate")
    lib.ntfs_attr_close(attr)
    volume.finish(holes)
    mixed = b"".join(units(b"mixed", 6 * UNIT)[unit * UNIT:(unit + 1) * UNIT]
                     if unit % 2 == 0 else noise(UNIT)
                     for unit in range(6))
    volume.file("/Packed", "mixed.bin", mixed)
    pair = [volume.create("/Packed", name) for name in ("one.txt", "two.txt")]
    for unit in range(5):
        for which, inode in enumerate(pair):
            data = units(b"one two".split()[which], 5 * UNIT)[unit * UNIT:(unit + 1) * UNIT]
            volume.write(inode, data, unit * UNIT, extend=False)
    for inode in pair:
        volume.finish(inode)
    volume.folder("/", "Fragments")
    pair = [volume.create("/Fragments", name) for name in ("a.bin", "b.bin")]
    for piece in range(400):
        for which, inode in enumerate(pair):
            volume.write(inode, fragment(which, piece), piece * 512, extend=False)
    for inode in pair:
        volume.finish(inode)
    volume.folder("/", "Links")
    volume.file("/Links", "target.txt", b"one file, many names\n")
    target, links = volume.inode("/Links/target.txt"), volume.inode("/Links")
    for number in range(1, 41):
        name = utf16(f"link {number:02}.txt")
        check(lib.ntfs_link(target, links, name, len(name) // 2) == 0, "link")
    lib.ntfs_inode_close(links)
    volume.finish(target)
    volume.umount()


if __name__ == "__main__":
    main()
