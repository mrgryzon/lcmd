# Windows build environment

lcmd builds and runs on Windows (native MSVC toolchain, GTK 4 and libadwaita
from gvsbuild) and ships as an MSI. This directory holds the tooling for
a Windows build host (a developer machine, a VM or a CI runner).

## Set up the host

In an elevated PowerShell (Windows 10/11 or Windows Server 2022/2025, also
Server Core):

```powershell
powershell -ExecutionPolicy Bypass -File packaging\windows\setup-build-env.ps1
```

The script is idempotent and installs, skipping what is present:

| Component | Where | Notes |
|---|---|---|
| Visual Studio 2022 Build Tools | VS default | C++ workload with the Windows SDK |
| Python 3, Git for Windows, 7-Zip | default | 7-Zip because the archive features run `7z` |
| MSYS2 | `C:\msys64` | only used by gvsbuild as a build tool, not on `PATH` |
| GTK 4, libadwaita, librsvg, dav1d (AVIF pictures), icon themes | `C:\gtk-build\gtk\x64\release`, junction `C:\gtk` | built from source with [gvsbuild](https://github.com/wingtk/gvsbuild) (installed with uv into `C:\gvs-tools`); takes about an hour |
| Rust | `%USERPROFILE%\.cargo` | rustup, stable, host `x86_64-pc-windows-msvc`, clippy and rustfmt |
| .NET 8 SDK, WiX Toolset CLI 6 | `C:\Program Files\dotnet`, `C:\dotnet-tools` | for the MSI; major 6 is pinned (an installed 7 is replaced) |
| App Compatibility FOD | Windows | Server Core only; may need a reboot (the script says so; `-RebootIfNeeded`) |

The gvsbuild version and the project list are in `gtk-stack.psd1`. A GTK tree
already present in `C:\gtk-build\gtk\x64\release` (for example restored from
a cache) is used as it is: gvsbuild is then not even installed, and a second
run of the script takes seconds. After a change of `gtk-stack.psd1`, build the
new stack next to the old one (`-GtkBuildDir`, `-GtkPrefix`, then
`$env:LCMD_GTK_DIR` for the build shell), so that the old one stays usable, and
update the licence texts ([`licenses/SOURCES.md`](licenses/SOURCES.md)).

Parameters: `-GtkBuildDir`, `-GtkPrefix`, `-GvsbuildArgs`, `-GvsbuildVersion`,
`-MsysRoot`, `-DotnetRoot`, `-WixToolPath`, `-Downloads`, `-SkipGtk`, `-SkipAppCompat`,
`-RebootIfNeeded`.

## Build environment

Dot-source the helper in each build shell:

```powershell
. packaging\windows\env.ps1
cargo build --workspace --locked
```

It loads the Visual Studio x64 developer environment, puts `C:\gtk\bin` first
on `PATH`, adds `C:\gtk\lib` to `LIB` and the GTK include directories to
`INCLUDE`, sets `PKG_CONFIG_PATH=C:\gtk\lib\pkgconfig` and `PKG_CONFIG`
(gvsbuild's pkgconf), and selects the `stable-x86_64-pc-windows-msvc`
toolchain. Set `LCMD_GTK_DIR` to use another GTK prefix.

## Build and run

```powershell
. packaging\windows\env.ps1
cargo build --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Default features work: the `terminal` feature (VTE) is Linux-only and does
nothing on Windows; the terminal panel there is the built-in one
(`builtin-terminal`). External terminal windows are Windows Terminal
(`wt.exe`) or `cmd.exe`. Network places that need GVfs and the Secret Service are
unavailable and hidden.

Run the app from an interactive desktop session (a GUI started from a
non-interactive ssh session crashes in GTK):

```powershell
$env:Path = 'C:\gtk\bin;' + $env:Path
target\debug\lcmd.exe --config-dir $env:TEMP\lcmd-cfg --self-test
```

With the gvsbuild prefix the runtime needs only the GTK DLLs on `PATH` (checked:
schemas, the Adwaita icons and the pixbuf loaders under `C:\gtk\share` and
`C:\gtk\lib` are found relative to the DLLs, with no `GSETTINGS_SCHEMA_DIR`,
`XDG_DATA_DIRS` or `GDK_PIXBUF_MODULE_FILE`). An installer has to ship the same
layout (`share\glib-2.0\schemas`, `share\icons`, `lib\gdk-pixbuf-2.0`).
Config and session live in the user's known folders (via the `directories`
crate).
Scenarios other than the default one need a fixture tree
(`cargo xtask fixtures DIR`, passed with `--left`/`--right`); `operations` and
`navigation` make their own in `%TEMP%`.

## Building the MSI

```powershell
. packaging\windows\env.ps1
cargo xtask dist-msi
```

This is the one entry point for developers and CI. It writes
`target\dist\lcmd-<version>-x86_64.msi` and prints the path. Options:
`--gtk-dir DIR` (env `LCMD_GTK_DIR`, default `C:\gtk`), `--version X.Y.Z`
(env `LCMD_MSI_VERSION`; overrides the Cargo version, e.g. to test upgrades),
`--wix PATH` (env `LCMD_WIX`; default `wix` from `PATH`), `--skip-build` (reuse
`lcmd.exe` and `lcmd-shellmenu.exe` in `target\release`).

What it does:

1. `cargo build --release --locked -p lcmd-app -p lcmd-shellmenu`. `build.rs` embeds
   `crates\lcmd-app\resources\lcmd.ico` and the version information with
   `rc.exe` (regenerate the icon with `packaging/windows/make-icon.py`). Release
   builds use the GUI subsystem (`windows_subsystem` in `main.rs`): no console
   window from the Start menu, but also no output in a terminal.
   `lcmd-shellmenu.exe` shows the context menu of Windows for lcmd, which
   starts it from its own folder only; its manifest is linked in without `rc.exe`.
2. Builds `lcmdc.exe` (`packaging\windows\lcmdc.rs`, plain `rustc`), a tiny
   console program that runs `lcmd.exe` with the terminal's handles and
   returns its exit code, for `--version` and `--self-test`. (Attaching the
   GUI program to the parent console itself needs a Win32 call, that is
   `unsafe`, which the workspace forbids.)
3. Stages `target\dist\msi-stage` with the layout of the GTK prefix (`bin`,
   `lib`, `share`, `etc`), which is how GLib and GTK find their data relative
   to the DLLs: `lcmd.exe`, `lcmdc.exe`, `lcmd-shellmenu.exe` and exactly the DLLs they and the
   gdk-pixbuf loaders import (read from the PE import tables, transitively;
   Windows' own DLLs are left out, the Visual C++ run-time DLLs come from
   `VCToolsRedistDir`, set by the developer shell), GLib's spawn helpers,
   `gdbus.exe` (the session bus of the single-instance application),
   compiled GSettings schemas, the pixbuf loaders with a relative
   `loaders.cache`, the Adwaita (without cursors) and hicolor icon themes with
   fresh icon caches plus lcmd's own icon, fontconfig's configuration, `LICENSE`,
   `THIRD_PARTY_LICENSES.txt` and the licences of the bundled libraries
   (`licenses\`, one folder per library). The table of libraries is in
   `crates/xtask/src/msi_licenses.rs`; a text comes from the GTK prefix or, where
   gvsbuild installs none, from [`licenses/`](licenses/SOURCES.md). The build
   fails, naming the library, when a text is missing, when something staged
   belongs to no library of the table, or when the prefix holds another version
   than the texts.
4. `wix build` of `lcmd.wxs`: per-machine install into `Program Files\lcmd`,
   fixed `UpgradeCode`, `MajorUpgrade` (an MSI of the same or a newer
   version replaces the installed lcmd, also a rebuild of the same version;
   downgrades are refused with a message), a Start menu shortcut whose AppUserModelID is the application ID
   `io.github.mrgryzon.lcmd` (`lcmd.exe` sets the same ID for its process, so that its windows group
   with a pinned shortcut; a portable copy does not, or pinning it would pin the installed lcmd),
   the Explorer context menu entry "Open in lcmd" (`HKLM\Software\Classes\{Directory,
   Directory\Background,Drive}\shell\lcmd`, removed on uninstall), an Apps entry with icon, publisher and URLs. The
   product version is the Cargo version (`X.Y.Z`; MSI ignores a fourth field).
   A pre-release suffix is left out of it (the file names keep it), so a beta
   and its release replace each other.
5. Next to the MSI, `lcmd-<version>-x86_64-windows-portable.zip`: the same
   staged tree (without the registry entries and shortcuts of the installer)
   in a folder `lcmd`, plus `lcmd\lcmd-data` (with a `README.txt`). The folder
   switches portable mode on: lcmd then keeps its settings, session, caches
   and logs there instead of in `%APPDATA%` and `%LOCALAPPDATA%` (see
   [Portable mode](../../docs/guide/windows.md#portable-mode)). It is written by `bsdtar` (`tar -a`),
   like the symbols archive.
6. Next to the MSI, `lcmd-<version>-x86_64-windows-symbols.zip`: the release
   is built with `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`, so
   `lcmd.pdb` (about 130 MB; and the small `lcmd_shellmenu.pdb`) has function names and source lines (MSVC keeps
   them out of `lcmd.exe`, which stays 41 MB), and the
   archive holds these PDBs plus the PDB of any staged GTK DLL that
   `C:\gtk\bin` has. gvsbuild (2026.12.0) installs **no** PDBs for GTK, GLib,
   Pango or libadwaita (checked: `C:\gtk\bin` has PDBs of the gettext tools and
   zlib only, and `C:\gtk-build` none for `gtk-4-1.dll`), so frames inside those libraries
   show as exported names or offsets only. To get them, the GTK stack would have
   to be built with debug information (Meson `-Dbuildtype=debugoptimized`
   through gvsbuild's `--extra-opts`), which means rebuilding it (about an hour)
   and changing `gtk-stack.psd1`; not done. The symbols are never installed;
   keep the archive of every release you publish (CI uploads it with the MSI as
   the `msi` artifact). The PDB matches one exact build: rebuilding gives a
   different one.

Needs WiX 6 (`dotnet tool install --global wix --version 6.*`; no extensions). WiX 7
requires accepting the Open Source Maintenance Fee EULA, so the build is pinned
to 6; `dist-msi` refuses other majors.

Check an MSI on a test machine (as Administrator):

```powershell
msiexec /i lcmd-0.1.0-x86_64.msi /qn /l*v install.log
msiexec /x lcmd-0.1.0-x86_64.msi /qn /l*v uninstall.log
```

### Crash dumps

The MSI sets the per-application Windows Error Reporting key
`HKLM\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\lcmd.exe`
(`DumpFolder` `%LOCALAPPDATA%\lcmd\crashdumps`, `DumpType` 1 = minidump,
`DumpCount` 5) in the component `CrashDumps` of `lcmd.wxs`; uninstalling removes
it. WER reads this key from HKLM only, so it needs the per-machine install, as the
MSI is. (A pure-Rust in-process handler was the alternative; it would need a new
dependency and cannot see a crash that kills the process before it runs, so the
operating system's service is used.) WER creates the folder (checked, also
when `%LOCALAPPDATA%\lcmd` is missing); lcmd creates it at start as well. The
user gets one file per crash, `lcmd.exe.<pid>.dmp`.

To read a dump (from a machine with the Windows SDK's debugging tools, `cdb` or
WinDbg), unpack the symbols archive of the same version and:

```text
cdb -z lcmd.exe.1234.dmp -y "C:\symbols\lcmd-0.5.0;srv*C:\symcache*https://msdl.microsoft.com/download/symbols" -c ".ecxr; kv; !analyze -v; q"
```

`.ecxr` switches to the exception context, `kv` prints the stack of the
crashing thread, `!analyze -v` the summary. Windows' own DLLs come from the
Microsoft symbol server; lcmd's own frames resolve with `lcmd.pdb` (function and
source line), the frames in GTK and GLib only by exported name (see above). In
WinDbg use `.sympath` with the same path and `.reload`. The diagnostic log the user
sends (`logs\diagnostic-DATE.log`) names the last commands, dialogs and focus
changes before the crash; see
[Diagnostic log](../../docs/guide/troubleshooting.md#diagnostic-log).

## Sources of the bundled libraries

The MSI and the portable zip bundle LGPL and MPL libraries, so every release
publishes their source beside them:

```sh
cargo xtask dist-windows-sources
```

It runs on Linux and Windows, needs no GTK, and writes
`target/dist/lcmd-VERSION-windows-sources.tar` (about 180 MB): the source
archive of every library of the table in `crates/xtask/src/msi_licenses.rs`,
under the name gvsbuild gives it, the crates that librsvg's `Cargo.lock` pins,
gvsbuild's source distribution (recipes, patches, build scripts),
`setup-build-env.ps1`, `env.ps1`, `gtk-stack.psd1` and a README on how to rebuild.

Every download is checked against its SHA-256 sum; a wrong sum or a download
that keeps failing fails the command and leaves no archive. Finished downloads
are kept in `target/windows-sources/`.

## Continuous integration

The same commands run on GitHub Actions, with no build logic in the workflows:

- the composite action `.github/actions/windows-setup` restores the cached GTK
  tree (`C:\gtk-build\gtk\x64\release`, key from the hash of
  `gtk-stack.psd1`), runs `setup-build-env.ps1` (it skips what the
  `windows-2022` image has and the restored GTK tree), and saves the cache
  right after a GTK build;
- the `windows` job in `weekly.yml` then runs, after `. packaging\windows\env.ps1`,
  `cargo clippy --workspace --all-targets --locked -- -D warnings` and
  `tools\test-windows.ps1 -Handoff target\gui-handoff`, and uploads that folder;
- after it, at the same time, `windows-tests` runs `tools\test-windows.ps1`
  (building from the cargo cache) and the four `windows-gui` jobs each run a
  part of the GUI tests of the uploaded programs, `tools\test-windows.ps1
  -Ignored -NoBuild -TestList target\gui-test-binaries.txt -Part K/4` (the
  hosted runner's session is interactive); these jobs fail when the GTK build is
  not in the cache instead of building it again;
- the `msi` job in `release.yml` runs `cargo xtask dist-msi --version X.Y.Z`
  and the MSI is attached to the draft of the GitHub release;
- the `windows-sources` job in `release.yml` (on Ubuntu) runs
  `cargo xtask dist-windows-sources`, and the release is not drafted without
  its archive.

The MSI is not code-signed (no certificate); `release.yml` marks where a
signing step would go.

## Test VM only

`setup-vm-user.ps1` is for the disposable development VM and is not needed by
a CI runner. It creates a non-administrator user (default `lcmdtest`; tests
must not run as an administrator), authorises an SSH public key for it and
configures console autologon so that GUI tests can run in its interactive
session:

```powershell
powershell -ExecutionPolicy Bypass -File packaging\windows\setup-vm-user.ps1 `
    -Password '<choose one>' -PublicKeyFile C:\path\key.pub
```

Never commit the password.

The other VM-only files, used when a Windows 11 test VM is created:
`autounattend.example.xml` (unattended installation, with password
placeholders), `vm-first-logon.ps1` (OpenSSH, Developer Mode, power settings,
autologon), `vm-privacy.ps1` (telemetry and tracking off, re-runnable) and
`vm-display.ps1` (resolution and display scaling of the console session).
