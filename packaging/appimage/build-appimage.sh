#!/usr/bin/env bash
# Build the x86_64 AppImage, the binary tarball or the .deb in an Debian 13
# container (podman or docker).
#
# Usage: packaging/appimage/build-appimage.sh [tarball|deb|plugins]   (from any directory)
# Output: target/appimage/out/lcmd-x86_64.AppImage
#         or, with "tarball" (needs LCMD_VERSION), lcmd-$LCMD_VERSION-x86_64-linux.tar.gz
#         in the same folder; with "deb" (needs LCMD_VERSION, e.g. 0.1.0 or
#         0.2.0-rc1; SOURCE_DATE_EPOCH dates the changelog) lcmd_<version>-1_amd64.deb.
#         With "plugins", the programs of the Total Commander plugin (Linux, and the
#         Windows ones for Wine) in target/appimage/out/totalcmd/; the image for it
#         adds the mingw compilers (packaging/plugins/Dockerfile) and needs the
#         network to fetch the crates of plugins/totalcmd/Cargo.lock.
#         `cargo xtask dist-plugins` calls this and makes the archive.
#         `cargo xtask dist-appimage`, `dist-tarball` and `dist-deb` call this script and publish the result in target/dist/.
#
# Environment:
#   LCMD_CONTAINER_RUNTIME   force "podman" or "docker" (default: podman, then docker)
#   LCMD_APPIMAGE_SOURCES=1  also download the Debian source packages of the
#                            bundled libraries to
#                            target/appimage/out/lcmd-x86_64.AppImage-sources.tar
#                            (needed to publish a release; several hundred MB)
set -euo pipefail

mode=${1:-appimage}
case "$mode" in
    appimage|plugins) ;;
    tarball|deb) [ -n "${LCMD_VERSION:-}" ] || { echo "error: set LCMD_VERSION for the $mode" >&2; exit 1; } ;;
    *) echo "usage: $0 [tarball|deb|plugins]" >&2; exit 2 ;;
esac

die() { echo "error: $*" >&2; exit 1; }

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$script_dir/../.." && pwd)

# Pick a container runtime.
runtime=${LCMD_CONTAINER_RUNTIME:-}
if [ -z "$runtime" ]; then
    if command -v podman >/dev/null 2>&1; then
        runtime=podman
    elif command -v docker >/dev/null 2>&1; then
        runtime=docker
    else
        die "neither podman nor docker was found. Install one, e.g. 'sudo pacman -S podman' or 'sudo apt install podman'."
    fi
fi
command -v "$runtime" >/dev/null 2>&1 || die "container runtime '$runtime' not found in PATH."
if ! info_err=$("$runtime" info 2>&1 >/dev/null); then
    if [ "$runtime" = docker ]; then
        die "cannot talk to the docker daemon. Start it (e.g. 'sudo systemctl start docker') and make sure your user is in the 'docker' group.
$info_err"
    fi
    die "'$runtime info' failed:
$info_err"
fi

for f in Dockerfile AppRun build-in-container.sh; do
    [ -e "$script_dir/$f" ] || die "missing $script_dir/$f"
done
# The container build is offline: vendor the locked crates on the host first.
# vendor/ is refreshed whenever Cargo.lock changed since it was last created
# (a copy of the lock file it matches is kept as vendor/.lcmd-cargo-lock), so
# crates added later are not missing from an older vendor/ folder.
vendor_stamp=$repo/vendor/.lcmd-cargo-lock
if [ "$mode" != plugins ] && { [ ! -d "$repo/vendor" ] || ! cmp -s "$repo/Cargo.lock" "$vendor_stamp"; }; then
    command -v cargo >/dev/null 2>&1 \
        || die "$repo/vendor is missing or older than Cargo.lock, and cargo is not installed to (re)create it."
    echo ">> Vendoring crates into $repo/vendor"
    (cd "$repo" && cargo vendor --locked --quiet vendor >/dev/null)
    cp "$repo/Cargo.lock" "$vendor_stamp"
fi

work=$repo/target/appimage
out=$work/out
mkdir -p "$out" "$work/cargo-home" "$work/cargo-target" "$work/runtime-temp"

image=io.github.mrgryzon.lcmd/appimage-builder:local
echo ">> Building builder image with $runtime ($image)"
"$runtime" build --file "$script_dir/Dockerfile" --tag "$image" "$script_dir"
if [ "$mode" = plugins ]; then
    plugin_image=io.github.mrgryzon.lcmd/plugin-builder:local
    "$runtime" build --file "$repo/packaging/plugins/Dockerfile" --tag "$plugin_image" \
        "$repo/packaging/plugins"
    image=$plugin_image
fi

# Run as the invoking user so that the output is not owned by root.
run_args=(run --rm)
uid=$(id -u)
gid=$(id -g)
if [ "$runtime" = podman ]; then
    if [ "$uid" -ne 0 ]; then
        # Rootless podman: map the host user to the same uid inside.
        run_args+=(--userns=keep-id --user "$uid:$gid")
    fi
else
    run_args+=(--user "$uid:$gid")
fi

# With SELinux enforcing, bind mounts are denied unless relabelled. Disable
# label separation for this container rather than relabelling the repository.
if command -v selinuxenabled >/dev/null 2>&1 && selinuxenabled; then
    run_args+=(--security-opt label=disable)
fi

# Pass SOURCE_DATE_EPOCH only when it is set: an empty value is invalid for
# mksquashfs (appimagetool fails with "Env Var SOURCE_DATE_EPOCH has invalid
# time value"); stage-deb.sh defaults it itself.
if [ -n "${SOURCE_DATE_EPOCH:-}" ]; then
    run_args+=(--env "SOURCE_DATE_EPOCH=$SOURCE_DATE_EPOCH")
fi

echo ">> Building $mode"
"$runtime" "${run_args[@]}" \
    --env CARGO_HOME=/cargo-home \
    --env CARGO_TARGET_DIR=/cargo-target \
    --env TMPDIR=/appimage-tmp \
    --env LCMD_APPIMAGE_SOURCES="${LCMD_APPIMAGE_SOURCES:-}" \
    --env LCMD_VERSION="${LCMD_VERSION:-}" \
    --env CARGO_BUILD_JOBS \
    --volume "$repo:/src:ro" \
    --volume "$out:/output" \
    --volume "$work/cargo-home:/cargo-home" \
    --volume "$work/cargo-target:/cargo-target" \
    --volume "$work/runtime-temp:/appimage-tmp" \
    "$image" "$mode"

if [ "$mode" = plugins ]; then
    echo ">> Programs of the Total Commander plugin written to $out/totalcmd"
elif [ "$mode" = deb ]; then
    echo ">> Debian package written to $out"
elif [ "$mode" = tarball ]; then
    echo ">> Tarball written to $out/lcmd-$LCMD_VERSION-x86_64-linux.tar.gz"
else
    echo ">> AppImage written to $out/lcmd-x86_64.AppImage"
fi
