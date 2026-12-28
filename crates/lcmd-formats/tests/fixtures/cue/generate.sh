#!/bin/sh
# Regenerates the CD image fixtures of this folder (CUE sheets with BIN track
# files) with real tools: genisoimage writes the ISO 9660 data (Rock Ridge and
# Joliet), and a small Python script turns its 2048-byte sectors into raw
# 2352-byte CD sectors (sync, header, XA subheader, user data, zero EDC/ECC)
# and writes the audio (a sine wave, 16-bit stereo at 44.1 kHz).
#
# Usage: generate.sh [FIXTURE...]   (default: all of them)
#
# Each fixture is a function `fixture_<name>` that writes its files to $work and
# stores each compressed: `<file>.zst` (zstd -19). Describe each in README.md.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export TZ=UTC LC_ALL=C
# File times of the contents (2024-01-02 03:04:06 UTC).
stamp=202401020304.06

need() {
    for tool; do
        command -v "$tool" >/dev/null 2>&1 || {
            echo "generate.sh: $tool is missing (sudo apt-get install -y genisoimage)" >&2
            exit 1
        }
    done
}

store() {
    zstd -19 -q -f -o "$here/$1.zst" "$work/$1"
    echo "wrote $1.zst ($(wc -c <"$here/$1.zst") bytes)"
}

# The ISO 9660 volume "LCMD CUE" (Rock Ridge, Joliet) all data tracks hold:
# README.TXT, "docs/Long file name.txt", docs/numbers.txt (1 to 3000, one per
# line), as $work/data.iso.
make_iso() {
    need genisoimage python3
    tree=$work/tree
    rm -rf "$tree"
    mkdir -p "$tree/docs"
    printf 'hello from a cue sheet\n' >"$tree/README.TXT"
    printf 'a long name, made by genisoimage\n' >"$tree/docs/Long file name.txt"
    seq 1 3000 >"$tree/docs/numbers.txt"
    find "$tree" -exec touch -t "$stamp" {} +
    genisoimage -quiet -R -J -V "LCMD CUE" -o "$work/data.iso" "$tree"
}

