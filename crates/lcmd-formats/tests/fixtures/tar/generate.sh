#!/bin/sh
# Regenerates the TAR fixtures of this folder with GNU tar, one archive per
# header format (`--format=v7`, `ustar`, `gnu`, `pax`) of the same small tree:
# readme.txt ("hello from tar\n"), folder/ and folder/inner.txt ("inner\n");
# the gnu and pax archives also hold a file whose name is longer than 100
# bytes (a `././@LongLink` header, a PAX `path` record). Every entry is owned
# by 0:0 and modified 2024-01-02 03:04:06 UTC. Each is stored as
# `<format>.tar.zst` (zstd -19), read by `tests/tar_detection.rs`.
#
# Usage: generate.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export TZ=UTC LC_ALL=C

for tool in tar zstd; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "generate.sh: $tool is missing" >&2
        exit 1
    }
done

tree=$work/tree
mkdir -p "$tree/folder"
printf 'hello from tar\n' >"$tree/readme.txt"
printf 'inner\n' >"$tree/folder/inner.txt"
long=a-file-with-a-name-longer-than-one-hundred-bytes-a-file-with-a-name-longer-than-one-hundred-bytes-a-file-with-a-name-longer-than-one-hundred-bytes-.txt
printf 'long\n' >"$tree/$long"

common="--sort=name --mtime=2024-01-02T03:04:06Z --owner=0 --group=0 --numeric-owner --mode=u=rwX,go=rX"
# shellcheck disable=SC2086 # $common is a list of options
tar --format=v7 $common -cf "$work/v7.tar" -C "$tree" readme.txt folder
# shellcheck disable=SC2086
tar --format=ustar $common -cf "$work/ustar.tar" -C "$tree" readme.txt folder
# shellcheck disable=SC2086
tar --format=gnu $common -cf "$work/gnu.tar" -C "$tree" readme.txt folder "$long"
# shellcheck disable=SC2086
tar --format=pax $common \
    --pax-option=delete=atime,delete=ctime,exthdr.name=%d/PaxHeaders/%f \
    -cf "$work/pax.tar" -C "$tree" readme.txt folder "$long"

for format in v7 ustar gnu pax; do
    zstd -19 -q -f -o "$here/$format.tar.zst" "$work/$format.tar"
    echo "wrote $format.tar.zst ($(wc -c <"$here/$format.tar.zst") bytes)"
done
