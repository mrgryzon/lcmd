#!/usr/bin/env python3
"""Encrypts files as Windows' Encrypting File System (EFS) does, for the NTFS
EFS fixture (`ntfs_tree.py efs`), and writes the certificates that open them.

No Linux tool encrypts files with EFS. The layout follows ntfs-3g's
`ntfsdecrypt` (the `$EFS` logged utility stream, the data decryption and
recovery fields, the key blob, the sector ciphers and IVs) and Microsoft's
documentation of the CryptoAPI algorithm ids, read to learn the format, no
code taken; `generate.sh` checks every file by decrypting it with
`ntfsdecrypt` (ntfs-3g's own reader). All numbers are little-endian.

    $EFS        header: length of the stream (u32), state (u32, 0), version
                (u32, 2), CryptoAPI version (u32, 0), three 16-byte digests
                (not checked by readers), offset of the DDF array (u32),
                offset of the DRF array (u32, 0: none), 4 reserved bytes
    array       count (u32), then the fields one after the other
    field       its length (u32), offset of its credential (u32, from the
                field), size of the encrypted key (u32), offset of the
                encrypted key (u32, from the field), 4 reserved bytes
    credential  its length (u32), offset of the user's SID (u32, from the
                credential; 0: none), type (u32, 3: certificate thumbprint),
                size and offset of the thumbprint header (u32 each, from the
                credential), 8 reserved bytes
    thumbprint  offset and size of the thumbprint (u32 each), offsets of the
    header      container name, provider name and user name (u32 each, 0:
                none; UTF-16 with a NUL), all from the thumbprint header; the
                thumbprint is the SHA-1 of the certificate (DER)
    key         the file encryption key (FEK) blob encrypted with the user's
                RSA key (PKCS #1 v1.5), stored byte-reversed (CryptoAPI
                order); the blob is the key length (u32), its entropy in
                bits (u32), the algorithm id (u32: CALG_AES_256 0x6610,
                CALG_3DES 0x6603, CALG_DESX 0x6604), 4 reserved bytes and
                the key

The unnamed data stream (and every named one) is encrypted in blocks of 512
bytes, each in CBC mode on its own with an IV made from its offset in the
stream: AES-256 with the two 64-bit halves 0x5816657BE9161312 + offset and
0x1989ADBE44918961 + offset, 3DES and DESX with 0x169119629891AD13 +
offset. DESX is DES with whitening, its keys made from the 16-byte FEK with
MD5 and the salts "Dan Simon  " and "Scott Field". The last block is padded
to 512 bytes; the stream's size stays the file's size.

`efs_make.py --ntfsdecrypt PFX PASSWORD VOLUME PATH OUT` runs ntfsdecrypt
on PATH of VOLUME with the certificate PFX into OUT, typing PASSWORD at its
prompt (it reads the password from its terminal only), and exits with its
status.

The certificates are self-signed with RSA keys made from fixed seeds (the
same keys every run); the PKCS #12 files get new salts each run. The user's
file is protected as `certutil -exportPFX` writes it (3DES, SHA-1 MAC), the
others as OpenSSL 3 does (PBES2 with AES-256-CBC and PBKDF2-HMAC-SHA-256,
SHA-256 MAC).
"""
import datetime
import hashlib
import os
import pty
import struct
import sys

from cryptography import x509
from cryptography.hazmat.decrepit.ciphers.algorithms import TripleDES
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.serialization import pkcs12
from cryptography.x509.oid import NameOID, ObjectIdentifier

CALG_3DES, CALG_DESX, CALG_AES_256 = 0x6603, 0x6604, 0x6610
KEY_BYTES = {CALG_AES_256: 32, CALG_3DES: 24, CALG_DESX: 16}
ENTROPY = {CALG_AES_256: 256, CALG_3DES: 168, CALG_DESX: 128}
AES_IV = (0x5816657BE9161312, 0x1989ADBE44918961)
DES_IV = 0x169119629891AD13
MASK = (1 << 64) - 1
BLOCK = 512
# The extended key usages of EFS certificates (szOID_EFS_CRYPTO,
# szOID_EFS_RECOVERY).
EFS_CRYPTO = ObjectIdentifier("1.3.6.1.4.1.311.10.3.4")
EFS_RECOVERY = ObjectIdentifier("1.3.6.1.4.1.311.10.3.4.1")
PROVIDER = "Microsoft Enhanced Cryptographic Provider v1.0"


