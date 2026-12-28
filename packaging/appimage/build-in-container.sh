#!/usr/bin/env bash
set -euo pipefail

# Runs INSIDE the builder container (see Dockerfile). On the host, run
# packaging/appimage/build-appimage.sh instead; it starts this script in the
# container with the repository mounted read-only at /src.
if [ "${LCMD_APPIMAGE_IN_CONTAINER:-}" != 1 ] || [ ! -d /src ]; then
    echo "error: this script runs inside the AppImage builder container." >&2
    echo "Run packaging/appimage/build-appimage.sh on the host instead." >&2
    exit 1
fi

mode=${1:-appimage}
cd /src
export TMPDIR=/appimage-tmp
if [ "$mode" = plugins ]; then
    # A cargo project of its own with a lock file of its own; its crates are fetched
    # (and checked against the lock file) here. Nothing of the desktop libraries is used.
    # Without the time of the build in the Windows programs, so that the archive of
    # the same sources is the same.
    CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS=-Clink-arg=-Wl,--no-insert-timestamp \
    CARGO_TARGET_I686_PC_WINDOWS_GNU_RUSTFLAGS=-Clink-arg=-Wl,--no-insert-timestamp \
    CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --bin lcmd-totalcmd \
        --manifest-path plugins/totalcmd/Cargo.toml \
        --target x86_64-unknown-linux-gnu \
        --target x86_64-pc-windows-gnu --target i686-pc-windows-gnu
    mkdir -p /output/totalcmd
    install -m 0755 /cargo-target/x86_64-unknown-linux-gnu/release/lcmd-totalcmd \
        /output/totalcmd/lcmd-totalcmd
    install -m 0755 /cargo-target/x86_64-pc-windows-gnu/release/lcmd-totalcmd.exe \
        /output/totalcmd/lcmd-totalcmd.exe
    install -m 0755 /cargo-target/i686-pc-windows-gnu/release/lcmd-totalcmd.exe \
        /output/totalcmd/lcmd-totalcmd32.exe
    # The C runtime in the two Windows programs asks for its notice to come along.
    install -m 0644 /usr/share/doc/mingw-w64-common/copyright \
        /output/totalcmd/MINGW_W64_COPYRIGHT.txt
    exit 0
fi
cargo build --offline --locked --release --package lcmd-app --bin lcmd --package lcmd-helper --bin lcmd-helper --package xtask --bin xtask \
    --config 'source.crates-io.replace-with="vendored-sources"' \
    --config 'source.vendored-sources.directory="vendor"'
# The translated desktop entry and metainfo come from `xtask i18n merge-data`.
export LCMD_XTASK=/cargo-target/release/xtask

if [ "$mode" = tarball ]; then
    # The binary tarball shares the builder (Debian 13: the glibc/GTK
    # baseline) with the AppImage; the staging script is the same one the
    # host build uses.
    [ -n "${LCMD_VERSION:-}" ] || { echo "error: LCMD_VERSION is not set" >&2; exit 1; }
    exec packaging/linux/stage-tarball.sh /cargo-target/release/lcmd /output \
        "lcmd-$LCMD_VERSION-x86_64-linux"
fi
if [ "$mode" = deb ]; then
    # The Debian package is built from the same binary; dpkg-shlibdeps and
    # lintian are in the builder image.
    [ -n "${LCMD_VERSION:-}" ] || { echo "error: LCMD_VERSION is not set" >&2; exit 1; }
    exec packaging/linux/stage-deb.sh /cargo-target/release/lcmd /output "$LCMD_VERSION"
fi
[ "$mode" = appimage ] || { echo "error: unknown mode '$mode'" >&2; exit 1; }

appdir=/work/AppDir
rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/applications" \
    "$appdir/usr/share/metainfo" "$appdir/usr/share/icons/hicolor/scalable/apps" \
    "$appdir/usr/share/licenses/io.github.mrgryzon.lcmd" "$appdir/apprun-hooks"
install -m 0755 /cargo-target/release/lcmd "$appdir/usr/bin/lcmd"
packaging/linux/install-appdata.sh "$appdir/usr/share" --exec AppRun
install -m 0644 data/icons/hicolor/scalable/apps/io.github.mrgryzon.lcmd.svg \
    "$appdir/usr/share/icons/hicolor/scalable/apps/io.github.mrgryzon.lcmd.svg"
cp -a /usr/share/icons/Adwaita "$appdir/usr/share/icons/Adwaita"
# GTK ignores an icon theme directory without an index.theme: without this
# copy the bundled hicolor directory (with lcmd's own icon) is never searched
# when a host icon theme such as Breeze is in use.
install -m 0644 /usr/share/icons/hicolor/index.theme \
    "$appdir/usr/share/icons/hicolor/index.theme"
rsvg-convert -w 256 -h 256 \
    -o "$appdir/io.github.mrgryzon.lcmd.png" \
    data/icons/hicolor/scalable/apps/io.github.mrgryzon.lcmd.svg
install -m 0644 LICENSE THIRD_PARTY_LICENSES.txt \
    "$appdir/usr/share/licenses/io.github.mrgryzon.lcmd/"
