#!/usr/bin/env bash
# Regenerates the screenshots in docs/screenshots from a demo directory tree.
#
# Usage: docs/screenshots/generate.sh LCMD_BINARY OUTPUT_DIR [NAME...]
#
# Without names every screenshot is made; with names (for example
# "main-light viewer") only those. The images of the user documentation
# (docs/FEATURES.md and docs/guide/) and of the README all come from here.
#
# Run it inside a headless X session with an isolated home, for example:
#   xvfb-run -a -s "-screen 0 1920x1080x24" dbus-run-session -- \
#     docs/screenshots/generate.sh target/debug/lcmd docs/screenshots
# The script points HOME and the XDG directories at a fresh temporary
# directory, so it never reads or changes the real configuration. The paths
# show up in the screenshots: set LCMD_DEMO_HOME to an empty directory such as
# /home/user (in a container) to use it as the demo home instead. Where
# /home/user cannot be created, a private mount namespace gives the script one
# (the demo then runs as "root" of that namespace, never as the real root):
#   unshare -rm sh -c 'mount -t tmpfs tmpfs /home && mkdir /home/user &&
#     LCMD_DEMO_HOME=/home/user xvfb-run -a ... docs/screenshots/generate.sh ...'
# The demo files need python3 (the photos and the archive); the picture of the
# skins needs ImageMagick (`magick` or `convert`), which, with `optipng` when
# found, also makes the PNG files small. The free space below the panels is made up (see
# LCMD_DOC_DISK below). The Places picture lists the drives of the computer the
# script runs on: run it in a container without folders of the host mounted to
# get none.
set -euo pipefail

binary=$(realpath "$1")
out=$(realpath "$2")
shift 2
wanted=" $* "
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
repo=$(cd "$(dirname "$0")/../.." && pwd)
magick=$(command -v magick || command -v convert || true)

export HOME="${LCMD_DEMO_HOME:-$root/home/user}"
# Only the data folder is in the demo home (hidden, so no panel shows it): the
# Plugins page of Preferences shows its path.
export XDG_CONFIG_HOME="$root/xdg/config" XDG_DATA_HOME="$HOME/.local/share"
export XDG_CACHE_HOME="$root/xdg/cache" XDG_STATE_HOME="$root/xdg/state"
# The prompt of the shell in the terminal screenshot.
export PS1='$ '
unset PROMPT_COMMAND
export GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo NO_AT_BRIDGE=1
export LCMD_SCREENSHOT_FILE=project-plan.pdf
export LCMD_DOC_VIEW_FILE="$HOME/Documents/Notes/release-notes.md"
export LCMD_DOC_SEARCH_ROOT="$HOME/Documents"
export LCMD_DOC_ARCHIVE="$HOME/Downloads/website.zip"
# Free and total space of the demo disk, in GiB.
export LCMD_DOC_DISK=312:500
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME"

docs="$HOME/Documents"
backup="$HOME/Backup"

# file PATH SIZE DATE: a sparse file of SIZE bytes, modified at DATE.
file() {
    mkdir -p "$(dirname "$1")"
    truncate -s "$2" "$1"
    touch -d "$3" "$1"
}
dir() {
    mkdir -p "$1"
    touch -d "$2" "$1"
}

file "$docs/project-plan.pdf" 2457600 "2026-11-28 14:12"
file "$docs/budget-2026.ods" 48213 "2026-12-02 09:41"
file "$docs/meeting-notes.md" 6120 "2026-12-05 16:03"
file "$docs/presentation.odp" 5242880 "2026-11-19 11:27"
file "$docs/contacts.csv" 18342 "2026-10-30 08:55"
file "$docs/report-q3.docx" 734003 "2026-10-07 17:20"
file "$docs/scan-0012.png" 1887436 "2026-09-22 10:14"
file "$docs/archive-2025.tar.gz" 157286400 "2026-01-03 19:48"
mkdir -p "$docs"
printf 'Demo documents for the lcmd screenshots.\n' > "$docs/README.txt"
touch -d "2026-08-16 12:00" "$docs/README.txt"

