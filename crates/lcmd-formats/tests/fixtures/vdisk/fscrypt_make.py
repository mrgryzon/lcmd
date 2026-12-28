#!/usr/bin/env python3
"""Encrypts folders of an ext4 volume as fscrypt does, for test fixtures (the
dev container cannot mount, so neither the kernel nor the `fscrypt` tool can
encrypt anything). Independent of lcmd's Rust code: AES, XTS, CTR, HMAC and
HKDF come from python3-cryptography; Argon2id, SipHash and CTS are written
here from their specifications (RFC 9106, the SipHash paper, NIST SP 800-38A
addendum CS3) and Argon2id is checked against RFC 9106's test vector.

Usage: fscrypt_make.py metadata TREE   (before mkfs.ext4 -d TREE)
       fscrypt_make.py encrypt VOLUME  (after it)

`metadata` writes the `fscrypt` tool's metadata into TREE/.fscrypt: one
policy file per folder that has one and its protectors (protocol buffers,
field numbers of the tool's metadata/metadata.proto). `encrypt` encrypts
the folders of FOLDERS in the bare ext4 VOLUME in place (made with
`-O encrypt,stable_inodes,^metadata_csum,^has_journal -b 1024 -I 256`, so
no checksums need rewriting): every inode below each folder (the folder
included) gets the encryption flag and its context (extended attribute
index 9, name `c`, in the inode); folder entries get their names encrypted
(the folder block rewritten, one block per folder); file blocks are
encrypted in place by data unit (the block); fast symbolic links get their
encrypted target. Keys, nonces, salts and IVs are fixed, so the output is
reproducible.

What it follows, from the kernel's Documentation/filesystems/fscrypt.rst
and fs/crypto/ (keyring.c, keysetup.c, hkdf.c, fname.c, crypto.c):

- contexts: v1 (28 bytes: 1, modes, flags, 8-byte descriptor, nonce), v2
  (40 bytes: 2, modes, flags, data unit size 0, 3 reserved, 16-byte
  identifier, nonce);
- v1 per-file keys: AES-128-ECB of the master key keyed by the nonce;
- v2: HKDF-SHA512 (zero salt), info "fscrypt\\0" + context byte + info:
  identifier (1), per-file key (2, nonce), IV_INO_LBLK_64 key (4, mode +
  UUID), IV_INO_LBLK_32 key (6, mode + UUID), inode hash key (7);
- IVs: the data unit index (little-endian, 16 bytes), with the inode number
  in bits 32-63 (IV_INO_LBLK_64) or plus SipHash-2-4 of the inode number
  (IV_INO_LBLK_32, 32 bits); names use index 0;
- names: zero-padded to a multiple of 4 << (flags & 3), at least 16, then
  AES-256-CTS-CBC (CS3); links: le16 length + encrypted target;
- the fscrypt tool (crypto/crypto.go): Argon2id(passphrase, salt, costs) is
  the protector's wrapping key; HKDF-SHA256 (no salt, no info) of a wrapping
  key gives an AES-256-CTR key and an HMAC-SHA256 key (over IV + ciphertext);
  descriptors: first 8 bytes of double SHA-512 (v1, protectors), the
  identifier (v2).
"""
import hashlib
import os
import struct
import sys

from cryptography.hazmat.primitives import hashes, hmac
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

MASK = (1 << 64) - 1

# Passphrases the tests type.
CUSTOM = b"correct horse"
LOGIN = b"login secret"
# Cheap Argon2id costs (the tool's are tuned to one second).
COSTS = {"time": 1, "memory": 64, "parallelism": 1}


def seeded(label, size):
    """Fixed bytes derived from label."""
    out = b""
    counter = 0
    while len(out) < size:
        out += hashlib.sha512(b"lcmd fscrypt fixture %d " % counter + label.encode()).digest()
        counter += 1
    return out[:size]


# Folder: (version, contents mode, filenames mode, flags, protector or None).
FOLDERS = {
    "v1": (1, 1, 4, 0x03, "custom"),
    "v2": (2, 1, 4, 0x02, "custom"),
    "lblk64": (2, 1, 4, 0x08, "login"),
    "lblk32": (2, 1, 4, 0x10 | 0x01, "custom"),
    "adiantum": (2, 9, 9, 0x00, "custom"),
    "nokey": (2, 1, 4, 0x00, None),
}
PROTECTORS = {
    "custom": (2, CUSTOM, "lcmd test"),
    "login": (1, LOGIN, ""),
}