# AppRun must be a regular file, not a symlink to usr/bin/lcmd: it sets up the
# bundled GTK environment before exec-ing the binary.
packaging/linux/install-locale.sh "$appdir/usr/share/locale"
install -m 0755 packaging/appimage/AppRun "$appdir/AppRun"

export DEPLOY_GTK_VERSION=4
export APPIMAGE_EXTRACT_AND_RUN=1
/usr/local/bin/linuxdeploy-x86_64.AppImage \
    --appdir "$appdir" \
    --executable "$appdir/usr/bin/lcmd" \
    --desktop-file "$appdir/usr/share/applications/io.github.mrgryzon.lcmd.desktop" \
    --icon-file "$appdir/io.github.mrgryzon.lcmd.png" \
    --library /usr/lib/x86_64-linux-gnu/libfribidi.so.0 \
    --library /usr/lib/x86_64-linux-gnu/libharfbuzz.so.0 \
    --library /usr/lib/x86_64-linux-gnu/libfontconfig.so.1 \
    --library /usr/lib/x86_64-linux-gnu/libfreetype.so.6 \
    --library /usr/lib/x86_64-linux-gnu/libexpat.so.1 \
    --library /usr/lib/x86_64-linux-gnu/gio/modules/libgvfsdbus.so \
    --library /usr/lib/x86_64-linux-gnu/gio/modules/libgioremote-volume-monitor.so \
    --library /usr/lib/x86_64-linux-gnu/gio/modules/libgiognutls.so \
    --library /usr/lib/x86_64-linux-gnu/gio/modules/libdconfsettings.so \
    --plugin gtk

# linuxdeploy strips everything it deploys, and lcmd would lose the function
# names that the backtrace in a crash report needs (NO_STRIP would keep those of
# the bundled libraries too). Put the binary of the build back, with the library
# path linuxdeploy gave it.
rpath=$(patchelf --print-rpath "$appdir/usr/bin/lcmd")
[ -n "$rpath" ] || { echo "error: linuxdeploy set no library path for lcmd" >&2; exit 1; }
install -m 0755 /cargo-target/release/lcmd "$appdir/usr/bin/lcmd"
patchelf --set-rpath "$rpath" "$appdir/usr/bin/lcmd"

# GIO loads its modules from the directory compiled into libgio, which would
# be the host's: modules built for the host's (newer) GLib fail to load into
# the bundled one ("undefined symbol"), and GVfs, i.e. SFTP/SMB/trash:// and
# the mounted-volume places, would be missing. Debian's GVfs client module and
# glib-networking's TLS module are bundled instead and AppRun points GIO at
# them (GIO_MODULE_DIR); the GVfs daemons are the host's.
#
# GVfs has a second client module, libgioremote-volume-monitor.so: the only
# source of drives and volumes that are not mounted. Without it GIO falls back
# to the mount table, and a plugged-in USB stick shows in Places only after
# another program has mounted it.
#
# The dconf GSettings backend is bundled for the same reason: without it GLib
# falls back to the memory backend and GTK never sees the desktop's settings
# (icon theme, window button layout, fonts), e.g. KDE Plasma's
# kde-gtk-config writes them to dconf; the AppImage then showed a header bar
# with only a close button and a generic icon theme. It only reads the host's
# dconf database (no daemon is needed to read).
mkdir -p "$appdir/usr/lib/gio/modules"
for module in libgvfsdbus.so libgioremote-volume-monitor.so libgiognutls.so libdconfsettings.so; do
    mv "$appdir/usr/lib/$module" "$appdir/usr/lib/gio/modules/$module"
done

# The bundled libgio starts desktop applications through the helper
# `gio-launch-desktop`, found at the path compiled into it (Debian's
# /usr/lib/x86_64-linux-gnu/glib-2.0/...), else by name in PATH. Neither exists
# on most other distributions, and opening any file with its default
# application then failed with 'Failed to execute child process
# "gio-launch-desktop" (No such file or directory)'. Bundle the helper and let
# AppRun point GLib at it (GIO_LAUNCH_DESKTOP). The build fails without it.
helper=/usr/lib/x86_64-linux-gnu/glib-2.0/gio-launch-desktop
[ -x "$helper" ] || {
    echo "error: $helper not found; the AppImage could not open files" >&2
    exit 1
}
install -Dm755 "$helper" "$appdir/usr/libexec/lcmd/gio-launch-desktop"
# AppRun (which linuxdeploy has renamed to AppRun.wrapped by now) must point
# GLib at the very path the helper was installed to.
grep -qF 'GIO_LAUNCH_DESKTOP="$APPDIR/usr/libexec/lcmd/gio-launch-desktop"' packaging/appimage/AppRun || {
    echo "error: AppRun does not export GIO_LAUNCH_DESKTOP for the bundled helper" >&2
    exit 1
}