# More files for the search, synchronize and multi-rename screenshots.
file "$docs/Invoices/invoice-2026-09.pdf" 184320 "2026-09-30 15:10"
file "$docs/Invoices/invoice-2026-10.pdf" 192512 "2026-10-31 15:42"
file "$docs/Invoices/invoice-2026-11.pdf" 188416 "2026-12-01 10:30"
file "$docs/Reports/report-q1.pdf" 912384 "2026-04-03 09:12"
file "$docs/Reports/report-q2.pdf" 1048576 "2026-07-04 11:48"
file "$docs/Reports/report-q3.pdf" 1228800 "2026-10-07 17:20"
file "$docs/Templates/letter.odt" 22528 "2026-06-21 13:05"
file "$docs/Templates/offer.pdf" 96256 "2026-03-11 10:02"
mkdir -p "$docs/Notes"
cat > "$docs/Notes/release-notes.md" <<'NOTES'
# Release notes: Project Atlas 2.4

Released on 5 December 2026.

## Highlights

- The dashboard loads three times faster on large accounts.
- Invoices can be exported as PDF, CSV or OpenDocument spreadsheets.
- Reports remember their filters between sessions.
- New dark theme that follows the system setting.

## Fixes

- Fixed a crash when a report contained more than 10 000 rows.
- Fixed the wrong total on invoices with mixed tax rates.
- Fixed the contacts import for files with a byte order mark.

## Upgrading

1. Back up the `Documents` folder.
2. Install the new version over the old one.
3. Start the application; it migrates your data on the first run.

If something goes wrong, restore the backup and write to the support
address in the `README.txt` file.

## Known issues

- Printing from the presentation view ignores the page margins.
- Very long file names are shortened in the export dialog.
NOTES
touch -d "2026-12-05 16:03" "$docs/Notes/release-notes.md"
# photo PATH SKY_TOP SKY_BOTTOM SUN: a landscape with a sun and two ridges.
photo() {
    python3 - "$1" "$2" "$3" "$4" <<'PY'
import math
import struct
import sys
import zlib

path, top, bottom, sun = sys.argv[1:5]
width, height = 1280, 960
seed = sum(path.encode())


def rgb(text):
    return [int(text[i:i + 2], 16) for i in (0, 2, 4)]


top, bottom, sun = rgb(top), rgb(bottom), rgb(sun)
far = bytes(c * 3 // 5 for c in bottom)
near = bytes(c // 3 for c in bottom)


def ridge(base, size, shift):
    return [
        base
        + size * math.sin(x / 173 + shift)
        + size * 0.5 * math.sin(x / 67 + 2 * shift)
        + size * 0.12 * math.sin(x / 19 + 3 * shift)
        for x in range(width)
    ]


back = ridge(620, 80, seed % 7)
front = ridge(770, 60, seed % 11 + 2)
rows = []
for y in range(height):
    t = y / height
    colour = bytes(round(top[i] + (bottom[i] - top[i]) * t) for i in range(3))
    row = bytearray(colour * width)
    if abs(y - 260) < 90:
        half = int(math.sqrt(90 * 90 - (y - 260) ** 2))
        row[(940 - half) * 3:(940 + half) * 3] = bytes(sun) * (2 * half)
    for x in range(width):
        if y > front[x]:
            row[x * 3:x * 3 + 3] = near
        elif y > back[x]:
            row[x * 3:x * 3 + 3] = far
    rows.append(b"\0" + bytes(row))


def chunk(kind, data):
    body = kind + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))


png = b"\x89PNG\r\n\x1a\n"
png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
png += chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
png += chunk(b"IEND", b"")
open(path, "wb").write(png)
PY
}
mkdir -p "$docs/Photos"
photo "$docs/Photos/IMG_4201.png" 1d3557 a8dadc f1faee
photo "$docs/Photos/IMG_4202.png" 355070 e56b6f ffd166
photo "$docs/Photos/IMG_4203.png" 0b3d91 74c69d fff3b0
photo "$docs/Photos/IMG_4204.png" 6d597a b56576 ffcdb2
photo "$docs/Photos/IMG_4205.png" 264653 2a9d8f e9c46a
photo "$docs/Photos/IMG_4206.png" 03045e 90e0ef caf0f8
photo "$docs/Photos/IMG_4207.png" 5f0f40 fb8b24 ffe8d6
photo "$docs/Photos/IMG_4208.png" 233d4d fe7f2d fcca46
for n in 1 2 3 4 5 6 7 8; do touch -d "2026-11-1$n 18:4$n" "$docs/Photos/IMG_420$n.png"; done
printf 'Not a photo: a note about the trip.\n' > "$docs/Photos/trip-notes.txt"
touch -d "2026-11-12 19:00" "$docs/Photos/trip-notes.txt"