class Drbg:
    """Bytes from SHA-256 in counter mode over a seed: the same every run."""

    def __init__(self, seed):
        self.seed = seed if isinstance(seed, bytes) else seed.encode()
        self.counter = 0

    def bytes(self, count):
        out = b""
        while len(out) < count:
            out += hashlib.sha256(self.seed + struct.pack("<Q", self.counter)).digest()
            self.counter += 1
        return out[:count]

    def number(self, bits):
        return int.from_bytes(self.bytes((bits + 7) // 8), "big") >> (-bits % 8)


def probably_prime(candidate, drbg, rounds=40):
    if candidate < 4:
        return candidate in (2, 3)
    for small in (2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37):
        if candidate % small == 0:
            return candidate == small
    odd, shift = candidate - 1, 0
    while odd % 2 == 0:
        odd //= 2
        shift += 1
    for _ in range(rounds):
        base = 2 + drbg.number(candidate.bit_length()) % (candidate - 3)
        value = pow(base, odd, candidate)
        if value in (1, candidate - 1):
            continue
        for _ in range(shift - 1):
            value = pow(value, 2, candidate)
            if value == candidate - 1:
                break
        else:
            return False
    return True


def prime(drbg, bits, exponent):
    while True:
        candidate = drbg.number(bits) | (3 << (bits - 2)) | 1
        if (candidate - 1) % exponent and probably_prime(candidate, drbg):
            return candidate


def rsa_key(seed, bits=2048):
    """The RSA key of `bits` made from `seed` (the same every run)."""
    drbg, exponent = Drbg("rsa " + seed), 65537
    p = prime(drbg, bits // 2, exponent)
    q = prime(drbg, bits // 2, exponent)
    while q == p:
        q = prime(drbg, bits // 2, exponent)
    if p < q:
        p, q = q, p
    phi = (p - 1) * (q - 1)
    d = pow(exponent, -1, phi)
    public = rsa.RSAPublicNumbers(exponent, p * q)
    return rsa.RSAPrivateNumbers(
        p, q, d, d % (p - 1), d % (q - 1), pow(q, -1, p), public
    ).private_key()


class User:
    """A user with an EFS certificate (self-signed, as Windows makes one when
    a user first encrypts a file) and the RSA key it holds."""

    def __init__(self, name, seed, recovery=False):
        self.name = name
        self.key = rsa_key(seed)
        subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, name)])
        usage = [EFS_RECOVERY] if recovery else [EFS_CRYPTO]
        # ntfsdecrypt (ntfs-3g 2022.10.3) cuts the last character of each
        # key purpose (it expects GnuTLS to count a NUL): a second purpose,
        # the first with a digit appended, reads to it as the EFS purpose.
        usage.append(ObjectIdentifier(usage[0].dotted_string + "1"))
        self.cert = (
            x509.CertificateBuilder()
            .subject_name(subject)
            .issuer_name(subject)
            .public_key(self.key.public_key())
            .serial_number(int.from_bytes(hashlib.sha1(seed.encode()).digest()[:8], "big"))
            .not_valid_before(datetime.datetime(2024, 1, 2, tzinfo=datetime.timezone.utc))
            .not_valid_after(datetime.datetime(2124, 1, 2, tzinfo=datetime.timezone.utc))
            .add_extension(x509.ExtendedKeyUsage(usage), critical=False)
            .sign(self.key, hashes.SHA256())
        )
        self.der = self.cert.public_bytes(serialization.Encoding.DER)
        self.thumbprint = hashlib.sha1(self.der).digest()
        # A SID of the form Windows gives local users (S-1-5-21-…-1001).
        sub = struct.unpack("<3I", hashlib.sha1(b"sid " + seed.encode()).digest()[:12])
        self.sid = struct.pack("<BB6s5I", 1, 5, (5).to_bytes(6, "big"), 21, *sub, 1001)

    def pfx(self, password, legacy):
        """The certificate and its key as a PKCS #12 file protected with
        `password`: as certutil writes it (`legacy`) or as OpenSSL 3 does."""
        builder = serialization.PrivateFormat.PKCS12.encryption_builder().kdf_rounds(2000)
        if legacy:
            builder = builder.key_cert_algorithm(
                pkcs12.PBES.PBESv1SHA1And3KeyTripleDESCBC
            ).hmac_hash(hashes.SHA1())
        else:
            builder = builder.key_cert_algorithm(
                pkcs12.PBES.PBESv2SHA256AndAES256CBC
            ).hmac_hash(hashes.SHA256())
        return pkcs12.serialize_key_and_certificates(
            self.name.encode(), self.key, self.cert, None, builder.build(password)
        )


def fek(algorithm, seed):
    """The file encryption key of `algorithm` made from `seed`, and its blob."""
    key = Drbg("fek " + seed).bytes(KEY_BYTES[algorithm])
    blob = struct.pack("<4I", len(key), ENTROPY[algorithm], algorithm, 0) + key
    return key, blob


def rsa_encrypt(user, message, drbg):
    """`message` encrypted with the public key of `user` (PKCS #1 v1.5 with
    padding bytes from `drbg`: the same every run), byte-reversed as
    CryptoAPI stores it."""
    numbers = user.key.public_key().public_numbers()
    size = (numbers.n.bit_length() + 7) // 8
    fill = bytearray()
    while len(fill) < size - 3 - len(message):
        fill += bytes(byte for byte in drbg.bytes(64) if byte)
    block = b"\x00\x02" + bytes(fill[: size - 3 - len(message)]) + b"\x00" + message
    value = pow(int.from_bytes(block, "big"), numbers.e, numbers.n)
    encrypted = value.to_bytes(size, "big")
    # The key decrypts it back (a check of this function).
    assert user.key.decrypt(encrypted, padding.PKCS1v15()) == message
    return encrypted[::-1]


def utf16z(text):
    return text.encode("utf-16-le") + b"\0\0"


def field(user, blob, drbg, thumbprint_size=20):
    """A data decryption (or recovery) field for `user` holding `blob`."""
    names = utf16z("{" + hashlib.md5(user.der).hexdigest() + "}") + utf16z(PROVIDER)
    display = utf16z(user.name)
    # The thumbprint header, then the thumbprint and the names.
    thumb_header = 20
    thumb_at = thumb_header
    container_at = thumb_at + 20
    provider_at = container_at + len(utf16z("{" + hashlib.md5(user.der).hexdigest() + "}"))
    user_at = container_at + len(names)
    thumbprint = (
        struct.pack("<5I", thumb_at, thumbprint_size, container_at, provider_at, user_at)
        + user.thumbprint
        + names
        + display
    )
    # The credential: header, SID, thumbprint header and the rest.
    credential_header = 28
    sid_at = credential_header
    thumb_header_at = sid_at + len(user.sid)
    credential_length = thumb_header_at + len(thumbprint)
    credential = (
        struct.pack(
            "<7I", credential_length, sid_at, 3, len(thumbprint), thumb_header_at, 0, 0
        )
        + user.sid
        + thumbprint
    )
    encrypted = rsa_encrypt(user, blob, drbg)
    header = 20
    key_at = header + len(credential)
    length = key_at + len(encrypted)
    return struct.pack("<5I", length, header, len(encrypted), key_at, 0) + credential + encrypted


def efs_stream(blob, ddf, drf, seed):
    """The `$EFS` stream of a file whose key blob is `blob`, readable by the
    users `ddf` (data decryption fields) and `drf` (recovery fields)."""
    drbg = Drbg("pad " + seed)
    arrays = []
    for users in (ddf, drf):
        if users:
            fields = b"".join(field(user, blob, drbg) for user in users)
            arrays.append(struct.pack("<I", len(users)) + fields)
        else:
            arrays.append(b"")
    header = 0x4C
    ddf_at = header
    drf_at = ddf_at + len(arrays[0]) if arrays[1] else 0
    length = header + len(arrays[0]) + len(arrays[1])
    digests = hashlib.sha256(("efs " + seed).encode()).digest()
    digests += hashlib.sha256(digests).digest()[:16]
    return (
        struct.pack("<4I", length, 0, 2, 0)
        + digests
        + struct.pack("<3I", ddf_at, drf_at, 0)
        + arrays[0]
        + arrays[1]
    )


def desx_keys(key):
    """The DES key and the whitening of DESX (XORed into the plain text
    before DES, and into the result after it) from the 16-byte FEK `key`."""
    first = hashlib.md5(key + b"Dan Simon  \0").digest()
    second = hashlib.md5(key + b"Scott Field\0").digest()
    des = bytes(a ^ b for a, b in zip(first[0:4] + first[8:12], first[4:8] + first[12:16]))
    return des, second[8:16], second[0:8]


def xor(a, b):
    return bytes(x ^ y for x, y in zip(a, b))


def iv(algorithm, offset):
    if algorithm == CALG_AES_256:
        return struct.pack("<2Q", (AES_IV[0] + offset) & MASK, (AES_IV[1] + offset) & MASK)
    return struct.pack("<Q", (DES_IV + offset) & MASK)


def encrypt(algorithm, key, data):
    """`data` encrypted as EFS stores it: padded to blocks of 512 bytes, each
    in CBC mode with the IV of its offset."""
    padded = data + bytes(-len(data) % BLOCK)
    out = bytearray()
    for offset in range(0, len(padded), BLOCK):
        block = padded[offset:offset + BLOCK]
        vector = iv(algorithm, offset)
        if algorithm == CALG_AES_256:
            cipher = Cipher(algorithms.AES(key), modes.CBC(vector)).encryptor()
            out += cipher.update(block) + cipher.finalize()
        elif algorithm == CALG_3DES:
            cipher = Cipher(TripleDES(key), modes.CBC(vector)).encryptor()
            out += cipher.update(block) + cipher.finalize()
        else:
            # Windows' DESX runs DES backwards: encrypting decrypts.
            des_key, before, after = desx_keys(key)
            des = Cipher(TripleDES(des_key * 3), modes.ECB()).decryptor()
            chain = vector
            for at in range(0, BLOCK, 8):
                plain = xor(xor(block[at:at + 8], chain), before)
                chain = xor(des.update(plain), after)
                out += chain
    return bytes(out)


def decrypt(algorithm, key, data):
    """The inverse of `encrypt` (a check of it)."""
    out = bytearray()
    for offset in range(0, len(data), BLOCK):
        block = data[offset:offset + BLOCK]
        vector = iv(algorithm, offset)
        if algorithm == CALG_AES_256:
            cipher = Cipher(algorithms.AES(key), modes.CBC(vector)).decryptor()
            out += cipher.update(block) + cipher.finalize()
        elif algorithm == CALG_3DES:
            cipher = Cipher(TripleDES(key), modes.CBC(vector)).decryptor()
            out += cipher.update(block) + cipher.finalize()
        else:
            des_key, before, after = desx_keys(key)
            des = Cipher(TripleDES(des_key * 3), modes.ECB()).encryptor()
            chain = vector
            for at in range(0, BLOCK, 8):
                stored = block[at:at + 8]
                out += xor(xor(des.update(xor(stored, after)), before), chain)
                chain = stored
    return bytes(out)


def ntfsdecrypt(pfx, password, volume, path, out):
    """Runs ntfsdecrypt on a terminal that answers its password prompt;
    returns its exit status."""
    pid, terminal = pty.fork()
    if pid == 0:
        os.dup2(os.open(out, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), 1)
        os.execvp("ntfsdecrypt", ["ntfsdecrypt", "-k", pfx, volume, path])
    said, answered = b"", False
    while True:
        try:
            chunk = os.read(terminal, 1024)
        except OSError:
            break
        if not chunk:
            break
        said += chunk
        if not answered and b"password" in said:
            os.write(terminal, password.encode() + b"\n")
            answered = True
    _, status = os.waitpid(pid, 0)
    return os.waitstatus_to_exitcode(status)


if __name__ == "__main__":
    if sys.argv[1:2] != ["--ntfsdecrypt"] or len(sys.argv) != 7:
        sys.exit(__doc__)
    sys.exit(ntfsdecrypt(*sys.argv[2:]))
