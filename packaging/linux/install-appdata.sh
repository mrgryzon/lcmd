#!/usr/bin/env bash
# Install the desktop entry and the AppStream metainfo, with their translations
# from po/<lang>.po merged in, into SHARE/applications and SHARE/metainfo.
#
# Usage: packaging/linux/install-appdata.sh SHARE [--exec PROGRAM]
#   SHARE          the share directory of the package tree (created as needed)
#   --exec PROGRAM replace the command of the desktop entry by "PROGRAM %U"
#
# Used by every package script, so all packages ship the same translated files
# (the files in data/ are English only). The merge is `cargo xtask i18n
# merge-data` (pure Rust, no gettext tools needed). Set LCMD_XTASK to a built
# xtask binary to use it instead of `cargo run` (package builders without
# network access build it with the other binaries).
set -euo pipefail

usage() { echo "usage: $0 SHARE [--exec PROGRAM]" >&2; exit 2; }
[ $# -eq 1 ] || { [ $# -eq 3 ] && [ "$2" = --exec ]; } || usage
share=$1
program=${3:-}
app_id=io.github.mrgryzon.lcmd
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$repo"
if [ -n "${LCMD_XTASK:-}" ]; then
    "$LCMD_XTASK" i18n merge-data "$tmp"
else
    cargo run --quiet --locked --package xtask -- i18n merge-data "$tmp"
fi

desktop=$tmp/$app_id.desktop
if [ -n "$program" ]; then
    sed "s|^Exec=.*|Exec=$program %U|" "$desktop" > "$desktop.exec"
    mv "$desktop.exec" "$desktop"
fi
install -Dm644 "$desktop" "$share/applications/$app_id.desktop"
install -Dm644 "$tmp/$app_id.metainfo.xml" "$share/metainfo/$app_id.metainfo.xml"