# --- Argon2id (RFC 9106) ---------------------------------------------------

def blake2b_long(data, size):
    if size <= 64:
        return hashlib.blake2b(struct.pack("<I", size) + data, digest_size=size).digest()
    out = b""
    v = hashlib.blake2b(struct.pack("<I", size) + data, digest_size=64).digest()
    rounds = (size + 31) // 32 - 2
    out += v[:32]
    for _ in range(rounds - 1):
        v = hashlib.blake2b(v, digest_size=64).digest()
        out += v[:32]
    v = hashlib.blake2b(v, digest_size=size - 32 * rounds).digest()
    return out + v


def _gb(v, a, b, c, d):
    def f(x, y):
        return (x + y + 2 * (x & 0xFFFFFFFF) * (y & 0xFFFFFFFF)) & MASK

    def rot(x, n):
        return ((x >> n) | (x << (64 - n))) & MASK

    v[a] = f(v[a], v[b])
    v[d] = rot(v[d] ^ v[a], 32)
    v[c] = f(v[c], v[d])
    v[b] = rot(v[b] ^ v[c], 24)
    v[a] = f(v[a], v[b])
    v[d] = rot(v[d] ^ v[a], 16)
    v[c] = f(v[c], v[d])
    v[b] = rot(v[b] ^ v[c], 63)


def _permute(v):
    _gb(v, 0, 4, 8, 12)
    _gb(v, 1, 5, 9, 13)
    _gb(v, 2, 6, 10, 14)
    _gb(v, 3, 7, 11, 15)
    _gb(v, 0, 5, 10, 15)
    _gb(v, 1, 6, 11, 12)
    _gb(v, 2, 7, 8, 13)
    _gb(v, 3, 4, 9, 14)


def compress(x, y):
    r = [a ^ b for a, b in zip(x, y)]
    q = list(r)
    for row in range(8):
        v = q[16 * row:16 * row + 16]
        _permute(v)
        q[16 * row:16 * row + 16] = v
    for col in range(8):
        idx = []
        for row in range(8):
            idx += [16 * row + 2 * col, 16 * row + 2 * col + 1]
        v = [q[i] for i in idx]
        _permute(v)
        for i, value in zip(idx, v):
            q[i] = value
    return [a ^ b for a, b in zip(q, r)]


def words(data):
    return list(struct.unpack("<128Q", data))


def argon2id(password, salt, time, memory, lanes, size, secret=b"", data=b""):
    h0 = hashlib.blake2b(
        struct.pack("<IIIIII", lanes, size, memory, time, 0x13, 2)
        + struct.pack("<I", len(password)) + password
        + struct.pack("<I", len(salt)) + salt
        + struct.pack("<I", len(secret)) + secret
        + struct.pack("<I", len(data)) + data,
        digest_size=64,
    ).digest()
    memory = max(memory, 8 * lanes) // (4 * lanes) * (4 * lanes)
    columns = memory // lanes
    segment = columns // 4
    blocks = [[None] * columns for _ in range(lanes)]
    for lane in range(lanes):
        for i in range(2):
            blocks[lane][i] = words(blake2b_long(h0 + struct.pack("<II", i, lane), 1024))
    zero = [0] * 128
    for pas in range(time):
        for sl in range(4):
            for lane in range(lanes):
                independent = pas == 0 and sl < 2
                counter = 0
                addresses = None

                def next_addresses():
                    nonlocal counter, addresses
                    counter += 1
                    z = [pas, lane, sl, memory, time, 2, counter] + [0] * 121
                    addresses = compress(zero, compress(zero, z))

                start = 2 if pas == 0 and sl == 0 else 0
                if independent:
                    next_addresses()
                for i in range(start, segment):
                    if independent and i % 128 == 0 and i != 0:
                        next_addresses()
                    j = sl * segment + i
                    prev = j - 1 if j > 0 else columns - 1
                    if independent:
                        rand = addresses[i % 128]
                    else:
                        rand = blocks[lane][prev][0]
                    j1 = rand & 0xFFFFFFFF
                    j2 = rand >> 32
                    ref_lane = lane if pas == 0 and sl == 0 else j2 % lanes
                    same = ref_lane == lane
                    if pas == 0:
                        area = sl * segment + (i - 1 if same else (-1 if i == 0 else 0))
                    else:
                        area = columns - segment + (i - 1 if same else (-1 if i == 0 else 0))
                    x = (j1 * j1) >> 32
                    y = (area * x) >> 32
                    rel = area - 1 - y
                    begin = 0 if pas == 0 or sl == 3 else (sl + 1) * segment
                    ref = (begin + rel) % columns
                    new = compress(blocks[lane][prev], blocks[ref_lane][ref])
                    if pas > 0:
                        new = [a ^ b for a, b in zip(new, blocks[lane][j])]
                    blocks[lane][j] = new
    final = blocks[0][columns - 1]
    for lane in range(1, lanes):
        final = [a ^ b for a, b in zip(final, blocks[lane][columns - 1])]
    return blake2b_long(struct.pack("<128Q", *final), size)


