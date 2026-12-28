#!/usr/bin/env bash
# Scrolling and listing performance of lcmd with a big folder, measured in the
# test container under Xvfb with a private D-Bus session and an isolated
# configuration (never on your desktop). See docs/PERFORMANCE.md.
#
# Usage: tools/scroll-perf.sh [--count N] [--view full|brief] [--renderer cairo|gl|ngl]
#                             [--seconds S] [--phases LIST] [--alloc] [--debug]
#
#   --count N       entries of the fixture folder (default 100000; made with
#                   `cargo xtask fixtures-flat`, kept in $LCMD_PERF_FIXTURES or
#                   /tmp/lcmd-perf-fixtures)
#   --view MODE     panel view: full (default) or brief
#   --renderer R    GSK_RENDERER inside the container (default cairo; the
#                   container has no GPU, so gl/ngl run on llvmpipe)
#   --seconds S     length of each scrolling phase (default 5)
#   --phases LIST   comma-separated subset of
#                   sort,filter,mark,scroll-wheel,scroll-keys,scroll-page
#                   (the default), plus search and search-cancel (search the
#                   fixture folder for every name while scrolling the results)
#                   and sync and sync-cancel (compare the left and the right
#                   folder in the Synchronize window while scrolling; the right
#                   folder of this script is empty, so every item differs), and
#                   delta (files added, changed and removed in the listing, as
#                   the folder watcher reports them) and delete-all (every file
#                   of a throwaway copy of the folder deleted while it is shown),
#                   and for the memory: visits (the folder left and entered again,
#                   LCMD_PERF_VISITS=0,10,50,200 times) and copy-undo-delete (a
#                   throwaway copy of the folder copied, undone and deleted)
#                   and rounds (copy, pack, unpack, browse an archive, search,
#                   view, Quick View, a tab, again and again; use it alone:
#                   LCMD_PERF_VISITS=0,1,5,10,20,40 rounds, and
#                   LCMD_PERF_ACTIVITIES for only some of these)
#   --alloc         build with the alloc-profile feature and report Rust heap
#                   allocations per frame (slower; also writes dhat-heap.json
#                   of the scrolling phases to the output directory)
#   --debug         use the debug build instead of release
#   --config DIR    start with a copy of this configuration folder (to measure
#                   with a skin: its skins/ folder and a desktop.toml)
#   --binary PATH   measure this lcmd binary instead of building one (to
#                   compare with an older build; it needs the scroll-perf
#                   scenario, and --alloc needs one built with alloc-profile)
#
# LCMD_PERF_CPUS (as for docker --cpuset-cpus) pins the run to processors.
# LCMD_PERF_LANG is the locale of the run (default C.UTF-8): names are sorted
# by the rules of its language.
#
# Output goes to stdout ("perf: ..." lines) and to $LCMD_PERF_OUT (default
# /tmp/lcmd-perf-out) as run.log.
set -euo pipefail

die() { echo "error: $*" >&2; exit 2; }

count=100000 view=full renderer=cairo seconds=5 phases= alloc=0 profile=release binary= config=
while [ $# -gt 0 ]; do
    case "$1" in
        --count) shift; count=${1:?} ;;
        --view) shift; view=${1:?} ;;
        --renderer) shift; renderer=${1:?} ;;
        --seconds) shift; seconds=${1:?} ;;
        --phases) shift; phases=${1:?} ;;
        --alloc) alloc=1 ;;
        --debug) profile=debug ;;
        --binary) shift; binary=${1:?} ;;
        --config) shift; config=${1:?} ;;
        -h|--help) sed -n '2,46p' "$0"; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
image=${LCMD_TEST_IMAGE:-lcmd-test:local}
[ "$(id -u)" != 0 ] || die "run as a normal user, not root"
[ ! -e /.dockerenv ] && [ ! -e /run/.containerenv ] && ! command -v docker >/dev/null &&
    die "docker is required"

target=${CARGO_TARGET_DIR:-$repo/target}
if [ -z "$binary" ]; then
    flags=(--locked -p lcmd-app)
    [ "$profile" = release ] && flags+=(--release)
    [ "$alloc" = 1 ] && flags+=(--features alloc-profile)
    (cd "$repo" && cargo build "${flags[@]}")
    binary=$target/$profile/lcmd