# linuxdeploy-plugin-gtk's hook hard-codes GDK_BACKEND=x11, which forces a
# Wayland session through XWayland (xwayland-satellite on niri), where GTK4
# popovers/menus misbehave. Let GDK pick Wayland first and fall back to X11, and
# keep any GDK_BACKEND the user already exported.
hook="$appdir/apprun-hooks/linuxdeploy-plugin-gtk.sh"
grep -q '^export GDK_BACKEND=x11' "$hook" || {
    echo "error: GDK_BACKEND line not found in $hook" >&2
    exit 1
}
sed -i 's|^export GDK_BACKEND=x11.*|export GDK_BACKEND="${GDK_BACKEND:-wayland,x11}"|' "$hook"

# The hook also exports GTK_THEME=Adwaita:light|dark. With GTK_THEME set,
# libadwaita refuses to use its own stylesheet and GTK falls back to the plain
# GTK4 Adwaita theme (grey header bar, saturated selection, square corners).
# Only export a theme when the user asked for one explicitly.
grep -q '^APPIMAGE_GTK_THEME="\${APPIMAGE_GTK_THEME:-"Adwaita:' "$hook" &&
    grep -q '^export GTK_THEME="\$APPIMAGE_GTK_THEME"' "$hook" || {
    echo "error: GTK_THEME lines not found in $hook" >&2
    exit 1
}
sed -i \
    -e 's|^APPIMAGE_GTK_THEME=.*|APPIMAGE_GTK_THEME="${APPIMAGE_GTK_THEME:-}"|' \
    -e 's|^export GTK_THEME=.*|if [ -n "$APPIMAGE_GTK_THEME" ]; then export GTK_THEME="$APPIMAGE_GTK_THEME"; fi|' \
    "$hook"

# The icons (Adwaita's symbolic SVGs) are decoded by gdk-pixbuf's SVG loader,
# which AppRun points at the cache below. Debian names that loader
# libpixbufloader_svg.so (underscore) while the others use a dash, so a glob on
# libpixbufloader-*.so silently misses it. Fail the build when the cache has
# no SVG entry or names a loader that was not bundled.
cache="$appdir/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"
[ -f "$cache" ] || { echo "error: $cache is missing" >&2; exit 1; }
grep -q '"image/svg+xml"' "$cache" || {
    echo "error: the gdk-pixbuf loader cache has no SVG entry; the AppImage would show no icons" >&2
    exit 1
}
grep -E '^"[^"]+\.so"$' "$cache" | tr -d '"' | while read -r loader; do
    [ -f "$appdir/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders/$loader" ] || {
        echo "error: the loader cache names $loader, which is not bundled" >&2
        exit 1
    }
done

# Record the host environment before the bundled-library variables are
# exported, so that programs started from lcmd get it back.
{
    head -n 1 "$hook"
    cat packaging/appimage/save-host-env.sh
    tail -n +2 "$hook"
} > "$hook.new"
mv "$hook.new" "$hook"
chmod 0755 "$hook"

# Copyright files and a package list for everything taken from Debian, and,
# for a release, the corresponding source packages.
bash packaging/appimage/bundled-notices.sh "$appdir"
if [ "${LCMD_APPIMAGE_SOURCES:-}" = 1 ]; then
    rm -rf /work/sources
    bash packaging/appimage/download-sources.sh \
        "$appdir/usr/share/licenses/io.github.mrgryzon.lcmd/BUNDLED_PACKAGES.txt" /work/sources
    tar -C /work -cf /output/lcmd-x86_64.AppImage-sources.tar sources
fi

# AppImage managers (AppImageLauncher, Gear Lever, Shelly, ...) read the
# version from X-AppImage-Version in the desktop file; without it they show
# "Unknown". appimagetool's $VERSION only names the output file, so it is
# not exported (the file name stays lcmd-x86_64.AppImage).
version=${LCMD_VERSION:-}
if [ -z "$version" ]; then
    version=$(awk '/^\[workspace\.package\]/ {ws=1; next} /^\[/ {ws=0}
        ws && /^version[[:space:]]*=/ {gsub(/^[^"]*"|".*$/, ""); print; exit}' Cargo.toml)
fi
[ -n "$version" ] || { echo "error: cannot determine the version for X-AppImage-Version" >&2; exit 1; }
# The top-level entry may be a symlink to the one under usr/share/applications
# (linuxdeploy): edit each distinct real file once.
for entry in "$appdir/io.github.mrgryzon.lcmd.desktop" \
    "$appdir/usr/share/applications/io.github.mrgryzon.lcmd.desktop"; do
    [ -e "$entry" ] || continue
    real=$(readlink -f "$entry")
    grep -q '^X-AppImage-Version=' "$real" || echo "X-AppImage-Version=$version" >> "$real"
done
grep -q "^X-AppImage-Version=$version\$" "$appdir/io.github.mrgryzon.lcmd.desktop" || {
    echo "error: the top-level desktop file has no X-AppImage-Version" >&2
    exit 1
}
desktop-file-validate "$appdir/io.github.mrgryzon.lcmd.desktop"

/usr/local/bin/appimagetool-x86_64.AppImage \
    "$appdir" /output/lcmd-x86_64.AppImage
chmod 0755 /output/lcmd-x86_64.AppImage

# Run the finished AppImage headless and fail on icon-loading warnings.
LCMD_APPIMAGE_VERSION=$version bash packaging/appimage/smoke-test.sh /output/lcmd-x86_64.AppImage
