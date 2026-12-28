<#
.SYNOPSIS
    Runs lcmd's tests on Windows (the counterpart of tools/test-in-container.sh).

.DESCRIPTION
    Builds the test binaries of the workspace (`cargo test --no-run`) and runs
    them: every normal test binary in one process, or with -Ignored the
    #[ignore] GUI tests, each in its own process (GTK can only be initialised
    once per process) with a fresh temporary directory. The GUI tests need an
    interactive desktop session: a GitHub `windows-latest` runner has one; over
    ssh, GTK crashes with 0xC0000005 (see packaging/windows/README.md).

    Run it from a build shell (Rust, Visual Studio and GTK on PATH, as set up
    by `. packaging\windows\env.ps1`) as a normal user, not an administrator:
    administrators bypass permission checks some tests rely on.

.PARAMETER Ignored
    Run the #[ignore] GUI tests instead of the normal tests.

.PARAMETER Filter
    Only tests whose name contains this text.

.PARAMETER BuildEnv
    Dot-source packaging\windows\env.ps1 first (use on a host set up with
    packaging\windows\setup-build-env.ps1; not needed in a prepared shell).

.PARAMETER TestList
    File with the test binaries (one "crate directory|executable" per line).
    Written after a build; with -NoBuild it is read instead, so the binaries
    can be built by one user and run by another.
    Default: target\test-binaries.txt.

.PARAMETER NoBuild
    Do not build; run the binaries listed in -TestList.

.PARAMETER TimeoutSeconds
    Per-process time limit for the GUI tests (default 300).

.EXAMPLE
    tools\test-windows.ps1
    tools\test-windows.ps1 -Filter mask
    tools\test-windows.ps1 -Ignored -Filter viewer
#>
[CmdletBinding()]
param(
    [switch]$Ignored,
    [string]$Filter = '',
    [switch]$BuildEnv,
    [string]$TestList = '',
    [switch]$NoBuild,
    [int]$TimeoutSeconds = 300
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $TestList) { $TestList = Join-Path $repo 'target\test-binaries.txt' }

if ($BuildEnv) { . (Join-Path $repo 'packaging\windows\env.ps1') }

# A full drive fails builds and tests in ways that do not say so.
try {
    $buildDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { $repo }
    $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot([IO.Path]::GetFullPath($buildDir)))
    $free = [math]::Round($drive.AvailableFreeSpace / 1GB, 1)
    Write-Host ">> Free space on the build drive $($drive.Name): $free GB"
    if ($free -lt 20) { Write-Warning "less than 20 GB free on the build drive $($drive.Name)" }
} catch {
    Write-Host ">> Free space on the build drive: unknown ($_)"
}

if (-not $NoBuild) {
    Write-Host '>> Building test binaries'
    Push-Location $repo
    # Windows PowerShell 5.1 turns native stderr output into errors.
    $ErrorActionPreference = 'Continue'
    try {
        $json = cargo test --workspace --locked --no-run --message-format=json 2>$null
        if ($LASTEXITCODE -ne 0) {
            throw 'cargo test --no-run failed (run it without the script to see why)'
        }
    } finally { Pop-Location; $ErrorActionPreference = 'Stop' }
    $lines = foreach ($line in $json) {
        if (-not $line.StartsWith('{')) { continue }
        $message = $line | ConvertFrom-Json
        if ($message.reason -eq 'compiler-artifact' -and $message.executable -and $message.profile.test) {
            '{0}|{1}' -f (Split-Path $message.manifest_path), $message.executable
        }
    }
    if (-not $lines) { throw 'no test binaries were built' }
    New-Item -ItemType Directory -Force (Split-Path $TestList) | Out-Null
    $lines | Set-Content -Encoding ascii $TestList
}
if (-not (Test-Path $TestList)) { throw "test list $TestList not found (build first)" }
$binaries = Get-Content $TestList | Where-Object { $_ } | ForEach-Object {
    $dir, $exe = $_ -split '\|', 2
    [pscustomobject]@{ Dir = $dir; Exe = $exe }
}

