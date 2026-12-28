#!/usr/bin/env bash
# Checks a built AppImage: the bundled gdk-pixbuf loaders (SVG above all) must
# be listed in the loader cache and find all their libraries inside the image,
# or the toolbar icons are drawn as broken-image placeholders, and so must the
# bundled GIO modules (GVfs, volume monitor, TLS, dconf); then runs the
# AppImage headless (Xvfb, private D-Bus session, throwaway config) and fails
# on a crash or on logged "Failed to load icon" / "Unrecognized image file
# format" (GTK only logs these in some builds, hence the checks above). A WebP,
# an AVIF, a JPEG XL and an SVG picture are decoded by the program inside, and
# no HEVC decoder (libde265, x265, or libheif, which loads them) may be bundled.
# A crash made on purpose must name lcmd's functions in its backtrace.
# Finally runs a copy of it with a `lcmd-data` folder beside it (portable mode):
# the data must land there and nothing of lcmd in the user's folders.
#
# Usage: packaging/appimage/smoke-test.sh path/to/lcmd.AppImage
# Needs xvfb-run and dbus-run-session; runs in the builder container.
set -euo pipefail

appimage=${1:?usage: smoke-test.sh APPIMAGE}
[ -x "$appimage" ] || { echo "error: $appimage is not executable" >&2; exit 1; }
appimage=$(readlink -f "$appimage")

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/home" "$tmp/config"
export HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/home/.config" XDG_STATE_HOME="$tmp/home/.state" \
    XDG_CACHE_HOME="$tmp/home/.cache" XDG_DATA_HOME="$tmp/home/.local/share" \
    APPIMAGE_EXTRACT_AND_RUN=1 GTK_A11Y=none

