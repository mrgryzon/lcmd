#!/usr/bin/env bash
# Runs INSIDE the AppImage builder container (its apt lists include deb-src).
# Downloads the Debian source packages of everything the AppImage bundles, as
# listed by bundled-notices.sh, so that a release can publish the
# corresponding source the LGPL and GPL require next to the AppImage.
#
# Usage: download-sources.sh BUNDLED_PACKAGES.txt OUTPUT_DIR
set -euo pipefail

list=${1:?usage: download-sources.sh BUNDLED_PACKAGES.txt OUTPUT_DIR}
output=${2:?usage: download-sources.sh BUNDLED_PACKAGES.txt OUTPUT_DIR}
mkdir -p "$output"
cd "$output"
grep -v '^#' "$list" | awk 'NF >= 4 { print $3 "=" $4 }' | sort -u | while IFS= read -r source; do
    echo ">> $source"
    apt-get source --download-only --quiet "$source"
done
cp "$list" "$output/BUNDLED_PACKAGES.txt"