# python3 "$work/cd.py" raw MODE ISO OUT: the 2048-byte sectors of ISO as raw
# sectors of MODE (1 or 2, XA Form 1). python3 "$work/cd.py" sine SECTORS OUT
# [big]: SECTORS audio sectors of a 441 Hz sine (left) and its half (right).
write_tool() {
    cat >"$work/cd.py" <<'PY'
import math, struct, sys

def bcd(n):
    return ((n // 10) << 4) | (n % 10)

def raw(mode, source, target):
    data = open(source, "rb").read()
    out = bytearray()
    for lba in range(len(data) // 2048):
        sector = data[lba * 2048:(lba + 1) * 2048]
        address = lba + 150
        minute, rest = divmod(address, 75 * 60)
        second, frame = divmod(rest, 75)
        out += b"\x00" + b"\xff" * 10 + b"\x00"
        out += bytes([bcd(minute), bcd(second), bcd(frame), mode])
        if mode == 1:
            out += sector + bytes(288)
        else:
            out += bytes([0, 0, 8, 0, 0, 0, 8, 0]) + sector + bytes(280)
    open(target, "wb").write(out)

def sine(sectors, target, big=False):
    order = ">" if big else "<"
    out = bytearray()
    for i in range(sectors * 588):
        left = int(round(12000 * math.sin(2 * math.pi * 441 * i / 44100)))
        out += struct.pack(order + "hh", left, left // 2)
    open(target, "wb").write(out)

if sys.argv[1] == "raw":
    raw(int(sys.argv[2]), sys.argv[3], sys.argv[4])
else:
    sine(int(sys.argv[2]), sys.argv[3], len(sys.argv) > 4)
PY
}

# Writes the cue sheet $1 with the text on standard input (CRLF line ends, as
# Windows rippers write them).
cue() {
    sed 's/$/\r/' >"$work/$1"
}

# MODE1/2048: the ISO itself as the track file.
fixture_mode1_2048() {
    make_iso
    cp "$work/data.iso" "$work/mode1-2048.bin"
    cue mode1-2048.cue <<'CUE'
FILE "mode1-2048.bin" BINARY
  TRACK 01 MODE1/2048
    INDEX 01 00:00:00
CUE
    store mode1-2048.bin
    store mode1-2048.cue
}

# MODE1/2352: raw Mode 1 sectors.
fixture_mode1_2352() {
    make_iso
    write_tool
    python3 "$work/cd.py" raw 1 "$work/data.iso" "$work/mode1-2352.bin"
    cue mode1-2352.cue <<'CUE'
FILE "mode1-2352.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
CUE
    store mode1-2352.bin
    store mode1-2352.cue
}

# MODE2/2352: raw CD-ROM XA Form 1 sectors (PlayStation style), an unquoted
# file name and a lowercase keyword.
fixture_mode2_2352() {
    make_iso
    write_tool
    python3 "$work/cd.py" raw 2 "$work/data.iso" "$work/mode2-2352.bin"
    cue mode2-2352.cue <<'CUE'
REM written by generate.sh
file mode2-2352.bin BINARY
  TRACK 01 MODE2/2352
    INDEX 01 00:00:00
CUE
    store mode2-2352.bin
    store mode2-2352.cue
}

# A mixed-mode disc in one file: a MODE1/2352 data track, a 2-second pregap
# (INDEX 00) and 20 sectors of audio for track 2, 10 sectors for track 3.
fixture_mixed() {
    make_iso
    write_tool
    python3 "$work/cd.py" raw 1 "$work/data.iso" "$work/data.raw"
    python3 "$work/cd.py" sine 150 "$work/gap.pcm"
    python3 "$work/cd.py" sine 20 "$work/sine20.pcm"
    python3 "$work/cd.py" sine 10 "$work/sine10.pcm"
    cat "$work/data.raw" "$work/gap.pcm" "$work/sine20.pcm" "$work/sine10.pcm" \
        >"$work/mixed.bin"
    data=$(($(wc -c <"$work/data.raw") / 2352))
    msf() { printf '%02d:%02d:%02d' $(($1 / 4500)) $(($1 / 75 % 60)) $(($1 % 75)); }
    cue mixed.cue <<CUE
REM GENRE Test
PERFORMER "lcmd"
TITLE "Mixed mode"
FILE "mixed.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Sine"
    PERFORMER "Generator"
    INDEX 00 $(msf "$data")
    INDEX 01 $(msf $((data + 150)))
  TRACK 03 AUDIO
    TITLE "Short sine"
    INDEX 01 $(msf $((data + 170)))
CUE
    store mixed.bin
    store mixed.cue
}

# One file per track (as many rippers write): names with spaces and
# parentheses; the data track's file in a different letter case than the sheet
# says.
fixture_split() {
    make_iso
    write_tool
    python3 "$work/cd.py" raw 1 "$work/data.iso" "$work/Split (Track 1).bin"
    python3 "$work/cd.py" sine 20 "$work/split (Track 2).bin"
    cue split.cue <<'CUE'
FILE "split (Track 1).bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
FILE "split (Track 2).bin" BINARY
  TRACK 02 AUDIO
    INDEX 01 00:00:00
CUE
    store "Split (Track 1).bin"
    store "split (Track 2).bin"
    store split.cue
}

# An audio-only disc with big-endian samples (MOTOROLA): the same 20 sectors of
# sine as track 2 of `mixed`, then 10.
fixture_motorola() {
    write_tool
    python3 "$work/cd.py" sine 20 "$work/a.pcm" big
    python3 "$work/cd.py" sine 10 "$work/b.pcm" big
    cat "$work/a.pcm" "$work/b.pcm" >"$work/motorola.bin"
    cue motorola.cue <<'CUE'
TITLE "Big endian"
FILE "motorola.bin" MOTOROLA
  TRACK 01 AUDIO
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    INDEX 01 00:00:20
CUE
    store motorola.bin
    store motorola.cue
}

# An audio-only disc whose track file is a WAVE file (a LIST chunk before the
# data, as tools write): the 20 sectors of sine of `mixed`.
fixture_wave() {
    write_tool
    python3 "$work/cd.py" sine 20 "$work/sine.pcm"
    python3 - "$work/sine.pcm" "$work/wave.wav" <<'PY'
import struct, sys
pcm = open(sys.argv[1], "rb").read()
info = b"INFOISFT\x06\x00\x00\x00lcmd\x00\x00"
chunks = (b"fmt " + struct.pack("<IHHIIHH", 16, 1, 2, 44100, 176400, 4, 16)
          + b"LIST" + struct.pack("<I", len(info)) + info
          + b"data" + struct.pack("<I", len(pcm)) + pcm)
open(sys.argv[2], "wb").write(b"RIFF" + struct.pack("<I", 4 + len(chunks)) + b"WAVE" + chunks)
PY
    cue wave.cue <<'CUE'
FILE "wave.wav" WAVE
  TRACK 01 AUDIO
    INDEX 01 00:00:00
CUE
    store wave.wav
    store wave.cue
}

all="mode1_2048 mode1_2352 mode2_2352 mixed split motorola wave"
for name in ${@:-$all}; do
    "fixture_$name"
done
