#!/bin/sh
# Regenerates the UDF bridge disc fixtures of this folder with genisoimage
# (`-udf` writes a UDF file system next to the ISO 9660 one over the same
# data; `-hide` leaves a file or folder out of the ISO 9660 tree only, so the
# two trees can differ as on Windows installation discs). 7-Zip (`7z`, from the
# 7zip package) checks what was written: the stub's UDF tree must hold the
# hidden files.
#
# Usage: generate.sh [FIXTURE...]   (default: all of them)
#
# Each fixture is a function `fixture_<name>` that writes its image to $work and
# stores it compressed: `<file>.zst` (zstd -19). Describe each in README.md.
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
            echo "generate.sh: $tool is missing (sudo apt-get install -y genisoimage 7zip zstd)" >&2
            exit 1
        }
    done
}

store() {
    zstd -19 -q -f -o "$here/$1.zst" "$work/$1"
    echo "wrote $1.zst ($(wc -c <"$here/$1.zst") bytes)"
}

# The tree both fixtures hold, as on a Windows installation disc: README.TXT,
# sources/install.wim (the numbers 1 to 3000, one per line), boot/bcd and
# efi/boot/bootx64.efi.
make_tree() {
    tree=$work/tree
    rm -rf "$tree"
    mkdir -p "$tree/sources" "$tree/boot" "$tree/efi/boot"
    printf 'This disc contains a "UDF" file system.\n' >"$tree/README.TXT"
    seq 1 3000 >"$tree/sources/install.wim"
    printf 'boot configuration\n' >"$tree/boot/bcd"
    printf 'efi loader\n' >"$tree/efi/boot/bootx64.efi"
    find "$tree" -exec touch -t "$stamp" {} +
}

# A UDF bridge whose ISO 9660 tree is a stub (README.TXT only, as on Windows
# installation discs); the UDF tree holds everything.
fixture_udf_bridge_stub() {
    need genisoimage 7z zstd
    make_tree
    genisoimage -quiet -udf -V "LCMD STUB" -hide sources -hide boot -hide efi \
        -o "$work/udf-bridge-stub.iso" "$tree"
    7z l -tudf -ba "$work/udf-bridge-stub.iso" | grep -q 'sources/install.wim'
    if 7z l -tiso -ba "$work/udf-bridge-stub.iso" | grep -qi 'install.wim'; then
        echo "generate.sh: the ISO 9660 tree of the stub holds install.wim" >&2
        exit 1
    fi
    store udf-bridge-stub.iso
}

# A normal UDF bridge: the same tree in ISO 9660 (Rock Ridge, Joliet) and UDF.
fixture_udf_bridge() {
    need genisoimage 7z zstd
    make_tree
    genisoimage -quiet -udf -R -J -V "LCMD BRIDGE" -o "$work/udf-bridge.iso" "$tree"
    7z l -tudf -ba "$work/udf-bridge.iso" | grep -q 'sources/install.wim'
    7z l -tiso -ba "$work/udf-bridge.iso" | grep -q 'install.wim'
    store udf-bridge.iso
}

all="udf_bridge_stub udf_bridge"
for name in ${@:-$all}; do
    "fixture_$name"
done
