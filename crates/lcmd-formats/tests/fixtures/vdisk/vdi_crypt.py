#!/usr/bin/env python3
"""Builds VDI images encrypted as VirtualBox encrypts them, with the .vbox
machine file that holds their key stores, for test fixtures (VirtualBox is not
in the dev container). Independent of lcmd's Rust code.

Usage: vdi_crypt.py RAW VBOX PASSWORD NAME:CIPHER:BLOCK[:EOL]...
       vdi_crypt.py --plain RAW NAME   (the VDI writer alone, 1 MiB blocks)
       vdi_crypt.py --decrypt VBOX PASSWORD IMAGE OUT   (the second code path:
                    IMAGE decrypted into the raw disk OUT, to check images
                    that lcmd changed)

RAW is the plain disk. For each NAME (a .vdi path) it writes a normal
(dynamic) VDI of RAW with blocks of BLOCK bytes (blocks of zeros stay
unallocated), encrypts it with CIPHER (AES-XTS128-PLAIN64 or
AES-XTS256-PLAIN64) under a random data encryption key (DEK) protected by
PASSWORD, and registers it in the machine file VBOX with its key store
(EOL `crlf` writes the key store's base64 lines as a Windows host does, the
default `lf` as Linux and macOS hosts do). Then it decrypts every image again
by a second code path (its own XTS on AES-ECB, its own VDI reader, the key
store read back from VBOX with an XML parser and PBKDF2 from another library)
and compares the disk with RAW.

What it follows, from the VirtualBox sources (https://www.virtualbox.org/svn/vbox/trunk):

- src/VBox/Storage/VDKeyStore.cpp: the key store, `VDKeyStore` (250 bytes,
  packed, little-endian: magic 0x454e4353 "SCNE", version 0x0100, cipher and
  key derivation names of 32 bytes, key size, DEK digest (32 bytes) and its
  size, digest salt and iterations, DEK salt and iterations, encrypted DEK
  size and 64 bytes of encrypted DEK), base64-encoded. `vdKeyStoreCreate`:
  "PBKDF2-SHA256"; the key is PBKDF2(password, DEK salt, DEK iterations,
  key size); the DEK is encrypted with the store's cipher under that key and
  an all-zero IV (one XTS data unit); the digest is PBKDF2(DEK, digest salt,
  digest iterations, 32).
- src/VBox/Storage/VDFilterCrypt.cpp: the "CRYPT" filter. Ciphers
  AES-XTS128-PLAIN64 (32-byte key) and AES-XTS256-PLAIN64 (64-byte key);
  every data unit (512 bytes for VDI: the block size of its region,
  `vdIOIntIoCtxGetDataUnitSize` in VD.cpp) is encrypted with the IV
  "plain64": the unit's number (disk offset / 512, little-endian in the
  first 8 of 16 bytes). The offset is the one of the virtual disk.
- src/VBox/Storage/VD.cpp, `VDPrepareWithFilters` (`VBoxManage
  encryptmedium`): encrypts the allocated blocks in place; unallocated
  blocks stay unallocated.
- src/VBox/Storage/VDICore.h: the VDI header (version 1.1).
- src/VBox/Main/src-server/MediumImpl.cpp and src/VBox/Main/xml/Settings.cpp:
  the key store is the property `CRYPT/KeyStore` of the base medium,
  `CRYPT/KeyId` the password id; properties are `<Property name= value=>`
  children of the `<HardDisk uuid="{…}">` element of the machine's media
  registry.
- src/VBox/Runtime/common/string/base64.cpp: `RTBase64Encode` breaks lines
  after 64 characters with the host's end of line (escaped in the XML
  attribute as `&#10;` or `&#13;&#10;`).

VirtualBox writes 1 MiB blocks (and reads blocks of 128 KiB to 128 MiB); the
fixtures use small blocks so that only written sectors are stored (encrypted
data does not compress). The encryption does not depend on the block size.
"""
import base64
import hashlib
import os
import struct
import sys
import uuid
import xml.etree.ElementTree as ElementTree
from xml.sax.saxutils import quoteattr

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.kdf.pbkdf2 import PBKDF2HMAC

