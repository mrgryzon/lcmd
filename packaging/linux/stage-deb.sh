#!/usr/bin/env bash
# Build the Debian package.
#
# Usage: packaging/linux/stage-deb.sh BINARY OUTPUT_DIR VERSION
#   BINARY      the release build of `lcmd` (`lcmd-helper` is expected next to it)
#   OUTPUT_DIR  where lcmd_VERSION-1_amd64.deb is written (created)
#   VERSION     the upstream version, e.g. 0.1.0 or 0.2.0-rc1 (a pre-release
#               suffix becomes `~rc1`, so it sorts before the release)
#
# Needs dpkg-dev (dpkg-deb, dpkg-shlibdeps), binutils and gzip; lintian is run
# when installed. Used by `cargo xtask dist-deb` inside the Debian 13
# builder container, so the package depends on that release's GTK 4.18 /
# libadwaita 1.7 / VTE 0.80 / glibc 2.41 at the lowest (the versions
# dpkg-shlibdeps computes), and installs on Debian 13 and later and on
# Ubuntu 25.04 and later. SOURCE_DATE_EPOCH (default: now) dates the
# changelog entry and the file times.
set -euo pipefail

[ $# -eq 3 ] || { echo "usage: $0 BINARY OUTPUT_DIR VERSION" >&2; exit 2; }
binary=$(realpath "$1")
output=$(mkdir -p "$2" && realpath "$2")
upstream=$3
app_id=io.github.mrgryzon.lcmd
# Contact address for the project, chosen by its owner; it feeds the control
# file Maintainer, the changelog trailer and the copyright Upstream-Contact.
maintainer="lcmd contributors <github@pg.gryzon.net>"
homepage=https://github.com/mrgryzon/lcmd

debversion="${upstream/-/\~}-1"
epoch=${SOURCE_DATE_EPOCH:-$(date +%s)}
export SOURCE_DATE_EPOCH=$epoch

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root="$work/pkg"
doc="$root/usr/share/doc/lcmd"

# The programs keep their symbol table, so that the backtrace in a crash report
# names the functions; only debug information goes.
install -Dm755 "$binary" "$root/usr/bin/lcmd"
strip --strip-debug --remove-section=.comment "$root/usr/bin/lcmd"
# Administrator mode: the elevation helper that pkexec starts, and the polkit
# policy that names it (the path in the policy is /usr/libexec/lcmd-helper).
install -Dm755 "$(dirname "$binary")/lcmd-helper" "$root/usr/libexec/lcmd-helper"
strip --strip-debug --remove-section=.comment "$root/usr/libexec/lcmd-helper"
install -Dm644 "data/$app_id.policy" "$root/usr/share/polkit-1/actions/$app_id.policy"
packaging/linux/install-appdata.sh "$root/usr/share"
install -Dm644 "data/icons/hicolor/scalable/apps/$app_id.svg" \
    "$root/usr/share/icons/hicolor/scalable/apps/$app_id.svg"
install -Dm644 "data/icons/hicolor/symbolic/apps/$app_id-symbolic.svg" \
    "$root/usr/share/icons/hicolor/symbolic/apps/$app_id-symbolic.svg"
packaging/linux/install-locale.sh "$root/usr/share/locale"
install -Dm644 packaging/linux/lcmd.lintian-overrides \
    "$root/usr/share/lintian/overrides/lcmd"
install -Dm644 README.md "$doc/README.md"
install -Dm644 THIRD_PARTY_LICENSES.txt "$doc/THIRD_PARTY_LICENSES.txt"
# The upstream changelog (Markdown) is changelog.gz; the Debian one,
# generated here, is changelog.Debian.gz.
gzip -9n -c CHANGELOG.md > "$doc/changelog.gz"
gzip -9n -c packaging/linux/lcmd.1 > "$work/lcmd.1.gz"
install -Dm644 "$work/lcmd.1.gz" "$root/usr/share/man/man1/lcmd.1.gz"
{
    echo "lcmd ($debversion) unstable; urgency=medium"
    echo
    echo "  * Debian package of lcmd $upstream, built from the upstream release."
    echo "    See changelog.gz (the upstream CHANGELOG.md) for the changes."
    echo
    echo " -- $maintainer  $(date -R -u -d "@$epoch")"
} | gzip -9n > "$doc/changelog.Debian.gz"
chmod 0644 "$doc/changelog.Debian.gz"

cat > "$doc/copyright" <<COPYRIGHT
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: lcmd
Upstream-Contact: $maintainer
Source: $homepage
Comment:
 The lcmd binary is statically linked with Rust crates that have their own
 licences (all compatible with GPL-3.0-or-later). Their notices are in
 /usr/share/doc/lcmd/THIRD_PARTY_LICENSES.txt.

Files: *
Copyright: 2026 lcmd contributors
License: GPL-3.0+

License: GPL-3.0+
 This program is free software: you can redistribute it and/or modify
 it under the terms of the GNU General Public License as published by
 the Free Software Foundation, either version 3 of the License, or
 (at your option) any later version.
 .
 This program is distributed in the hope that it will be useful,
 but WITHOUT ANY WARRANTY; without even the implied warranty of
 MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 GNU General Public License for more details.
 .
 On Debian systems, the complete text of the GNU General Public
 License version 3 can be found in "/usr/share/common-licenses/GPL-3".
COPYRIGHT
chmod 0644 "$doc/copyright"

# Depends from the libraries the binary links to (dpkg-shlibdeps wants a
# debian/control to look at, in the current directory).
mkdir -p "$work/shlibs/debian"
cd "$work/shlibs"
printf 'Source: lcmd\n\nPackage: lcmd\nArchitecture: any\n' > debian/control
dpkg-shlibdeps -O -e"$root/usr/bin/lcmd" > shlibs.out 2> shlibs.err || { cat shlibs.err >&2; exit 1; }
grep -v '^$' shlibs.err >&2 || true
depends=$(sed -n 's/^shlibs:Depends=//p' shlibs.out)
[ -n "$depends" ] || { echo "error: dpkg-shlibdeps found no dependencies" >&2; exit 1; }
cd "$repo"

# 7-Zip and unrar are looked up on PATH at run time (RAR and 7z archives);
# gvfs backends give the network places; pkexec (polkit) starts the helper
# of administrator mode. heif-gdk-pixbuf shows HEIC pictures: lcmd has no HEVC
# decoder of its own, and never depends on one.
mkdir -p "$root/DEBIAN"
size=$(du -sk --exclude=DEBIAN "$root" | cut -f1)
cat > "$root/DEBIAN/control" <<CONTROL
Package: lcmd
Version: $debversion
Architecture: amd64
Maintainer: $maintainer
Installed-Size: $size
Depends: $depends, librsvg2-common
Recommends: gvfs-backends, 7zip, pkexec | policykit-1
Suggests: unrar, heif-gdk-pixbuf
Section: utils
Priority: optional
Homepage: $homepage
Description: dual-pane file manager
 lcmd is a dual-pane file manager with a modern GTK interface using
 libadwaita. It provides two independently navigable file panels,
 keyboard-oriented file operations and configurable views.
 .
 Browse local files, compare locations side by side, and copy, move, rename
 or delete files with progress and conflict handling. The application
 supports tabs, bookmarks, search, custom shortcuts, configurable file
 associations, archives as folders, an embedded terminal and network places
 through GVfs.
CONTROL

(cd "$root" && find usr -type f -print0 | sort -z | xargs -0 md5sum > "$work/md5sums")
install -m644 "$work/md5sums" "$root/DEBIAN/md5sums"

# Debian policy: directories 0755, owner root (dpkg-deb --root-owner-group).
find "$root" -type d -exec chmod 0755 {} +
find "$root" -exec touch -h -d "@$epoch" {} +

# `-` in the file name, not the `~` of the package version: GitHub renames a
# release file with a `~` in its name.
deb="$output/lcmd_${upstream}-1_amd64.deb"
dpkg-deb --root-owner-group -Zxz --build "$root" "$deb" > /dev/null
echo "wrote $deb"

if command -v lintian >/dev/null 2>&1; then
    lintian --fail-on error,warning --display-info "$deb"
fi