def check_argon2():
    tag = argon2id(b"\x01" * 32, b"\x02" * 16, 3, 32, 4, 32, b"\x03" * 8, b"\x04" * 12)
    expected = "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659"
    if tag.hex() != expected:
        sys.exit("fscrypt_make.py: Argon2id does not match RFC 9106")


# --- other primitives ------------------------------------------------------

def siphash(key, value):
    k0, k1 = struct.unpack("<QQ", key)
    v = [k0 ^ 0x736F6D6570736575, k1 ^ 0x646F72616E646F6D,
         k0 ^ 0x6C7967656E657261, k1 ^ 0x7465646279746573]

    def rot(x, n):
        return ((x << n) | (x >> (64 - n))) & MASK

    def rnd():
        v[0] = (v[0] + v[1]) & MASK
        v[1] = rot(v[1], 13) ^ v[0]
        v[0] = rot(v[0], 32)
        v[2] = (v[2] + v[3]) & MASK
        v[3] = rot(v[3], 16) ^ v[2]
        v[0] = (v[0] + v[3]) & MASK
        v[3] = rot(v[3], 21) ^ v[0]
        v[2] = (v[2] + v[1]) & MASK
        v[1] = rot(v[1], 17) ^ v[2]
        v[2] = rot(v[2], 32)

    for word in (value, 8 << 56):
        v[3] ^= word
        rnd()
        rnd()
        v[0] ^= word
    v[2] ^= 0xFF
    for _ in range(4):
        rnd()
    return v[0] ^ v[1] ^ v[2] ^ v[3]


def check_siphash():
    # The reference vector for an 8-byte message 00..07 under key 00..0f.
    value = siphash(bytes(range(16)), struct.unpack("<Q", bytes(range(8)))[0])
    if struct.pack("<Q", value).hex() != "6224939a79f5f593":
        sys.exit("fscrypt_make.py: SipHash does not match its reference vector")


def ecb(key, data):
    enc = Cipher(algorithms.AES(key), modes.ECB()).encryptor()
    return enc.update(data) + enc.finalize()