fi
binary=$(readlink -f "$binary")
(cd "$repo" && cargo run -q -p xtask --locked -- fixtures-flat \
    "${LCMD_PERF_FIXTURES:-/tmp/lcmd-perf-fixtures}/flat-$count" "$count")

out=${LCMD_PERF_OUT:-/tmp/lcmd-perf-out}
fixtures=${LCMD_PERF_FIXTURES:-/tmp/lcmd-perf-fixtures}
mkdir -p "$out" "$fixtures/empty"
rm -f "$out/dhat-heap.json"

home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
chmod 700 "$home"
[ -z "$config" ] || cp -a "$config" "$home/perf-config"
left=$fixtures/flat-$count
right=/fixtures/empty
case ",$phases," in
    *,delete-all,* | *,copy-undo-delete,*)
        # These phases delete the files: a copy, not the kept fixture.
        cp -a "$left" "$home/delete-me"
        left=/home/tester/delete-me
        mkdir "$home/right"
        right=/home/tester/right
        ;;
    *,rounds,*)
        mkdir -p "$home/work" "$home/right"
        cp -a "$left" "$home/work/large"
        python3 -I - "$home/work" <<'PY'
import os, sys, zipfile
work = sys.argv[1]
with zipfile.ZipFile(f"{work}/sample.zip", "w") as archive:
    for i in range(300):
        name = f"tree/d{i % 20}/f{i}.bin"
        os.makedirs(os.path.dirname(f"{work}/{name}"), exist_ok=True)
        with open(f"{work}/{name}", "wb") as file:
            file.write(os.urandom(200_000))
        archive.write(f"{work}/{name}", name)
with open(f"{work}/text.txt", "w") as file:
    for i in range(300_000):
        file.write(f"line {i} of the long text file, with some words\n")
with open(f"{work}/binary.bin", "wb") as file:
    for _ in range(200):
        file.write(os.urandom(1 << 20))
PY
        left=/home/tester/work
        right=/home/tester/right
        ;;
esac
run=(env -u WAYLAND_DISPLAY HOME=/home/tester XDG_RUNTIME_DIR=/home/tester LANG="${LCMD_PERF_LANG:-C.UTF-8}"
    GDK_BACKEND=x11 GTK_A11Y=none NO_AT_BRIDGE=1 GSK_RENDERER="$renderer"
    LCMD_PERF_VIEW="$view" LCMD_PERF_SECONDS="$seconds" LCMD_PERF_PHASES="${phases:-sort,filter,mark,scroll-wheel,scroll-keys,scroll-page}"
    LCMD_PERF_DHAT_FILE=/out/dhat-heap.json LCMD_PERF_VISITS="${LCMD_PERF_VISITS:-0,10,50,200}"
    LCMD_PERF_VISIT="${LCMD_PERF_VISIT:-}" LCMD_PERF_ACTIVITIES="${LCMD_PERF_ACTIVITIES:-}"
    xvfb-run -a -s "-screen 0 1920x1080x24" dbus-run-session --
    "$binary" --self-test --scenario scroll-perf --config-dir /home/tester/perf-config
    --left "$left" --right "$right")
printf '%s\n' "root:x:0:0:root:/root:/bin/sh" \
    "tester:x:$(id -u):$(id -g)::/home/tester:/bin/bash" > "$home/passwd"
mounts=(-v "$(dirname "$repo"):$(dirname "$repo"):ro" -v "$fixtures:$fixtures:ro"
    -v "$fixtures/empty:/fixtures/empty:ro" -v "$out:/out" -v "$home/passwd:/etc/passwd:ro" -v "$home:/home/tester")
case "$(dirname "$binary")" in "$(dirname "$repo")"/*) ;; *) mounts+=(-v "$(dirname "$binary"):$(dirname "$binary"):ro") ;; esac
docker run --rm ${LCMD_PERF_CPUS:+--cpuset-cpus "$LCMD_PERF_CPUS"} \
    --user "$(id -u):$(id -g)" -w /out "${mounts[@]}" "$image" \
    "${run[@]}" 2> >(grep -v -E 'portal|dbus-daemon|fuse|MESA|^$' >&2) | tee "$out/run.log"