SECTOR = 512
KEY_BYTES = {"AES-XTS128-PLAIN64": 32, "AES-XTS256-PLAIN64": 64}
# Small, to keep the tests fast (VirtualBox benchmarks 250 ms, at least 20000).
DEK_ITERATIONS = 2000
DIGEST_ITERATIONS = 1000
STORE_FORMAT = "<IH32s32sI32sI32sI32sII64s"
MAGIC = 0x454E4353
VERSION = 0x0100
VDI_SIGNATURE = 0xBEDA107F


# --- writing (the `cryptography` XTS mode, hashlib PBKDF2) -----------------

def xts_encrypt(key, unit, data):
    tweak = unit.to_bytes(8, "little") + bytes(8)
    encryptor = Cipher(algorithms.AES(key), modes.XTS(tweak)).encryptor()
    return encryptor.update(data) + encryptor.finalize()


def key_store(password, cipher, dek):
    """vdKeyStoreCreate: the encoded key store protecting `dek`."""
    key_bytes = KEY_BYTES[cipher]
    dek_salt, digest_salt = os.urandom(32), os.urandom(32)
    digest = hashlib.pbkdf2_hmac("sha256", dek, digest_salt, DIGEST_ITERATIONS, 32)
    key = hashlib.pbkdf2_hmac("sha256", password, dek_salt, DEK_ITERATIONS, key_bytes)
    encrypted = xts_encrypt(key, 0, dek)
    raw = struct.pack(
        STORE_FORMAT, MAGIC, VERSION, cipher.encode(), b"PBKDF2-SHA256", key_bytes,
        digest, 32, digest_salt, DIGEST_ITERATIONS, dek_salt, DEK_ITERATIONS,
        len(encrypted), encrypted)
    assert len(raw) == 250
    return raw


def base64_lines(raw, eol):
    text = base64.b64encode(raw).decode()
    return eol.join(text[at:at + 64] for at in range(0, len(text), 64))