def cts_encrypt(key, iv, data):
    """AES-CBC with ciphertext stealing, CS3 (the kernel's cts(cbc(aes)))."""
    padded = data + bytes(-len(data) % 16)
    enc = Cipher(algorithms.AES(key), modes.CBC(iv)).encryptor()
    cbc = enc.update(padded) + enc.finalize()
    if len(data) <= 16:
        return cbc
    tail = len(data) - 16 * ((len(data) + 15) // 16 - 1)
    head = cbc[:-32]
    return head + cbc[-16:] + cbc[-32:-16][:tail]


def xts(key, tweak, data):
    enc = Cipher(algorithms.AES(key), modes.XTS(tweak)).encryptor()
    return enc.update(data) + enc.finalize()


def hkdf512(secret, context, info, size):
    return HKDF(hashes.SHA512(), size, None, b"fscrypt\0" + bytes([context]) + info).derive(secret)


def hkdf256(secret, size):
    return HKDF(hashes.SHA256(), size, None, None).derive(secret)


def double_sha512(key):
    return hashlib.sha512(hashlib.sha512(key).digest()).digest()[:8]


def wrap(wrapping, secret, label):
    stretched = hkdf256(wrapping, 64)
    iv = seeded("iv " + label, 16)
    enc = Cipher(algorithms.AES(stretched[:32]), modes.CTR(iv)).encryptor()
    encrypted = enc.update(secret) + enc.finalize()
    mac = hmac.HMAC(stretched[32:], hashes.SHA256())
    mac.update(iv + encrypted)
    return iv, encrypted, mac.finalize()


# --- protocol buffers --------------------------------------------------------

def varint(value):
    out = b""
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out += bytes([byte | 0x80])
        else:
            return out + bytes([byte])


def field(number, value):
    if isinstance(value, int):
        return varint(number << 3) + varint(value)
    return varint(number << 3 | 2) + varint(len(value)) + value


def wrapped_message(wrapped):
    iv, encrypted, mac = wrapped
    return field(1, iv) + field(2, encrypted) + field(3, mac)


# --- keys --------------------------------------------------------------------

def master_key(name):
    return seeded("master " + name, 64)


def key_ref(name):
    version = FOLDERS[name][0]
    key = master_key(name)
    if version == 1:
        return double_sha512(key)
    return hkdf512(key, 1, b"", 16)


def protector_key(name):
    return seeded("protector " + name, 32)


def write_metadata(tree):
    base = os.path.join(tree, ".fscrypt")
    os.makedirs(os.path.join(base, "policies"), exist_ok=True)
    os.makedirs(os.path.join(base, "protectors"), exist_ok=True)
    for name, (source, passphrase, label) in PROTECTORS.items():
        salt = seeded("salt " + name, 16)
        hashed = argon2id(passphrase, salt, COSTS["time"], COSTS["memory"],
                          COSTS["parallelism"], 32)
        key = protector_key(name)
        descriptor = double_sha512(key).hex()
        costs = (field(2, COSTS["time"]) + field(3, COSTS["memory"])
                 + field(4, COSTS["parallelism"]) + field(5, 1))
        message = (field(1, descriptor.encode()) + field(2, source)
                   + (field(3, label.encode()) if label else b"")
                   + field(4, costs) + field(5, salt)
                   + (field(6, 1000) if source == 1 else b"")
                   + field(7, wrapped_message(wrap(hashed, key, "protector " + name))))
        with open(os.path.join(base, "protectors", descriptor), "wb") as out:
            out.write(message)
    for name, (version, contents, filenames, flags, protector) in FOLDERS.items():
        if protector is None:
            continue
        options = (field(1, 4 << (flags & 3)) + field(2, contents) + field(3, filenames)
                   + field(4, version))
        descriptor = double_sha512(protector_key(protector)).hex()
        wrapped = field(1, descriptor.encode()) + field(
            2, wrapped_message(wrap(protector_key(protector), master_key(name), "policy " + name)))
        message = field(1, key_ref(name).hex().encode()) + field(2, options) + field(3, wrapped)
        with open(os.path.join(base, "policies", key_ref(name).hex()), "wb") as out:
            out.write(message)


# --- ext4 ----------------------------------------------------------------------

class Volume:
    def __init__(self, path):
        self.file = open(path, "r+b")
        self.file.seek(1024)
        sb = self.file.read(1024)
        (self.inodes,) = struct.unpack_from("<I", sb, 0)
        self.block_size = 1024 << struct.unpack_from("<I", sb, 0x18)[0]
        (self.inodes_per_group,) = struct.unpack_from("<I", sb, 0x28)
        (self.inode_size,) = struct.unpack_from("<H", sb, 0x58)
        self.uuid = sb[0x68:0x78]
        incompat, ro_compat = struct.unpack_from("<II", sb, 0x60)
        if not incompat & 0x10000 or ro_compat & 0x400 or incompat & 0x4:
            sys.exit("fscrypt_make.py: needs encrypt, no metadata_csum, no journal")
        self.wide = incompat & 0x80
        self.desc_size = struct.unpack_from("<H", sb, 0xFE)[0] if self.wide else 32
        (first_data_block,) = struct.unpack_from("<I", sb, 0x14)
        self.gdt = (first_data_block + 1) * self.block_size

    def read(self, offset, size):
        self.file.seek(offset)
        return self.file.read(size)

    def write(self, offset, data):
        self.file.seek(offset)
        self.file.write(data)

    def inode_at(self, number):
        group, index = divmod(number - 1, self.inodes_per_group)
        desc = self.read(self.gdt + group * self.desc_size, self.desc_size)
        table = struct.unpack_from("<I", desc, 8)[0]
        if self.wide:
            table |= struct.unpack_from("<I", desc, 0x28)[0] << 32
        return table * self.block_size + index * self.inode_size

    def inode(self, number):
        return bytearray(self.read(self.inode_at(number), self.inode_size))

    def put_inode(self, number, raw):
        self.write(self.inode_at(number), bytes(raw))

    def extents(self, raw):
        """(logical, physical, count) of an inode with a depth-0 extent tree."""
        magic, count, _, depth = struct.unpack_from("<HHHH", raw, 0x28)
        if magic != 0xF30A or depth != 0:
            sys.exit("fscrypt_make.py: only small files with in-inode extents")
        out = []
        for i in range(count):
            logical, length, hi, lo = struct.unpack_from("<IHHI", raw, 0x28 + 12 + 12 * i)
            if length > 32768:
                sys.exit("fscrypt_make.py: unwritten extent")
            out.append((logical, (hi << 32) | lo, length))
        return out

    def entries(self, raw):
        """(inode, type, name) of a one-block folder."""
        runs = self.extents(raw)
        size = struct.unpack_from("<I", raw, 4)[0]
        if len(runs) != 1 or size != self.block_size:
            sys.exit("fscrypt_make.py: folders must be one block")
        block = runs[0][1]
        data = self.read(block * self.block_size, self.block_size)
        at = 0
        found = []
        while at < len(data):
            inode, length, name_len, kind = struct.unpack_from("<IHBB", data, at)
            if inode:
                found.append((inode, kind, data[at + 8:at + 8 + name_len]))
            at += length
        return block, found

    def write_entries(self, block, entries):
        out = b""
        for index, (inode, kind, name) in enumerate(entries):
            length = (8 + len(name) + 3) & ~3
            if index == len(entries) - 1:
                length = self.block_size - len(out)
            if length < 8 + len(name):
                sys.exit("fscrypt_make.py: a folder no longer fits one block")
            record = struct.pack("<IHBB", inode, length, len(name), kind) + name
            out += record + bytes(length - len(record))
        self.write(block * self.block_size, out)

    def lookup(self, name):
        _, found = self.entries(self.inode(2))
        for inode, _, entry in found:
            if entry == name.encode():
                return inode
        sys.exit("fscrypt_make.py: no folder " + name)


def xattr_hash(name, value):
    value = value + bytes(-len(value) % 4)
    h = 0
    for c in name:
        h = ((h << 5) ^ (h >> 27) ^ c) & 0xFFFFFFFF
    for (word,) in struct.iter_unpack("<I", value):
        h = ((h << 16) ^ (h >> 16) ^ word) & 0xFFFFFFFF
    return h


def set_context(raw, context):
    """The context as the only in-inode attribute of the inode raw."""
    (extra,) = struct.unpack_from("<H", raw, 0x80)
    area = 128 + extra
    if struct.unpack_from("<I", raw, area)[0] not in (0, 0xEA020000):
        sys.exit("fscrypt_make.py: unexpected in-inode attributes")
    if any(raw[area + 4:]):
        sys.exit("fscrypt_make.py: the inode has attributes already")
    first = area + 4
    entry = struct.pack("<BBHIII", 1, 9, 24, 0, len(context), xattr_hash(b"c", context)) + b"c\0\0\0"
    raw[area:area + 4] = struct.pack("<I", 0xEA020000)
    raw[first:first + len(entry)] = entry
    raw[first + 24:first + 24 + len(context)] = context
    flags = struct.unpack_from("<I", raw, 0x20)[0]
    struct.pack_into("<I", raw, 0x20, flags | 0x800)


class Policy:
    def __init__(self, volume, name):
        self.version, self.contents, self.filenames, self.flags, _ = FOLDERS[name]
        self.name = name
        self.master = master_key(name)
        self.ref = key_ref(name)
        self.uuid = volume.uuid
        self.counter = 0

    def nonce(self, number):
        return seeded("nonce %s %d" % (self.name, number), 16)

    def context(self, nonce):
        if self.version == 1:
            return bytes([1, self.contents, self.filenames, self.flags]) + self.ref + nonce
        return (bytes([2, self.contents, self.filenames, self.flags, 0, 0, 0, 0])
                + self.ref + nonce)

    def key(self, nonce, mode):
        size = 64 if mode == 1 else 32
        if self.version == 1:
            return ecb(nonce, self.master[:size])
        if self.flags & 0x08:
            return hkdf512(self.master, 4, bytes([mode]) + self.uuid, size)
        if self.flags & 0x10:
            return hkdf512(self.master, 6, bytes([mode]) + self.uuid, size)
        return hkdf512(self.master, 2, nonce, size)

    def iv(self, number, index):
        if self.flags & 0x08:
            index |= number << 32
        elif self.flags & 0x10:
            hashed = siphash(hkdf512(self.master, 7, b"", 16), number) & 0xFFFFFFFF
            index = (hashed + index) & 0xFFFFFFFF
        return struct.pack("<Q", index) + bytes(8)

    def encrypt_name(self, nonce, number, name, limit=255):
        size = min(max(len(name), 16) + (-max(len(name), 16) % (4 << (self.flags & 3))), limit)
        if self.contents == 9:
            # Adiantum: lcmd only lists such names; bytes of the right size.
            return seeded("adiantum %d %s" % (number, name.hex()), size)
        padded = name + bytes(size - len(name))
        return cts_encrypt(self.key(nonce, self.filenames), self.iv(number, 0), padded)


def encrypt_tree(volume, policy, number):
    raw = volume.inode(number)
    mode = struct.unpack_from("<H", raw, 0)[0] & 0o170000
    nonce = policy.nonce(number)
    set_context(raw, policy.context(nonce))
    if mode == 0o040000:
        block, found = volume.entries(raw)
        renamed = []
        for inode, kind, name in found:
            if name in (b".", b".."):
                renamed.append((inode, kind, name))
                continue
            encrypt_tree(volume, policy, inode)
            renamed.append((inode, kind, policy.encrypt_name(nonce, number, name)))
        volume.write_entries(block, renamed)
    elif mode == 0o100000:
        for logical, physical, count in volume.extents(raw):
            for i in range(count):
                at = (physical + i) * volume.block_size
                data = volume.read(at, volume.block_size)
                if policy.contents == 9:
                    data = seeded("adiantum data %d %d" % (number, logical + i), len(data))
                else:
                    key = policy.key(nonce, policy.contents)
                    data = xts(key, policy.iv(number, logical + i), data)
                volume.write(at, data)
    elif mode == 0o120000:
        size = struct.unpack_from("<I", raw, 4)[0]
        if size >= 60 or struct.unpack_from("<I", raw, 0x1C)[0] != 0:
            sys.exit("fscrypt_make.py: only fast links")
        target = bytes(raw[0x28:0x28 + size])
        encrypted = policy.encrypt_name(nonce, number, target, volume.block_size - 2)
        stored = struct.pack("<H", len(encrypted)) + encrypted
        if len(stored) >= 60:
            sys.exit("fscrypt_make.py: the link target became too long")
        raw[0x28:0x28 + 60] = stored + bytes(60 - len(stored))
        struct.pack_into("<I", raw, 4, len(stored))
    volume.put_inode(number, raw)


def main():
    check_argon2()
    check_siphash()
    if len(sys.argv) != 3 or sys.argv[1] not in ("metadata", "encrypt"):
        sys.exit(__doc__)
    if sys.argv[1] == "metadata":
        write_metadata(sys.argv[2])
        return
    volume = Volume(sys.argv[2])
    for name in FOLDERS:
        number = volume.lookup(name)
        encrypt_tree(volume, Policy(volume, name), number)
    volume.file.close()


if __name__ == "__main__":
    main()
