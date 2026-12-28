#!/usr/bin/env bash
# Install lcmd for the current user (or into any prefix) and remove it again.
#
# Usage: install.sh [--prefix DIR] [--uninstall]
#   default prefix: ~/.local (as root: /usr/local)
#
# Run it from the unpacked binary tarball (next to bin/ and share/), or from a
# source checkout after `cargo build --release --locked` (the binary is taken
# from target/release/lcmd, data from data/). The desktop entry's Exec line is
# rewritten to the installed binary, so the launcher works even when
# PREFIX/bin is not in the session's PATH. The optional D-Bus activation file
# for org.freedesktop.FileManager1 is not installed (see docs/guide/installing.md).
#
# The elevation helper of administrator mode goes to PREFIX/libexec/lcmd-helper
# (lcmd looks there, next to bin/). The polkit policy that names it, with the
# authentication dialog's text, is installed only for --prefix /usr: polkit
# reads the actions of the system's own prefix. Elsewhere, pkexec still asks
# for the password with its generic message.
set -euo pipefail

app_id=io.github.mrgryzon.lcmd
prefix=${HOME}/.local
[ "$(id -u)" -eq 0 ] && prefix=/usr/local
uninstall=0
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) prefix=${2:?--prefix needs a directory}; shift 2 ;;
        --uninstall) uninstall=1; shift ;;
        -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "usage: $0 [--prefix DIR] [--uninstall]" >&2; exit 2 ;;
    esac
done
prefix=${prefix%/}

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if [ -x "$here/bin/lcmd" ]; then
    # Unpacked tarball.
    binary=$here/bin/lcmd
    helper=$here/libexec/lcmd-helper
    data=$here/share
    policy=$data/polkit-1/actions/$app_id.policy
    desktop=$data/applications/$app_id.desktop
    metainfo=$data/metainfo/$app_id.metainfo.xml
    icon=$data/icons/hicolor/scalable/apps/$app_id.svg
    symbolic=$data/icons/hicolor/symbolic/apps/$app_id-symbolic.svg
    licenses=$data/licenses/lcmd
    docs=$data/doc/lcmd
else
    repo=$(cd "$here/../.." && pwd)
    binary=$repo/target/release/lcmd
    helper=$repo/target/release/lcmd-helper
    policy=$repo/data/$app_id.policy
    desktop=$repo/data/$app_id.desktop
    metainfo=$repo/data/$app_id.metainfo.xml
    icon=$repo/data/icons/hicolor/scalable/apps/$app_id.svg
    symbolic=$repo/data/icons/hicolor/symbolic/apps/$app_id-symbolic.svg
    licenses=$repo
    docs=$repo
fi

bin_dst=$prefix/bin/lcmd
helper_dst=$prefix/libexec/lcmd-helper
policy_dst=$prefix/share/polkit-1/actions/$app_id.policy
desktop_dst=$prefix/share/applications/$app_id.desktop
metainfo_dst=$prefix/share/metainfo/$app_id.metainfo.xml
icon_dst=$prefix/share/icons/hicolor/scalable/apps/$app_id.svg
symbolic_dst=$prefix/share/icons/hicolor/symbolic/apps/$app_id-symbolic.svg
lic_dst=$prefix/share/licenses/lcmd
doc_dst=$prefix/share/doc/lcmd
locale_dst=$prefix/share/locale

refresh_caches() {
    command -v update-desktop-database >/dev/null 2>&1 \
        && update-desktop-database "$prefix/share/applications" >/dev/null 2>&1 || true
    command -v gtk4-update-icon-cache >/dev/null 2>&1 \
        && gtk4-update-icon-cache -q -t "$prefix/share/icons/hicolor" >/dev/null 2>&1 || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 \
        && gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" >/dev/null 2>&1 || true
}

if [ "$uninstall" -eq 1 ]; then
    rm -f "$bin_dst" "$helper_dst" "$policy_dst" "$desktop_dst" "$metainfo_dst" "$icon_dst" "$symbolic_dst"
    rm -rf "$lic_dst" "$doc_dst"
    rm -f "$locale_dst"/*/LC_MESSAGES/lcmd.mo
    refresh_caches
    echo "removed lcmd from $prefix"
    exit 0
fi

[ -x "$binary" ] || { echo "error: $binary not found (build with: cargo build --release --locked)" >&2; exit 1; }
install -Dm755 "$binary" "$bin_dst"
if [ -x "$helper" ]; then
    install -Dm755 "$helper" "$helper_dst"
    if [ "$prefix" = /usr ]; then
        install -Dm644 "$policy" "$policy_dst"
    fi
fi
if [ -x "$here/bin/lcmd" ]; then
    # Unpacked tarball: the files are translated already.
    mkdir -p "$(dirname "$desktop_dst")"
    sed "s|^Exec=lcmd |Exec=$bin_dst |" "$desktop" > "$desktop_dst.tmp"
    install -Dm644 "$desktop_dst.tmp" "$desktop_dst"
    rm -f "$desktop_dst.tmp"
    install -Dm644 "$metainfo" "$metainfo_dst"
else
    "$here/install-appdata.sh" "$prefix/share" --exec "$bin_dst"
fi
install -Dm644 "$icon" "$icon_dst"
install -Dm644 "$symbolic" "$symbolic_dst"
install -Dm644 "$licenses/LICENSE" "$lic_dst/LICENSE"
install -Dm644 "$licenses/THIRD_PARTY_LICENSES.txt" "$lic_dst/THIRD_PARTY_LICENSES.txt"
install -Dm644 "$docs/README.md" "$doc_dst/README.md"
install -Dm644 "$docs/CHANGELOG.md" "$doc_dst/CHANGELOG.md"
if [ -d "$here/share/locale" ] && [ -x "$here/bin/lcmd" ]; then
    # Unpacked tarball: the catalogs are compiled already.
    for mo in "$here"/share/locale/*/LC_MESSAGES/lcmd.mo; do
        [ -e "$mo" ] || continue
        install -Dm644 "$mo" "$locale_dst/${mo#"$here"/share/locale/}"
    done
elif [ ! -x "$here/bin/lcmd" ]; then
    "$here/install-locale.sh" "$locale_dst"
fi
refresh_caches
echo "installed lcmd in $prefix (binary: $bin_dst)"
