#!/usr/bin/env bash
# Runs lcmd's tests with Xvfb, a private D-Bus session and a throwaway HOME, as
# the invoking user (never root: root bypasses the permission checks some tests
# rely on). Inside a container (such as a dev container) the tests run directly;
# on a host they run in a Docker container, so nothing touches the host display,
# D-Bus session or configuration.
#
# Usage: tools/test-in-container.sh [--minimum] [--ignored] [--cloud | --totalcmd | --totalcmd-wine] [--jobs N] [--filter TEXT] [-- TEST-ARGS...]
#
#   (default)       every test binary of the workspace, normal (non-ignored) tests
#   --ignored       the #[ignore] GUI tests instead, each in its own process (GTK
#                   can only be initialised once per process), with fresh XDG
#                   directories and TMPDIR=/tmp
#   --minimum       build and run everything on the minimum platform instead (Debian
#                   13: GTK 4.18, libadwaita 1.7, VTE 0.80, Rust 1.95); the image comes from
#                   tools/test-container/Dockerfile.minimum, the build cache lives in
#                   the Docker volumes lcmd-min-cargo (shared) and
#                   lcmd-min-target-<hash of the checkout path> (one per checkout or
#                   worktree, so parallel runs never use each other's binaries)
#   --filter TEXT   only tests whose name contains TEXT; repeatable: the tests
#                   of each filter run in the order of the filters (with
#                   --jobs 1, to replay a sequence that fails only after other
#                   tests)
#   --jobs N        run N test processes at a time, each with its own X server,
#                   D-Bus session, HOME and copy of crates/ (on a host also its
#                   own container). The default is half of the processors, one job
#                   per 2 GiB of available memory at most, at most 12; N is never
#                   more than the processors. The normal tests use at most 4 of
#                   them, the processors shared between their test threads, and
#                   run each test of vdisk_corruption (one at a time in a
#                   process) as its own job. With 1, everything runs one after
#                   the other in the order it was listed.
#   -- ARGS         extra arguments for every test binary (default mode)
#
# --cloud runs only the cloud storage integration test (lcmd-cloud, feature
# emulator-tests; tests/emulators.rs) instead of the workspace. It needs the
# LCMD_TEST_S3_* / LCMD_TEST_AZURE_* variables of tools/cloud-emulators.sh, or
# LCMD_TEST_ENV_FILE=PATH: a file of NAME=value lines (no quotes) handed to the
# container (docker --env-file) and nowhere else, for a run against a real S3
# account (LCMD_TEST_S3_REGION set means AWS, virtual-hosted style) or a real
# Azure storage account (LCMD_TEST_AZURE_ACCOUNT, _KEY, _ENDPOINT and _HNS, and
# no LCMD_TEST_AZURE_CONTAINER). The default run passes no cloud variable. The
# file's values are never printed. LCMD_TEST_VERBOSE=1 also prints the log of a
# failed test binary (the panic messages).
#
# --totalcmd runs the tests of plugins/totalcmd, a cargo project of its own (its
# Cargo.toml says why), instead of the workspace.
#
# --totalcmd-wine runs those of its tests that use packer plugins, with plugins built
# for Windows, through Wine, and those about Wine itself. The image is another one
# (tools/test-container/Dockerfile.wine, lcmd-test-wine:local or
# LCMD_TEST_WINE_IMAGE), as Wine and the compiler for Windows are large. Needs
# Docker. The Windows programs are built in it, into totalcmd-wine in the target
# directory (packages in the Docker volume lcmd-wine-cargo).
#
# LCMD_TERMINAL_BACKEND=builtin in the environment runs the terminal tests with the
# built-in terminal emulator instead of VTE.
#
# Parallel jobs start the slowest first, by the times of earlier runs kept in
# test-times.tsv in the target directory. The run fails if a listed test binary
# or GUI test was not run, and ends with the names of what failed.
#
# Test binaries are built first (`cargo test --no-run`), so Rust and the GTK
# development packages are needed. On a host, the image is built from
# tools/test-container/Dockerfile on first use (set LCMD_TEST_IMAGE to use
# another tag, LCMD_TEST_REBUILD=1 to rebuild it).
set -euo pipefail

