<#
.SYNOPSIS
    Starts (or with -Stop stops) a throwaway OpenSSH server for the
    sftp-builtin scenario: Windows' own sshd.exe (the "OpenSSH Server"
    optional feature must be installed; the system service is not used or
    changed), run as the current user on 127.0.0.1:$Port with its own host
    key, a client key without passphrase (id_test) and authorized_keys, all
    in $Dir. The user's known_hosts is saved first and restored by -Stop.
#>
param(
    [Parameter(Mandatory)][string]$Dir,
    [int]$Port = 47447,
    [switch]$Stop
)
$ErrorActionPreference = 'Stop'
$knownHosts = Join-Path $env:USERPROFILE '.ssh\known_hosts'
$saved = Join-Path $Dir 'known_hosts.saved'
if ($Stop) {
    $pidFile = Join-Path $Dir 'sshd.pid'
    if (Test-Path $pidFile) { Stop-Process -Id ([int](Get-Content $pidFile)) -Force -ErrorAction SilentlyContinue }
    if (Test-Path $saved) { Copy-Item -Force $saved $knownHosts }
    elseif (Test-Path (Join-Path $Dir 'known_hosts.absent')) { Remove-Item -Force $knownHosts -ErrorAction SilentlyContinue }
    return
}
$openssh = Join-Path $env:SystemRoot 'System32\OpenSSH'
if (-not (Test-Path "$openssh\sshd.exe")) { throw 'sshd.exe is not installed (OpenSSH Server optional feature)' }
if (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) { throw "port $Port is in use" }
New-Item -ItemType Directory -Force $Dir, "$Dir\root" | Out-Null
if (Test-Path $knownHosts) { Copy-Item $knownHosts $saved } else { Set-Content (Join-Path $Dir 'known_hosts.absent') '' }
foreach ($name in 'host_key', 'id_test') {
    cmd /c "`"$openssh\ssh-keygen.exe`" -q -t ed25519 -N `"`" -C $name -f `"$Dir\$name`" < NUL"
    if ($LASTEXITCODE -ne 0) { throw "ssh-keygen failed for $name" }
}
Get-Content "$Dir\id_test.pub" | Set-Content -Encoding ascii "$Dir\authorized_keys"
$slash = $Dir -replace '\\', '/'
@"
Port $Port
ListenAddress 127.0.0.1
HostKey $slash/host_key
AuthorizedKeysFile $slash/authorized_keys
PasswordAuthentication no
KbdInteractiveAuthentication no
StrictModes no
PidFile none
Subsystem sftp internal-sftp
"@ | Set-Content -Encoding ascii "$Dir\sshd_config"
$server = Start-Process -FilePath "$openssh\sshd.exe" -ArgumentList @('-D', '-E', "`"$Dir\sshd.log`"", '-f', "`"$Dir\sshd_config`"") -WindowStyle Hidden -PassThru
Set-Content "$Dir\sshd.pid" $server.Id
$deadline = (Get-Date).AddSeconds(10)
while (-not (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue)) {
    if ((Get-Date) -gt $deadline) { throw 'sshd did not start' }
    Start-Sleep -Milliseconds 200
}
