<#
.SYNOPSIS
  VM-ONLY: sets the resolution and the display scaling of the interactive
  session. Run it in that session (tools\run-in-console.ps1, as lcmdtest), not
  over plain ssh. Needs the QXL display driver (qxldod from the virtio-win
  ISO); the basic display adapter offers one mode.

.EXAMPLE
  vm-display.ps1 -Width 1920 -Height 1080 -ScalePercent 125   # sign out and in afterwards for the scale
#>
param(
    [int]$Width = 1920,
    [int]$Height = 1080,
    [ValidateSet(100, 125, 150, 175, 200)][int]$ScalePercent = 0
)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class LcmdDisplay {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Ansi)]
    public struct DEVMODE {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
        public short dmSpecVersion, dmDriverVersion, dmSize, dmDriverExtra;
        public int dmFields;
        public int dmPositionX, dmPositionY, dmDisplayOrientation, dmDisplayFixedOutput;
        public short dmColor, dmDuplex, dmYResolution, dmTTOption, dmCollate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
        public short dmLogPixels;
        public int dmBitsPerPel, dmPelsWidth, dmPelsHeight, dmDisplayFlags, dmDisplayFrequency;
        public int dmICMMethod, dmICMIntent, dmMediaType, dmDitherType, dmReserved1, dmReserved2, dmPanningWidth, dmPanningHeight;
    }
    [DllImport("user32.dll", CharSet = CharSet.Ansi)] public static extern bool EnumDisplaySettings(string dev, int mode, ref DEVMODE dm);
    [DllImport("user32.dll", CharSet = CharSet.Ansi)] public static extern int ChangeDisplaySettings(ref DEVMODE dm, int flags);
}
'@
$dev = '\\.\DISPLAY1'   # the primary display
$dm = New-Object LcmdDisplay+DEVMODE
$dm.dmSize = [Runtime.InteropServices.Marshal]::SizeOf($dm)
if ($Width -gt 0) {
    $i = 0; $found = $false
    while ([LcmdDisplay]::EnumDisplaySettings($dev, $i, [ref]$dm)) {
        if ($dm.dmPelsWidth -eq $Width -and $dm.dmPelsHeight -eq $Height -and $dm.dmBitsPerPel -eq 32) { $found = $true; break }
        $i++
    }
    if (-not $found) { Write-Host ("Modes: " + ((0..($i-1) | % { $null = [LcmdDisplay]::EnumDisplaySettings($dev, $_, [ref]$dm); "$($dm.dmPelsWidth)x$($dm.dmPelsHeight)x$($dm.dmBitsPerPel)" } | sort -Unique) -join " ")); throw "Mode ${Width}x${Height} is not offered by the display driver" }
    $dm.dmFields = 0x80000 -bor 0x100000   # DM_PELSWIDTH | DM_PELSHEIGHT
    $r = [LcmdDisplay]::ChangeDisplaySettings([ref]$dm, 1)   # CDS_UPDATEREGISTRY
    Write-Host "ChangeDisplaySettings: $r (0 = ok)"
}
if ($ScalePercent) {
    # LogPixels: 96 = 100 %; applies at the next sign-in.
    $dpi = [int](96 * $ScalePercent / 100)
    Set-ItemProperty 'HKCU:\Control Panel\Desktop' LogPixels $dpi -Type DWord
    Set-ItemProperty 'HKCU:\Control Panel\Desktop' Win8DpiScaling 1 -Type DWord
    Write-Host "Scale $ScalePercent % ($dpi dpi) set; sign out and in to apply."
}
