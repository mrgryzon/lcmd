#!/usr/bin/env bash
# Installs each Linux package and starts lcmd from it, without a display of its
# own (Xvfb, a private D-Bus session, throwaway folders): `--version` and the
# self-test. A crash made on purpose (`--version` with a full standard output)
# must name lcmd's functions in its backtrace. The AppImage has
# packaging/appimage/smoke-test.sh.
#
# Usage: packaging/linux/start-test.sh PACKAGE...
#   *.deb      in a new Debian 13 container; its dependencies must be complete
#   *.tar.gz   the same, with the libraries docs/guide/installing.md names
#   *.flatpak  here, into a throwaway Flatpak folder; only for a build machine
#              or a virtual machine (needs flatpak, xvfb-run, dbus-run-session)
#
# LCMD_CONTAINER_RUNTIME: podman or docker (default docker).
set -euo pipefail

start() { # program...
    local tmp
    tmp=$(mktemp -d)
    "$@" --version
    # The packaged program keeps its function names: writing to a full output
    # panics, and the backtrace must name them.
    XDG_STATE_HOME="$tmp/state" "$@" --version > /dev/full 2> "$tmp/panic" || true
    grep -q 'lcmd::main' "$tmp/panic" || {
        echo "error: the backtrace of a crash names no function of lcmd:" >&2
        cat "$tmp/panic" >&2
        return 1
    }
    xvfb-run -a -s "-screen 0 1280x800x24" dbus-run-session -- \
        "$@" --config-dir "$tmp/config" --self-test --left / --right /usr
    rm -rf "$tmp"
}

if [ "${1:-}" = --inside ]; then
    # In the container, as root: install, then start as a normal user.
    package=$2
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    case "$package" in
        *.deb) apt-get install -y -qq --no-install-recommends "$package" > /dev/null ;;
        *)
            apt-get install -y -qq --no-install-recommends \
                libgtk-4-1 libadwaita-1-0 libvte-2.91-gtk4-0 libdav1d7 > /dev/null
            mkdir /unpacked
            tar -xf "$package" -C /unpacked --strip-components=1
            /unpacked/install.sh --prefix /usr/local > /dev/null
            ;;
    esac
    apt-get install -y -qq --no-install-recommends xvfb xauth dbus-daemon > /dev/null
    useradd --create-home tester
    runuser -u tester -- env HOME=/home/tester GTK_A11Y=none \
        bash -c "set -euo pipefail; $(declare -f start); cd; start lcmd"
    exit
fi

[ $# -gt 0 ] || { echo "usage: start-test.sh PACKAGE..." >&2; exit 2; }
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
for package in "$@"; do
    package=$(realpath "$package")
    name=$(basename "$package")
    echo ">> $name"
    case "$name" in
        *.deb | *.tar.gz)
            "${LCMD_CONTAINER_RUNTIME:-docker}" run --rm \
                -v "$package:/packages/$name:ro" -v "$here/start-test.sh:/start-test.sh:ro" \
                debian:13 bash /start-test.sh --inside "/packages/$name"
            ;;
        *.flatpak)
            (
                FLATPAK_USER_DIR=$(mktemp -d)
                export FLATPAK_USER_DIR
                flatpak remote-add --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo
                flatpak install --user --noninteractive "$package"
                export GTK_A11Y=none
                start flatpak run --user io.github.mrgryzon.lcmd
                rm -rf "$FLATPAK_USER_DIR"
            )
            ;;
        *) echo "error: no idea how to start $name" >&2; exit 2 ;;
    esac
    echo ">> $name starts"
done
