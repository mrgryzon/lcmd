#!/usr/bin/env bash
# Runs the cloud storage integration test (crates/lcmd-cloud/tests/emulators.rs:
# the shared VFS conformance suite, folder markers and the account level) against
# local emulators: an S3 server (RustFS by default, or MinIO) and Azurite for
# Azure Blob Storage, each in a
# throwaway container published on 127.0.0.1 only, with fresh random
# credentials. No cloud service is contacted.
#
# Usage: tools/cloud-emulators.sh [-- TEST-ARGS...]
#
# Without docker or podman it prints "skipped" and exits 0. The images are
# pulled on first use; CI does not run this script. Override them with
# LCMD_S3_IMAGE and LCMD_AZURITE_IMAGE (MinIO no longer publishes images; an
# image of its own with "minio" in the name is started as a MinIO server). Needs curl (7.75 or newer, for
# --aws-sigv4) and openssl. Only the containers this script started are
# removed, also when it fails or is interrupted. Inside a container the test
# runs directly; on a host it is built there and run in the test image of
# tools/test-in-container.sh (LCMD_TEST_IMAGE, default lcmd-test:local, built
# on first use) on the host network, so tests never run on the desktop.
set -euo pipefail

die() { echo "error: $*" >&2; exit 2; }

extra=()
while [ $# -gt 0 ]; do
    case "$1" in
        --) shift; extra=("$@"); break ;;
        -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

engine=
for candidate in docker podman; do
    if command -v "$candidate" >/dev/null 2>&1 && "$candidate" info >/dev/null 2>&1; then
        engine=$candidate
        break
    fi
done
if [ -z "$engine" ]; then
    echo "skipped: neither docker nor podman is available"
    exit 0
fi
command -v curl >/dev/null || die "curl is required"
command -v openssl >/dev/null || die "openssl is required"

s3_image=${LCMD_S3_IMAGE:-${LCMD_MINIO_IMAGE:-docker.io/rustfs/rustfs:latest}}
azurite_image=${LCMD_AZURITE_IMAGE:-mcr.microsoft.com/azure-storage/azurite:latest}
repo=$(cd "$(dirname "$0")/.." && pwd)

started=()
cleanup() {
    for id in "${started[@]}"; do
        "$engine" rm -f "$id" >/dev/null 2>&1 || true
    done
}
trap cleanup EXIT INT TERM

host_port() {
    # The host port a container port is published on (127.0.0.1:PORT).
    "$engine" port "$1" "$2" | head -n 1 | sed 's/.*://'
}

wait_for() {
    local url=$1 tries=0
    until curl -s -o /dev/null "$url"; do
        tries=$((tries + 1))
        [ "$tries" -lt 120 ] || die "$url did not answer"
        sleep 0.5
    done
}

# The S3 server: random root credentials, one bucket.
s3_command=()
case $s3_image in *minio*) s3_command=(server /data) ;; esac
s3_key_id=lcmd$(openssl rand -hex 6)
s3_secret=$(openssl rand -hex 20)
s3_bucket=lcmd-test
minio=$("$engine" run -d --rm -p 127.0.0.1::9000 \
    -e RUSTFS_ACCESS_KEY="$s3_key_id" -e RUSTFS_SECRET_KEY="$s3_secret" \
    -e MINIO_ROOT_USER="$s3_key_id" -e MINIO_ROOT_PASSWORD="$s3_secret" \
    "$s3_image" "${s3_command[@]}")
started+=("$minio")
s3_endpoint="http://127.0.0.1:$(host_port "$minio" 9000/tcp)"
wait_for "$s3_endpoint/"
curl -fsS -X PUT --aws-sigv4 "aws:amz:us-east-1:s3" \
    --user "$s3_key_id:$s3_secret" "$s3_endpoint/$s3_bucket" >/dev/null

# Azurite: one account with a random key, one container (created with a
# SharedKey-signed request).
az_account=lcmdtest
az_key=$(openssl rand -base64 64 | tr -d '\n')
az_container=lcmd-test
azurite=$("$engine" run -d --rm -p 127.0.0.1::10000 \
    -e AZURITE_ACCOUNTS="$az_account:$az_key" \
    "$azurite_image" azurite-blob --blobHost 0.0.0.0 --skipApiVersionCheck --loose)
started+=("$azurite")
az_endpoint="http://127.0.0.1:$(host_port "$azurite" 10000/tcp)/$az_account"
wait_for "$az_endpoint"
az_date=$(LC_ALL=C TZ=GMT date '+%a, %d %b %Y %H:%M:%S GMT')
az_version=2021-08-06
az_hex_key=$(printf '%s' "$az_key" | openssl base64 -d -A | od -An -tx1 | tr -d ' \n')
az_signature=$(printf 'PUT\n\n\n\n\n\n\n\n\n\n\n\nx-ms-date:%s\nx-ms-version:%s\n/%s/%s/%s\nrestype:container' \
        "$az_date" "$az_version" "$az_account" "$az_account" "$az_container" |
    openssl dgst -sha256 -mac HMAC -macopt "hexkey:$az_hex_key" -binary | openssl base64 -A)
curl -fsS -X PUT -H "Content-Length: 0" -H "x-ms-date: $az_date" \
    -H "x-ms-version: $az_version" \
    -H "Authorization: SharedKey $az_account:$az_signature" \
    "$az_endpoint/$az_container?restype=container" >/dev/null

cd "$repo"
export LCMD_TEST_S3_ENDPOINT="$s3_endpoint"
export LCMD_TEST_S3_BUCKET="$s3_bucket"
export LCMD_TEST_S3_KEY_ID="$s3_key_id"
export LCMD_TEST_S3_SECRET="$s3_secret"
export LCMD_TEST_AZURE_ENDPOINT="$az_endpoint"
export LCMD_TEST_AZURE_ACCOUNT="$az_account"
export LCMD_TEST_AZURE_CONTAINER="$az_container"
export LCMD_TEST_AZURE_KEY="$az_key"
if [ -e /.dockerenv ] || [ -e /run/.containerenv ]; then
    cargo test --locked -p lcmd-cloud --features emulator-tests --test emulators -- "${extra[@]}"
    exit
fi
# On a host: build here, run in the test image.
exe=$(cargo test --locked -p lcmd-cloud --features emulator-tests --test emulators \
        --no-run --message-format=json 2>/dev/null |
    python3 -c '
import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable"):
        print(message["executable"])
' | tail -n 1)
[ -n "$exe" ] || die "the test was not built (run cargo test --features emulator-tests --test emulators --no-run to see why)"
image=${LCMD_TEST_IMAGE:-lcmd-test:local}
if ! "$engine" image inspect "$image" >/dev/null 2>&1; then
    echo ">> Building test image $image"
    "$engine" build -t "$image" "$repo/tools/test-container"
fi
"$engine" run --rm --network host --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -e LCMD_TEST_S3_ENDPOINT -e LCMD_TEST_S3_BUCKET -e LCMD_TEST_S3_KEY_ID \
    -e LCMD_TEST_S3_SECRET -e LCMD_TEST_AZURE_ENDPOINT -e LCMD_TEST_AZURE_ACCOUNT \
    -e LCMD_TEST_AZURE_CONTAINER -e LCMD_TEST_AZURE_KEY \
    -v "$exe:/tmp/emulators:ro" -w /tmp "$image" /tmp/emulators "${extra[@]}"