dir "$docs/Invoices" "2026-12-01 10:30"
dir "$docs/Notes" "2026-12-05 16:03"
dir "$docs/Photos" "2026-11-12 18:45"
dir "$docs/Reports" "2026-10-07 17:20"
dir "$docs/Templates" "2026-06-21 13:05"

file "$backup/documents-2026-11.tar.zst" 912261120 "2026-11-30 23:00"
file "$backup/documents-2026-10.tar.zst" 887095296 "2026-10-31 23:00"
file "$backup/photos-2026.tar.zst" 3221225472 "2026-11-15 23:00"
file "$backup/backup.log" 30720 "2026-11-30 23:04"
dir "$backup/Projects" "2026-11-20 12:00"
dir "$backup/Mail" "2026-11-30 23:02"
dir "$docs" "2026-12-05 16:03"
dir "$backup" "2026-11-30 23:04"

# A mirror of the documents with a few differences, for the synchronize shot.
mirror="$HOME/Archive/Documents"
mkdir -p "$HOME/Archive"
cp -a "$docs" "$mirror"
rm "$mirror/scan-0012.png" "$mirror/Invoices/invoice-2026-11.pdf"
touch -d "2026-11-20 08:00" "$mirror/budget-2026.ods"
touch -d "2026-12-05 16:30" "$mirror/meeting-notes.md"
touch -d "2026-12-01 09:15" "$mirror/Reports/report-q3.pdf"
file "$mirror/old-draft.odt" 31744 "2026-05-14 12:20"
file "$mirror/Notes/archive-notes.md" 2048 "2026-09-02 10:00"

# An archive to look into.
mkdir -p "$HOME/Downloads"
python3 - "$HOME/Downloads/website.zip" <<'PY'
import sys
import zipfile

files = [
    ("css/", 0, (2026, 11, 3, 9, 12)),
    ("images/", 0, (2026, 11, 18, 14, 5)),
    ("js/", 0, (2026, 10, 2, 16, 40)),
    ("about.html", 3810, (2026, 11, 20, 10, 2)),
    ("contact.html", 2144, (2026, 9, 14, 8, 31)),
    ("favicon.ico", 4286, (2026, 3, 7, 12, 0)),
    ("index.html", 6522, (2026, 11, 21, 17, 48)),
    ("products.html", 12904, (2026, 11, 19, 11, 15)),
    ("robots.txt", 68, (2026, 3, 7, 12, 0)),
    ("sitemap.xml", 940, (2026, 11, 21, 17, 50)),
    ("css/style.css", 8120, (2026, 11, 3, 9, 12)),
    ("images/logo.svg", 2210, (2026, 3, 7, 12, 0)),
    ("js/menu.js", 1530, (2026, 10, 2, 16, 40)),
]
with zipfile.ZipFile(sys.argv[1], "w") as archive:
    for name, size, date in files:
        info = zipfile.ZipInfo(name, date + (0,))
        folder = name.endswith("/")
        info.external_attr = (0o40755 << 16 | 0x10) if folder else 0o100644 << 16
        info.compress_type = zipfile.ZIP_STORED if folder else zipfile.ZIP_DEFLATED
        archive.writestr(info, (b"<p>lcmd demo</p>\n" * size)[:size])
PY
touch -d "2026-11-21 18:00" "$HOME/Downloads/website.zip"

# An e-mail message to open like a folder, with made-up people.
python3 - "$HOME/Downloads/Trip to the Alps.eml" "$docs/Photos/IMG_4203.png" <<'PY'
import sys
from email.message import EmailMessage

message = EmailMessage()
message["From"] = "Ann Smith <ann@example.org>"
message["To"] = "Bob Brown <bob@example.com>"
message["Subject"] = "Trip to the Alps"
message["Date"] = "Sat, 21 Nov 2026 18:05:00 +0000"
message.set_content("Hi Bob,\n\nhere are the plan and a picture from last year.\n\nAnn\n")
message.add_alternative("<p>Hi Bob,</p><p>here are the plan and a picture from last year.</p><p>Ann</p>", subtype="html")
with open(sys.argv[2], "rb") as picture:
    message.add_attachment(picture.read(), maintype="image", subtype="png", filename="summit.png")
