#!/bin/sh
# Makes the multipart RAR fixtures of tests/multipart.rs with the non-free
# `rar` (RAR 7; not in the test container: run it where rar is installed,
# e.g. a test VM, and copy the files back next to this script):
#
#   vol5.part1.rar … vol5.part3.rar   RAR 5 volumes, `name.partN.rar` naming
#
# The set holds readme.txt ("hello world\n") and docs/guide.txt (150
# numbered lines), stored (-m0) in volumes of 1 KiB, so each volume is about
# 1 KiB. RAR 7 no longer writes RAR 4 archives and ignores -vn (the older
# `.r00` naming) for RAR 5, so the RAR 4 sets, also the one with the older
# naming, come from gen_fixtures.py. Self-extracting RAR archives and volume sets are made by the tests
# themselves (a small program stub followed by rar5.rar, rar4.rar or the
# first volume of a set, named `name.part1.exe` or `name.exe`), since a real
# `rar a -sfx` module is a few hundred KiB.
set -eu
out=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/src/docs"
printf 'hello world\n' > "$work/src/readme.txt"
i=1
while [ $i -le 150 ]; do
    printf 'guide line %03d\n' $i
    i=$((i + 1))
done > "$work/src/docs/guide.txt"
touch -d '2024-03-14 12:30:20' "$work/src/readme.txt" "$work/src/docs/guide.txt" "$work/src/docs"
cd "$work/src"
rm -f "$out"/vol5.part*.rar
rar a -idq -m0 -ma5 -v1k -tsm- -tsc- -tsa- "$out/vol5.rar" readme.txt docs
ls -l "$out"/vol5.part*.rar
