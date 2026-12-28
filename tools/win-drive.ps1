<#
.SYNOPSIS
    Drives lcmd.exe on Windows through a small scenario file (real keys, real
    windows, screenshots), for the checks that need a real desktop.

.DESCRIPTION
    Runs in the interactive console session of the test user (GTK crashes from
    ssh): start it through tools\run-in-console.ps1, or with tools/win-drive.sh
    from the host, which does that, takes the console lock and fetches the
    screenshots. The scenario is a text file with one step per line (blank
    lines and lines starting with # are skipped; "double quotes" group words):

      start [--keep-config] [--portable] [--left DIR] [--right DIR] [--lang CODE] [--setting a.b=value]... [-- EXTRA ARGS]
                 isolated --config-dir (--portable: none, the program's own
                 lcmd-data folder is used and nothing is cleaned); lcmd.exe runs without a console window,
                 its output goes to %OUT%\lcmd.log. --setting is written to
                 settings.toml as section.key=value (true/false/numbers stay
                 literal, everything else is a string). The config folder is
                 emptied at each start unless --keep-config (restart cycles:
                 session and window state survive). Starts once; after
                 quit another start is allowed.
      keys CHORD...     SendInput to the lcmd window on top: Enter, Escape,
                 Tab, Space, Backspace, Delete, Insert, Home, End, PageUp,
                 PageDown, Up, Down, Left, Right, F1..F12, letters, digits,
                 with Ctrl+, Alt+, Shift+, Win+ prefixes: keys Ctrl+PageDown F5;
                 vk:0xNN is a virtual-key code (a dead key); Ctrl+Alt+a is
                 AltGr+a on a layout that has AltGr
      text "abc"        types the characters
      click X Y [right] [double]   mouse click, X Y from the top left of the
                 window on top
      drag X1 Y1 X2 Y2 [KEY] [screen]  left-button drag, with KEY (Ctrl, Shift,
                 Alt) held while it moves and drops; coordinates from the top
                 left of the window on top, or of the screen with `screen`
      place X Y W H     restore the main window and move/resize it
      wait MS | wait-title "PATTERN" [MS] | wait-window "PATTERN" [MS]
      wait-file PATH [MS]          (default timeouts 5000 / 5000 / 5000 / 10000)
                 wait-title looks at the main window, wait-window at every
                 window of lcmd. Patterns are -like wildcards.
      shot NAME [screen]  JPEG (at most 1280 px wide) of each lcmd window into
                 the output folder: NAME.jpg (main window), NAME-2.jpg, ...; with
                 `screen` one JPEG of the whole screen (popups reach outside)
      syscmd maximize|minimize|restore   WM_SYSCOMMAND to the main window: what
                 Windows does for Win+Up/Win+Down, the taskbar menu and
                 snapping (SendInput Win+Up did not reach the shell on the VM)
      rect              prints the main window's rectangle (screen pixels),
                 whether it is maximized, and the screen size
      cat PATH [REGEX]  prints a text file (only the lines matching REGEX),
                 e.g. cat %WORK%\config\session.toml "x|y|maximized"
      assert-file PATH [SHA256] | assert-no-window ["any"] "PATTERN" | dump-titles ["all"]
      mkdir PATH | write PATH "text" | zip ZIPFILE SRCDIR | ps "POWERSHELL"
                 fixtures: ps runs a snippet, a throw fails the step
      quit              closes lcmd (WM_CLOSE), kills its process tree by PID
                 after a timeout. Never touches other processes.

    In arguments %WORK% (scratch folder, emptied at the start), %FIX% (files
    the host wrapper copied) and %OUT% are replaced. One compact line per step,
    then a summary; the script stops at the first failing step (unless
    -KeepGoing), cleans up and exits 1 on failure.

.PARAMETER Scenario
    The scenario file.

.PARAMETER Exe
    The lcmd.exe to run. Debug builds are console programs, so the driver
    starts them hidden.

.PARAMETER Out
    Folder for the screenshots and lcmd.log (created, emptied of old shots).

.PARAMETER Work
    Scratch folder (default: C:\Users\<user>\win-drive\work, emptied first).

.PARAMETER Fix
    Fixture folder, available as %FIX%.

.EXAMPLE
    tools\run-in-console.ps1 -Path C:\gtk\bin -Command "& C:\x\win-drive.ps1 -Scenario C:\x\s.txt -Exe C:\src\lcmd\target\debug\lcmd.exe -Out C:\x\out"
#>
param(
    [Parameter(Mandatory)][string]$Scenario,
    [Parameter(Mandatory)][string]$Exe,
    [string]$Out = (Join-Path $env:USERPROFILE 'win-drive\out'),
    [string]$Work = (Join-Path $env:USERPROFILE 'win-drive\work'),
    [string]$Fix = '',
    [string]$GtkBin = 'C:\gtk\bin',
    [switch]$KeepGoing
)

$ErrorActionPreference = 'Stop'
trap { Write-Output "FATAL: $($_.Exception.Message)"; exit 2 }
Add-Type -AssemblyName System.Drawing

Add-Type -ReferencedAssemblies System.Drawing,System.Windows.Forms -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public class WinInfo {
    public long Handle; public uint Pid; public string Title; public string Class;
    public int Left, Top, Right, Bottom;
}

public static class Drv {
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] struct MOUSEINPUT { public int dx, dy; public uint mouseData, dwFlags, time; public IntPtr extra; }
    [StructLayout(LayoutKind.Sequential)] struct KEYBDINPUT { public ushort vk, scan; public uint flags, time; public IntPtr extra; }
    [StructLayout(LayoutKind.Explicit)] struct INPUTUNION { [FieldOffset(0)] public MOUSEINPUT mi; [FieldOffset(0)] public KEYBDINPUT ki; }
    [StructLayout(LayoutKind.Sequential)] struct INPUT { public uint type; public INPUTUNION u; }

    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsZoomed(IntPtr h);
    public static bool Zoomed(long h) { return IsZoomed(new IntPtr(h)); }
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int attr, out RECT r, int size);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int c);
    [DllImport("user32.dll")] static extern bool MoveWindow(IntPtr h, int x, int y, int w, int ht, bool r);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool attach);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern uint SendInput(uint n, INPUT[] i, int size);
    [DllImport("user32.dll")] static extern uint MapVirtualKey(uint code, uint type);
    [DllImport("user32.dll")] static extern short VkKeyScan(char c);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);

    static Drv() { SetProcessDPIAware(); }

    public static List<WinInfo> Windows(HashSet<uint> pids) {
        var r = new List<WinInfo>();
        EnumWindows(delegate(IntPtr h, IntPtr l) {
            uint p; GetWindowThreadProcessId(h, out p);
            if (!IsWindowVisible(h)) return true;
            if (pids != null && !pids.Contains(p)) return true;
            var w = new WinInfo(); w.Handle = h.ToInt64(); w.Pid = p;
            var s = new StringBuilder(512); GetWindowText(h, s, 512); w.Title = s.ToString();
            var c = new StringBuilder(256); GetClassName(h, c, 256); w.Class = c.ToString();
            RECT rc;
            if (DwmGetWindowAttribute(h, 9, out rc, 16) != 0) GetWindowRect(h, out rc);
            w.Left = rc.L; w.Top = rc.T; w.Right = rc.R; w.Bottom = rc.B;
            r.Add(w); return true;
        }, IntPtr.Zero);
        return r;
    }

    public static bool Activate(long handle) {
        IntPtr h = new IntPtr(handle);
        if (IsIconic(h)) ShowWindow(h, 9);
        if (GetForegroundWindow() == h) return true;
        SetForegroundWindow(h);
        Thread.Sleep(100);
        if (GetForegroundWindow() == h) return true;
        uint dummy;
        uint fg = GetWindowThreadProcessId(GetForegroundWindow(), out dummy);
        uint me = GetCurrentThreadId();
        AttachThreadInput(me, fg, true);
        SetForegroundWindow(h);
        AttachThreadInput(me, fg, false);
        Thread.Sleep(150);
        return GetForegroundWindow() == h;
    }

    public static long Foreground() { return GetForegroundWindow().ToInt64(); }
    public static void Close(long handle) { PostMessage(new IntPtr(handle), 0x0010, IntPtr.Zero, IntPtr.Zero); }
    public static void SysCommand(long handle, string what) {
        int sc = what == "maximize" ? 0xF030 : what == "minimize" ? 0xF020 : what == "restore" ? 0xF120 : -1;
        if (sc < 0) throw new ArgumentException("syscmd maximize|minimize|restore");
        PostMessage(new IntPtr(handle), 0x0112, new IntPtr(sc), IntPtr.Zero);
    }
    public static void Place(long handle, int x, int y, int w, int h) {
        ShowWindow(new IntPtr(handle), 1); MoveWindow(new IntPtr(handle), x, y, w, h, true);
    }

    static void Key(ushort vk, bool up, bool unicode, ushort ch) {
        var i = new INPUT(); i.type = 1;
        if (unicode) { i.u.ki.scan = ch; i.u.ki.flags = 4u | (up ? 2u : 0u); }
        else {
            i.u.ki.vk = vk;
            i.u.ki.scan = (ushort)MapVirtualKey(vk, 0);
            bool ext = (vk >= 0x21 && vk <= 0x2E && vk != 0x29 && vk != 0x2A && vk != 0x2B && vk != 0x2C) || vk == 0x5B || vk == 0x5C;
            i.u.ki.flags = (up ? 2u : 0u) | (ext ? 1u : 0u);
        }
        SendInput(1, new INPUT[] { i }, Marshal.SizeOf(typeof(INPUT)));
        Thread.Sleep(15);
    }

    static readonly Dictionary<string, ushort> Names = new Dictionary<string, ushort>(StringComparer.OrdinalIgnoreCase) {
        {"Enter",0x0D},{"Return",0x0D},{"Escape",0x1B},{"Esc",0x1B},{"Tab",0x09},{"Space",0x20},{"Backspace",0x08},
        {"Delete",0x2E},{"Del",0x2E},{"Insert",0x2D},{"Home",0x24},{"End",0x23},{"PageUp",0x21},{"PageDown",0x22},
        {"Left",0x25},{"Up",0x26},{"Right",0x27},{"Down",0x28},{"Menu",0x5D},
        {"Ctrl",0x11},{"Control",0x11},{"Alt",0x12},{"Shift",0x10},{"Win",0x5B},{"Super",0x5B}
    };

    public static ushort VkOf(string name) {
        ushort v;
        if (Names.TryGetValue(name, out v)) return v;
        // vk:0xDC, a virtual-key code: keys no character names (the dead key
        // ^ left of 1 on a German layout is vk:0xDC).
        if (name.StartsWith("vk:", StringComparison.OrdinalIgnoreCase)) {
            return Convert.ToUInt16(name.Substring(3).Replace("0x", ""), 16);
        }
        if (name.Length >= 2 && (name[0] == 'F' || name[0] == 'f')) {
            int n; if (int.TryParse(name.Substring(1), out n) && n >= 1 && n <= 24) return (ushort)(0x6F + n);
        }
        if (name.Length == 1) {
            short s = VkKeyScan(name[0]);
            if (s != -1) return (ushort)(s & 0xFF);
        }
        throw new ArgumentException("unknown key '" + name + "'");
    }

    public static void Chord(string chord) {
        var parts = new List<string>(chord.Split('+'));
        if (parts[parts.Count - 1] == "") { parts.RemoveAt(parts.Count - 1); parts[parts.Count - 1] = "+"; }
        var vks = new List<ushort>();
        foreach (var p in parts) vks.Add(VkOf(p));
        foreach (var v in vks) { Key(v, false, false, 0); Thread.Sleep(40); }
        Thread.Sleep(80);
        for (int i = vks.Count - 1; i >= 0; i--) Key(vks[i], true, false, 0);
    }

    public static void Type(string text) {
        foreach (char c in text) {
            // VkKeyScan answers for some other letters with the key of a
            // look-alike (z for a dotted z): only ASCII goes by keys.
            short s = c < 128 ? VkKeyScan(c) : (short)-1;
            if (s == -1 || (s & 0x600) != 0) { Key(0, false, true, c); Key(0, true, true, c); continue; }
            bool shift = (s & 0x100) != 0;
            if (shift) Key(0x10, false, false, 0);
            Key((ushort)(s & 0xFF), false, false, 0); Key((ushort)(s & 0xFF), true, false, 0);
            if (shift) Key(0x10, true, false, 0);
        }
    }

    [DllImport("user32.dll")] static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
    public static void Click(int x, int y, bool right, bool dbl) {
        SetCursorPos(x, y); Thread.Sleep(80);
        uint down = right ? 0x8u : 0x2u, up = right ? 0x10u : 0x4u;
        for (int i = 0; i < (dbl ? 2 : 1); i++) {
            mouse_event(down, 0, 0, 0, IntPtr.Zero); Thread.Sleep(30);
            mouse_event(up, 0, 0, 0, IntPtr.Zero); Thread.Sleep(60);
        }
    }

    // Press, move in small steps (OLE drag and drop needs real moves) and
    // release; `mod` (a virtual-key code, 0 for none) is held from just after
    // the drag began until after the drop, as a user holds Ctrl or Shift.
    public static void Drag(int x1, int y1, int x2, int y2, ushort mod) {
        SetCursorPos(x1, y1); Thread.Sleep(200);
        mouse_event(0x2, 0, 0, 0, IntPtr.Zero); Thread.Sleep(150);
        const int steps = 30;
        for (int i = 1; i <= steps; i++) {
            SetCursorPos(x1 + (x2 - x1) * i / steps, y1 + (y2 - y1) * i / steps);
            mouse_event(0x1, 0, 0, 0, IntPtr.Zero); Thread.Sleep(30);
            if (i == 8 && mod != 0) { Key(mod, false, false, 0); Thread.Sleep(150); }
        }
        Thread.Sleep(300); mouse_event(0x1, 1, 0, 0, IntPtr.Zero); Thread.Sleep(300);
        mouse_event(0x4, 0, 0, 0, IntPtr.Zero); Thread.Sleep(300);
        if (mod != 0) Key(mod, true, false, 0);
    }

    public static void Shot(WinInfo w, string path, int maxWidth) {
        int vx = System.Windows.Forms.SystemInformation.VirtualScreen.Left;
        int vy = System.Windows.Forms.SystemInformation.VirtualScreen.Top;
        int vr = System.Windows.Forms.SystemInformation.VirtualScreen.Right;
        int vb = System.Windows.Forms.SystemInformation.VirtualScreen.Bottom;
        int l = Math.Max(w.Left, vx), t = Math.Max(w.Top, vy), r = Math.Min(w.Right, vr), b = Math.Min(w.Bottom, vb);
        int width = r - l, height = b - t;
        if (width <= 0 || height <= 0) throw new InvalidOperationException("window is outside the screen");
        using (var bmp = new Bitmap(width, height))
        {
            using (var g = Graphics.FromImage(bmp)) g.CopyFromScreen(l, t, 0, 0, bmp.Size);
            int nw = Math.Min(width, maxWidth), nh = (int)((long)height * nw / width);
            using (var small = new Bitmap(nw, nh))
            {
                using (var g2 = Graphics.FromImage(small)) {
                    g2.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
                    g2.DrawImage(bmp, 0, 0, nw, nh);
                }
                ImageCodecInfo codec = null;
                foreach (var c in ImageCodecInfo.GetImageEncoders()) if (c.MimeType == "image/jpeg") codec = c;
                var ps = new EncoderParameters(1);
                ps.Param[0] = new EncoderParameter(System.Drawing.Imaging.Encoder.Quality, 72L);
                small.Save(path, codec, ps);
            }
        }
    }
}
'@ -ErrorAction Stop
Add-Type -AssemblyName System.Windows.Forms