def write_vdi(raw, block, image_uuid):
    """A normal VDI 1.1 of the disk `raw`: (bytes, data offsets of blocks)."""
    count = -(-len(raw) // block)
    blocks_at = 512
    data_at = -(-(blocks_at + 4 * count) // 512) * 512
    header = bytearray(data_at)
    info = b"<<< Oracle VM VirtualBox Disk Image >>>\n"
    header[:len(info)] = info
    struct.pack_into("<II", header, 0x40, VDI_SIGNATURE, 0x00010001)
    # VDIHEADER1PLUS: cbHeader, type (1: normal), flags, comment.
    struct.pack_into("<III", header, 0x48, 0x190, 1, 0)
    # offBlocks, offData, legacy geometry (C/H/S, sector size), dummy, disk
    # size, block size, extra, blocks, allocated (set below).
    struct.pack_into("<IIIIIIIQIII", header, 0x154, blocks_at, data_at, 0, 0, 0,
                     SECTOR, 0, len(raw), block, 0, count)
    header[0x188:0x198] = image_uuid.bytes_le
    header[0x198:0x1A8] = uuid.uuid4().bytes_le
    data = bytearray()
    offsets = []
    for index in range(count):
        chunk = raw[index * block:(index + 1) * block]
        if not any(chunk):
            struct.pack_into("<I", header, blocks_at + 4 * index, 0xFFFFFFFF)
            continue
        struct.pack_into("<I", header, blocks_at + 4 * index, len(offsets))
        offsets.append((index, data_at + len(data)))
        data += chunk.ljust(block, b"\0")
    struct.pack_into("<I", header, 0x184, len(offsets))
    return header + data, offsets


def encrypt_blocks(image, offsets, block, disk_size, dek):
    """VDPrepareWithFilters: every allocated block, in 512-byte data units
    numbered by their offset on the virtual disk."""
    for index, at in offsets:
        logical = index * block
        for start in range(0, min(block, disk_size - logical), SECTOR):
            unit = (logical + start) // SECTOR
            plain = bytes(image[at + start:at + start + SECTOR])
            image[at + start:at + start + SECTOR] = xts_encrypt(dek, unit, plain)


def vbox_file(disks):
    rows = []
    for image_uuid, location, key_id, store in disks:
        rows.append(f'        <HardDisk uuid="{{{image_uuid}}}" location={quoteattr(location)}'
                    ' format="VDI" type="Normal">')
        rows.append(f"          <Property name=\"CRYPT/KeyId\" value={quoteattr(key_id)}/>")
        value = quoteattr(store).replace("\r", "&#13;").replace("\n", "&#10;")
        rows.append(f"          <Property name=\"CRYPT/KeyStore\" value={value}/>")
        rows.append("        </HardDisk>")
    machine = uuid.uuid4()
    attached = "\n".join(
        f'          <AttachedDevice type="HardDisk" hotpluggable="false" port="{port}" device="0">\n'
        f'            <Image uuid="{{{image_uuid}}}"/>\n'
        "          </AttachedDevice>"
        for port, (image_uuid, _, _, _) in enumerate(disks))
    registry = "\n".join(rows)
    return f"""<?xml version="1.0"?>
<!--
** DO NOT EDIT THIS FILE.
** If you make changes to this file while any VirtualBox related application
** is running, your changes will be overwritten later, without taking effect.
** Use VBoxManage or the VirtualBox Manager GUI to make changes.
**
** Written by VirtualBox 7.1.4 (C) 2004-2024 Oracle and/or its affiliates
-->
<VirtualBox xmlns="http://www.virtualbox.org/" version="1.19-linux">
  <Machine uuid="{{{machine}}}" name="Crypt VM" OSType="Linux_64" snapshotFolder="Snapshots" lastStateChange="2024-01-02T03:04:06Z">
    <MediaRegistry>
      <HardDisks>
{registry}
      </HardDisks>
    </MediaRegistry>
    <Hardware>
      <Memory RAMSize="1024"/>
      <StorageControllers>
        <StorageController name="SATA" type="AHCI" PortCount="{len(disks)}" useHostIOCache="false" Bootable="true">
{attached}
        </StorageController>
      </StorageControllers>
    </Hardware>
  </Machine>
</VirtualBox>
"""


# --- reading back (own XTS over AES-ECB, PBKDF2 of `cryptography`) --------

def gf_double(tweak):
    value = int.from_bytes(tweak, "little") << 1
    if value >> 128:
        value = (value & ((1 << 128) - 1)) ^ 0x87
    return value.to_bytes(16, "little")


def xts_decrypt(key, unit, data):
    half = len(key) // 2
    data_key = Cipher(algorithms.AES(key[:half]), modes.ECB()).decryptor()
    tweak = Cipher(algorithms.AES(key[half:]), modes.ECB()).encryptor().update(
        unit.to_bytes(16, "little"))
    out = bytearray()
    for at in range(0, len(data), 16):
        masked = bytes(a ^ b for a, b in zip(data[at:at + 16], tweak))
        out += bytes(a ^ b for a, b in zip(data_key.update(masked), tweak))
        tweak = gf_double(tweak)
    return bytes(out)


def pbkdf2(secret, salt, iterations, size):
    kdf = PBKDF2HMAC(algorithm=hashes.SHA256(), length=size, salt=salt, iterations=iterations)
    return kdf.derive(secret)


def unlock(store_text, password):
    store = base64.b64decode("".join(store_text.split()), validate=True)
    (magic, version, cipher, kdf, key_bytes, digest, digest_size, digest_salt,
     digest_iterations, dek_salt, dek_iterations, encrypted_size,
     encrypted) = struct.unpack(STORE_FORMAT, store)
    assert (magic, version) == (MAGIC, VERSION)
    assert kdf.rstrip(b"\0") == b"PBKDF2-SHA256"
    assert key_bytes == KEY_BYTES[cipher.rstrip(b"\0").decode()] == encrypted_size
    key = pbkdf2(password, dek_salt, dek_iterations, key_bytes)
    dek = xts_decrypt(key, 0, encrypted[:encrypted_size])
    assert pbkdf2(dek, digest_salt, digest_iterations, digest_size) == digest[:digest_size]
    return dek


def read_vdi(image, dek):
    (signature,) = struct.unpack_from("<I", image, 0x40)
    assert signature == VDI_SIGNATURE
    blocks_at, data_at = struct.unpack_from("<II", image, 0x154)
    (disk_size,) = struct.unpack_from("<Q", image, 0x170)
    block, _, count = struct.unpack_from("<III", image, 0x178)
    disk = bytearray(disk_size)
    for index in range(count):
        (entry,) = struct.unpack_from("<I", image, blocks_at + 4 * index)
        if entry >= 0xFFFFFFFE:
            continue
        at = data_at + entry * block
        for start in range(0, min(block, disk_size - index * block), SECTOR):
            logical = index * block + start
            disk[logical:logical + SECTOR] = xts_decrypt(
                dek, logical // SECTOR, image[at + start:at + start + SECTOR])
    return bytes(disk), uuid.UUID(bytes_le=bytes(image[0x188:0x198]))


def stores_of(vbox_path):
    """The key stores of the machine file, by image UUID (Python's XML parser)."""
    namespace = {"vbox": "http://www.virtualbox.org/"}
    root = ElementTree.parse(vbox_path).getroot()
    stores = {}
    for disk in root.iterfind(".//vbox:HardDisk", namespace):
        properties = {prop.get("name"): prop.get("value")
                      for prop in disk.iterfind("vbox:Property", namespace)}
        if "CRYPT/KeyStore" in properties:
            stores[disk.get("uuid").strip("{}")] = properties["CRYPT/KeyStore"]
    return stores


def main():
    if sys.argv[1:2] == ["--decrypt"] and len(sys.argv) == 6:
        # An image (changed by lcmd) read back by the second code path alone.
        vbox_path, password, name, out = sys.argv[2], sys.argv[3].encode(), sys.argv[4], sys.argv[5]
        with open(name, "rb") as file:
            image = file.read()
        _, image_uuid = read_vdi(image, bytes(64))
        dek = unlock(stores_of(vbox_path)[str(image_uuid)], password)
        disk, _ = read_vdi(image, dek)
        with open(out, "wb") as file:
            file.write(disk)
        return
    if sys.argv[1:2] == ["--plain"] and len(sys.argv) == 4:
        # To check the VDI writer with another reader (qemu-img).
        with open(sys.argv[2], "rb") as file:
            image, _ = write_vdi(file.read(), 1 << 20, uuid.uuid4())
        with open(sys.argv[3], "wb") as file:
            file.write(image)
        return
    if len(sys.argv) < 5:
        sys.exit(__doc__.split("\n\n")[1])
    raw_path, vbox_path, password = sys.argv[1], sys.argv[2], sys.argv[3].encode()
    with open(raw_path, "rb") as file:
        raw = file.read()
    assert len(raw) % SECTOR == 0
    vbox_dir = os.path.dirname(os.path.abspath(vbox_path))
    disks = []
    for spec in sys.argv[4:]:
        name, cipher, block, *eol = spec.split(":")
        block = int(block)
        eol = "\r\n" if eol == ["crlf"] else "\n"
        dek = os.urandom(KEY_BYTES[cipher])
        image_uuid = uuid.uuid4()
        image, offsets = write_vdi(raw, block, image_uuid)
        encrypt_blocks(image, offsets, block, len(raw), dek)
        with open(name, "wb") as file:
            file.write(image)
        store = base64_lines(key_store(password, cipher, dek), eol)
        location = os.path.relpath(os.path.abspath(name), vbox_dir)
        disks.append((str(image_uuid), location, "Crypt VM", store))
    with open(vbox_path, "w", encoding="utf-8", newline="\n") as file:
        file.write(vbox_file(disks))

    # Read everything back by the other code path.
    stores = stores_of(vbox_path)
    for spec in sys.argv[4:]:
        name = spec.split(":")[0]
        with open(name, "rb") as file:
            image = file.read()
        _, image_uuid = read_vdi(image, bytes(64))
        dek = unlock(stores[str(image_uuid)], password)
        try:
            unlock(stores[str(image_uuid)], password + b"!")
        except AssertionError:
            pass
        else:
            sys.exit("a wrong password unlocked the key store")
        disk, _ = read_vdi(image, dek)
        if disk != raw:
            sys.exit(f"{name}: decrypted disk differs from {raw_path}")
        print(f"{name}: {spec.split(':')[1]}, decrypted back and compared")


if __name__ == "__main__":
    main()
