#!/usr/bin/env bash
# Stage the binary tarball tree and pack it.
#
# Usage: packaging/linux/stage-tarball.sh BINARY OUTPUT_DIR NAME
#   BINARY      the release build of `lcmd` (`lcmd-helper` is expected next to it)
#   OUTPUT_DIR  where NAME.tar.gz is written (created if needed)
#   NAME        e.g. lcmd-0.1.0-x86_64-linux; also the top-level folder
#
# Used by `cargo xtask dist-tarball` (on the host and in the builder
# container), so the release workflow and a local build stage the same files.
set -euo pipefail

[ $# -eq 3 ] || { echo "usage: $0 BINARY OUTPUT_DIR NAME" >&2; exit 2; }
binary=$(realpath "$1")
output=$(mkdir -p "$2" && realpath "$2")
name=$3
app_id=io.github.mrgryzon.lcmd

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"

install -Dm755 "$binary" "$root/bin/lcmd"
# The elevation helper (administrator mode); lcmd finds it in ../libexec.
helper=$(dirname "$binary")/lcmd-helper
install -Dm755 "$helper" "$root/libexec/lcmd-helper"
install -Dm644 "data/$app_id.policy" "$root/share/polkit-1/actions/$app_id.policy"
packaging/linux/install-appdata.sh "$root/share"
install -Dm644 "data/icons/hicolor/scalable/apps/$app_id.svg" \
    "$root/share/icons/hicolor/scalable/apps/$app_id.svg"
install -Dm644 "data/icons/hicolor/symbolic/apps/$app_id-symbolic.svg" \
    "$root/share/icons/hicolor/symbolic/apps/$app_id-symbolic.svg"
install -Dm644 LICENSE "$root/share/licenses/lcmd/LICENSE"
install -Dm644 THIRD_PARTY_LICENSES.txt "$root/share/licenses/lcmd/THIRD_PARTY_LICENSES.txt"
install -Dm644 README.md "$root/share/doc/lcmd/README.md"
install -Dm644 CHANGELOG.md "$root/share/doc/lcmd/CHANGELOG.md"
packaging/linux/install-locale.sh "$root/share/locale"
install -Dm755 packaging/linux/install.sh "$root/install.sh"

tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$output/$name.tar.gz" "$name"
echo "wrote $output/$name.tar.gz"
