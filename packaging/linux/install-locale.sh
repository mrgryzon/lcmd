#!/usr/bin/env bash
# Compile the translations listed in po/LINGUAS into DESTINATION/<lang>/LC_MESSAGES/lcmd.mo.
#
# Usage: packaging/linux/install-locale.sh DESTINATION
#   DESTINATION  the share/locale directory of the package tree (created when
#                there is something to install)
#
# Used by every package script, so all packages get the same catalogs. With no
# language in po/LINGUAS nothing is installed (and msgfmt is not needed).
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 DESTINATION" >&2; exit 2; }
dest=$1
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

while read -r line; do
    line=${line%%#*}
    for lang in $line; do
        command -v msgfmt >/dev/null || { echo "msgfmt (package gettext) is needed to build the translations" >&2; exit 1; }
        install -d "$dest/$lang/LC_MESSAGES"
        msgfmt --check-format -o "$dest/$lang/LC_MESSAGES/lcmd.mo" "$repo/po/$lang.po"
    done
done < "$repo/po/LINGUAS"