die() { echo "error: $*" >&2; exit 2; }

ignored=0
minimum=0
cloud=0
totalcmd=0
wine=0
filter=
jobs=
extra=()
while [ $# -gt 0 ]; do
    case "$1" in
        --ignored) ignored=1 ;;
        --minimum) minimum=1 ;;
        --cloud) cloud=1 ;;
        --totalcmd) totalcmd=1 ;;
        --totalcmd-wine) totalcmd=1; wine=1 ;;
        --filter) shift; filter=${filter:+$filter$'\n'}${1:-} ;;
        --jobs) shift; jobs=${1:-}; [[ $jobs =~ ^[1-9][0-9]*$ ]] || die "--jobs needs a number, 1 or more" ;;
        --) shift; extra=("$@"); break ;;
        -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d'; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
image=${LCMD_TEST_IMAGE:-lcmd-test:local}
[ "$(id -u)" != 0 ] || die "run the tests as a normal user, not root"
if [ "$wine" = 1 ]; then
    [ "$minimum" = 0 ] || die "--totalcmd-wine has an image of its own, so --minimum makes no sense"
    [ "$ignored" = 0 ] || die "there are no ignored tests for --totalcmd-wine"
    [ ! -e /.dockerenv ] && [ ! -e /run/.containerenv ] ||
        die "--totalcmd-wine needs docker (not available here); run it on a host with docker"
    image=${LCMD_TEST_WINE_IMAGE:-lcmd-test-wine:local}
fi