status=0
# The loaders: cache entry for SVG, and every loader's libraries resolvable from
# the image's own lib directory (the builder has the usual host libraries, so a
# "not found" here is a library the AppImage forgot to bundle).
(cd "$tmp" && "$appimage" --appimage-extract > /dev/null)
root=$tmp/squashfs-root
loaders=$root/usr/lib/gdk-pixbuf-2.0/2.10.0
grep -q '"image/svg+xml"' "$loaders/loaders.cache" || {
    echo "error: the gdk-pixbuf loader cache of the AppImage has no SVG entry" >&2
    status=1
}
for loader in "$loaders"/loaders/*.so; do
    missing=$(LD_LIBRARY_PATH="$root/usr/lib" ldd "$loader" | grep 'not found' || true)
    if [ -n "$missing" ]; then
        echo "error: $(basename "$loader") misses libraries in the AppImage:" >&2
        echo "$missing" >&2
        status=1
    fi
done
# The GIO modules: a missing or unloadable one only costs a feature silently
# (GVfs locations, drives that are not mounted, TLS, the desktop's settings).
modules=$root/usr/lib/gio/modules
for name in libgvfsdbus.so libgioremote-volume-monitor.so libgiognutls.so libdconfsettings.so; do
    if [ ! -f "$modules/$name" ]; then
        echo "error: the GIO module $name is not in the AppImage" >&2
        status=1
        continue
    fi
    missing=$(LD_LIBRARY_PATH="$root/usr/lib" ldd "$modules/$name" | grep 'not found' || true)
    if [ -n "$missing" ]; then
        echo "error: $name misses libraries in the AppImage:" >&2
        echo "$missing" >&2
        status=1
    fi
done
# AppImage managers read the version from the desktop file; "Unknown" without.
want=${LCMD_APPIMAGE_VERSION:-${LCMD_VERSION:-}}
got=$(sed -n 's/^X-AppImage-Version=//p' "$root/io.github.mrgryzon.lcmd.desktop" | head -n 1)
if [ -z "$got" ] || [ "$got" != "$want" ]; then
    echo "error: the desktop file of the AppImage has X-AppImage-Version='$got', expected '${want:-<unset>}'" >&2
    status=1
fi
[ -f "$loaders/loaders/libpixbufloader_svg.so" ] || {
    echo "error: the SVG pixbuf loader is not in the AppImage" >&2
    status=1
}

run() { # name args...: run the AppImage, keep its output in $tmp/<name>.log
    local name=$1
    shift
    if ! xvfb-run -a -s "-screen 0 1280x800x24" dbus-run-session -- \
        "$appimage" --config-dir "$tmp/config" "$@" \
        > "$tmp/$name.log" 2>&1; then
        echo "error: the AppImage failed in '$name':" >&2
        cat "$tmp/$name.log" >&2
        status=1
    fi
    if grep -E 'Failed to load icon|Unrecognized image file format|Could not load .*icon' "$tmp/$name.log" >&2; then
        echo "error: the AppImage logged icon-loading failures in '$name' (is the SVG pixbuf loader bundled?)" >&2
        status=1
    fi
}
run self-test --self-test --left "$tmp" --right "$tmp"
# The pictures: decoded by lcmd itself (AVIF through the bundled libdav1d) and by
# the bundled librsvg.
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
mkdir "$tmp/pictures"
for name in lossy.webp 8bit-420.avif lossy.jxl; do
    cp "$repo/crates/lcmd-formats/tests/fixtures/image/$name" "$tmp/pictures/"
done
cp "$repo/data/icons/hicolor/scalable/apps/io.github.mrgryzon.lcmd.svg" "$tmp/pictures/icon.svg"
run pictures --self-test --scenario pictures --left "$tmp/pictures" --right "$tmp/pictures"
if [ "$(grep -c ' × ' "$tmp/pictures.log")" != 4 ]; then
    echo "error: the AppImage did not decode the four test pictures" >&2
    cat "$tmp/pictures.log" >&2
    status=1
fi
[ -n "$(find "$root/usr/lib" -name 'libdav1d.so*')" ] || {
    echo "error: libdav1d (AVIF) is not in the AppImage" >&2
    status=1
}
hevc=$(find "$root/usr/lib" \( -iname '*de265*' -o -iname '*x265*' -o -iname '*heif*' \))
if [ -n "$hevc" ]; then
    echo "error: the AppImage bundles an HEVC decoder or HEIC loader:" >&2
    echo "$hevc" >&2
    status=1
fi
# The program keeps its function names, for the backtrace in a crash report:
# writing to a full output panics, and the backtrace must name them.
XDG_STATE_HOME="$tmp/panic-state" "$appimage" --version > /dev/full 2> "$tmp/panic.log" || true
grep -q 'lcmd::main' "$tmp/panic.log" || {
    echo "error: the backtrace of a crash in the AppImage names no function of lcmd:" >&2
    cat "$tmp/panic.log" >&2
    status=1
}
run screenshot --screenshot "$tmp/screenshot.png" --left "$tmp" --right "$tmp"
[ -s "$tmp/screenshot.png" ] || { echo "error: the AppImage wrote no screenshot" >&2; status=1; }

# Portable mode: no --config-dir, a marker folder beside the AppImage file, and
# fresh HOME/XDG folders that must stay free of lcmd's files. (APPIMAGE is set
# by the runtime; with extract-and-run it names the file as well.)
mkdir -p "$tmp/stick/lcmd-data" "$tmp/phome"
cp "$appimage" "$tmp/stick/lcmd.AppImage"
if ! HOME="$tmp/phome" XDG_CONFIG_HOME="$tmp/phome/.config" XDG_STATE_HOME="$tmp/phome/.state" \
    XDG_CACHE_HOME="$tmp/phome/.cache" XDG_DATA_HOME="$tmp/phome/.local/share" \
    xvfb-run -a -s "-screen 0 1280x800x24" dbus-run-session -- \
    "$tmp/stick/lcmd.AppImage" --self-test --left "$tmp" --right "$tmp" \
    > "$tmp/portable.log" 2>&1; then
    echo "error: the AppImage failed in portable mode:" >&2
    cat "$tmp/portable.log" >&2
    status=1
fi
[ -f "$tmp/stick/lcmd-data/settings.toml" ] || {
    echo "error: portable mode wrote no settings.toml into lcmd-data beside the AppImage" >&2
    ls -la "$tmp/stick/lcmd-data" >&2
    status=1
}
leaked=$(find "$tmp/phome" \( -iname '*lcmd*' -o -name thumbnails \) 2>/dev/null || true)
if [ -n "$leaked" ]; then
    echo "error: portable mode left files of lcmd in the user's folders:" >&2
    echo "$leaked" >&2
    status=1
fi
[ "$status" = 0 ] && echo ">> AppImage smoke test passed"
exit "$status"
