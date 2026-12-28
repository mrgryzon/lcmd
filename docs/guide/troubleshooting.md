# Troubleshooting

Common problems and what to do, how to get a diagnostic log and crash dumps,
and how to report a problem.

- [Installing and starting](#installing-and-starting)
- [Using lcmd](#using-lcmd)
- [Windows](#windows)
- [After a crash](#after-a-crash)
- [Diagnostic log](#diagnostic-log)
- [Crash dumps](#crash-dumps)
- [Reporting a problem](#reporting-a-problem)

## Installing and starting

| Problem | What to do |
|---|---|
| It does not run on Ubuntu 24.04 LTS | The `.deb`, tarball and AppImage need a newer system. Use the [Flatpak](installing.md#flatpak). |
| `dpkg -i` reports missing dependencies | Install with `sudo apt install ./FILE.deb` ([Debian and Ubuntu](installing.md#debian-and-ubuntu)). |
| The AppImage does not start | Make it executable. Install `fuse3` or `fuse`, or start it with `--appimage-extract-and-run`. |
| The AppImage on a FAT32 stick says "Permission denied" | Use an exFAT stick, or mount the stick so that programs can run. |
| No launcher entry after installing the Flatpak | If Flatpak was just set up, log out and in. |
| The AppImage has no launcher entry | It is not installed: use AppImageLauncher or Gear Lever. |
| Folders still open in another program | Check `xdg-mime query default inode/directory` ([Default file manager](installing.md#setting-as-default-file-manager)). |
| "Show in folder" opens another file manager | It already holds the service ([details](installing.md#orgfreedesktopfilemanager1)). |

## Using lcmd

| Problem | What to do |
|---|---|
| The Flatpak cannot see a folder | It sees your home folder, `/run/media` and `/media` ([limits](installing.md#limits-of-the-sandbox)). |
| The Flatpak cannot trash a symbolic link | Delete it permanently. |
| Network places are missing or do not connect | Install `gvfs-backends`; see [Network problems](network.md#problems). |
| RAR or 7z archives do not open | Install 7-Zip (for RAR, `unrar` also works). |
| "File too large" in portable mode | The stick is FAT32; use exFAT ([details](windows.md#fat-and-exfat-sticks-on-linux)). |
| `lcmd-data` is ignored | It does not work in the Flatpak or a system installation ([Portable mode](windows.md#portable-mode)). |
| A plugin cannot be used | See [When it does not work](plugins.md#when-it-does-not-work). |
| A skin looks wrong | See [Skins: Troubleshooting](skins.md#troubleshooting). |

## Windows

| Problem | What to do |
|---|---|
| SmartScreen warns about the installer | The installer is not signed. Check the file against `SHA256SUMS` from the release. |
| Typing in a text field crashes lcmd | Turn off the [input method](windows.md#input-methods-ime). |
| `lcmd --version` prints nothing | Use `lcmdc.exe`. |
| Win+arrow keys do not snap the window | A [known limit](windows.md#other-limits); use the maximize button. |
| A screen reader reads only the window title | A [known limit](windows.md#other-limits). |
| Paths over 260 characters fail | Enable long paths in Windows (`LongPathsEnabled`). |

## After a crash

At the first start after a crash, lcmd says "lcmd closed unexpectedly last
time." **Details…** opens a dialog with:

- **Save report…**: one text file, at a place you choose.
- **Open log folder**, when there is one.
- The address of the issues page, to copy. Attach the report to a new issue.

Nothing is sent by itself and no browser opens. The message comes once for each
crash. It does not come after lcmd was quit, stopped by you, or ended by
logging out or shutting down. One exception: stopping
the AppImage through systemd (`systemctl stop`) takes its files away while it
is still ending, so it crashes without saving its tabs, and the next start says
so.

The report holds the versions and system of the installation, what lcmd
recorded of the error, what systemd says about it (the signal and the stack
traces), and the last events of the diagnostic log if it was on. Passwords and
user names in addresses are replaced by `***`, and your home folder is shown as
`~`. lcmd does not add the contents of files. **The report may still name files,
folders and servers, and an error message can quote a piece of text**: read it
before you send it.

A memory dump is never part of the report. The dialog says where it is.

lcmd says something only when there is a sign of a crash:

| What happened | Noticed |
|---|---|
| An internal error (panic) that ended lcmd | yes |
| A crash in a library, on Linux | when systemd kept a core dump (`coredumpctl list lcmd`); not in the Flatpak, which cannot see it |
| A crash in a library, on Windows | when installed with the MSI, from the dump |
| Out of memory, a forced stop, a power cut | no |

## Diagnostic log

A diagnostic log helps to find the cause of a crash or of odd behaviour. It is
off by default. To turn it on:

- Preferences > General > Diagnostics > "Keep a diagnostic log", or
- for one run: `lcmd --diagnostics` or `LCMD_DIAGNOSTICS=1`.

The file is `logs/diagnostic-YYYY-MM-DD.log` in this folder:

| Case | Folder |
|---|---|
| Linux | `~/.local/state/lcmd` |
| Windows | `%LOCALAPPDATA%\lcmd` |
| `--config-dir` or `LCMD_CONFIG_DIR` | that configuration folder |
| [Portable mode](windows.md#portable-mode) | `lcmd-data` |

Each line is written at once, so the log survives a crash. A file grows to
5 MiB, then a new one starts; the last 5 files are kept. **Help > Open log
folder** opens the folder (on Windows also the crash dump folder) in a tab. It
is available when the log is on or the folder exists.

### What is in the log

- A header: lcmd version and build, operating system, GTK, libadwaita and GLib
  versions, display backend and scale, input method and locale.
- Warnings and errors from GTK, GLib and other libraries.
- Crashes (panics) of lcmd with a backtrace and the events before them.
- Recent actions: commands run, windows and dialogs opened and closed, focus
  moving into or out of text fields, and the state of file jobs.

The recorded actions never contain file or folder names, typed text, the
clipboard, passwords or server addresses. **Library warnings and crash messages
are written as they are** and may name files, folders or servers. Only your home
folder is replaced by `~`, and the user name and password in a web address by
`***`. Nothing is sent anywhere. Read the log before you attach it to a report.

Even with the log off, lcmd keeps the last 200 actions in memory. On a crash
(panic) it writes them, with the backtrace, to the log file (creating it), to
the terminal and to the folder `running` next to `logs`, for the report
[after a crash](#after-a-crash). While lcmd runs, that folder also holds a small
file that says so; lcmd removes both when it ends normally or once it has looked
at them.

The Linux packages keep the function names in lcmd, so the backtrace names the
functions the crash went through; it has no source file names or line numbers.
With the AppImage that holds for an internal error. After a crash in a library,
systemd cannot read the files inside an AppImage: the stack trace it keeps ends
at the first library of the AppImage and names no function of lcmd.

**Help > About lcmd > Troubleshooting > "Debugging information"** shows the
header and the latest actions, to copy or save.

## Crash dumps

**Windows.** If lcmd was installed with the MSI, Windows writes a dump of each
crash of `lcmd.exe` to `%LOCALAPPDATA%\lcmd\crashdumps` and keeps the five
newest. Uninstalling turns this off. A dump holds the program's memory and can
contain file names and text you had open: send it only to someone you trust,
with the diagnostic log. It is read with the symbols of the same release,
`lcmd-VERSION-x86_64-windows-symbols.zip`
(see [Crash dumps](../../packaging/windows/README.md#crash-dumps) for
developers).

**Linux.** lcmd writes no dumps; your system does. With systemd:

| Command | Shows |
|---|---|
| `coredumpctl list lcmd` | the crashes |
| `coredumpctl info lcmd` | the latest one with its stack trace |
| `coredumpctl gdb lcmd` | the latest one in gdb |

## Reporting a problem

After a crash, save the report as [described above](#after-a-crash). Open an
[issue on GitHub](https://github.com/mrgryzon/lcmd/issues) with the report or the lcmd
version, your system, the steps to repeat the problem and, if you can, the
diagnostic log. Report security problems as the
[security policy](../../SECURITY.md) says, not in a public issue.