if [ "$minimum" = 1 ]; then
    # Run this very script inside the minimum image: it builds and tests there
    # (it is started there without --minimum). Inside another container without
    # Docker the minimum platform cannot be reached: fail instead of silently
    # testing the current image.
    command -v docker >/dev/null || die "--minimum needs docker (not available here); run it on a host with docker, or rely on the weekly run on GitHub (weekly.yml)"
    min_image=${LCMD_TEST_MIN_IMAGE:-lcmd-test-min:local}
    if [ "${LCMD_TEST_REBUILD:-0}" = 1 ] || ! docker image inspect "$min_image" >/dev/null 2>&1; then
        echo ">> Building test image $min_image"
        docker build -t "$min_image" -f "$repo/tools/test-container/Dockerfile.minimum" \
            "$repo/tools/test-container"
    fi
    args=()
    [ "$ignored" = 0 ] || args+=(--ignored)
    [ "$totalcmd" = 0 ] || args+=(--totalcmd)
    [ -z "$filter" ] || args+=(--filter "$filter")
    [ -z "$jobs" ] || args+=(--jobs "$jobs")
    [ ${#extra[@]} -eq 0 ] || args+=(-- "${extra[@]}")
    # The checkout's parent (a worktree's .git file points into the main
    # checkout next to it), read-only; builds go to Docker volumes.
    parent=$(dirname "$repo")
    mounts=(-v "$parent:$parent:ro")
    common=$(git -C "$repo" rev-parse --path-format=absolute --git-common-dir)
    case "$common" in "$parent"/*) ;; *) mounts+=(-v "$common:$common:ro") ;; esac
    # One build volume per checkout: worktrees built in parallel would otherwise
    # overwrite each other's test binaries (same names) in a shared target dir.
    target_volume="lcmd-min-target-$(printf '%s' "$repo" | sha256sum | cut -c1-12)"
    echo ">> Running on the minimum platform in $min_image (build volume $target_volume)"
    # The image has no entry for the invoking user's id, and dbus-daemon refuses
    # to start without one: give the container a passwd file that lists it.
    min_passwd=$(mktemp)
    printf '%s\n' "root:x:0:0:root:/root:/bin/sh" \
        "tester:x:$(id -u):$(id -g)::/home/tester:/bin/bash" > "$min_passwd"
    # ProFTPD (the FTP tests) wants a name for the group as well.
    min_group=$(mktemp)
    printf '%s\n' "root:x:0:" "tester:x:$(id -g):" > "$min_group"
    chmod 644 "$min_passwd" "$min_group"
    docker run --rm --user "$(id -u):$(id -g)" -v "$min_passwd:/etc/passwd:ro" \
        -v "$min_group:/etc/group:ro" \
        -e HOME=/home/tester -e CARGO_HOME=/cargo-home -e CARGO_TARGET_DIR=/cargo-target \
        -e LCMD_TERMINAL_BACKEND -e LCMD_TEST_VERBOSE -e LCMD_CONTRAST_SHOW -e CARGO_BUILD_JOBS \
        -e CARGO_INCREMENTAL -e CARGO_PROFILE_DEV_DEBUG \
        -e GIT_CONFIG_COUNT=1 -e GIT_CONFIG_KEY_0=safe.directory -e GIT_CONFIG_VALUE_0='*' \
        -v lcmd-min-cargo:/cargo-home -v "$target_volume":/cargo-target "${mounts[@]}" \
        -w "$repo" "$min_image" "$repo/tools/test-in-container.sh" "${args[@]}"
    status=$?
    rm -f "$min_passwd" "$min_group"
    exit "$status"
fi

# Docker and Podman mark their containers with one of these files.
direct=0
if [ -e /.dockerenv ] || [ -e /run/.containerenv ]; then
    direct=1
    command -v xvfb-run >/dev/null || die "xvfb-run is required"
    command -v dbus-run-session >/dev/null || die "dbus-run-session is required"
else
    command -v docker >/dev/null || die "docker is required"
    if [ "${LCMD_TEST_REBUILD:-0}" = 1 ] || ! docker image inspect "$image" >/dev/null 2>&1; then
        echo ">> Building test image $image"
        dockerfile=Dockerfile
        [ "$wine" = 0 ] || dockerfile=Dockerfile.wine
        docker build -t "$image" -f "$repo/tools/test-container/$dockerfile" \
            "$repo/tools/test-container"
    fi
fi

echo ">> Building test binaries"
build_args=(--workspace)
[ "$cloud" = 0 ] || build_args=(-p lcmd-cloud --features emulator-tests --test emulators)
[ "$totalcmd" = 0 ] || build_args=(--manifest-path plugins/totalcmd/Cargo.toml)
list=$(cd "$repo" && cargo test "${build_args[@]}" --locked --no-run --message-format=json 2>/dev/null |
    python3 -c '
import json, os, sys
for line in sys.stdin:
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable") \
            and message["profile"]["test"]:
        print(os.path.dirname(message["manifest_path"]), message["executable"])
')
[ -n "$list" ] || die "no test binaries were built (run cargo test --no-run to see why)"

wine_args=()
if [ "$wine" = 1 ]; then
    # Those that use Total Commander plugins or Wine.
    list=$(grep -E '/(packer|packing|content|filesystem|wine|wine_processes)-[0-9a-f]+$' <<< "$list")
    echo ">> Building for Windows in $image"
    windows=${CARGO_TARGET_DIR:-$repo/target}/totalcmd-wine
    mkdir -p "$windows"
    docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/cargo-home \
        -e CARGO_TARGET_DIR=/cargo-target -e CARGO_BUILD_JOBS \
        -v lcmd-wine-cargo:/cargo-home -v "$windows:/cargo-target" \
        -v "$(dirname "$repo"):$(dirname "$repo"):ro" -w "$repo/plugins/totalcmd" "$image" \
        cargo build --locked --quiet --bin lcmd-totalcmd --examples \
        --target x86_64-pc-windows-gnu --target i686-pc-windows-gnu
    # --init: programs whose parent has ended are taken care of, as on a real system.
    wine_args=(--init -e "LCMD_TOTALCMD_WINDOWS=$windows")
fi

processors=$(nproc)
if [ -z "$jobs" ]; then
    jobs=$((processors / 2 > 12 ? 12 : processors / 2))
    memory=$(awk '/^MemAvailable:/ { print int($2 / (2 * 1024 * 1024)) }' /proc/meminfo 2>/dev/null || true)
    [ -z "$memory" ] || [ "$memory" -ge "$jobs" ] || jobs=$memory
fi
[ "$jobs" -le "$processors" ] || jobs=$processors
[ "$jobs" -ge 1 ] || jobs=1
# The cloud tests are one binary against shared accounts.
[ "$cloud" = 0 ] || jobs=1
# Normal test binaries run many threads each: fewer of them at a time, sharing
# the processors, unless the caller chose the number of threads.
threads=${RUST_TEST_THREADS:-}
if [ "$ignored" = 0 ]; then
    [ "$jobs" -le 4 ] || jobs=4
    if [ -z "$threads" ] && [ "$jobs" -gt 1 ]; then
        threads=$((processors / jobs > 2 ? processors / jobs : 2))
    fi
fi

scratch=$(mktemp -d)
name="lcmd-test-$$"
workers=()
containers=()
worker_tmp=()
stop_workers() {
    local i
    for i in "${!containers[@]}"; do
        docker rm -f "${containers[$i]}" >/dev/null 2>&1 || true
    done
    # Only the process groups this script started (setsid below).
    if [ "$direct" = 1 ]; then
        for i in "${!workers[@]}"; do
            kill -TERM -- "-${workers[$i]}" 2>/dev/null || true
        done
    fi
}
cleanup() {
    stop_workers
    # A test can leave folders that their owner cannot empty (the archive tests
    # unpack folders stored without write or search permission), which would
    # keep rm from removing them: give the permissions back first.
    chmod -R u+rwX "$scratch" "${worker_tmp[@]}" 2>/dev/null || true
    # A D-Bus service the tests started (gvfsd-metadata) may still be writing
    # for a moment: retry, and never turn a passing run into a failure.
    local attempt
    for attempt in 1 2 3 4 5; do
        rm -rf "$scratch" "${worker_tmp[@]}" 2>/dev/null && return
        sleep 1
    done
    echo "warning: could not remove all of $scratch ${worker_tmp[*]}" >&2
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -p "$scratch/claim" "$scratch/results"
# Root must be listed too: some tests resolve it (users() has no id 0 otherwise).
# The script refuses to run as root, so the tester line never duplicates it.
printf '%s\n' "root:x:0:0:root:/root:/bin/sh" \
    "tester:x:$(id -u):$(id -g)::/tmp/lcmd-home:/bin/bash" > "$scratch/passwd"
# Dovecot (the IMAP plugin tests) wants a name for the group as well.
printf '%s\n' "root:x:0:" "tester:x:$(id -g):" > "$scratch/group"
printf '%s\n' "$list" > "$scratch/tests.txt"
# NUL-separated; empty when there are none (an empty argument would act as a
# test filter that matches everything).
: > "$scratch/extra-args"
if [ ${#extra[@]} -gt 0 ]; then
    printf '%s\0' "${extra[@]}" > "$scratch/extra-args"
fi

# Each X server is shared by the test processes of its job and keeps the pointer
# where the last test left it (the click tests move it into their window): a
# window mapped under it gets a hover that steals focus (F9 menu tests). Each
# test starts with the pointer parked in the bottom right corner, outside any
# test window.
cat > "$scratch/park-pointer.py" <<'EOF'
import ctypes, ctypes.util
x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
xtst = ctypes.CDLL(ctypes.util.find_library("Xtst"))
x11.XOpenDisplay.restype = ctypes.c_void_p
display = ctypes.c_void_p(x11.XOpenDisplay(None))
if display:
    xtst.XTestFakeMotionEvent(display, -1, 1919, 1079, 0)
    x11.XSync(display, 0)
    x11.XCloseDisplay(display)
EOF

# The work: one line per job, "crate-directory<TAB>binary<TAB>test<TAB>key".
# A GUI test is a job of its own (GTK can be initialised only once per
# process), and so is each test of a binary whose tests run one at a time
# inside one process; any other binary is one job, with no test named.
cat > "$scratch/list.sh" <<'EOF'
#!/bin/bash
s=$(dirname "$0")
mapfile -t filters <<< "$FILTER"
# vdisk_corruption limits the memory of the whole process, so its tests hold a
# lock and use one processor: a process for each runs them side by side.
split='^vdisk_corruption$'
while read -r dir exe; do
    binary=$(basename "$exe")
    binary=${binary%-????????????????}
    key="$(basename "$dir")/$binary"
    if [ "$IGNORED" = 1 ]; then
        all=$("$exe" --ignored --list --format terse 2>/dev/null) || { echo "cannot list $exe" >&2; exit 2; }
        all=$(sed -n 's/: test$//p' <<< "$all")
        # The tests of each filter, in the order of the filters.
        for one in "${filters[@]}"; do
            grep -F -- "$one" <<< "$all" | while read -r test; do
                [ -z "$test" ] || printf '%s\t%s\t%s\t%s\n' "$dir" "$exe" "$test" "$key::$test"
            done
        done
    elif [[ $binary =~ $split ]] && [ "$JOBS" -gt 1 ] && [ ! -s "$s/extra-args" ]; then
        all=$("$exe" --list --format terse 2>/dev/null) || { echo "cannot list $exe" >&2; exit 2; }
        sed -n 's/: test$//p' <<< "$all" | while read -r test; do
            for one in "${filters[@]}"; do
                if [[ $test == *"$one"* ]]; then
                    printf '%s\t%s\t%s\t%s\n' "$dir" "$exe" "$test" "$key::$test"
                    break
                fi
            done
        done
    else
        printf '%s\t%s\t%s\t%s\n' "$dir" "$exe" "" "$key"
    fi
done < "$s/tests.txt" > "$s/items"
EOF

# A worker: takes the next job nobody has claimed until none is left, and
# leaves its output in results/<number> and "status milliseconds" next to it.
cat > "$scratch/run.sh" <<'EOF'
#!/bin/bash
s=$(dirname "$0")
mapfile -d '' extra < "$s/extra-args"

gui_test() {
    local dir=$1 exe=$2 test=$3 xdg status a11y contrast
    cd "$dir" || return 2
    xdg=$(mktemp -d)
    python3 "$s/park-pointer.py" || true
    # The accessibility audits (a11y_audit_*) need GTK's test
    # accessibility backend, the *atspi* ones the real one (the other tests
    # run without any), and the *_high_contrast_* ones libadwaita's
    # high-contrast style.
    a11y=none
    case $test in *a11y_audit*) a11y=test ;; esac
    case $test in *atspi*) a11y=atspi ;; esac
    contrast=()
    case $test in *high_contrast*) contrast=(ADW_DEBUG_HIGH_CONTRAST=1) ;; esac
    # The *file_chooser* ones drive the chooser of GTK, not that of a portal.
    case $test in *file_chooser*) contrast+=(GDK_DEBUG=no-portals) ;; esac
    if env XDG_CONFIG_HOME="$xdg/config" XDG_DATA_HOME="$xdg/data" XDG_CACHE_HOME="$xdg/cache" \
        XDG_STATE_HOME="$xdg/state" TMPDIR="${TMPDIR:-/tmp}" GTK_A11Y=$a11y "${contrast[@]}" \
        timeout 300 "$exe" "$test" --exact --ignored --test-threads=1 \
        > "$log" 2>&1; then
        status=0
        echo "PASS $test"
        [ -z "${LCMD_TEST_VERBOSE:-}" ] || sed 's/^/     | /' "$log"
    else
        status=1
        echo "FAIL $test"
        [ -z "${LCMD_TEST_VERBOSE:-}" ] || sed 's/^/     | /' "$log"
        case $test in
            # The audits list every finding in the panic message.
            *a11y_audit*|*contrast_audit*)
                sed -n '/panicked/,/^note:/p' "$log" | head -400 | sed 's/^/     /' ;;
            *) grep -E 'panicked|assert' -A2 "$log" | head -6 | sed 's/^/     /' ;;
        esac
    fi
    rm -rf "$xdg"
    return $status
}

normal_tests() {
    local dir=$1 exe=$2 test=$3 status args filters
    cd "$dir" || return 2
    args=("${extra[@]}")
    if [ -n "$test" ]; then
        args=("$test" --exact)
    elif [ -n "$FILTER" ]; then
        # One libtest filter per --filter (a test matching any of them runs).
        mapfile -t filters <<< "$FILTER"
        args=("${filters[@]}" "${args[@]}")
    fi
    echo "== $(basename "$exe")${test:+ $test}"
    "$exe" "${args[@]}" > "$log" 2>&1
    status=$?
    grep -E '^test result|FAILED|panicked' "$log" | sed 's/^/   /'
    [ $status -eq 0 ] || [ -z "${LCMD_TEST_VERBOSE:-}" ] || sed 's/^/     | /' "$log"
    [ $status -eq 0 ] || echo "   !! exit status $status"
    return $status
}

log=$(mktemp)
number=0
while IFS=$'\t' read -r -u 3 dir exe rest; do
    number=$((number + 1))
    mkdir "$s/claim/$number" 2>/dev/null || continue
    # (read would drop an empty field between tabs.)
    test=${rest%$'\t'*}
    [ "$test" != "$rest" ] || test=
    start=${EPOCHREALTIME/[.,]/}
    if [ "$IGNORED" = 1 ]; then
        ( gui_test "${dir/#"$REPO_CRATES"/$CRATES}" "$exe" "$test" ) > "$s/results/$number" 2>&1
    else
        ( normal_tests "${dir/#"$REPO_CRATES"/$CRATES}" "$exe" "$test" ) > "$s/results/$number" 2>&1
    fi
    status=$?
    end=${EPOCHREALTIME/[.,]/}
    echo "$status $(((end - start) / 1000))" > "$s/results/$number.tmp"
    mv "$s/results/$number.tmp" "$s/results/$number.status"
done 3< "$s/queue"
rm -f "$log"
EOF
chmod +x "$scratch/list.sh" "$scratch/run.sh"

# Some tests create (and trash) files in their crate directory: each job gets a
# throwaway copy of crates/, never the checkout itself, and a HOME of its own.
# ~/.local/share is there, as in any session: a GVfs trash daemon that something
# watches trash:/// with before it exists never sees what is put into the trash
# later (the trash test of lcmd-gio then waits for an item that never shows).
prepare_worker() {
    mkdir -p "$scratch/w$1/home/.local/share"
    cp -a "$repo/crates" "$scratch/w$1/crates"
}

noise="portal|dbus-daemon|fuse|MESA|GVFS-[A-Za-z0-9]+-WARNING|^A connection to the bus can't be made\$|^\$"
target=${CARGO_TARGET_DIR:-$repo/target}

if [ "$direct" = 1 ]; then
    if [ -n "${LCMD_TEST_ENV_FILE:-}" ]; then
        set -a
        . "$LCMD_TEST_ENV_FILE"
        set +a
    fi
    list_items() {
        IGNORED="$ignored" FILTER="$filter" JOBS="$jobs" "$scratch/list.sh"
    }
    start_worker() {
        local home=$scratch/w$1/home tmp
        chmod 700 "$home"
        # A temporary folder of its own (a container has its own /tmp): some
        # tests count what lies there. Short, for the paths of Unix sockets.
        tmp=$(mktemp -d /tmp/lt.XXXXXX)
        worker_tmp+=("$tmp")
        # Same environment as tools/test-container/Dockerfile, without anything
        # that points at the surrounding session or its configuration.
        setsid env -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
            -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u XDG_CACHE_HOME -u XDG_STATE_HOME \
            -u LCMD_CONFIG_DIR \
            HOME="$home" XDG_RUNTIME_DIR="$home" LANG=C.UTF-8 \
            SSH_AUTH_SOCK="$home/.lcmd-test-agent.sock" TMPDIR="$tmp" \
            GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo NO_AT_BRIDGE=1 \
            IGNORED="$ignored" FILTER="$filter" ${threads:+RUST_TEST_THREADS="$threads"} \
            REPO_CRATES="$repo/crates" CRATES="$scratch/w$1/crates" \
            xvfb-run -a -n $((99 + 20 * $1)) -s "-screen 0 1920x1080x24" \
            dbus-run-session -- "$scratch/run.sh" 2> >(grep --line-buffered -v -E "$noise" >&2) &
        workers+=($!)
    }
else
    # Mount the checkout's parent directory, at the same path: test binaries
    # embed absolute source paths. (Mounting a git worktree directory directly
    # has shown up empty in some setups; its parent works.)
    mounts=(-v "$(dirname "$repo"):$(dirname "$repo"):ro")
    case "$target" in
        "$(dirname "$repo")"/*) ;;
        *) mounts+=(-v "$target:$target:ro") ;;
    esac

    # LCMD_SHOT_DIR=DIR: the screenshot-saving GUI tests write there (the
    # directory must be writable by the invoking user).
    shot_args=()
    if [ -n "${LCMD_SHOT_DIR:-}" ]; then
        mkdir -p "$LCMD_SHOT_DIR"
        shot_dir=$(cd "$LCMD_SHOT_DIR" && pwd)
        shot_args=(-e "LCMD_SHOT_DIR=$shot_dir" -v "$shot_dir:$shot_dir")
    fi

    env_file_args=()
    if [ -n "${LCMD_TEST_ENV_FILE:-}" ]; then
        [ -f "$LCMD_TEST_ENV_FILE" ] || die "LCMD_TEST_ENV_FILE is not a file"
        env_file_args=(--env-file "$LCMD_TEST_ENV_FILE")
    fi

    list_items() {
        containers+=("$name-list")
        docker run --rm --name "$name-list" --user "$(id -u):$(id -g)" \
            -e IGNORED="$ignored" -e FILTER="$filter" -e JOBS="$jobs" \
            -v "$scratch:/s" "${mounts[@]}" "$image" /s/list.sh
    }
    # HOME is under /tmp: the GVfs trash daemon (started by the session bus with
    # this environment) uses the trash of $HOME, and its test refuses any other
    # than a throwaway one.
    # SSH_AUTH_SOCK names a socket in that throwaway HOME, never the caller's
    # agent: the SFTP tests (network/tests/sftp_auth_tests.rs) start their own
    # agent there, and the GVfs daemon, started by the session bus with this
    # environment, uses it.
    start_worker() {
        local home=$scratch/w$1/home
        containers+=("$name-$1")
        docker run --rm --name "$name-$1" --user "$(id -u):$(id -g)" "${env_file_args[@]}" "${wine_args[@]}" \
            -e HOME=/tmp/lcmd-home -e XDG_RUNTIME_DIR=/home/tester \
            -e SSH_AUTH_SOCK=/tmp/lcmd-home/.lcmd-test-agent.sock \
            -e IGNORED="$ignored" -e FILTER="$filter" ${threads:+-e RUST_TEST_THREADS="$threads"} \
            -e REPO_CRATES="$repo/crates" -e CRATES="$repo/crates" \
            -e LCMD_TERMINAL_BACKEND -e LCMD_TEST_VERBOSE -e LCMD_CONTRAST_SHOW \
            -v "$scratch/passwd:/etc/passwd:ro" -v "$scratch/group:/etc/group:ro" \
            -v "$home:/home/tester" \
            -v "$home:/tmp/lcmd-home" \
            -v "$scratch:/s" "${mounts[@]}" -v "$scratch/w$1/crates:$repo/crates" "${shot_args[@]}" \
            "$image" xvfb-run -a -s "-screen 0 1920x1080x24" dbus-run-session -- /s/run.sh \
            2> >(grep --line-buffered -v -E "$noise" >&2) &
        workers+=($!)
    }
fi

list_items || die "could not list the tests"
total=$(wc -l < "$scratch/items")

# Parallel jobs start the slowest first, so that they end together; a job never
# timed before counts as slow. One job keeps the listed order.
times="$target/test-times.tsv"
[ -f "$times" ] || times=/dev/null
if [ "$jobs" -gt 1 ]; then
    awk -F'\t' -v OFS='\t' 'FILENAME == ARGV[1] { ms[$1] = $2; next }
        { print ($4 in ms ? ms[$4] : 1000000000), FNR, $0 }' "$times" "$scratch/items" |
        sort -t $'\t' -k1,1nr -k2,2n | cut -f3- > "$scratch/queue"
else
    cp "$scratch/items" "$scratch/queue"
fi

[ "$jobs" -le "$total" ] || jobs=$total
where=
[ "$direct" = 1 ] || where=" in $image"
echo ">> Running tests$where ($total jobs, $jobs at a time)"
for ((i = 0; i < jobs; i++)); do
    prepare_worker "$i"
    start_worker "$i"
done

# Print each result as a whole as soon as it is there.
shown=()
print_new() {
    local file number
    for file in "$scratch"/results/*.status; do
        [ -e "$file" ] || continue
        number=$(basename "$file" .status)
        [ -z "${shown[$number]:-}" ] || continue
        cat "$scratch/results/$number"
        shown[$number]=1
    done
}
while [ -n "$(jobs -rp)" ]; do
    print_new
    sleep 0.5
done
wait || true
print_new

# Every job must have a result: a worker that died leaves the rest to the
# others, but not the job it was running.
failed=()
missing=()
passed=0
ran=0
new_times="$scratch/new-times"
: > "$new_times"
number=0
while IFS= read -r line; do
    number=$((number + 1))
    key=${line##*$'\t'}
    if [ ! -f "$scratch/results/$number.status" ]; then
        missing+=("$key")
        continue
    fi
    read -r status ms < "$scratch/results/$number.status"
    ran=$((ran + 1))
    printf '%s\t%s\n' "$key" "$ms" >> "$new_times"
    if [ "$status" != 0 ]; then
        failed+=("$key")
    fi
    if [ "$ignored" = 1 ]; then
        [ "$status" != 0 ] || passed=$((passed + 1))
    else
        n=$(sed -n 's/^   test result: .* \([0-9]*\) passed;.*/\1/p' "$scratch/results/$number" |
            awk '{ s += $1 } END { print s + 0 }')
        passed=$((passed + n))
    fi
done < "$scratch/queue"

# Best effort: the target directory may be missing or read-only.
if [ -d "$target" ] && [ "$jobs" -gt 0 ]; then
    { awk -F'\t' -v OFS='\t' '{ ms[$1] = $2 } END { for (k in ms) print k, ms[k] }' \
        "$times" "$new_times" > "$target/test-times.tsv.$$" &&
        mv "$target/test-times.tsv.$$" "$target/test-times.tsv"; } 2>/dev/null ||
        rm -f "$target/test-times.tsv.$$"
fi

echo ">> $passed tests passed; $ran of $total jobs run, ${#failed[@]} failed (${SECONDS}s)"
[ ${#failed[@]} -eq 0 ] || printf '   !! failed: %s\n' "${failed[@]}"
[ ${#missing[@]} -eq 0 ] || printf '   !! not run: %s\n' "${missing[@]}"
[ ${#failed[@]} -eq 0 ] && [ ${#missing[@]} -eq 0 ]
