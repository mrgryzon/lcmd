<#
.SYNOPSIS
  Installs the toolchain needed to build lcmd on Windows with MSVC (re-runnable).

.DESCRIPTION
  Run as Administrator in Windows PowerShell 5.1 or newer:

    powershell -ExecutionPolicy Bypass -File packaging\windows\setup-build-env.ps1

  Installs, skipping whatever is already present:
    - Visual Studio 2022 Build Tools (C++ workload, Windows SDK)
    - Python 3, Git for Windows, uv, MSYS2 (gvsbuild uses it as a build tool only)
    - the GTK 4 / libadwaita stack, built from source with gvsbuild
      (https://github.com/wingtk/gvsbuild) into $GtkBuildDir; the result
      is $GtkBuildDir\gtk\x64\release and is linked to $GtkPrefix
    - Rust (rustup, stable, host x86_64-pc-windows-msvc, clippy + rustfmt)
    - 7-Zip (the archive features run `7z`)
    - the .NET SDK and the WiX Toolset CLI (for the MSI package)
    - on Windows Server Core: the App Compatibility Feature on Demand
      (GUI components GTK apps need); this may require a reboot, which the
      script announces but does not perform unless -RebootIfNeeded is given.

  Everything is skipped when present, so a second run is quick. In particular
  a GTK tree restored from a cache into $GtkBuildDir\gtk\x64\release (what CI
  does, see .github/actions/windows-setup) is used as it is, without gvsbuild.

  The GTK build takes a long time (about an hour). The build itself must run in
  the environment set by env.ps1 (dot-source it):  . packaging\windows\env.ps1

  User, password and autologon of a test VM are NOT handled here; see
  setup-vm-user.ps1.

.PARAMETER GtkBuildDir    gvsbuild build directory (default C:\gtk-build).
.PARAMETER GtkPrefix      Directory junction to the finished GTK tree (default C:\gtk).
.PARAMETER GvsbuildArgs   Projects built by gvsbuild (default: gtk-stack.psd1).
.PARAMETER GvsbuildVersion gvsbuild version to install (default: gtk-stack.psd1).
.PARAMETER MsysRoot       MSYS2 install directory (default C:\msys64).
.PARAMETER DotnetRoot     .NET SDK install directory (default C:\Program Files\dotnet).
.PARAMETER WixToolPath    Directory for the WiX tool (default C:\dotnet-tools).
.PARAMETER Downloads      Scratch directory for installers (default $env:TEMP\lcmd-setup).
.PARAMETER SkipGtk        Do not build GTK (the slow part).
.PARAMETER SkipAppCompat  Do not install the Server Core App Compatibility FOD.
.PARAMETER RebootIfNeeded Restart the computer when a step needs it (then re-run the script).
#>
[CmdletBinding()]
param(
    [string]$GtkBuildDir = 'C:\gtk-build',
    [string]$GtkPrefix = 'C:\gtk',
    [string[]]$GvsbuildArgs,
    [string]$GvsbuildVersion,
    [string]$MsysRoot = 'C:\msys64',
    [string]$DotnetRoot = 'C:\Program Files\dotnet',
    [string]$WixToolPath = 'C:\dotnet-tools',
    [string]$Downloads = (Join-Path $env:TEMP 'lcmd-setup'),
    [switch]$SkipGtk,
    [switch]$SkipAppCompat,
    [switch]$RebootIfNeeded
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$NeedsReboot = $false

$stack = Import-PowerShellDataFile (Join-Path $PSScriptRoot 'gtk-stack.psd1')
if (-not $GvsbuildArgs) { $GvsbuildArgs = $stack.Projects }
if (-not $GvsbuildVersion) { $GvsbuildVersion = $stack.GvsbuildVersion }

function Write-Step([string]$Text) { Write-Host "==> $Text" }

function Download([string]$Url, [string]$Name) {
    New-Item -ItemType Directory -Force -Path $Downloads | Out-Null
    $target = Join-Path $Downloads $Name
    Write-Step "Downloading $Url"
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $target
    return $target
}

function Get-GithubAsset([string]$Repo, [string]$Pattern) {
    $release = Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/$Repo/releases/latest"
    $asset = $release.assets | Where-Object { $_.name -match $Pattern } | Select-Object -First 1
    if (-not $asset) { throw "No asset matching $Pattern in $Repo" }
    return $asset.browser_download_url
}

# Re-reads PATH from the registry so that tools installed above are found.
function Update-SessionPath {
    $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $user = [Environment]::GetEnvironmentVariable('Path', 'User')
    $env:Path = (($machine, $user) -join ';')
}

function Add-MachinePath([string]$Dir) {
    $current = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $parts = $current -split ';' | Where-Object { $_ }
    if ($parts -notcontains $Dir) {
        [Environment]::SetEnvironmentVariable('Path', (($parts + $Dir) -join ';'), 'Machine')
        Write-Step "Added $Dir to the machine PATH"
        # The next steps of a GitHub job do not read the machine's PATH again.
        if ($env:GITHUB_PATH) { Add-Content -Path $env:GITHUB_PATH -Value $Dir -Encoding ascii }
    }
    Update-SessionPath
}

function Invoke-Native([string]$Exe, [string[]]$Arguments, [int[]]$OkCodes = @(0)) {
    # Native tools write progress and notices to stderr; that is not an error here.
    $ErrorActionPreference = 'Continue'
    & $Exe @Arguments 2>&1 | ForEach-Object { "$_" } | Write-Host
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($OkCodes -notcontains $code) { throw "$Exe $($Arguments -join ' ') failed with exit code $code" }
    return $code
}

# --- Server Core App Compatibility FOD ---------------------------------------
if (-not $SkipAppCompat) {
    $isCore = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion').InstallationType -eq 'Server Core'
    if ($isCore) {
        $cap = Get-WindowsCapability -Online -Name 'ServerCore.AppCompatibility~~~~0.0.1.0'
        if ($cap.State -eq 'InstallPending') {
            Write-Step 'App Compatibility FOD installed, waiting for a reboot'
            $NeedsReboot = $true
        } elseif ($cap.State -ne 'Installed') {
            Write-Step 'Installing the Server Core App Compatibility Feature on Demand (large download)'
            # Over SSH (a network-type logon) DISM answers "Access is denied", so
            # run it as SYSTEM through a one-shot scheduled task and wait for it.
            $log = Join-Path $env:TEMP 'lcmd-fod.log'
            Remove-Item $log -ErrorAction SilentlyContinue
            $command = "`$r = Add-WindowsCapability -Online -Name ServerCore.AppCompatibility~~~~0.0.1.0; " +
                "'RestartNeeded=' + `$r.RestartNeeded | Out-File '$log' -Encoding ascii"
            $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -Command `"$command`""
            Register-ScheduledTask -TaskName 'lcmd-fod' -Action $action -User 'SYSTEM' -RunLevel Highest -Force | Out-Null
            Start-ScheduledTask -TaskName 'lcmd-fod'
            while ((Get-ScheduledTask -TaskName 'lcmd-fod').State -ne 'Ready') { Start-Sleep -Seconds 10 }
            Unregister-ScheduledTask -TaskName 'lcmd-fod' -Confirm:$false
            if ((Get-WindowsCapability -Online -Name 'ServerCore.AppCompatibility~~~~0.0.1.0').State -notin 'Installed', 'InstallPending') {
                throw 'Installing the App Compatibility FOD failed (needs internet access to Windows Update).'
            }
            if ((Test-Path $log) -and ((Get-Content $log) -match 'RestartNeeded=True')) { $NeedsReboot = $true }
        } else {
            Write-Step 'App Compatibility FOD already installed'
        }
    } else {
        Write-Step 'Not Server Core: App Compatibility FOD not needed'
    }
}

# --- Visual Studio Build Tools ------------------------------------------------
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$haveVs = (Test-Path $vswhere) -and (& $vswhere -products '*' -latest -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath)
if (-not $haveVs) {
    $installer = Download 'https://aka.ms/vs/17/release/vs_BuildTools.exe' 'vs_BuildTools.exe'
    Write-Step 'Installing Visual Studio 2022 Build Tools (C++ workload; takes a while)'
    $code = Invoke-Native $installer @('--quiet', '--wait', '--norestart', '--nocache',
        '--add', 'Microsoft.VisualStudio.Workload.VCTools', '--includeRecommended') @(0, 3010)
    if ($code -eq 3010) { $NeedsReboot = $true }
} else {
    Write-Step 'Visual Studio Build Tools already installed'
}

# --- Python, Git, 7-Zip, MSYS2, uv ----------------------------------------------
Update-SessionPath
if (-not (Get-Command python.exe -ErrorAction SilentlyContinue | Where-Object { $_.Source -notmatch 'WindowsApps' })) {
    $installer = Download 'https://www.python.org/ftp/python/3.12.10/python-3.12.10-amd64.exe' 'python-installer.exe'
    Write-Step 'Installing Python 3'
    Invoke-Native $installer @('/quiet', 'InstallAllUsers=1', 'PrependPath=1', 'Include_test=0') | Out-Null
    Update-SessionPath
}

if (-not (Get-Command git.exe -ErrorAction SilentlyContinue)) {
    $installer = Download (Get-GithubAsset 'git-for-windows/git' '64-bit\.exe$') 'git-installer.exe'
    Write-Step 'Installing Git for Windows'
    Invoke-Native $installer @('/VERYSILENT', '/NORESTART', '/SUPPRESSMSGBOXES') | Out-Null
    Update-SessionPath
}

if (-not (Test-Path 'C:\Program Files\7-Zip\7z.exe')) {
    $installer = Download (Get-GithubAsset 'ip7z/7zip' '^7z\d+-x64\.msi$') '7zip.msi'
    Write-Step 'Installing 7-Zip'
    Invoke-Native 'msiexec.exe' @('/i', $installer, '/qn', '/norestart') | Out-Null
}
Add-MachinePath 'C:\Program Files\7-Zip'

if (-not (Test-Path (Join-Path $MsysRoot 'usr\bin\bash.exe'))) {
    $installer = Download 'https://github.com/msys2/msys2-installer/releases/latest/download/msys2-x86_64-latest.exe' 'msys2-installer.exe'
    Write-Step "Installing MSYS2 into $MsysRoot (only used by gvsbuild as a build tool)"
    Invoke-Native $installer @('in', '--confirm-command', '--accept-messages', '--root', $MsysRoot) | Out-Null
}

# uv runs gvsbuild; keep its tools in a fixed place instead of a user profile.
# Both are installed only when GTK has to be built (see the GTK section below).
$uvDir = 'C:\gvs-tools'
$env:UV_TOOL_DIR = Join-Path $uvDir 'tools'
$env:UV_TOOL_BIN_DIR = Join-Path $uvDir 'bin'
$gtkRelease = Join-Path $GtkBuildDir 'gtk\x64\release'
$gtkBuilt = Test-Path (Join-Path $gtkRelease 'lib\pkgconfig\libadwaita-1.pc')
if (-not $SkipGtk -and -not $gtkBuilt) {
    $gvsbuild = Join-Path $env:UV_TOOL_BIN_DIR 'gvsbuild.exe'
    $installed = (Test-Path $gvsbuild) -and (Test-Path (Join-Path $env:UV_TOOL_DIR "gvsbuild\Lib\site-packages\gvsbuild-$GvsbuildVersion.dist-info"))
    if (-not $installed) {
        Write-Step "Installing uv and gvsbuild $GvsbuildVersion"
        Invoke-Native 'python.exe' @('-m', 'pip', 'install', '--upgrade', 'uv') | Out-Null
        Invoke-Native 'python.exe' @('-m', 'uv', 'tool', 'install', '--force', "gvsbuild==$GvsbuildVersion") | Out-Null
    }
}

# --- Rust ---------------------------------------------------------------------
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustup = Join-Path $cargoHome 'bin\rustup.exe'
if (-not (Test-Path $rustup)) {
    $init = Download 'https://win.rustup.rs/x86_64' 'rustup-init.exe'
    Write-Step 'Installing Rust (stable, x86_64-pc-windows-msvc)'
    Invoke-Native $init @('-y', '--default-host', 'x86_64-pc-windows-msvc', '--default-toolchain', 'stable',
        '--profile', 'minimal', '-c', 'clippy', '-c', 'rustfmt', '--no-modify-path') | Out-Null
}
Add-MachinePath (Join-Path $cargoHome 'bin')
Invoke-Native $rustup @('set', 'default-host', 'x86_64-pc-windows-msvc') | Out-Null
Invoke-Native $rustup @('component', 'add', 'clippy', 'rustfmt') | Out-Null

# --- .NET SDK and WiX ---------------------------------------------------------
$dotnet = Join-Path $DotnetRoot 'dotnet.exe'
$haveSdk = (Test-Path $dotnet) -and ((& $dotnet --list-sdks) -match '^[89]\.|^\d\d\.')
if (-not $haveSdk) {
    $script = Download 'https://dot.net/v1/dotnet-install.ps1' 'dotnet-install.ps1'
    Write-Step 'Installing the .NET 8 SDK'
    & $script -Channel 8.0 -InstallDir $DotnetRoot -NoPath
}
Add-MachinePath $DotnetRoot
[Environment]::SetEnvironmentVariable('DOTNET_CLI_TELEMETRY_OPTOUT', '1', 'Machine')
$env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
$env:DOTNET_NOLOGO = '1'

# WiX 6: `cargo xtask dist-msi` needs major 6. WiX 7 refuses to run until the
# Open Source Maintenance Fee EULA is accepted, which this script never does.
$wix = Join-Path $WixToolPath 'wix.exe'
# `dotnet tool list` fails (and Windows PowerShell 5.1 turns that into a terminating
# error) when the tool directory does not exist yet.
$wixListed = if (Test-Path $WixToolPath) { (& $dotnet tool list --tool-path $WixToolPath 2>$null | Out-String) } else { '' }
$wixMajor = if ($wixListed -match '(?m)^wix\s+(\d+)\.') { [int]$Matches[1] } else { 0 }
if (-not (Test-Path $wix)) {
    Write-Step 'Installing the WiX Toolset CLI 6'
    Invoke-Native $dotnet @('tool', 'install', 'wix', '--version', '6.*', '--tool-path', $WixToolPath)
} elseif ($wixMajor -eq 6) {
    Invoke-Native $dotnet @('tool', 'update', 'wix', '--version', '6.*', '--tool-path', $WixToolPath)
} else {
    Write-Step "Replacing WiX $wixMajor by WiX 6"
    Invoke-Native $dotnet @('tool', 'uninstall', 'wix', '--tool-path', $WixToolPath)
    Invoke-Native $dotnet @('tool', 'install', 'wix', '--version', '6.*', '--tool-path', $WixToolPath)
}
Add-MachinePath $WixToolPath

# --- GTK 4 and libadwaita (gvsbuild) --------------------------------------------
if (-not $SkipGtk) {
    if (-not $gtkBuilt) {
        Write-Step "Building GTK with gvsbuild into $GtkBuildDir (about an hour)"
        # gvsbuild finds Visual Studio and MSYS2 itself; run it from a VS developer environment.
        $arguments = @('build', '--configuration', 'release', '--build-dir', $GtkBuildDir, '--vs-ver', 'vs2022') + $GvsbuildArgs
        Invoke-Native (Join-Path $env:UV_TOOL_BIN_DIR 'gvsbuild.exe') $arguments | Out-Null
    } else {
        Write-Step 'GTK and libadwaita already built'
    }
    if (-not (Test-Path $GtkPrefix)) {
        New-Item -ItemType Junction -Path $GtkPrefix -Target $gtkRelease | Out-Null
    }
}

# --- Summary ------------------------------------------------------------------
Write-Step 'Installed versions'
# env.ps1 must look into the prefix of this run, not into the default C:\gtk.
$env:LCMD_GTK_DIR = $GtkPrefix
& (Join-Path $PSScriptRoot 'env.ps1')
& (Join-Path $GtkPrefix 'bin\pkgconf.exe') --modversion gtk4 libadwaita-1
& (Join-Path $cargoHome 'bin\rustc.exe') -V
& (Join-Path $cargoHome 'bin\cargo.exe') -V
& (Join-Path $WixToolPath 'wix.exe') --version

if ($NeedsReboot) {
    Write-Warning 'A reboot is required to finish an installation (App Compatibility FOD or Build Tools).'
    if ($RebootIfNeeded) { Restart-Computer -Force } else { Write-Host 'Reboot, then run this script once more.' }
}
