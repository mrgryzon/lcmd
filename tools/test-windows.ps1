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

.PARAMETER Part
    With -Ignored: K/N runs the K-th of N parts of the GUI tests, to run the
    parts at the same time on N computers (never on one desktop, where the
    tests fight for the focus and the pointer). The tests are sorted by name
    and every N-th belongs to a part, so tests with a common name, which tend
    to take similarly long, are spread; -Filter applies first. An empty part
    is an error.

.PARAMETER List
    With -Ignored: print the names of the tests that would run, one per line,
    and run none. Lines that start with ">>" are not test names.

.PARAMETER Handoff
    Build, then copy into this folder what another computer needs to run the
    GUI tests of this build, and run none: the test programs that have such
    tests, the programs built beside them, the compiled translations and
    gui-test-binaries.txt (the -TestList for them). The files keep their places
    in the target folder: copy the folder over the target folder of a checkout
    of the same commit at the same path, then use -NoBuild -TestList.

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
    tools\test-windows.ps1 -Ignored -NoBuild -Part 2/4
#>
[CmdletBinding()]
param(
    [switch]$Ignored,
    [string]$Filter = '',
    [switch]$BuildEnv,
    [string]$TestList = '',
    [switch]$NoBuild,
    [int]$TimeoutSeconds = 300,
    [string]$Part = '',
    [switch]$List,
    [string]$Handoff = ''
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $TestList) { $TestList = Join-Path $repo 'target\test-binaries.txt' }

$partNumber = 1
$partCount = 1
if ($PSBoundParameters.ContainsKey('Part')) {
    if (-not $Ignored) { throw '-Part needs -Ignored' }
    if ($Part -notmatch '^([0-9]{1,4})/([0-9]{1,4})$') { throw "-Part must be K/N, such as 2/4, not '$Part'" }
    $partNumber = [int]$Matches[1]
    $partCount = [int]$Matches[2]
    if ($partNumber -lt 1 -or $partNumber -gt $partCount) { throw "-Part $Part`: K must be from 1 to N" }
}
if ($List -and -not $Ignored) { throw '-List needs -Ignored' }
if ($Handoff -and ($NoBuild -or $Ignored -or $Filter)) {
    throw '-Handoff builds and copies only: it takes none of -NoBuild, -Ignored and -Filter'
}

if ($BuildEnv) { . (Join-Path $repo 'packaging\windows\env.ps1') }

# A full drive fails builds and tests in ways that do not say so.
if (-not $List) { try {
    $buildDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { $repo }
    $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot([IO.Path]::GetFullPath($buildDir)))
    $free = [math]::Round($drive.AvailableFreeSpace / 1GB, 1)
    Write-Host ">> Free space on the build drive $($drive.Name): $free GB"
    if ($free -lt 20) { Write-Warning "less than 20 GB free on the build drive $($drive.Name)" }
} catch {
    Write-Host ">> Free space on the build drive: unknown ($_)"
} }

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

# The names of the #[ignore] tests of one test program. A program that cannot say
# (a DLL is missing, say) must not count as one without tests.
function Get-IgnoredTests([string]$Exe) {
    if (-not (Test-Path -LiteralPath $Exe)) { throw "test program $Exe not found (build first)" }
    $ErrorActionPreference = 'Continue'
    # The pipeline makes PowerShell wait and read the output: a release binary
    # is a GUI program, and `$x = & it` captures nothing from one.
    $listing = & $Exe --ignored --list --format terse 2>$null | ForEach-Object { $_ }
    if ($LASTEXITCODE -ne 0) { throw "cannot list the tests of $Exe (exit status $LASTEXITCODE)" }
    $listing | ForEach-Object { if ($_ -match '^(.+): test\r?$') { $Matches[1] } }
}

if ($Handoff) {
    $destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Handoff)
    $gui = @($binaries | Where-Object { @(Get-IgnoredTests $_.Exe).Count -gt 0 })
    if (-not $gui) { throw 'no test program has GUI tests' }
    # Asked of cargo: where in it the test programs are depends on its version.
    Push-Location $repo
    $ErrorActionPreference = 'Continue'
    try {
        $metadata = cargo metadata --no-deps --locked --format-version 1 2>$null
        if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed (run it without the script to see why)' }
    } finally { Pop-Location; $ErrorActionPreference = 'Stop' }
    $target = ($metadata | ConvertFrom-Json).target_directory
    $debug = Join-Path $target 'debug'
    $files = @($gui | ForEach-Object { $_.Exe })
    # Programs that tests start, such as lcmd and its helpers.
    $files += @(Get-ChildItem -LiteralPath $debug -File | Where-Object { $_.Name -like '*.exe' } |
        ForEach-Object { $_.FullName })
    # The translations: the test programs hold the path of this folder.
    $locales = @(foreach ($line in $json) {
        if (-not $line.StartsWith('{')) { continue }
        $message = $line | ConvertFrom-Json
        if ($message.reason -eq 'build-script-executed' -and $message.package_id -match 'lcmd-app[#@ ]') {
            Join-Path $message.out_dir 'locale'
        }
    })
    if (-not $locales) { throw 'the translations of lcmd-app were not found' }
    foreach ($locale in $locales) {
        $files += @(Get-ChildItem -LiteralPath $locale -Recurse -File | ForEach-Object { $_.FullName })
    }
    if (Test-Path -LiteralPath $destination) { Remove-Item -Recurse -Force $destination }
    New-Item -ItemType Directory -Force $destination | Out-Null
    $bytes = 0
    foreach ($file in $files) {
        if (-not $file.StartsWith("$target\", [StringComparison]::OrdinalIgnoreCase)) {
            throw "$file is not in the target folder $target"
        }
        $copy = Join-Path $destination $file.Substring($target.Length + 1)
        New-Item -ItemType Directory -Force (Split-Path $copy) | Out-Null
        Copy-Item -LiteralPath $file -Destination $copy
        $bytes += (Get-Item -LiteralPath $file).Length
    }
    $gui | ForEach-Object { '{0}|{1}' -f $_.Dir, $_.Exe } |
        Set-Content -Encoding ascii (Join-Path $destination 'gui-test-binaries.txt')
    Write-Host ">> Copied $($files.Count) files, $([math]::Round($bytes / 1MB)) MB, to $destination"
    exit 0
}

