#!/bin/sh
# Run a win-drive scenario (tools/win-drive.ps1) on the Windows test VM and
# fetch its screenshots. Host side only.
#
#   tools/win-drive.sh [-o SHOTDIR] [-f FIXTUREDIR] [-e EXE] SCENARIO
#
#   -o  host folder for the screenshots and lcmd.log (default: ./win-drive-out)
#   -f  host folder whose files are copied to the VM; scenarios see it as %FIX%
#   -e  lcmd.exe on the VM (default $LCMD_WIN_EXE)
#
# Environment:
#   LCMD_WINVM_DIR   folder with the local VM helpers `ssh` (and `push`)
#                    (default: vm/win11vm in the project folder, which holds
#                    the main checkout and the folder of the worktrees)
#   LCMD_GTK_DIR     GTK prefix on the VM, as for the build (default C:\gtk)
#   LCMD_WIN_EXE     lcmd.exe on the VM (default C:\src\lcmd\target\debug\lcmd.exe)
#   LCMD_WIN_USER    the console user (default lcmdtest)
#   LCMD_WIN_LOCK_ID text written into C:\console.lock (default: win-drive)
#   LCMD_WIN_HIGHEST set: run elevated (the user must be an administrator)
#   LCMD_WIN_TIMEOUT minutes before the run is stopped (default 15)
#   LCMD_WIN_BASE    folder on the VM for the driver, scenario, work folder and
#                    shots (default C:\Users\<user>\win-drive). Agents sharing the
#                    VM each use their own: the upload happens before the
#                    console lock is taken.
# The helper `ssh [user] -- <powershell>` runs a command on the VM as
# Administrator; passwords stay in the helper's folder, never here.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
out=./win-drive-out
fix=
exe=${LCMD_WIN_EXE:-C:\\src\\lcmd\\target\\debug\\lcmd.exe}
while getopts o:f:e: opt; do
    case $opt in
        o) out=$OPTARG ;;
        f) fix=$OPTARG ;;
        e) exe=$OPTARG ;;
        *) sed -n '2,20p' "$0"; exit 2 ;;
    esac
done
shift $((OPTIND - 1))
[ $# -eq 1 ] && [ -f "$1" ] || { echo "usage: $0 [-o SHOTDIR] [-f FIXTUREDIR] [-e EXE] SCENARIO" >&2; exit 2; }
scenario=$1

helpers=${LCMD_WINVM_DIR:-}
if [ -z "$helpers" ]; then
    for d in "$here/../../vm/win11vm" "$here/../../../vm/win11vm"; do
        [ -x "$d/ssh" ] && { helpers=$d; break; }
    done
fi
[ -x "$helpers/ssh" ] || { echo "set LCMD_WINVM_DIR to the folder with the VM helper 'ssh'" >&2; exit 2; }
vmssh() { "$helpers/ssh" -- "$@"; }

user=${LCMD_WIN_USER:-lcmdtest}
lock=${LCMD_WIN_LOCK_ID:-win-drive}
timeout=${LCMD_WIN_TIMEOUT:-15}
base=${LCMD_WIN_BASE:-"C:\\Users\\$user\\win-drive"}
gtk_bin=${LCMD_GTK_DIR:-'C:\gtk'}'\bin'
highest=
if [ -n "${LCMD_WIN_HIGHEST:-}" ]; then highest=-Highest; fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/in/fix" "$out"
cp "$here/win-drive.ps1" "$here/run-in-console.ps1" "$stage/in/"
cp "$scenario" "$stage/in/scenario.txt"
[ -z "$fix" ] || cp -r "$fix"/. "$stage/in/fix/"

# The driver reads the config version from the checkout when it is next to it.
vmssh "Remove-Item '$base\\in' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$base\\in' | Out-Null; New-Item -ItemType Directory -Force '$base\\out' | Out-Null"
tar -C "$stage/in" -cf - . | vmssh "tar.exe --options hdrcharset=UTF-8 -xf - -C '$base\\in'"
vmssh "icacls '$base' /grant '${user}:(OI)(CI)F' /T | Out-Null"

remote="while (\$true) { try { [IO.File]::Open('C:\\console.lock','CreateNew').Close(); break } catch { Start-Sleep 5 } }; Set-Content C:\\console.lock '$lock'; try { & '$base\\in\\run-in-console.ps1' -Path '$gtk_bin' -Log '$base\\run.log' -TimeoutMinutes $timeout $highest -Command \"& '$base\\in\\win-drive.ps1' -Scenario '$base\\in\\scenario.txt' -Exe '$exe' -Out '$base\\out' -Work '$base\\work' -Fix '$base\\in\\fix' -GtkBin '$gtk_bin'\" } finally { Remove-Item C:\\console.lock -ErrorAction SilentlyContinue }; exit \$LASTEXITCODE"
[ -z "${WIN_DRIVE_DEBUG:-}" ] || echo "$remote" >&2
rc=0
vmssh "$remote" | tr -d '\r' || rc=$?

# Fetch the shots and lcmd.log as one tar, base64 encoded (ssh text channel).
vmssh "tar.exe -cf '$base\\out.tar' -C '$base\\out' .; [Convert]::ToBase64String([IO.File]::ReadAllBytes('$base\\out.tar'))" \
    | tr -d '\r\n' | base64 -d | tar -x -C "$out"
echo "shots in $out: $(cd "$out" && ls *.jpg 2>/dev/null | tr '\n' ' ')"
exit "$rc"
