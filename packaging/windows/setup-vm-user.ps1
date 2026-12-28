<#
.SYNOPSIS
  VM-ONLY: creates the non-admin test user, its SSH access and console autologon.
  A CI runner does not need this; it only needs setup-build-env.ps1.

.DESCRIPTION
  Run as Administrator:

    powershell -ExecutionPolicy Bypass -File setup-vm-user.ps1 -Password <pw> -PublicKeyFile key.pub

  Creates the local standard user (default lcmdtest; tests must never run as an
  administrator), installs the SSH public key for it (OpenSSH server must be
  running; ACLs are set as sshd requires) and configures Winlogon autologon so
  that, after a reboot, the interactive console session belongs to that user.
  Re-runnable: existing user, key and settings are left or updated in place.

.PARAMETER UserName      Account name (default lcmdtest).
.PARAMETER Password      Account password (plain text; keep it out of the repository).
.PARAMETER PublicKey     SSH public key line, or
.PARAMETER PublicKeyFile file containing it.
.PARAMETER NoAutologon   Skip the autologon configuration.
#>
[CmdletBinding()]
param(
    [string]$UserName = 'lcmdtest',
    [Parameter(Mandatory)][string]$Password,
    [string]$PublicKey,
    [string]$PublicKeyFile,
    [switch]$NoAutologon
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $PublicKey -and $PublicKeyFile) { $PublicKey = (Get-Content -Raw $PublicKeyFile).Trim() }
$secure = ConvertTo-SecureString $Password -AsPlainText -Force

if (-not (Get-LocalUser -Name $UserName -ErrorAction SilentlyContinue)) {
    Write-Host "==> Creating user $UserName"
    New-LocalUser -Name $UserName -Password $secure -PasswordNeverExpires -AccountNeverExpires | Out-Null
    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $UserName   # Users
} else {
    Set-LocalUser -Name $UserName -Password $secure -PasswordNeverExpires $true
}
# sshd_config on this VM has `AllowGroups administrators "openssh users"`.
if (-not (Get-LocalGroup -Name 'OpenSSH Users' -ErrorAction SilentlyContinue)) {
    New-LocalGroup -Name 'OpenSSH Users' | Out-Null
}
if (-not (Get-LocalGroupMember -Group 'OpenSSH Users' -ErrorAction SilentlyContinue | Where-Object { $_.Name -like "*\$UserName" })) {
    Add-LocalGroupMember -Group 'OpenSSH Users' -Member $UserName
}
if (Get-LocalGroupMember -SID 'S-1-5-32-544' -ErrorAction SilentlyContinue | Where-Object { $_.Name -like "*\$UserName" }) {
    throw "$UserName is an administrator; tests must run as a standard user."
}

if ($PublicKey) {
    # Make sure the profile exists: log the user on once without a shell.
    $home_ = "C:\Users\$UserName"
    if (-not (Test-Path $home_)) {
        $cred = New-Object Management.Automation.PSCredential("$env:COMPUTERNAME\$UserName", $secure)
        Start-Process cmd.exe -ArgumentList '/c exit' -Credential $cred -LoadUserProfile -WindowStyle Hidden -Wait -WorkingDirectory 'C:\Windows\System32'
    }
    $ssh = Join-Path $home_ '.ssh'
    New-Item -ItemType Directory -Force -Path $ssh | Out-Null
    $keys = Join-Path $ssh 'authorized_keys'
    if (-not (Test-Path $keys) -or -not ((Get-Content $keys) -contains $PublicKey)) {
        Add-Content -Path $keys -Value $PublicKey -Encoding ascii
    }
    # sshd requires that only the user, SYSTEM and Administrators can write the file.
    & icacls.exe $ssh /inheritance:r /grant "${UserName}:(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
    & icacls.exe $keys /inheritance:r /grant "${UserName}:F" '*S-1-5-18:F' '*S-1-5-32-544:F' | Out-Null
}

if (-not $NoAutologon) {
    $key = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
    Set-ItemProperty $key AutoAdminLogon '1'
    Set-ItemProperty $key DefaultUserName $UserName
    Set-ItemProperty $key DefaultDomainName $env:COMPUTERNAME
    Set-ItemProperty $key DefaultPassword $Password
    Remove-ItemProperty $key AutoLogonCount -ErrorAction SilentlyContinue
    Write-Host '==> Autologon configured; it takes effect after the next reboot.'
}
Write-Host "==> User $UserName ready"