# The mouse pointer stays where an earlier test or a scenario left it, and GTK
# gives the focus (or opens a menu) for the item under it when a window appears
# there (f9_focuses_first_menu_item failed 6 times in 10 with the pointer over the
# menu bar). Xvfb has no such leftovers; here every GUI test starts with the
# pointer in the bottom right corner of the screen.
function Move-PointerAway {
    try {
        if (-not ('LcmdPointer' -as [type])) {
            Add-Type -TypeDefinition 'using System.Runtime.InteropServices; public static class LcmdPointer { [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y); [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index); }'
        }
        $null = [LcmdPointer]::SetCursorPos([LcmdPointer]::GetSystemMetrics(0) - 1, [LcmdPointer]::GetSystemMetrics(1) - 1)
    } catch { }
}

$scratch = Join-Path ([IO.Path]::GetTempPath()) ('lcmd-test-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $scratch | Out-Null
$failed = $false
$passed = 0
$skipped = @()
$originalTemp = @{ USERPROFILE = $env:USERPROFILE; APPDATA = $env:APPDATA; LOCALAPPDATA = $env:LOCALAPPDATA
    TEMP = $env:TEMP; TMP = $env:TMP; GTK_A11Y = $env:GTK_A11Y; ADW_DEBUG_HIGH_CONTRAST = $env:ADW_DEBUG_HIGH_CONTRAST }

# Runs one test process with a time limit; returns the exit code (-1 on timeout).
function Invoke-Test([string]$Exe, [string[]]$Arguments, [string]$Dir, [string]$Log, [int]$Seconds) {
    $out = "$Log.out"; $err = "$Log.err"
    $start = @{
        FilePath = $Exe; WorkingDirectory = $Dir; NoNewWindow = $true; PassThru = $true
        RedirectStandardOutput = $out; RedirectStandardError = $err
    }
    if ($Arguments) { $start.ArgumentList = $Arguments }
    $process = Start-Process @start
    $null = $process.Handle  # keeps the exit code available after WaitForExit
    if (-not $process.WaitForExit($Seconds * 1000)) {
        $process.Kill()
        $process.WaitForExit()
        $code = -1
    } else {
        $code = $process.ExitCode
    }
    Get-Content $out, $err -ErrorAction SilentlyContinue | Set-Content -Encoding utf8 $Log
    return $code
}

try {
    foreach ($binary in $binaries) {
        $name = [IO.Path]::GetFileNameWithoutExtension($binary.Exe)
        if ($Ignored) {
            $ErrorActionPreference = 'Continue'
            # The pipeline makes PowerShell wait and read the output: a release
            # binary is a GUI program, and `$x = & it` captures nothing from one.
            $listing = & $binary.Exe --ignored --list --format terse 2>$null |
                ForEach-Object { $_ }
            $ErrorActionPreference = 'Stop'
            $tests = @($listing | ForEach-Object { if ($_ -match '^(.+): test$') { $Matches[1] } } |
                Where-Object { $_.Contains($Filter) })
            foreach ($test in $tests) {
                # A fresh temporary directory and configuration per process.
                $run = Join-Path $scratch ([Guid]::NewGuid().ToString('N'))
                New-Item -ItemType Directory -Force "$run\tmp" | Out-Null
                $env:TEMP = "$run\tmp"; $env:TMP = "$run\tmp"
                $env:XDG_CONFIG_HOME = "$run\config"; $env:XDG_DATA_HOME = "$run\data"
                $env:XDG_CACHE_HOME = "$run\cache"; $env:XDG_STATE_HOME = "$run\state"
                # Windows takes no notice of those: the known folders for
                # application data follow %USERPROFILE%. Without this the tests
                # share the user's own (and put their plugins there).
                New-Item -ItemType Directory -Force "$run\profile\AppData\Roaming", "$run\profile\AppData\Local" | Out-Null
                # Windows reports a user folder only when it exists.
                foreach ($folder in 'Desktop', 'Documents', 'Downloads', 'Music', 'Pictures', 'Videos') {
                    New-Item -ItemType Directory -Force "$run\profile\$folder" | Out-Null
                }
                $env:USERPROFILE = "$run\profile"
                $env:APPDATA = "$run\profile\AppData\Roaming"; $env:LOCALAPPDATA = "$run\profile\AppData\Local"
                $log = Join-Path $run 'log.txt'
                Move-PointerAway
                # As tools/test-in-container.sh: the accessibility audits need GTK's
                # test accessibility backend, the *_high_contrast_* tests
                # libadwaita's high-contrast style.
                $env:GTK_A11Y = if ($test -like '*a11y_audit*') { 'test' } else { $originalTemp.GTK_A11Y }
                $env:ADW_DEBUG_HIGH_CONTRAST = if ($test -like '*high_contrast*') { '1' } else { $originalTemp.ADW_DEBUG_HIGH_CONTRAST }
                $code = Invoke-Test $binary.Exe @($test, '--exact', '--ignored', '--test-threads=1') `
                    $binary.Dir $log $TimeoutSeconds
                # A test that lacks what it needs says so and returns.
                $skip = Get-Content $log -ErrorAction SilentlyContinue |
                    Where-Object { $_ -match '^SKIPPED: ' } | Select-Object -First 1
                if ($code -eq 0 -and $skip) {
                    Write-Host "SKIP $test ($($skip.Substring(9)))"
                    $skipped += $test
                } elseif ($code -eq 0) {
                    $passed++
                    Write-Host "PASS $test"
                } else {
                    $reason = if ($code -eq -1) { "timeout after $TimeoutSeconds s" } else { "exit code $code" }
                    Write-Host "FAIL $test ($reason)"
                    Get-Content $log -ErrorAction SilentlyContinue | Select-Object -Last 40 |
                        ForEach-Object { Write-Host "     $_" }
                    $failed = $true
                }
                $env:TEMP = $originalTemp.TEMP; $env:TMP = $originalTemp.TMP
                $env:USERPROFILE = $originalTemp.USERPROFILE
                $env:APPDATA = $originalTemp.APPDATA; $env:LOCALAPPDATA = $originalTemp.LOCALAPPDATA
                $env:GTK_A11Y = $originalTemp.GTK_A11Y
                $env:ADW_DEBUG_HIGH_CONTRAST = $originalTemp.ADW_DEBUG_HIGH_CONTRAST
            }
        } else {
            Write-Host "== $name"
            $arguments = @()
            if ($Filter) { $arguments += $Filter }
            $log = Join-Path $scratch "$name.log"
            $code = Invoke-Test $binary.Exe $arguments $binary.Dir $log 3600
            $skipped += @(Get-Content $log | Where-Object { $_ -match '^SKIPPED: ' })
            Get-Content $log | Select-String '^test result|\.\.\. FAILED|panicked|^SKIPPED: ' | ForEach-Object { Write-Host "   $_" }
            if ($code -ne 0) {
                Write-Host "   !! exit status $code"
                $failed = $true
                # What the failed tests printed, as tools/test-in-container.sh shows it.
                $lines = @(Get-Content -Encoding UTF8 $log -ErrorAction SilentlyContinue)
                $first = [Array]::IndexOf($lines, 'failures:')
                if ($first -lt 0) { $first = [Math]::Max(0, $lines.Count - 40) }
                $lines | Select-Object -Skip $first -First 200 | ForEach-Object { Write-Host "     | $_" }
            }
        }
    }
} finally {
    $env:TEMP = $originalTemp.TEMP; $env:TMP = $originalTemp.TMP
    $env:USERPROFILE = $originalTemp.USERPROFILE
    $env:APPDATA = $originalTemp.APPDATA; $env:LOCALAPPDATA = $originalTemp.LOCALAPPDATA
    Remove-Item -Recurse -Force $scratch -ErrorAction SilentlyContinue
}
if ($Ignored) { Write-Host ">> $passed tests passed, $($skipped.Count) skipped" }
if ($skipped) {
    Write-Host '>> Skipped, not counted as passed:'
    $skipped | ForEach-Object { Write-Host "   $_" }
}
if ($failed) { exit 1 }
