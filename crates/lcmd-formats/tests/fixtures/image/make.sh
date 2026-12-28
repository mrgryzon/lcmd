#!/bin/bash
# Makes the picture fixtures of this folder; see README.md. Runs in a throwaway
# container, never on the host.
set -euo pipefail
cd "$(mktemp -d)"
out=${1:?usage: make.sh OUTPUT_DIR}

# The original: red grows to the right, green downwards, blue stays at 128
# (tests/image.rs computes the same values).
cat > pattern.py <<'PY'
import struct, sys, zlib
def png(name, w, h, kind):
    rows = b""
    for y in range(h):
        rows += b"\0"
        for x in range(w):
            r, g, b, a = x * 255 // (w - 1), y * 255 // (h - 1), 128, 255 - x * 128 // (w - 1)
            rows += bytes({"rgb": (r, g, b), "rgba": (r, g, b, a), "gray": (r,)}[kind])
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))
    colour = {"rgb": 2, "rgba": 6, "gray": 0}[kind]
    open(name, "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, colour, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
png("rgb.png", 64, 48, "rgb")
png("rgba.png", 64, 48, "rgba")
png("gray.png", 64, 48, "gray")
png("wide.png", 128, 64, "rgb")
PY
python3 pattern.py

cwebp -quiet -q 90 rgb.png -o "$out/lossy.webp"
cwebp -quiet -lossless rgb.png -o "$out/lossless.webp"
cwebp -quiet -lossless -exact rgba.png -o "$out/lossless-alpha.webp"
cwebp -quiet -q 90 -exact rgba.png -o "$out/lossy-alpha.webp"
cwebp -quiet -lossless gray.png -o second.webp
webpmux -frame "$out/lossless.webp" +100 -frame second.webp +100 -loop 0 -o "$out/animated.webp"

avif() { avifenc -s 6 -q 90 --qalpha 100 "$@" > /dev/null; }
avif -d 8 -y 420 rgb.png "$out/8bit-420.avif"
avif -d 8 -y 422 -r limited rgb.png "$out/8bit-422-limited.avif"
avif -d 8 -y 444 rgb.png "$out/8bit-444.avif"
avif -d 10 -y 420 rgb.png "$out/10bit-420.avif"
avif -d 12 -y 444 rgb.png "$out/12bit-444.avif"
avif -d 8 -y 420 rgba.png "$out/alpha.avif"
avif -d 8 -y 444 --premultiply rgba.png "$out/alpha-premultiplied.avif"
avif -d 8 -y 400 gray.png "$out/gray.avif"
avif -d 8 -y 444 --irot 1 rgb.png "$out/rotated.avif"
avif -d 8 -y 444 --imir 1 rgb.png "$out/mirrored.avif"
avif -d 8 -y 420 --grid 2x1 wide.png "$out/grid.avif"
avif -d 8 -y 420 --progressive rgb.png "$out/progressive.avif"
avif -d 10 -y 444 --cicp 9/16/9 rgb.png "$out/hdr-pq.avif"
avifenc -s 6 --lossless rgb.png "$out/lossless.avif" > /dev/null

cjxl --quiet -d 1 rgb.png "$out/lossy.jxl"
cjxl --quiet -d 0 rgb.png "$out/lossless.jxl"
cjxl --quiet -d 0 rgba.png "$out/alpha.jxl"
cjxl --quiet -d 0 gray.png "$out/gray.jxl"
convert rgb.png -quality 95 -sampling-factor 4:4:4 photo.jpg
cjxl --quiet --lossless_jpeg=1 photo.jpg "$out/from-jpeg.jxl"
# A JPEG with an Exif orientation of 6 (turn right to see it): JPEG XL keeps the
# turn in its header.
python3 - <<'PY'
data = open("photo.jpg", "rb").read()
exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0"
open("turned.jpg", "wb").write(data[:2] + b"\xff\xe1" + (len(exif) + 2).to_bytes(2, "big") + exif + data[2:])
PY
cjxl --quiet --lossless_jpeg=1 turned.jpg "$out/rotated.jxl"
cp turned.jpg "$out/rotated.jpg"
cjxl --quiet -d 1 -x color_space=RGB_D65_202_Rel_PeQ rgb.png "$out/hdr-pq.jxl"

# Photos stored on their side, mirrored or upside down, with the Exif
# orientation that says so. Upright, each is 48 by 32 pixels with four coloured
# quarters: red, green (top), blue, white (bottom).
cat > turned.py <<'PY'
import struct, sys, zlib
W, H = 48, 32
QUARTERS = [(230, 30, 30), (30, 200, 30), (30, 30, 230), (230, 230, 230)]
def stored(orientation):
    """The pixels as they are stored for an orientation: (width, height, rows)."""
    w, h = (W, H) if orientation < 5 else (H, W)
    place = [lambda x, y: (x, y), lambda x, y: (w - 1 - x, y),
             lambda x, y: (w - 1 - x, h - 1 - y), lambda x, y: (x, h - 1 - y),
             lambda x, y: (y, x), lambda x, y: (h - 1 - y, x),
             lambda x, y: (h - 1 - y, w - 1 - x), lambda x, y: (y, w - 1 - x)][orientation - 1]
    def pixel(x, y):
        ux, uy = place(x, y)
        return bytes(QUARTERS[2 * (uy >= H // 2) + (ux >= W // 2)])
    return w, h, [b"".join(pixel(x, y) for x in range(w)) for y in range(h)]
def exif(orientation):
    return b"MM\0*" + struct.pack(">IHHHIHHI", 8, 1, 0x112, 3, 1, orientation, 0, 0)
def png(name, w, h, rows):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))
    open(name, "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(b"".join(b"\0" + row for row in rows))) + chunk(b"IEND", b""))
def tiff(name, orientation):
    w, h, rows = stored(orientation)
    data = b"".join(rows)
    tags = [(256, 3, 1, w), (257, 3, 1, h), (258, 3, 3, None), (259, 3, 1, 1), (262, 3, 1, 2),
            (273, 4, 1, None), (274, 3, 1, orientation), (277, 3, 1, 3), (278, 3, 1, h),
            (279, 4, 1, len(data))]
    bits = 8 + 2 + 12 * len(tags) + 4
    out = b"II*\0" + struct.pack("<IH", 8, len(tags))
    for tag, kind, count, value in tags:
        value = {258: bits, 273: bits + 6}.get(tag, value)
        short = kind == 3 and count == 1
        out += struct.pack("<HHI", tag, kind, count) + (struct.pack("<HH", value, 0) if short else struct.pack("<I", value))
    open(name, "wb").write(out + struct.pack("<IHHH", 0, 8, 8, 8) + data)
command = sys.argv[1]
if command == "png":
    for orientation in range(1, 9):
        png(f"stored-{orientation}.png", *stored(orientation))
        open(f"exif-{orientation}.bin", "wb").write(exif(orientation))
    tiff(sys.argv[2], 6)
elif command == "jpeg":
    orientation = int(sys.argv[2])
    data = open(sys.argv[3], "rb").read()
    segment = b"Exif\0\0" + exif(orientation)
    open(sys.argv[4], "wb").write(data[:2] + b"\xff\xe1" + struct.pack(">H", len(segment) + 2) + segment + data[2:])
elif command == "patch":
    # Changes the orientation inside a finished file, where the encoder would
    # have made `irot` of it.
    data = open(sys.argv[3], "rb").read()
    assert data.count(exif(1)) == 1
    open(sys.argv[3], "wb").write(data.replace(exif(1), exif(int(sys.argv[2]))))
PY
python3 turned.py png "$out/turned-6.tif"
for n in 1 2 3 4 5 6 7 8; do
    convert "stored-$n.png" -quality 100 -sampling-factor 4:4:4 "plain-$n.jpg"
    python3 turned.py jpeg "$n" "plain-$n.jpg" "$out/turned-$n.jpg"
done
cwebp -quiet -lossless stored-6.png -o plain.webp
webpmux -set exif exif-6.bin plain.webp -o "$out/turned-6.webp"
avif -d 8 -y 444 --exif exif-1.bin stored-6.png "$out/turned-6.avif"
python3 turned.py patch 6 "$out/turned-6.avif"
# `irot` 3 (a quarter turn to the right) and, against the standard's order, an
# Exif orientation of 6 too: only `irot` counts.
avif -d 8 -y 444 --exif exif-1.bin --irot 3 stored-6.png "$out/turned-6-irot.avif"
python3 turned.py patch 6 "$out/turned-6-irot.avif"
