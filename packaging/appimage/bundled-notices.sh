#!/usr/bin/env bash
# Runs INSIDE the AppImage builder container, after linuxdeploy (see
# build-in-container.sh). For every file the AppDir took from Debian
# packages (libraries, GTK modules, typelibs, schemas, the Adwaita icons), it
# finds the owning package and:
#   - copies the package's copyright file to usr/share/doc/<package>/copyright
#     (linuxdeploy does this only for the libraries it deploys itself);
#   - lists the package in usr/share/licenses/<app id>/BUNDLED_PACKAGES.txt
#     with its version and source package, which download-sources.sh uses to
#     fetch the corresponding source and the About dialog shows.
#
# Usage: bundled-notices.sh APPDIR
set -euo pipefail

appdir=${1:?usage: bundled-notices.sh APPDIR}
app_id=io.github.mrgryzon.lcmd
licenses="$appdir/usr/share/licenses/$app_id"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# dpkg records library paths under /lib or /usr/lib (multiarch or not), so
# libraries are looked up by a pattern; everything else by its exact path.
(
    cd "$appdir/usr"
    find . \( -type f -o -type l \) -print | sed 's|^\./||' | sort
) | while IFS= read -r rel; do
    case "$rel" in
        bin/lcmd | share/applications/* | share/metainfo/* | share/icons/hicolor/* | \
            share/licenses/* | share/doc/*) ;;
        lib/*) printf '*/%s\n' "${rel#lib/}" >> "$work/patterns" ;;
        *) printf '/usr/%s\n' "$rel" >> "$work/patterns" ;;
    esac
done

# `dpkg -S` prints "pkg[:arch][, pkg…]: path" for every match and complains
# about the files no package owns (caches and other generated files).
xargs -d '\n' dpkg -S < "$work/patterns" 2> "$work/unowned" > "$work/owned" || true
grep -v '^diversion ' "$work/owned" | cut -d: -f1 | tr ',' '\n' \
    | sed 's/^ *//; s/ *$//' | sed 's/:.*//' | sort -u > "$work/packages"
[ -s "$work/packages" ] || { echo "error: no bundled package found" >&2; exit 1; }
if [ -s "$work/unowned" ]; then
    echo ">> Files that no Debian package owns (generated in the AppDir):"
    sed 's/^/   /' "$work/unowned"
fi

mkdir -p "$licenses"
{
    echo "# The Debian 13 packages this AppImage contains files from:"
    echo "# binary package, version, source package, source version."
    while IFS= read -r package; do
        dpkg-query -W -f='${binary:Package} ${Version} ${source:Package} ${source:Version}\n' \
            "$package" | sed 's/:[a-z0-9]* / /'
        copyright=/usr/share/doc/$package/copyright
        if [ ! -e "$copyright" ]; then
            echo "error: $package has no $copyright" >&2
            exit 1
        fi
        install -D -m 0644 "$copyright" "$appdir/usr/share/doc/$package/copyright"
    done < "$work/packages"
} > "$licenses/BUNDLED_PACKAGES.txt"
echo ">> $(wc -l < "$work/packages") bundled Debian packages listed in BUNDLED_PACKAGES.txt"