# The GUI tests to run, over all programs: sorted by name the same way on every
# computer (by code points), then every N-th of them.
if ($Ignored) {
    $tests = @(foreach ($binary in $binaries) {
        foreach ($test in Get-IgnoredTests $binary.Exe) {
            if ($test.Contains($Filter)) {
                [pscustomobject]@{ Test = $test; Binary = $binary }
            }
        }
    })
    $sorted = [Collections.Generic.SortedList[string, object]]::new([StringComparer]::Ordinal)
    foreach ($item in $tests) {
        $program = "$(Split-Path $item.Binary.Dir -Leaf)`t$(Split-Path $item.Binary.Exe -Leaf)"
        # A tab sorts before every character of a name.
        $sorted.Add("$($item.Test)`t$program", $item)
    }
    $tests = @($sorted.Values)
    $total = $tests.Count
    if ($PSBoundParameters.ContainsKey('Part')) {
        $tests = @(for ($i = $partNumber - 1; $i -lt $total; $i += $partCount) { $tests[$i] })
        if (-not $tests) { throw "part $Part is empty: there are $total tests" }
        Write-Host ">> Part $Part`: $($tests.Count) of $total tests"
    }
    if ($List) {
        $tests | ForEach-Object { Write-Output $_.Test }
        exit 0
    }
}

$scratch = Join-Path ([IO.Path]::GetTempPath()) ('lcmd-test-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $scratch | Out-Null
$failed = $false
$passed = 0
$skipped = @()
$failures = @()
$durations = @()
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
    if ($Ignored) {
        foreach ($item in $tests) {
            $test = $item.Test
            $binary = $item.Binary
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
            $watch = [Diagnostics.Stopwatch]::StartNew()
            $code = Invoke-Test $binary.Exe @($test, '--exact', '--ignored', '--test-threads=1') `
                $binary.Dir $log $TimeoutSeconds
            $seconds = [math]::Round($watch.Elapsed.TotalSeconds, 1)
            $durations += [pscustomobject]@{ Test = $test; Seconds = $seconds }
            $long = if ($seconds -gt 15) { " [$seconds s]" } else { '' }
            # A test that lacks what it needs says so and returns.
            $skip = Get-Content $log -ErrorAction SilentlyContinue |
                Where-Object { $_ -match '^SKIPPED: ' } | Select-Object -First 1
            if ($code -eq 0 -and $skip) {
                Write-Host "SKIP $test ($($skip.Substring(9)))$long"
                $skipped += $test
            } elseif ($code -eq 0) {
                $passed++
                Write-Host "PASS $test$long"
            } else {
                $reason = if ($code -eq -1) { "timeout after $TimeoutSeconds s" } else { "exit code $code" }
                Write-Host "FAIL $test ($reason)$long"
                $failures += "$test ($reason)"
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
        foreach ($binary in $binaries) {
            $name = [IO.Path]::GetFileNameWithoutExtension($binary.Exe)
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
if ($Ignored) { Write-Host ">> $passed tests passed, $($failures.Count) failed, $($skipped.Count) skipped" }
if ($skipped) {
    Write-Host '>> Skipped, not counted as passed:'
    $skipped | ForEach-Object { Write-Host "   $_" }
}
if ($Ignored) {
    $slowest = @($durations | Sort-Object Seconds -Descending | Select-Object -First 10)
    Write-Host '>> The slowest tests:'
    $slowest | ForEach-Object { Write-Host "   $($_.Seconds) s  $($_.Test)" }
    if ($failures) {
        Write-Host '>> Failed:'
        $failures | ForEach-Object { Write-Host "   $_" }
    }
    # A GitHub job shows this on the page of its run.
    if ($env:GITHUB_STEP_SUMMARY) {
        $title = if ($PSBoundParameters.ContainsKey('Part')) { "GUI tests, part $Part" } else { 'GUI tests' }
        $summary = @("### $title", '', "$passed passed, $($failures.Count) failed, $($skipped.Count) skipped", '')
        if ($failures) { $summary += @('Failed:', '') + @($failures | ForEach-Object { "- $_" }) + '' }
        $summary += @('Slowest:', '') + @($slowest | ForEach-Object { "- $($_.Seconds) s $($_.Test)" })
        $summary | Add-Content -Encoding utf8 $env:GITHUB_STEP_SUMMARY
    }
}
if ($failed) { exit 1 }
