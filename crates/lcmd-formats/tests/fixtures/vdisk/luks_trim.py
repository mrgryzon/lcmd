#!/usr/bin/env python3
"""Shrinks a LUKS1/LUKS2 volume made by cryptsetup for a test fixture.

Usage: luks_trim.py IMAGE PAYLOAD_BYTES

Keeps the header (LUKS1: its 592 bytes; LUKS2: both header copies), the key
material of the active keyslots and the first PAYLOAD_BYTES of the encrypted
data; zeros everything else (unused keyslot areas, which cryptsetup fills with
random bytes that do not compress) and cuts the image after the kept data.
Nothing that unlocking or reading the volume uses is changed.
"""
import json
import struct
import sys


def main():
    path, payload_bytes = sys.argv[1], int(sys.argv[2])
    with open(path, "rb") as file:
        data = file.read()
    if data[:6] != b"LUKS\xba\xbe":
        sys.exit(f"{path}: not a LUKS volume")
    version = struct.unpack(">H", data[6:8])[0]
    if version == 1:
        payload = struct.unpack(">I", data[104:108])[0] * 512
        key_bytes = struct.unpack(">I", data[108:112])[0]
        keep = [(0, 592)]
        for slot in range(8):
            base = 208 + 48 * slot
            active = struct.unpack(">I", data[base : base + 4])[0]
            offset, stripes = struct.unpack(">II", data[base + 40 : base + 48])
            if active == 0x00AC71F3:
                keep.append((offset * 512, key_bytes * stripes))
    elif version == 2:
        header = struct.unpack(">Q", data[8:16])[0]
        metadata = json.loads(data[4096:header].split(b"\0")[0])
        keep = [(0, 2 * header)]
        for slot in metadata["keyslots"].values():
            keep.append((int(slot["area"]["offset"]), int(slot["area"]["size"])))
        payload = int(metadata["segments"]["0"]["offset"])
    else:
        sys.exit(f"{path}: unknown LUKS version {version}")
    out = bytearray(payload + payload_bytes)
    for offset, length in keep:
        out[offset : offset + length] = data[offset : offset + length]
    out[payload:] = data[payload : payload + payload_bytes]
    with open(path, "wb") as file:
        file.write(out)


main()
