# Windows and portable mode

What works differently on Windows, how to install lcmd there, and portable
mode, which keeps lcmd and its settings in one folder, on Windows and on Linux.

- [Windows](#windows): installing, the command line, drives and paths, network,
  clipboard and drag and drop, the system menu, terminal, input methods, limits
- [Portable mode](#portable-mode): setting it up, temporary files, FAT and
  exFAT sticks, what stays on the computer, passwords, paths

## Windows

lcmd runs on 64-bit Windows 10 or later.

### Installing

Run `lcmd-VERSION-x86_64.msi` from
[GitHub Releases](https://github.com/mrgryzon/lcmd/releases). It installs for
all users into `C:\Program Files\lcmd` and adds a Start menu shortcut.
Everything lcmd needs is inside.

| Task | How |
|---|---|
| Install silently | `msiexec /i lcmd-VERSION-x86_64.msi /qn` |
| Update | run the newer MSI (an older one is refused) |
| Uninstall | Settings > Apps, or `msiexec /x` |

Your settings and session stay in your profile after uninstalling. The
installer is not signed, so SmartScreen may warn you.

The installer adds **Open in lcmd** to Explorer's right-click menu of folders,
folder backgrounds and drives (on Windows 11 under "Show more options"). If
lcmd is running, the folder opens in a new tab.

To run lcmd without installing it, see [Portable mode](#portable-mode). The
portable zip adds nothing to Windows.

### Command line

`lcmd.exe` prints nothing to a terminal. For output, such as
`lcmdc --version`, use `lcmdc.exe` in the same folder. Both take the same
options.

### Drives and paths

- **Places** lists the drives by letter with their labels, such as
  "System (C:)". Removable, optical and network drives have their own icons;
  network drives are under Network.
- A file is hidden when it has the hidden attribute, as in Explorer. A name
  that starts with a dot is not hidden.
- The path bar accepts `C:\Users`, `c:/users`, `\\?\C:\Users` and
  `\\server\share`.
- Junctions and symbolic links to folders are shown as links and can be opened.
- Paths longer than 260 characters work if long paths are enabled in Windows
  (the `LongPathsEnabled` policy). Copying and listing work even without it.

### Network and cloud

SFTP, FTP, FTPS and cloud storage work through lcmd's own clients. For SFTP,
lcmd uses the OpenSSH agent (`\\.\pipe\openssh-ssh-agent`) or Pageant, the key
files in `%USERPROFILE%\.ssh` and `%USERPROFILE%\.ssh\known_hosts`. See
[Network places](network.md).

For Windows shares, use network drives or `\\server\share`. SMB, WebDAV, NFS
and AFP addresses do not work: they need GVfs, which is Linux only. lcmd uses no
keyring on Windows: saved passwords are kept encrypted in its settings, and
Preferences > Network says so (see
[Where passwords are kept](network.md#where-passwords-are-kept)).

### Clipboard and drag and drop

Files can be copied and pasted both ways between lcmd and Explorer, the desktop
and other programs:

- What you take with Ctrl+C or Ctrl+X in Explorer is pasted into lcmd with
  Ctrl+V. A cut file is moved, and the clipboard is emptied after the move
  succeeds.
- Local files copied or cut in lcmd can be pasted elsewhere, even after lcmd is
  closed.
- Files in archives and on servers can be pasted only in lcmd.

You can drag local files and folders to Explorer, its folder tree and the
desktop. Explorer decides: it moves on the same drive and copies to another
one; Ctrl copies and Shift moves.

Limits of dragging:

- Programs that accept only a plain file list, such as Microsoft Edge, do not
  take files from lcmd. Neither do the Recycle Bin and ZIP folders in
  Explorer: delete with F8 and pack with Alt+F5 in lcmd instead.
- Files in archives and on servers can be dropped only in lcmd.
- When you drag from another program into lcmd, lcmd does not see Shift: files
  from another drive are copied, not moved.

### The system menu

The menu Explorer shows for a file or folder, with the entries that 7-Zip, Git,
virus scanners and other programs add, is also there in lcmd. Right-click and
choose **More > System menu**. It is for the marked items if you click
one of them, otherwise for the item you click. On the empty space of a panel,
**System menu** opens the menu of the folder.

**Preferences > Panels and layout > Right click opens** (`general.right_click`)
decides what a right click does:

| Choice | Right click |
|---|---|
| lcmd's menu, with "System menu" in it (default) | lcmd's menu; **System menu** opens the other one |
| Only lcmd's menu | lcmd's menu without that entry |
| Only the system's menu | the system's menu at once |

- **Shift+right click**, the **Menu** key and **Shift+F10** always open lcmd's
  menu.
- The command **System menu** (command palette) opens the system's menu at the
  cursor, whatever the setting. Give it a shortcut in Preferences > Keyboard.
- Windows has no menu for items inside archives, on servers opened by lcmd and in
  the Recycle Bin, for marked items from several folders (search results, branch
  view) and for names that end in a dot or a space. There lcmd's menu opens.

What you choose in it is done by Windows and the other programs, not by lcmd:

- **Delete**, **Paste**, **Cut** and the like do not appear in lcmd's job list, do
  not follow its settings (such as asking before deleting), and lcmd's Undo does
  not take them back. **Delete** moves to the Recycle Bin.
- The menu is the long, classic one, not the short menu of Windows 11, and stays
  light when Windows is dark. A few entries that Explorer has are missing, such as
  **Paste** in the menu of a folder's empty space (use Ctrl+V), **Rename** (F2) and
  **Open in Terminal**.
- A dialog it opens, such as **Properties**, is a window of its own and can end up
  behind lcmd.

The menu is shown by a separate program, `lcmd-shellmenu.exe` in the folder of
`lcmd.exe`. If an entry of another program crashes or hangs, lcmd says so and
goes on. The program stays for some seconds after a command, or as long as its
dialogs and copies last, also when you quit lcmd: do not end it in the Task
Manager while it copies. If lcmd runs as administrator, so does everything
started from this menu.

### Terminal

The terminal panel is built into lcmd and runs PowerShell or `cmd.exe`. See
[Command line and terminal](terminal.md#platform-notes).

### Input methods (IME)

Text fields use the Windows input method. GTK's support for it on Windows has
been known to crash. To turn it off, clear Preferences > Keyboard > "Use the
system input method (IME)" (`general.native_input`, on by default) and restart
lcmd.

With it off, dead keys and AltGr letters still work (Polish, German and other
layouts type as usual), but input methods for Chinese, Japanese, Korean and
similar scripts do not.

| For one run | Effect |
|---|---|
| `lcmd --no-native-input` or `LCMD_NATIVE_INPUT=0` | off, whatever the setting says |
| `LCMD_NATIVE_INPUT=1` | on |

The header of the [diagnostic log](troubleshooting.md#diagnostic-log) says which
input method is in use. The option and the variable work on Linux too. There, if
`GTK_IM_MODULE` is set (as with Fcitx), lcmd starts itself again without it;
programs you start from lcmd still get your value.

### Other limits

- **Window snapping.** Win+Up, Win+Left, Win+Right and dragging to the top edge
  do nothing. Use the maximize button or double-click the title bar. This is a
  limit of GTK 4
  ([proposed fix](https://gitlab.gnome.org/GNOME/gtk/-/merge_requests/8915)).
- **Screen readers.** NVDA and Narrator read only the window title, not the
  panels or dialogs: GTK has no accessibility support on Windows yet.
- **Files in use.** Windows does not let a file be replaced, renamed or deleted
  while another program has it open. lcmd says so and, where Windows tells,
  names the program: close it there and choose Retry.
- **Recycle Bin.** Its files and folders cannot be opened there; restore them
  first. See [The trash](files.md#deleting-and-the-trash).
- **Names.** Names that Windows does not allow, such as `con` or `a:b` from an
  archive made on Linux, are changed when they are unpacked. See
  [Names and links in archives](archives.md#names-and-links-in-archives).
- **Archives.** Formats that need `7z` or `unrar` work only if 7-Zip is
  installed and on `PATH`.

## Portable mode

In portable mode, lcmd keeps everything it writes next to the program. A copy
then runs from a USB stick or any folder and leaves nothing in your user
profile, apart from the [exceptions below](#what-stays-on-the-computer).

### Setting it up

A folder named `lcmd-data` next to the program turns portable mode on. Delete
the folder to turn it off.

| Package | What to do |
|---|---|
| Windows portable zip (`lcmd-VERSION-x86_64-windows-portable.zip`) | Unpack it anywhere and start `lcmd\bin\lcmd.exe`. `lcmd-data` is already there, in the folder above `bin`. To update, unpack the newer zip over the old folder; `lcmd-data` stays. |
| AppImage | Create `lcmd-data` in the folder that holds the `.AppImage` file. |
| Other builds | Create `lcmd-data` next to the program (symbolic links are followed). |

The folder is ignored in the Flatpak and in a system installation (`/usr`,
`C:\Program Files`, so also with the `.deb` and the MSI). The header of the
diagnostic log says so.

The first of these that applies decides where settings go: `--config-dir`,
`LCMD_CONFIG_DIR`, `lcmd-data`, the usual folders (`~/.config/lcmd`,
`%APPDATA%`). With `--config-dir` or `LCMD_CONFIG_DIR`, `lcmd-data` is not used
at all, also not for thumbnails and temporary files.

`lcmd-data` holds:

| Item | Content |
|---|---|
| `settings.toml`, `desktop.toml`, `machine.toml`, `state.toml` | settings |
| `secrets.toml`, `credentials.key` | saved passwords and their key |
| `session.toml` | tabs and histories |
| `skins`, `plugins` | your [skins](skins.md) and [plugins](plugins.md) |
| `cache/thumbnails`, `cache/archive-thumbnails` | thumbnails |
| `temp/open` | temporary files |
| `logs` | the diagnostic log |

A portable copy does not pass work to a running installed lcmd, and the other
way round. Two portable copies started from the same folder share their data,
so run only one.

On FAT32 sticks, Linux desktops usually do not allow programs to run, so the
AppImage fails with "Permission denied". Use an exFAT stick, or mount the
FAT32 stick yourself.

### Temporary files

Temporary files go to `lcmd-data/temp/open/lcmd-open-<pid>` instead of the
system's temporary folder. These are:

- files from archives that you view or open in another program;
- the viewer's formatted text;
- the `{marked_list}` file of a user command;
- working folders for unpacking or testing with an external tool, and for
  administrator actions;
- large files being written into an archive;
- the icons of a skin.

Only you can read them. They are removed when closed, at the latest when lcmd
quits; what a crash leaves is removed at a later start (on Windows, once it is a
day old). If the folder cannot be
written or other users can enter it, the system's folders are used. Temporary
files that replace a file in one step are always made next to that file.

### FAT and exFAT sticks on Linux

FAT and exFAT have no permissions. lcmd still keeps temporary files on the
stick, so that they do not stay on the computer, but **other users of the
computer may be able to read them while the stick is plugged in**, like
everything else on it.

lcmd uses the computer's own folders (your cache folder for files opened from
an archive, otherwise the system's temporary folder), and cleans them in the
same way, in these cases:

- the stick is mounted so that other users can also *write* to it
  (`umask=000`), because they could swap a file before it is opened;
- unpacking 7z and RAR archives, testing TAR archives, and packing or unpacking
  as administrator, because the stick cannot keep permissions, links and some
  names;
- a file from an archive that the stick cannot hold, such as a name with `:` or
  `?` or a dot at the end, or 4 GiB or more on FAT.

On a FAT32 stick, you cannot copy a file of 4 GiB or more into an archive in
portable mode ("File too large"). Use an exFAT stick.

### What stays on the computer

- If a saved SFTP location uses a key file, lcmd writes
  `~/.ssh/config.d/lcmd`, because `ssh` reads only there
  (see [SSH keys](network.md#sftp-ssh-keys-the-ssh-agent-and-host-keys)). On a
  computer that is not yours, delete the location or that file afterwards.
- GTK, GLib and GVfs keep their own files (recently used list, thumbnails of
  other programs, `dconf`) where the system puts them.
- The terminal writes fixed start-up scripts for bash and zsh, without file
  names, to `$XDG_RUNTIME_DIR`.
- On Windows, crash dumps are not set up for a portable copy. If the MSI is also
  installed, Windows may still write dumps of the portable `lcmd.exe` to
  `%LOCALAPPDATA%\lcmd\crashdumps`.
- On Windows, the toolkit that lcmd is built on leaves a small file named
  `gdbus-nonce-file-…` in the temporary folder (`%TEMP%`) of the computer. It
  holds no names or settings and can be deleted once lcmd has quit.

### Passwords

Portable mode does not use the system keyring. Saved network passwords go to
`secrets.toml`, encrypted with the key in `credentials.key` next to it. Anyone
who copies the folder can read them: this only stops a casual look. In
Preferences > Network > "Save passwords of network locations", the keyring
choice is not offered; "Never store" works.

### Paths in the settings

So that the stick works under another drive letter or folder, lcmd stores:

| Path | Stored as |
|---|---|
| inside the program folder (`E:\lcmd\tools\ed.exe`) | `${portable}\tools\ed.exe` |
| on the program's drive, Windows (`E:\Music`) | `${portable-drive}\Music` |

This covers bookmarks, commands of file associations, and the editor, terminal
and shell commands. Open tabs keep full paths: a folder that no longer exists
opens as the nearest folder above it, and on a missing drive the tab keeps the
path and shows an error.

### AppImage `.home` and `.config` folders

The AppImage's own `NAME.AppImage.home` and `NAME.AppImage.config` folders still
work, but they are not portable mode: `.config` moves only the configuration,
and `.home` changes the home folder lcmd shows. `lcmd-data` takes precedence
over both.
