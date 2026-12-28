<#
.SYNOPSIS
  VM-ONLY: first-logon provisioning of the Windows 11 test VM. Run by
  autounattend.xml (see autounattend.example.xml) as the built-in
  Administrator from the answer-file ISO; not needed on a CI runner.

.DESCRIPTION
  Installs and starts OpenSSH Server (default shell Windows PowerShell),
  opens the firewall, authorises key.pub (next to this script) for
  administrators, turns on Developer Mode (symbolic links without the
  privilege), disables sleep, screen blanking, the lock screen and automatic
  restarts for updates, excludes the build directories from Defender, and
  switches the console autologon to the standard user lcmdtest. Log:
  C:\firstlogon.log. Packages and GTK come later from setup-build-env.ps1.

.PARAMETER TestPassword  Password of the standard user (for the autologon).
.PARAMETER UserName      Standard test user (default lcmdtest).
#>
param(
    [Parameter(Mandatory)][string]$TestPassword,
    [string]$UserName = 'lcmdtest'
)
$ErrorActionPreference = 'Continue'
Start-Transcript -Path C:\firstlogon.log -Append | Out-Null
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

function Step($text) { Write-Host "==> $text" }

Step 'Power: no sleep, hibernation, screen blanking or lock'
powercfg /change standby-timeout-ac 0
powercfg /change standby-timeout-dc 0
powercfg /change monitor-timeout-ac 0
powercfg /change monitor-timeout-dc 0
powercfg /change disk-timeout-ac 0
powercfg /hibernate off
$pol = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows'
New-Item -Force "$pol\Personalization" | Out-Null
Set-ItemProperty "$pol\Personalization" NoLockScreen 1 -Type DWord
New-Item -Force "$pol\System" | Out-Null
Set-ItemProperty "$pol\System" DisableLockWorkstation 1 -Type DWord -ErrorAction SilentlyContinue
New-Item -Force "$pol\Power\PowerSettings\0e796bdb-100d-47d6-a2d5-f7d2daa51f51" | Out-Null
Set-ItemProperty "$pol\Power\PowerSettings\0e796bdb-100d-47d6-a2d5-f7d2daa51f51" ACSettingIndex 0 -Type DWord
Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' InactivityTimeoutSecs 0 -Type DWord
Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' DisableLockWorkstation 1 -Type DWord

Step 'Privacy and telemetry settings (vm-privacy.ps1)'
if (Test-Path (Join-Path $here 'vm-privacy.ps1')) { & (Join-Path $here 'vm-privacy.ps1') }

Step 'Developer Mode (symbolic links without administrator rights)'
$dev = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock'
New-Item -Force $dev | Out-Null
Set-ItemProperty $dev AllowDevelopmentWithoutDevLicense 1 -Type DWord
Set-ItemProperty $dev AllowAllTrustedApps 1 -Type DWord

Step 'PowerShell execution policy'
Set-ExecutionPolicy -Scope LocalMachine -ExecutionPolicy RemoteSigned -Force

Step 'Defender exclusions for build directories'
foreach ($p in 'C:\src', 'C:\gtk-build', 'C:\gtk', 'C:\msys64', 'C:\gvs-tools', 'C:\Users\Administrator\.cargo', "C:\Users\$UserName\.cargo") {
    Add-MpPreference -ExclusionPath $p -ErrorAction SilentlyContinue
}

Step 'OpenSSH Server'
$ok = $false
for ($i = 0; $i -lt 30 -and -not $ok; $i++) {
    $ok = Test-Connection -ComputerName 1.1.1.1 -Count 1 -Quiet
    if (-not $ok) { Start-Sleep 10 }
}
if (-not (Get-Service sshd -ErrorAction SilentlyContinue)) {
    try { Add-WindowsCapability -Online -Name 'OpenSSH.Server~~~~0.0.1.0' | Out-Null } catch { Write-Warning $_ }
}
if (-not (Get-Service sshd -ErrorAction SilentlyContinue)) {
    Write-Host 'Capability not available, installing the Win32-OpenSSH MSI from GitHub'
    $msi = Join-Path $env:TEMP 'OpenSSH-Win64.msi'
    $rel = Invoke-RestMethod 'https://api.github.com/repos/PowerShell/Win32-OpenSSH/releases/latest'
    $url = ($rel.assets | Where-Object name -like 'OpenSSH-Win64-*.msi' | Select-Object -First 1).browser_download_url
    Invoke-WebRequest $url -OutFile $msi -UseBasicParsing
    Start-Process msiexec.exe -ArgumentList "/i `"$msi`" /qn" -Wait
}
Set-Service sshd -StartupType Automatic
Start-Service sshd
New-ItemProperty -Path HKLM:\SOFTWARE\OpenSSH -Name DefaultShell -PropertyType String -Force `
    -Value 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe' | Out-Null
# The rule the capability installs is for the Private profile only, and a new
# NAT network is Public: open the rule for every profile and mark the network Private.
if (Get-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -ErrorAction SilentlyContinue) {
    Set-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -Profile Any -Enabled True
} else {
    New-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -DisplayName 'OpenSSH Server (sshd)' -Enabled True `
        -Direction Inbound -Protocol TCP -Action Allow -LocalPort 22 -Profile Any | Out-Null
}
Get-NetConnectionProfile | Set-NetConnectionProfile -NetworkCategory Private -ErrorAction SilentlyContinue
$key = (Get-Content (Join-Path $here 'key.pub') -Raw).Trim()
$ak = 'C:\ProgramData\ssh\administrators_authorized_keys'
New-Item -Force -ItemType Directory C:\ProgramData\ssh | Out-Null
Set-Content -Path $ak -Value $key -Encoding ascii
icacls.exe $ak /inheritance:r /grant '*S-1-5-32-544:F' '*S-1-5-18:F' | Out-Null

Step "Console autologon as $UserName"
$wl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
Set-ItemProperty $wl AutoAdminLogon '1'
Set-ItemProperty $wl DefaultUserName $UserName
Set-ItemProperty $wl DefaultDomainName $env:COMPUTERNAME
Set-ItemProperty $wl DefaultPassword $TestPassword
Remove-ItemProperty $wl AutoLogonCount -ErrorAction SilentlyContinue

Step 'Done; restarting so the autologon starts the test user session'
Stop-Transcript | Out-Null
shutdown.exe /r /t 20 /c "vm-first-logon finished"
