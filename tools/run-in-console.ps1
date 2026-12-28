<#
.SYNOPSIS
    Runs a command in a user's interactive console session and waits for it.

.DESCRIPTION
    GTK crashes (0xC0000005) in processes started from a non-interactive
    session such as ssh or a service, so the GUI tests of
    tools/test-windows.ps1 must run in a logon session with a desktop. On a
    development VM that session is the console autologon of the test user (see
    packaging/windows/setup-vm-user.ps1); this script starts a command there
    through a scheduled task, waits, prints the output and removes the task.
    Run it as an administrator (registering a task for another user needs it).
    A GitHub `windows-latest` runner has an interactive session already and
    does not need it.

.PARAMETER Command
    PowerShell command line to run (its output is collected in -Log).

.PARAMETER User
    The user whose console session runs it (default lcmdtest).

.PARAMETER Path
    Directories put in front of PATH for the command (for example C:\gtk\bin).

.PARAMETER Log
    Output file (default: a file in the system temp directory, which the user
    must be able to write).

.PARAMETER TimeoutMinutes
    Give up (and stop the task) after this long (default 120).

.PARAMETER Highest
    Run elevated (RunLevel Highest). Only meaningful for a user who is an
    administrator and was logged on after becoming one (a split token).

.EXAMPLE
    tools\run-in-console.ps1 -Path C:\gtk\bin `
        -Command 'C:\src\lcmd\tools\test-windows.ps1 -NoBuild -Ignored -Filter viewer'
#>
param(
    [Parameter(Mandatory)][string]$Command,
    [string]$User = 'lcmdtest',
    [string[]]$Path = @(),
    [string]$Log = (Join-Path $env:SystemRoot 'Temp\lcmd-console.log'),
    [int]$TimeoutMinutes = 120,
    [switch]$Highest
)

$ErrorActionPreference = 'Stop'
$name = 'lcmd-console-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$prefix = if ($Path) { '$env:Path = ''' + ($Path -join ';') + ';'' + $env:Path; ' } else { '' }
$inner = "$prefix& { $Command } *>&1 | Out-File -Encoding utf8 '$Log'; exit `$LASTEXITCODE"
$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
Remove-Item $Log -ErrorAction SilentlyContinue
# Create the log first so the user can write to it whoever owns the directory.
New-Item -ItemType File $Log -Force | Out-Null
icacls $Log /grant "${User}:(M)" | Out-Null

$action = New-ScheduledTaskAction -Execute 'powershell.exe' `
    -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -EncodedCommand $encoded"
$principal = New-ScheduledTaskPrincipal -UserId $User -LogonType Interactive -RunLevel $(if ($Highest) { 'Highest' } else { 'Limited' })
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes $TimeoutMinutes)
Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings | Out-Null
try {
    Start-ScheduledTask -TaskName $name
    $deadline = (Get-Date).AddMinutes($TimeoutMinutes)
    Start-Sleep -Seconds 2
    while ((Get-ScheduledTask -TaskName $name).State -eq 'Running') {
        if ((Get-Date) -gt $deadline) {
            Stop-ScheduledTask -TaskName $name
            Write-Warning "timeout after $TimeoutMinutes minutes"
            break
        }
        Start-Sleep -Seconds 3
    }
    $result = (Get-ScheduledTaskInfo -TaskName $name).LastTaskResult
} finally {
    Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue
}
Get-Content $Log
exit $result
