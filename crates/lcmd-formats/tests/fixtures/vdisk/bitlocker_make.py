#!/usr/bin/env python3
"""Encrypts a plain volume (a small FAT image) with BitLocker, for test fixtures.

No Linux tool creates BitLocker volumes, so this writes one by the published
descriptions of the format, independently of lcmd's reader:

- libbde, "BitLocker Drive Encryption (BDE) format" (Joachim Metz), and its
  reader (libbde_volume_header.c, libbde_metadata*.c, libbde_sector_data.c);
- cryptsetup, lib/bitlk/bitlk.c (Milan Broz, Vojtech Trefny);
- dislocker (Romain Coltel), src/encryption/{decrypt,diffuser}.c.

The fixtures it makes are checked with `cryptsetup bitlkDump`,
`cryptsetup open --type bitlk --test-passphrase` and `dislocker-file`
(generate.sh does that).

Usage:
  bitlocker_make.py PLAIN OUT --method {xts128,xts256,cbc128,cbc256,
      elephant128,elephant256} [--password P] [--recovery R] [--clear-key]
      [--to-go] [--encrypted BYTES]
      [--state {complete,encrypting,decrypting,paused}]

Layout of OUT (Windows 7 and later; offsets in the volume, 512-byte sectors):
the plain volume's bytes (every sector encrypted with the FVEK where its
physical offset is below --encrypted, default all; IVs from the physical
offset), then 8 KiB holding the encrypted first 16 sectors of the plain
volume (the "volume header" BitLocker moves away), then three 64 KiB FVE
metadata areas. Sector 0 becomes the BitLocker volume header (`-FVE-FS-`, or
a FAT32-like `MSWIN4.1` boot sector for BitLocker To Go); sectors 1 to 15 are
zeros. Keys, salts and nonces are derived from fixed seeds so that the output
only depends on the input and the options.

The FVE block's conversion states (current, next; dislocker's
`curr_state`/`next_state`, cryptsetup's state): `complete` 4, 4 (encrypted,
the default without --encrypted), `encrypting` 2, 4 (the default with
--encrypted), `decrypting` 2, 1, `paused` 5, 4.

Key protectors: a user password (SHA-256 of SHA-256 of the UTF-16LE password,
then 1 048 576 rounds of SHA-256 over {last, initial, salt, counter}), a
48-digit recovery password (8 groups, each 11 times a 16-bit number; the key
is SHA-256 of the 16 bytes of numbers, stretched alike), or a clear key (the
VMK protector key stored in the metadata: BitLocker suspended). Each protector
encrypts the VMK with AES-CCM (12-byte nonce, 16-byte tag), the VMK encrypts
the FVEK.
"""
import argparse
import hashlib
import struct
import sys
import zlib

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.ciphers.aead import AESCCM

SECTOR = 512
HEADER_SECTORS = 16
METADATA_AREA = 64 * 1024

GUID_BITLOCKER = bytes.fromhex("3bd66749292ed84a8399f6a339e3d001")

METHODS = {
    # name: (method id, key data bytes)
    "elephant128": (0x8000, 64),
    "elephant256": (0x8001, 64),
    "cbc128": (0x8002, 16),
    "cbc256": (0x8003, 32),
    "xts128": (0x8004, 32),
    "xts256": (0x8005, 64),
}

# 2024-01-02 03:04:06 UTC as a FILETIME.
FILETIME = (1704164646 + 11644473600) * 10_000_000


def seeded(label, size):
    """Deterministic bytes for a key, salt or GUID."""
    out = b""
    counter = 0
    while len(out) < size:
        out += hashlib.sha256(b"lcmd bitlocker fixture %s %d" % (label.encode(), counter)).digest()
        counter += 1
    return out[:size]


def ecb_encrypt(key, block):
    encryptor = Cipher(algorithms.AES(key), modes.ECB()).encryptor()
    return encryptor.update(block) + encryptor.finalize()


def rotl(value, shift):
    shift %= 32
    return ((value << shift) | (value >> (32 - shift))) & 0xFFFFFFFF if shift else value


def diffuser_a_encrypt(words):
    count = len(words)
    rotations = (9, 0, 13, 0)
    for _ in range(5):
        for i in range(count - 1, -1, -1):
            words[i] = (words[i] - (words[(i - 2) % count] ^ rotl(words[(i - 5) % count], rotations[i % 4]))) & 0xFFFFFFFF


def diffuser_b_encrypt(words):
    count = len(words)
    rotations = (0, 10, 0, 25)
    for _ in range(3):
        for i in range(count - 1, -1, -1):
            words[i] = (words[i] - (words[(i + 2) % count] ^ rotl(words[(i + 5) % count], rotations[i % 4]))) & 0xFFFFFFFF