# --- state -----------------------------------------------------------------

$script:rootPid = 0
$script:failures = 0
$script:log = $null

function Get-AppPids {
    if ($script:rootPid -eq 0) { return $null }
    $set = New-Object 'System.Collections.Generic.HashSet[uint32]'
    [void]$set.Add([uint32]$script:rootPid)
    $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId)
    $grew = $true
    while ($grew) {
        $grew = $false
        foreach ($p in $all) {
            if ($set.Contains([uint32]$p.ParentProcessId) -and $set.Add([uint32]$p.ProcessId)) { $grew = $true }
        }
    }
    , $set
}

function Get-AppWindows {
    $pids = Get-AppPids
    if ($null -eq $pids) { return @() }
    @([Drv]::Windows($pids) | Where-Object { $_.Class -like 'gdkSurface*Toplevel' -or $_.Class -eq 'gdkSurfaceToplevel' })
}

function Get-MainWindow {
    $w = Get-AppWindows | Sort-Object { ($_.Right - $_.Left) * ($_.Bottom - $_.Top) } -Descending
    if ($w) { @($w)[0] } else { $null }
}

function Get-Titles { (@(Get-AppWindows) | ForEach-Object { '"' + $_.Title + '"' }) -join ' | ' }

function Wait-Until([scriptblock]$Test, [int]$Ms) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Test) { return $true }
        Start-Sleep -Milliseconds 250
    } while ($sw.ElapsedMilliseconds -lt $Ms)
    return [bool](& $Test)
}

