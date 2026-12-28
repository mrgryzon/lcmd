<#
.SYNOPSIS
  Sets up a PowerShell session for building lcmd on Windows (MSVC). Dot-source it:

    . packaging\windows\env.ps1

  Needs the toolchain from setup-build-env.ps1. It
    - loads the Visual Studio x64 developer environment (cl, link, LIB, INCLUDE),
    - puts the GTK prefix (default C:\gtk, from gvsbuild) first on PATH and adds
      its lib/include directories to LIB/INCLUDE (as the gtk-rs book describes),
    - sets PKG_CONFIG / PKG_CONFIG_PATH for the pkg-config crates,
    - selects the stable x86_64-pc-windows-msvc Rust toolchain.
  Override the GTK location with $env:LCMD_GTK_DIR before dot-sourcing.
#>
Set-StrictMode -Version Latest

$gtk = if ($env:LCMD_GTK_DIR) { $env:LCMD_GTK_DIR } else { 'C:\gtk' }
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }

# Visual Studio developer environment.
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -products '*' -latest -property installationPath
if (-not $vs) { throw 'Visual Studio Build Tools not found; run setup-build-env.ps1' }
$vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
cmd /c "`"$vcvars`" >nul && set" | ForEach-Object {
    if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}

$env:Path = (Join-Path $gtk 'bin') + ';' + (Join-Path $cargoHome 'bin') + ';' + $env:Path
$env:LIB = (Join-Path $gtk 'lib') + ';' + $env:LIB
$env:INCLUDE = ((@('include', 'include\cairo', 'include\glib-2.0', 'include\gobject-introspection-1.0', 'lib\glib-2.0\include') |
    ForEach-Object { Join-Path $gtk $_ }) -join ';') + ';' + $env:INCLUDE
# gettext-sys links the libintl of the GTK prefix (intl.lib / intl.dll) instead of
# building gettext from source.
$env:GETTEXT_DIR = $gtk
$env:PKG_CONFIG_PATH = Join-Path $gtk 'lib\pkgconfig'
$pkgconf = @('pkgconf.exe', 'pkg-config.exe') | ForEach-Object { Join-Path $gtk "bin\$_" } | Where-Object { Test-Path $_ } | Select-Object -First 1
if ($pkgconf) { $env:PKG_CONFIG = $pkgconf }
$env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