def encrypt_sector(method, key, offset, data):
    """Encrypts one sector whose physical byte offset in the volume is `offset`."""
    if method in ("xts128", "xts256"):
        tweak = (offset // SECTOR).to_bytes(16, "little")
        encryptor = Cipher(algorithms.AES(key), modes.XTS(tweak)).encryptor()
        return encryptor.update(data) + encryptor.finalize()
    if method.startswith("elephant"):
        bits = 16 if method == "elephant128" else 32
        fvek, tweak_key = key[:bits], key[32:32 + bits]
        block = offset.to_bytes(16, "little")
        sector_key = ecb_encrypt(tweak_key, block) + ecb_encrypt(tweak_key, block[:15] + b"\x80")
        data = bytes(byte ^ sector_key[i % 32] for i, byte in enumerate(data))
        words = list(struct.unpack("<%dI" % (len(data) // 4), data))
        diffuser_a_encrypt(words)
        diffuser_b_encrypt(words)
        data = struct.pack("<%dI" % len(words), *words)
    else:
        fvek = key
    iv = ecb_encrypt(fvek, offset.to_bytes(16, "little"))
    encryptor = Cipher(algorithms.AES(fvek), modes.CBC(iv)).encryptor()
    return encryptor.update(data) + encryptor.finalize()


def stretch(initial, salt):
    """BitLocker's key stretching: 0x100000 rounds of SHA-256."""
    last = bytes(32)
    for count in range(0x100000):
        last = hashlib.sha256(last + initial + salt + struct.pack("<Q", count)).digest()
    return last


def password_key(password, salt):
    initial = hashlib.sha256(hashlib.sha256(password.encode("utf-16-le")).digest()).digest()
    return stretch(initial, salt)


def recovery_key(recovery, salt):
    groups = recovery.split("-")
    assert len(groups) == 8 and all(len(group) == 6 for group in groups), recovery
    numbers = [int(group) for group in groups]
    assert all(number % 11 == 0 and number < 720896 for number in numbers), recovery
    raw = struct.pack("<8H", *(number // 11 for number in numbers))
    return stretch(hashlib.sha256(raw).digest(), salt)


def entry(kind, value, payload, version=1):
    return struct.pack("<HHHH", 8 + len(payload), kind, value, version) + payload


def key_entry(method, key):
    """A KEY property (value type 1): encryption method and key."""
    return entry(0, 1, struct.pack("<I", method) + key)


class Nonces:
    def __init__(self):
        self.counter = 0

    def next(self):
        self.counter += 1
        return struct.pack("<QI", FILETIME, self.counter)


def ccm_entry(kind, key, plaintext, nonces):
    """An AES-CCM encrypted key (value type 5): nonce, MAC, encrypted data."""
    nonce = nonces.next()
    sealed = AESCCM(key, tag_length=16).encrypt(nonce, plaintext, None)
    ciphertext, tag = sealed[:-16], sealed[-16:]
    return entry(kind, 5, nonce + tag + ciphertext)


def vmk_entry(identifier, protection, properties):
    header = identifier + struct.pack("<QHH", FILETIME, 0, protection)
    return entry(2, 8, header + b"".join(properties))


def utf16(text):
    return text.encode("utf-16-le") + b"\0\0"


STATES = {
    "complete": (4, 4),
    "encrypting": (2, 4),
    "decrypting": (2, 1),
    "paused": (5, 4),
}


def metadata(args, method_id, fvek, volume_size, encrypted, header_offset, offsets):
    nonces = Nonces()
    vmk = seeded("vmk", 32)
    vmk_plain = key_entry(0x2000, vmk)
    entries = []
    if args.password is not None:
        salt = seeded("password salt", 16)
        key = password_key(args.password, salt)
        entries.append(vmk_entry(seeded("password guid", 16), 0x2000, [
            entry(0, 2, utf16("DiskPassword")),
            entry(0, 3, struct.pack("<I", 0x1001) + salt),
            ccm_entry(0, key, vmk_plain, nonces),
        ]))
    if args.recovery is not None:
        salt = seeded("recovery salt", 16)
        key = recovery_key(args.recovery, salt)
        entries.append(vmk_entry(seeded("recovery guid", 16), 0x0800, [
            entry(0, 2, utf16("DiskPassword")),
            entry(0, 3, struct.pack("<I", 0x1000) + salt),
            ccm_entry(0, key, vmk_plain, nonces),
        ]))
    if args.clear_key:
        clear = seeded("clear key", 32)
        entries.append(vmk_entry(seeded("clear guid", 16), 0x0000, [
            key_entry(0x2000, clear),
            ccm_entry(0, clear, vmk_plain, nonces),
        ]))
    entries.append(ccm_entry(3, vmk, key_entry(method_id, fvek), nonces))
    # The relocated volume header: offset and size (value type 0xF).
    entries.append(entry(0xF, 0xF, struct.pack("<QQ", header_offset, HEADER_SECTORS * SECTOR)))
    # A description, padded so that the block ends on 16 bytes.
    description = "LCMD-TEST BitLocker fixture"
    while True:
        tail = entry(7, 2, utf16(description))
        total = 64 + 48 + sum(map(len, entries)) + len(tail)
        if total % 16 == 0:
            break
        description += " "
    entries.append(tail)
    body = b"".join(entries)
    metadata_size = 48 + len(body)
    header = struct.pack(
        "<IIII16sIHHQ",
        metadata_size, 1, 48, metadata_size, seeded("volume guid", 16),
        nonces.counter + 1, method_id, method_id, FILETIME,
    )
    state = args.state or ("complete" if args.encrypted is None else "encrypting")
    current, following = STATES[state]
    block_header = b"-FVE-FS-" + struct.pack(
        "<HHHHQII3QQ",
        (64 + metadata_size) // 16, 2, current, following, encrypted, 0, HEADER_SECTORS,
        offsets[0], offsets[1], offsets[2], header_offset,
    )
    block = block_header + header + body
    validation = struct.pack("<HHI", 8, 2, zlib.crc32(block))
    return block + validation


def volume_header(plain, to_go, size, offsets):
    sector = bytearray(SECTOR)
    if to_go:
        # A FAT32 boot sector of the discovery volume, cut to the fields
        # readers look at; the BitLocker fields at 0x1A8.
        sector[0:3] = b"\xeb\x58\x90"
        sector[3:11] = b"MSWIN4.1"
        struct.pack_into("<HBHBHHBHHHII", sector, 11, SECTOR, 8, 32, 2, 0, 0, 0xF8, 0, 63, 255, 0, size // SECTOR)
        sector[0x52:0x5A] = b"FAT32   "
        sector[0x1A8:0x1B8] = GUID_BITLOCKER
        struct.pack_into("<3Q", sector, 0x1B8, *offsets)
    else:
        sector[0:3] = b"\xeb\x58\x90"
        sector[3:11] = b"-FVE-FS-"
        struct.pack_into("<HB", sector, 11, SECTOR, 8)
        sector[0x15] = 0xF8
        struct.pack_into("<HHI", sector, 0x18, 63, 255, 0)
        struct.pack_into("<Q", sector, 0x28, size // SECTOR - 1)
        sector[0xA0:0xB0] = GUID_BITLOCKER
        struct.pack_into("<3Q", sector, 0xB0, *offsets)
    sector[510:512] = b"\x55\xaa"
    return bytes(sector)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("plain")
    parser.add_argument("out")
    parser.add_argument("--method", required=True, choices=sorted(METHODS))
    parser.add_argument("--password")
    parser.add_argument("--recovery")
    parser.add_argument("--clear-key", action="store_true")
    parser.add_argument("--to-go", action="store_true")
    parser.add_argument("--encrypted", type=int)
    parser.add_argument("--state", choices=sorted(STATES))
    args = parser.parse_args()
    with open(args.plain, "rb") as file:
        plain = file.read()
    if len(plain) % SECTOR or len(plain) < HEADER_SECTORS * SECTOR:
        sys.exit("the plain volume must be whole sectors, at least 8 KiB")
    method_id, key_bytes = METHODS[args.method]
    fvek = seeded("fvek " + args.method, key_bytes)
    header_offset = len(plain)
    offsets = [header_offset + HEADER_SECTORS * SECTOR + index * METADATA_AREA for index in range(3)]
    size = offsets[2] + METADATA_AREA
    encrypted = size if args.encrypted is None else args.encrypted

    def stored(offset, data):
        return encrypt_sector(args.method, fvek, offset, data) if offset < encrypted else data

    out = bytearray(size)
    for offset in range(HEADER_SECTORS * SECTOR, len(plain), SECTOR):
        out[offset:offset + SECTOR] = stored(offset, plain[offset:offset + SECTOR])
    for index in range(HEADER_SECTORS):
        offset = header_offset + index * SECTOR
        out[offset:offset + SECTOR] = stored(offset, plain[index * SECTOR:(index + 1) * SECTOR])
    out[0:SECTOR] = volume_header(plain, args.to_go, size, offsets)
    block = metadata(args, method_id, fvek, size, encrypted, header_offset, offsets)
    for offset in offsets:
        out[offset:offset + len(block)] = block
    with open(args.out, "wb") as file:
        file.write(out)


if __name__ == "__main__":
    main()