function Set-AppForeground {
    $windows = @(Get-AppWindows)
    if (-not $windows) { throw 'lcmd has no window' }
    $fg = [Drv]::Foreground()
    if ($windows | Where-Object { $_.Handle -eq $fg }) { return }
    # Windows come in z order, the first one is on top.
    if (-not [Drv]::Activate($windows[0].Handle)) { throw "cannot bring '$($windows[0].Title)' to the foreground" }
}

function Stop-App {
    if ($script:rootPid -eq 0) { return }
    $pids = Get-AppPids
    foreach ($w in @(Get-AppWindows | Sort-Object { $_.Handle -eq (Get-MainWindow).Handle })) { [Drv]::Close($w.Handle) }
    $deadline = (Get-Date).AddSeconds(8)
    while ((Get-Date) -lt $deadline -and @($pids | Where-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue }).Count -gt 0) {
        Start-Sleep -Milliseconds 250
    }
    foreach ($p in @($pids)) { Stop-Process -Id $p -Force -ErrorAction SilentlyContinue }
    $script:rootPid = 0
}

function Expand-Text([string]$s) { $s.Replace('%WORK%', $Work).Replace('%FIX%', $Fix).Replace('%OUT%', $Out) }

function Toml-Value([string]$v) {
    if ($v -match '^(true|false|-?\d+(\.\d+)?)$') { return $v }
    '"' + $v.Replace('\', '\\').Replace('"', '\"') + '"'
}

function Config-Version {
    $migrate = Join-Path $PSScriptRoot '..\crates\lcmd-core\src\config\migrate.rs'
    if (Test-Path $migrate) {
        $m = Select-String -Path $migrate -Pattern 'CURRENT_CONFIG_VERSION\s*:\s*u\d+\s*=\s*(\d+)' | Select-Object -First 1
        if ($m) { return $m.Matches[0].Groups[1].Value }
    }
    $null
}

# --- steps -----------------------------------------------------------------

function Step-Start([string[]]$a) {
    if ($script:rootPid -ne 0) { throw 'lcmd is already running (quit first)' }
    $cfg = Join-Path $Work 'config'
    $keep = $a -contains '--keep-config'
    # --portable: no --config-dir, so the program's own data folder decides.
    $portable = $a -contains '--portable'
    $a = @($a | Where-Object { $_ -ne '--keep-config' -and $_ -ne '--portable' })
    if (-not $keep -and -not $portable) { Remove-Item $cfg -Recurse -Force -ErrorAction SilentlyContinue }
    New-Item -ItemType Directory -Force $cfg | Out-Null
    $args2 = New-Object System.Collections.Generic.List[string]
    $settings = @{}
    $i = 0
    while ($i -lt $a.Count) {
        switch ($a[$i]) {
            '--left' { $args2.Add('--left'); $args2.Add($a[$i + 1]); $i += 2 }
            '--right' { $args2.Add('--right'); $args2.Add($a[$i + 1]); $i += 2 }
            '--lang' { $settings['interface.language'] = $a[$i + 1]; $i += 2 }
            '--setting' {
                $kv = $a[$i + 1]; $eq = $kv.IndexOf('=')
                if ($eq -lt 1) { throw "bad --setting '$kv'" }
                $settings[$kv.Substring(0, $eq)] = $kv.Substring($eq + 1); $i += 2
            }
            '--' { for ($j = $i + 1; $j -lt $a.Count; $j++) { $args2.Add($a[$j]) }; $i = $a.Count }
            default { throw "unknown start option '$($a[$i])'" }
        }
    }
    if ($settings.Count) {
        $bySection = @{}
        foreach ($k in $settings.Keys) {
            $dot = $k.LastIndexOf('.')
            if ($dot -lt 1) { throw "setting '$k' needs section.key" }
            $sec = $k.Substring(0, $dot)
            if (-not $bySection.ContainsKey($sec)) { $bySection[$sec] = @() }
            $bySection[$sec] += ($k.Substring($dot + 1) + ' = ' + (Toml-Value $settings[$k]))
        }
        $toml = New-Object System.Text.StringBuilder
        $ver = Config-Version
        if ($ver) { [void]$toml.AppendLine("version = $ver") }
        foreach ($sec in $bySection.Keys) {
            [void]$toml.AppendLine("[$sec]")
            foreach ($line in $bySection[$sec]) { [void]$toml.AppendLine($line) }
        }
        [IO.File]::WriteAllText((Join-Path $cfg 'settings.toml'), $toml.ToString(), (New-Object Text.UTF8Encoding $false))
    }
    $script:log = Join-Path $Out 'lcmd.log'
    $dirArgs = if ($portable) { @() } else { @('--config-dir', $cfg) }
    $quoted = ($dirArgs + $args2 | ForEach-Object { '"' + $_ + '"' }) -join ' '
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $env:ComSpec
    # cmd gives the program a hidden console and a log; no Windows Terminal window.
    $psi.Arguments = '/c ""' + $Exe + '" ' + $quoted + ' >"' + $script:log + '" 2>&1"'
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.WorkingDirectory = $Work
    $psi.EnvironmentVariables['Path'] = $GtkBin + ';' + $env:Path
    $p = [Diagnostics.Process]::Start($psi)
    $script:rootPid = $p.Id
    if (-not (Wait-Until { [bool](Get-MainWindow) } 30000)) {
        $tail = if (Test-Path $script:log) { (Get-Content $script:log -Tail 3) -join ' / ' } else { '' }
        throw "no lcmd window after 30 s; log: $tail"
    }
    Start-Sleep -Milliseconds 1200
}

function Step-Keys([string[]]$a) {
    Set-AppForeground
    foreach ($chord in $a) { [Drv]::Chord($chord); Start-Sleep -Milliseconds 120 }
    Start-Sleep -Milliseconds 150
}

function Step-Text([string[]]$a) {
    Set-AppForeground
    [Drv]::Type(($a -join ' '))
    Start-Sleep -Milliseconds 200
}

function Step-Click([string[]]$a) {
    Set-AppForeground
    $w = @(Get-AppWindows)[0]
    [Drv]::Click($w.Left + [int]$a[0], $w.Top + [int]$a[1], ($a -contains 'right'), ($a -contains 'double'))
    Start-Sleep -Milliseconds 300
}

function Step-Drag([string[]]$a) {
    Set-AppForeground
    $w = @(Get-AppWindows)[0]
    $x = 0; $y = 0
    if ($a -contains 'screen') { $a = @($a | Where-Object { $_ -ne 'screen' }) } else { $x = $w.Left; $y = $w.Top }
    $mod = 0
    if ($a.Count -gt 4) { $mod = [Drv]::VkOf($a[4]) }
    [Drv]::Drag($x + [int]$a[0], $y + [int]$a[1], $x + [int]$a[2], $y + [int]$a[3], $mod)
    Start-Sleep -Milliseconds 500
}

function Step-Place([string[]]$a) {
    $w = Get-MainWindow
    [Drv]::Place($w.Handle, [int]$a[0], [int]$a[1], [int]$a[2], [int]$a[3])
    Start-Sleep -Milliseconds 800
}

function Step-WaitTitle([string[]]$a, [bool]$any) {
    $ms = if ($a.Count -gt 1) { [int]$a[1] } else { 5000 }
    $pat = $a[0]
    $ok = Wait-Until {
        if ($any) { [bool](@(Get-AppWindows | Where-Object { $_.Title -like $pat })) }
        else { $m = Get-MainWindow; $m -and $m.Title -like $pat }
    } $ms
    if (-not $ok) { throw "no window titled '$pat' after $ms ms; windows: $(Get-Titles)" }
}

function Step-WaitFile([string[]]$a) {
    $ms = if ($a.Count -gt 1) { [int]$a[1] } else { 10000 }
    if (-not (Wait-Until { Test-Path -LiteralPath $a[0] } $ms)) { throw "'$($a[0])' did not appear in $ms ms" }
}

function Step-Shot([string[]]$a) {
    New-Item -ItemType Directory -Force $Out | Out-Null
    Set-AppForeground
    Start-Sleep -Milliseconds 400
    if ($a -contains 'screen') {
        # the whole virtual screen: popups (menus, popovers) are windows of
        # their own and may reach outside the main window
        $v = [Windows.Forms.SystemInformation]::VirtualScreen
        $w = New-Object WinInfo
        $w.Left = $v.Left; $w.Top = $v.Top; $w.Right = $v.Right; $w.Bottom = $v.Bottom
        [Drv]::Shot($w, (Join-Path $Out "$($a[0]).jpg"), 1280)
        return "$($a[0]).jpg"
    }
    $main = Get-MainWindow
    $n = 1
    $names = @()
    foreach ($w in @(@($main) + @(Get-AppWindows | Where-Object { $_.Handle -ne $main.Handle }))) {
        $file = if ($n -eq 1) { "$($a[0]).jpg" } else { "$($a[0])-$n.jpg" }
        [Drv]::Shot($w, (Join-Path $Out $file), 1280)
        $names += $file; $n++
    }
    return ($names -join ' ')
}

function Step-AssertFile([string[]]$a) {
    if (-not (Test-Path -LiteralPath $a[0])) { throw "'$($a[0])' does not exist" }
    if ($a.Count -gt 1) {
        $h = (Get-FileHash -LiteralPath $a[0] -Algorithm SHA256).Hash
        if ($h -ne $a[1]) { throw "sha256 of '$($a[0])' is $h, expected $($a[1])" }
    }
}

function Step-AssertNoWindow([string[]]$a) {
    if ($a[0] -eq 'any') {
        $pat = $a[1]
        $hit = @([Drv]::Windows($null) | Where-Object { $_.Title -like $pat })
    } else {
        $pat = $a[0]
        $hit = @(Get-AppWindows | Where-Object { $_.Title -like $pat })
    }
    if ($hit) { throw "window '$($hit[0].Title)' exists" }
}

function Step-DumpTitles([string[]]$a) {
    if ($a.Count -and $a[0] -eq 'all') {
        return ((@([Drv]::Windows($null)) | Where-Object { $_.Title } | ForEach-Object { '"' + $_.Title + '"' }) -join ' | ')
    }
    return (Get-Titles)
}

function Step-SysCmd([string[]]$a) {
    $w = Get-MainWindow
    if (-not $w) { throw 'no lcmd window' }
    [Drv]::SysCommand($w.Handle, $a[0])
    Start-Sleep -Milliseconds 800
}

function Step-Rect {
    $w = Get-MainWindow
    if (-not $w) { throw 'no lcmd window' }
    $m = [Drv]::Zoomed($w.Handle)
    Add-Type -AssemblyName System.Windows.Forms
    $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    "window $($w.Left),$($w.Top) $($w.Right - $w.Left)x$($w.Bottom - $w.Top) maximized=$m screen=$($b.Width)x$($b.Height)"
}

function Step-Cat([string[]]$a) {
    $lines = Get-Content -LiteralPath $a[0] -ErrorAction Stop
    if ($a.Count -gt 1) { $lines = $lines | Where-Object { $_ -match $a[1] } }
    ($lines -join ' ; ')
}

function Invoke-Step([string]$verb, [string[]]$a) {
    switch ($verb) {
        'start' { Step-Start $a }
        'keys' { Step-Keys $a }
        'text' { Step-Text $a }
        'click' { Step-Click $a }
        'drag' { Step-Drag $a }
        'place' { Step-Place $a }
        'wait' { Start-Sleep -Milliseconds ([int]$a[0]) }
        'wait-title' { Step-WaitTitle $a $false }
        'wait-window' { Step-WaitTitle $a $true }
        'wait-file' { Step-WaitFile $a }
        'shot' { return (Step-Shot $a) }
        'assert-file' { Step-AssertFile $a }
        'assert-no-window' { Step-AssertNoWindow $a }
        'dump-titles' { return (Step-DumpTitles $a) }
        'syscmd' { Step-SysCmd $a }
        'rect' { return (Step-Rect) }
        'cat' { return (Step-Cat $a) }
        'quit' { Stop-App }
        'mkdir' { New-Item -ItemType Directory -Force -Path $a[0] | Out-Null }
        'write' {
            New-Item -ItemType Directory -Force -Path (Split-Path $a[0]) | Out-Null
            [IO.File]::WriteAllText($a[0], ($a[1] -replace '\\n', "`n"), (New-Object Text.UTF8Encoding $false))
        }
        'zip' { Compress-Archive -Path (Join-Path $a[1] '*') -DestinationPath $a[0] -Force }
        'ps' { [void](Invoke-Expression ($a -join ' ')) }
        default { throw "unknown step '$verb'" }
    }
}

# --- main ------------------------------------------------------------------

$total = [Diagnostics.Stopwatch]::StartNew()
New-Item -ItemType Directory -Force $Out | Out-Null
Remove-Item (Join-Path $Out '*.jpg') -ErrorAction SilentlyContinue
Remove-Item $Work -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $Work | Out-Null

$lines = Get-Content -LiteralPath $Scenario -Encoding UTF8
$n = 0
$steps = 0
try {
    foreach ($raw in $lines) {
        $line = $raw.Trim()
        if (-not $line -or $line.StartsWith('#')) { continue }
        $n++
        $tokens = @([regex]::Matches($line, '"((?:[^"\\]|\\.)*)"|(\S+)') | ForEach-Object {
                if ($_.Groups[1].Success) { Expand-Text ($_.Groups[1].Value -replace '\\"', '"') } else { Expand-Text $_.Groups[2].Value }
            })
        $verb = $tokens[0]
        $rest = if ($tokens.Count -gt 1) { [string[]]$tokens[1..($tokens.Count - 1)] } else { [string[]]@() }
        $label = '{0:00} {1}' -f $n, ($line -replace '\s+', ' ')
        if ($label.Length -gt 100) { $label = $label.Substring(0, 97) + '...' }
        $steps++
        try {
            $note = Invoke-Step $verb $rest
            if ($note) { Write-Output "ok   $label -> $note" } else { Write-Output "ok   $label" }
        } catch {
            $script:failures++
            Write-Output "FAIL $label : $($_.Exception.Message)"
            if (-not $KeepGoing) { break }
        }
    }
} finally {
    Stop-App
}
$verdict = if ($script:failures) { 'FAILED' } else { 'PASSED' }
Write-Output ('{0}: {1} steps, {2} failed, {3:N1} s' -f $verdict, $steps, $script:failures, $total.Elapsed.TotalSeconds)
if ($script:failures) { exit 1 }
exit 0
