#!/usr/bin/env bash
# Unpacks every package in a folder and searches the files inside for a home
# folder that shows it was built on a developer's computer. Fails if there is
# one, or if a file cannot be unpacked.
#
# Usage: packaging/search-packages.sh FOLDER [PATTERN...]
#   PATTERN  more regular expressions (grep -E, case ignored) to search for
#
# Needs 7z, for a .deb ar (binutils), and for a .flatpak flatpak and ostree.
set -euo pipefail

folder=$(realpath "${1:?usage: search-packages.sh FOLDER [PATTERN...]}")
shift
patterns=(-e '/home/[a-z]*gryzon' -e '\\Users\\[a-z]*gryzon')
for pattern in "$@"; do
    patterns+=(-e "$pattern")
done

tmp=$(mktemp -d)
trap 'chmod -R u+rwX "$tmp"; rm -rf "$tmp"' EXIT

unpack() { # file folder
    case "$1" in
        *.tar | *.tar.gz) tar -xf "$1" -C "$2" ;;
        *.deb)
            (cd "$2" && ar x "$1" && for part in *.tar.*; do tar -xf "$part" && rm "$part"; done)
            ;;
        *.AppImage)
            cp "$1" "$tmp/image"
            chmod +x "$tmp/image"
            (cd "$2" && "$tmp/image" --appimage-extract > /dev/null)
            ;;
        *.flatpak)
            ostree init --repo="$tmp/repo" --mode=bare-user-only
            flatpak build-import-bundle --no-update-summary "$tmp/repo" "$1" > /dev/null
            ostree checkout --repo="$tmp/repo" --user-mode \
                "$(ostree refs --repo="$tmp/repo" | head -n 1)" "$2/app"
            ;;
        *.msi)
            7z x -y -o"$2" "$1" > /dev/null
            # The files are in cabinets inside.
            local cabinet
            while IFS= read -r -d '' cabinet; do
                7z x -y -o"$cabinet.files" "$cabinet" > /dev/null
            done < <(find "$2" -iname '*.cab' -print0)
            ;;
        *.zip) 7z x -y -o"$2" "$1" > /dev/null ;;
        *.md | *SHA256SUMS) cp "$1" "$2" ;;
        *) echo "error: no idea how to unpack $1" >&2; return 1 ;;
    esac
}

status=0
count=0
while IFS= read -r -d '' file; do
    name=$(basename "$file")
    count=$((count + 1))
    rm -rf "$tmp/files" "$tmp/repo" "$tmp/image"
    mkdir "$tmp/files"
    unpack "$file" "$tmp/files"
    chmod -R u+rwX "$tmp/files"
    number=$(find "$tmp/files" -type f | wc -l)
    [ "$number" -gt 0 ] || { echo "error: nothing came out of $name" >&2; exit 1; }
    # Only names and numbers: the text around a match is what must not be shown.
    result=0
    (cd "$tmp/files" && LC_ALL=C grep -raicE "${patterns[@]}" . > "$tmp/counts") || result=$?
    [ "$result" -le 1 ] || { echo "error: the search in $name failed" >&2; exit 1; }
    found=$(sed '/:0$/d' "$tmp/counts")
    if [ -n "$found" ]; then
        echo "error: $name has matching lines in these files:" >&2
        head -n 20 <<< "$found" >&2
        status=1
    else
        echo "ok: $name ($number files)"
    fi
done < <(find "$folder" -type f -print0 | sort -z)
[ "$count" -gt 0 ] || { echo "error: no packages in $folder" >&2; exit 1; }
exit "$status"