message.add_attachment(b"%PDF-1.4\n" + b" " * 48213, maintype="application", subtype="pdf", filename="itinerary.pdf")
message.add_attachment("Boots\nRain jacket\nMap\n", filename="packing-list.txt")
with open(sys.argv[1], "wb") as out:
    out.write(message.as_bytes())
PY
touch -d "2026-11-21 18:05" "$HOME/Downloads/Trip to the Alps.eml"

# The example plugins, each in a folder named by its id, for the Plugins page.
mkdir -p "$XDG_DATA_HOME/lcmd/plugins"
for example in "$repo"/plugins/examples/*-python; do
    id=$(sed -n 's/^id = "\(.*\)"$/\1/p' "$example/plugin.toml" | head -1)
    cp -r "$example" "$XDG_DATA_HOME/lcmd/plugins/$id"
done

made=()
# shot_as NAME SCENARIO CONFIG [ARGS...]: the screenshot NAME.png of a scenario
# with CONFIG (TOML text, may be empty) as the configuration, and ARGS for the
# binary (by default the demo documents on the left, the backups on the right).
shot_as() {
    local name=$1 scenario=$2 config=$3
    shift 3
    case "$wanted" in
    "  " | *" $name "*) ;;
    *) return 0 ;;
    esac
    rm -rf "$XDG_CONFIG_HOME/lcmd" "$XDG_STATE_HOME/lcmd"
    if [ -n "$config" ]; then
        mkdir -p "$XDG_CONFIG_HOME/lcmd"
        printf '%s\n' "$config" > "$XDG_CONFIG_HOME/lcmd/lcmd.toml"
    fi
    if [ $# -eq 0 ]; then
        set -- --left "$docs" --right "$backup"
    fi
    "$binary" --scenario "$scenario" --screenshot "$out/$name.png" "$@"
    made+=("$out/$name.png")
    echo "wrote $out/$name.png"
}
shot() { shot_as "$1" "$1" ""; }

# Saved servers for the Places menu; their names are made up.
servers='[[network.locations]]
id = "00000000000000000000000000000001"
name = "Web server"
uri = "sftp://web.example.org/"

[[network.locations]]
id = "00000000000000000000000000000002"
name = "Photo archive"
uri = "s3://photos/"'
shot_as places places "$servers"
shot copy-dialog
shot jobs-popover
# The conflict dialog needs the file to exist on the target side.
file "$backup/project-plan.pdf" 2310144 "2026-11-02 08:15"
shot conflict-dialog
rm "$backup/project-plan.pdf"

# A small colourful icon theme for the icon theme screenshots (it only needs
# the names of a few common file types; icons it lacks come from the system).
demo_icon() {
    local context=$1 name=$2 colour=$3
    mkdir -p "$XDG_DATA_HOME/icons/Demo/scalable/$context"
    printf '<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect x="8" y="6" width="48" height="52" rx="8" fill="#%s"/><rect x="18" y="18" width="28" height="6" rx="3" fill="#ffffff" fill-opacity=".8"/><rect x="18" y="30" width="28" height="6" rx="3" fill="#ffffff" fill-opacity=".8"/></svg>\n' \
        "$colour" > "$XDG_DATA_HOME/icons/Demo/scalable/$context/$name.svg"
}
mkdir -p "$XDG_DATA_HOME/icons/Demo"
printf '[Icon Theme]\nName=Demo colors\nDirectories=scalable/mimetypes,scalable/places\n\n[scalable/mimetypes]\nSize=64\nType=Scalable\nMinSize=16\nMaxSize=512\nContext=MimeTypes\n\n[scalable/places]\nSize=64\nType=Scalable\nMinSize=16\nMaxSize=512\nContext=Places\n' \
    > "$XDG_DATA_HOME/icons/Demo/index.theme"
demo_icon places folder e5a50a
for name in text-x-generic text-plain text-markdown text-x-markdown; do demo_icon mimetypes "$name" 3584e4; done
for name in application-pdf x-office-document application-vnd.oasis.opendocument.text; do demo_icon mimetypes "$name" e01b24; done
for name in image-x-generic image-png image-jpeg; do demo_icon mimetypes "$name" 9141ac; done
for name in package-x-generic application-zip application-x-compressed-tar; do demo_icon mimetypes "$name" 865e3c; done
for name in audio-x-generic video-x-generic; do demo_icon mimetypes "$name" 33a35a; done

# The pictures of the user documentation.
dark='[appearance]
theme = "dark"'
polish='[interface]
language = "pl"'
photos=(--left "$docs" --right "$docs/Photos")
shot_as main-light main "" "${photos[@]}"
shot_as main-dark main "$dark" "${photos[@]}"
# gettext needs a real message locale to honour the language of the config.
LC_ALL=en_US.UTF-8 shot_as main-pl main "$polish" "${photos[@]}"
shot_as view-brief brief ""
shot_as view-miller miller ""
shot_as view-thumbnails thumbnails "" --left "$docs/Photos" --right "$docs"
# Custom columns in the Full view.
columns='[[custom_columns]]
id = "type"
title = "Type"
template = "{ext.to_upper()}"

[[custom_columns]]
id = "month"
title = "Month"
template = "{format(modified, \"%B %Y\")}"

[[custom_columns]]
id = "mode"
title = "Permissions"
template = "{mode_string(entry[\"unix.mode\"])}"

[[view_modes]]
id = "full"
name = "Full"
kind = "columns"
columns = [
  { id = "name" },
  { id = "custom:type", width = 70 },
  { id = "custom:month", width = 150 },
  { id = "custom:mode", width = 110 },
]'
shot_as custom-columns full "$columns"
shot_as archive archive ""
LCMD_DOC_ARCHIVE="$HOME/Downloads/Trip to the Alps.eml" shot_as message archive "" \
    --left "$HOME/Downloads" --right "$backup"
shot_as quick-view quick-view "" --left "$docs/Photos" --right "$docs"
shot_as command-palette palette ""
shot_as search search ""
shot_as multi-rename rename-preview "" --left "$docs/Photos" --right "$backup"
shot_as synchronize sync-results "" --left "$docs" --right "$mirror"
shot_as viewer viewer ""
shot_as markdown markdown ""
LCMD_DOC_VIEW_FILE="$docs/Photos/IMG_4207.png" shot_as full-screen full-screen ""
shot_as preferences settings ""
shot_as preferences-appearance settings-appearance ""
shot_as preferences-appearance-dark settings-appearance "$dark"
shot_as plugins settings-plugins ""
icons='[appearance]
file_icon_theme = "Demo"'
shot_as icon-theme-light main "$icons"
shot_as icon-theme-dark main "$icons
theme = \"dark\""
shot_as terminal terminal ""

# Four built-in skins in one picture.
case "$wanted" in
"  " | *" skins "*)
    requested=$wanted
    wanted="  "
    final=$out
    out=$root/skins
    mkdir -p "$out"
    before=${#made[@]}
    for skin in blossom ledger linen pixels; do
        config="[appearance]
skin = \"$skin\""
        [ "$skin" != linen ] || config="$config
theme = \"dark\""
        shot_as "$skin" main "$config" "${photos[@]}"
    done
    out=$final
    wanted=$requested
    made=("${made[@]:0:before}")
    "$magick" \( "$root/skins/blossom.png" "$root/skins/ledger.png" +append \) \
        \( "$root/skins/linen.png" "$root/skins/pixels.png" +append \) \
        -append -resize 50% "$out/skins.png"
    made+=("$out/skins.png")
    echo "wrote $out/skins.png"
    ;;
esac

# Smaller files: a palette of 255 colours is enough for the pictures without
# photos (the skies of the photos would get stripes).
for picture in "${made[@]}"; do
    case "${picture##*/}" in
    main-* | full-screen.png | quick-view.png | view-thumbnails.png | view-miller.png | skins.png) ;;
    *)
        if [ -n "$magick" ]; then
            "$magick" "$picture" -strip -dither None -colors 255 \
                -define png:compression-level=9 "PNG8:$picture.tmp"
            mv "$picture.tmp" "$picture"
        fi
        ;;
    esac
    if command -v optipng > /dev/null; then
        optipng -quiet -o2 "$picture"
    fi
done
