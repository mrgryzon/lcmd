# Installing

How to install, update and remove lcmd, how to make it your default file
manager, and how to open folders in it from the command line.

[GitHub Releases](https://github.com/mrgryzon/lcmd/releases) is the only
official source of lcmd packages. lcmd does not update itself and there is no
package repository: to update, download the new version and install it.

- [Install](#install)
- [Debian and Ubuntu](#debian-and-ubuntu), [Binary tarball](#binary-tarball),
  [AppImage](#appimage), [Flatpak](#flatpak), [Arch Linux](#arch-linux),
  [Windows](#windows)
- [Plugins and other files](#plugins-and-other-files)
- [Updating and removing](#updating-and-removing)
- [Setting as default file manager](#setting-as-default-file-manager)
- [Opening locations from the command line](#opening-locations-from-the-command-line)

## Install

| Your system | Take |
|---|---|
| Debian 13 or newer, Ubuntu 25.04 or newer | [`.deb` package](#debian-and-ubuntu) |
| Another x86_64 Linux with glibc 2.41 or newer (for example Fedora 42) | [AppImage](#appimage) or [binary tarball](#binary-tarball) |
| Ubuntu 24.04 LTS or another older system | [Flatpak](#flatpak) |
| Arch Linux | [PKGBUILD](#arch-linux) |
| Windows 10 or later, 64-bit | [MSI installer or portable zip](#windows) |

The `.deb`, the tarball and the AppImage are built on Debian 13. They do not
run on Ubuntu 24.04 LTS.

To check a download, put `SHA256SUMS` from the same release in the same folder
and run:

```sh
sha256sum -c SHA256SUMS --ignore-missing
```

To build lcmd yourself, see [Build](../BUILDING.md#build).

## Debian and Ubuntu

The file is `lcmd_VERSION-1_amd64.deb`. Install it with apt:

```sh
sudo apt install ./lcmd_VERSION-1_amd64.deb
```

Use `apt`, not `dpkg -i`: only apt installs what the package needs (GTK 4,
libadwaita, VTE for GTK 4, libdav1d for AVIF pictures, and `librsvg2-common`
for SVG icons and pictures).

| Recommended or optional | For |
|---|---|
| `gvfs-backends` | network places |
| `7zip` | RAR and 7z archives |
| `pkexec` (polkit) | administrator mode; the package installs its helper and policy |

The package does not install the optional D-Bus activation file (see
[Show in folder](#orgfreedesktopfilemanager1)).

## Binary tarball

`lcmd-VERSION-x86_64-linux.tar.gz` holds the program, its desktop file, icons
and AppStream data in `bin/` and `share/` folders. It uses the libraries of
your system: GTK 4.18, libadwaita 1.7, VTE 0.80 (GTK 4) and glibc 2.41 or
newer. On Debian and Ubuntu install them with:

```sh
sudo apt install libgtk-4-1 libadwaita-1-0 libvte-2.91-gtk4-0 libdav1d7
```

Then unpack the archive and run `./install.sh` in the unpacked folder.

| Command | What it does |
|---|---|
| `./install.sh` | installs into `~/.local` (as root: `/usr/local`) |
| `./install.sh --prefix DIR` | installs into another place |
| `./install.sh --uninstall` | removes lcmd (add the same `--prefix` if you used one) |

It also installs `libexec/lcmd-helper`, the helper of administrator mode. The
launcher entry points at the installed program, so `~/.local/bin` need not be
in `PATH`.

## AppImage

`lcmd-VERSION-x86_64.AppImage` runs on x86_64 distributions with glibc 2.41 or
newer: Debian 13, Ubuntu 25.04, Fedora 42, Arch and newer. Make it executable
and start it:

```sh
chmod +x lcmd-*.AppImage
./lcmd-*.AppImage
```

It needs FUSE (`fuse3` or `fuse`) for the usual start. Without it, start it
with `--appimage-extract-and-run`.

An AppImage is not installed anywhere. For a launcher entry and icon, use
AppImageLauncher or Gear Lever.

- GTK, the icons and the GVfs client modules are inside. The GVfs services
  that reach servers (SFTP, SMB and so on) are those of your system: install
  `gvfs-backends`.
- It runs natively on Wayland, and on X11 otherwise. Set `GDK_BACKEND` (for
  example `GDK_BACKEND=x11`) to choose.
- It follows the system's light or dark style. Set `APPIMAGE_GTK_THEME` to
  force a GTK theme.
- Programs that lcmd starts (editors, 7-Zip, the shell, a terminal) get your
  original environment back, not the AppImage's libraries. The saved values are
  in `LCMD_APPIMAGE_HOST_<NAME>` variables, listed in `LCMD_APPIMAGE_ENV_VARS`.
- lcmd detects the AppImage by the `APPIMAGE` environment variable.
- It registers no file types with the system. The file associations set inside
  lcmd work as usual.

## Flatpak

`lcmd-VERSION.flatpak` is a single-file bundle. It needs the GNOME runtime
from Flathub, so add Flathub first:

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user lcmd-VERSION.flatpak
```

Start lcmd from the launcher or with `flatpak run io.github.mrgryzon.lcmd`. If
you have just set up Flatpak, the launcher entry appears after your next login.

### Limits of the sandbox

| Area | In the Flatpak |
|---|---|
| Files | Your home folder, `/run/media` and `/media` (removable drives). Other places, such as `/mnt`, only if you pick them in a system file dialog. |
| Removable drives | Mounting, unmounting and ejecting work. |
| Opening files | Local files open through the desktop. Files on servers that GVfs serves open with the system's handler for them; files of the built-in SFTP and FTP clients are [copied to a temporary folder](network.md#what-works-on-a-remote-location) and opened from there. |
| Trash | Works through the desktop. Symbolic links cannot go to the trash: delete them permanently. |
| Network places | Use the GVfs and protocol support of your system: SMB, WebDAV, NFS and AFP are offered only if your system has them. |
| Cloud storage, built-in SFTP and FTP | Work without GVfs: lcmd has network access of its own. Your SSH agent is available. The built-in SFTP and FTP clients are used where your system has no GVfs support for the protocol; else you can [switch them on](network.md#which-client-does-what). |
| Saved passwords | Kept through the secret portal, in an encrypted keyring file in the app's own data folder. |
| Terminal | The shell runs inside the sandbox. It does not see the programs installed on your system. |
| [Plugins](plugins.md#when-it-does-not-work) | Run inside the sandbox. |

## Arch Linux

The repository has two PKGBUILD files in `packaging/arch/`:

| File | Builds |
|---|---|
| `PKGBUILD` | the released version (the tagged source) |
| `PKGBUILD-git` | the latest development state |

Both make a package named `lcmd`, so you can have only one of them installed.
From `packaging/arch`, build and install with:

```sh
makepkg -s -i -C -f -p PKGBUILD        # or -p PKGBUILD-git
```

The package needs GTK 4, libadwaita, GLib, VTE, xz and dav1d. Optional:

| Package | For |
|---|---|
| polkit | administrator mode (the package installs `/usr/libexec/lcmd-helper`) |
| `gvfs`, `gvfs-smb` | network places, SMB shares |
| `7zip`, `unrar` | 7z and RAR archives (either one is enough for RAR) |
| `libheif` | HEIC pictures |
| `openssh` | SSH host aliases, host keys and the SSH agent for SFTP |
| `git` | the Git column in the panels |
| a Secret Service keyring (GNOME Keyring, KWallet) | remembering network passwords |

To also install the D-Bus service for "Show in folder", put
`_install_dbus_service=1` before `makepkg`; read the
[warning](#orgfreedesktopfilemanager1) first.

To check a built package, use `namcap PKGBUILD lcmd-*.pkg.tar.zst` and
`pacman -Qlp lcmd-*.pkg.tar.zst`.

## Windows

| File | What it is |
|---|---|
| `lcmd-VERSION-x86_64.msi` | the installer, see [Windows](windows.md#windows) |
| `lcmd-VERSION-x86_64-windows-portable.zip` | runs from a folder or USB stick, see [Portable mode](windows.md#portable-mode) |

## Plugins and other files

No package includes the plugins. Each is a separate archive, and none runs until
you turn it on (see [Writing a plugin](../PLUGINS.md#plugins-from-the-releases)).

| File | Contents |
|---|---|
| `lcmd-plugin-imap-PLUGINVERSION.zip` | IMAP mailboxes |
| `lcmd-plugin-examples-VERSION.zip` | short examples for programmers |
| `lcmd-plugin-totalcmd-PLUGINVERSION-linux-x86_64.zip`, `…-windows-x86_64.zip` | runs plugins of Total Commander |
| `lcmd-VERSION.tar.gz`, `lcmd-VERSION-vendor.tar.gz` | the source, and its dependencies for an offline [build](../BUILDING.md#build) |
| `…AppImage-sources.tar`, `…-flatpak-sources.tar`, `…-windows-sources.tar` | sources of libraries bundled in those packages and in the Windows ones (see [Licence](../../README.md#licence)) |
| `lcmd-VERSION-x86_64-windows-symbols.zip` | debugging symbols for [crash dumps](troubleshooting.md#crash-dumps) |
| `SHA256SUMS` | checksums of all files |

## Updating and removing

Download the new version from GitHub Releases, then:

| Package | Update | Remove |
|---|---|---|
| `.deb` | `sudo apt install ./lcmd_NEW-1_amd64.deb` | `sudo apt remove lcmd` (nothing is left behind, so `purge` is the same) |
| Tarball | unpack, run `./install.sh` again | `./install.sh --uninstall` |
| AppImage | replace the file | delete the file |
| Flatpak | `flatpak install --user lcmd-NEW.flatpak` (add `--reinstall` if Flatpak says it is already installed) | `flatpak uninstall --user io.github.mrgryzon.lcmd` |
| Arch | build the newer PKGBUILD | `sudo pacman -R lcmd` |
| Windows MSI | run the newer MSI | Settings > Apps |
| Windows zip | unpack over the old folder | delete the folder |

### News of updates on Windows

On Windows lcmd looks for new releases itself (the other packages are updated as
above, and lcmd there asks nothing). It only tells you: it downloads and installs
nothing.

- About a minute after it starts, and then about once a day, it asks GitHub for
  the latest release of your channel. A new version is announced once, with a
  **Download…** button that opens the page of the release, where the installer
  and the portable zip are. Nothing is said when there is nothing new or GitHub
  cannot be reached.
- **Help > Check for updates…** asks at once and says what it found, also while
  the automatic check is off.
- **Preferences > General > Updates** turns **Check for updates automatically**
  off, and sets the **Update channel**: *Stable* offers final releases, *Preview
  (beta)* also the versions published for testing. A preview version of lcmd
  uses Preview until you choose.

**Privacy:** the check is one request to `api.github.com` with the name and
version of lcmd (`lcmd/1.2.0`) and nothing about you or your files. As with any
connection, GitHub sees your network address. The proxy of Windows' settings is
used (a proxy configuration script is not), and certificates are checked by
Windows.

Your settings are not removed with the program. To see where they are, read
[The configuration files](customization.md#the-configuration-files).

## Setting as default file manager

Installing lcmd never changes your default. lcmd offers itself for folders, and
you choose it. This command works on every desktop:

```sh
xdg-mime default io.github.mrgryzon.lcmd.desktop inode/directory
```

It writes `~/.config/mimeapps.list`. Sandboxed apps follow it too.

An AppImage is in no list of applications until you add it with
AppImageLauncher or Gear Lever; then use the same steps.

### Make it the default

| Desktop | How |
|---|---|
| GNOME | Settings has no option for it: use the command above. Nautilus keeps showing the desktop's own folders and the shell may still start it. |
| KDE Plasma | System Settings > Default Applications > File manager, or the command |
| XFCE | Settings > Default Applications > Utilities > File Manager. See below if lcmd is not listed. |
| Cinnamon, MATE | Settings > Preferred Applications (Cinnamon: Default Applications), or the command |
| LXQt | Session Settings > File Associations > `inode/directory`, or the command |
| niri, sway, Hyprland and other minimal setups | the command is enough |

On XFCE, if lcmd is not listed, choose "Other..." and enter `lcmd %U`. Or
create `~/.local/share/xfce4/helpers/lcmd.desktop`:

```ini
[Desktop Entry]
Version=1.0
Type=X-XFCE-Helper
Name=lcmd
Icon=io.github.mrgryzon.lcmd
X-XFCE-Category=FileManager
X-XFCE-Commands=lcmd
X-XFCE-CommandsWithParameter=lcmd "%s"
```

To check the result:

```sh
xdg-mime query default inode/directory   # io.github.mrgryzon.lcmd.desktop
gio mime inode/directory
xdg-open ~
```

### `org.freedesktop.FileManager1`

Browsers, editors and other apps use this D-Bus service for "Show in folder".
While lcmd runs, it answers these requests, unless another file manager already
does (lcmd never takes the name over). Folders open as tabs of the active
panel. A file opens its folder with the cursor on it, and a request to show
properties also opens the Properties dialog.

To stop lcmd from claiming the service, set this in `desktop.toml`:

```toml
[general]
own_file_manager_dbus = false
```

To let the request start lcmd when it is not running, copy
`data/dbus/org.freedesktop.FileManager1.service` from the source to
`~/.local/share/dbus-1/services/` or `/usr/share/dbus-1/services/`. The file
runs `/usr/bin/lcmd`: change the path if lcmd is elsewhere.

**Warning:** Nautilus, Dolphin, Thunar and others ship a file of the same name.
The first one found wins, and two packages cannot both install it. Use it only
if lcmd is your only file manager.

The Flatpak answers these requests only while it runs.

To test it:

```sh
gdbus call --session --dest org.freedesktop.FileManager1 \
  --object-path /org/freedesktop/FileManager1 \
  --method org.freedesktop.FileManager1.ShowItems \
  "['file:///etc/hostname']" ""
```

## Opening locations from the command line

| Command | What it opens |
|---|---|
| `lcmd` | the last session, or your home folder |
| `lcmd LEFT RIGHT` | two folders, one in each panel |
| `lcmd --left DIR --right DIR` | a folder in a chosen panel |
| `lcmd --new-window LOCATION...` | the locations in a new window |
| `lcmd --config-dir DIR` | a separate configuration and session |

A location can be:

- a folder, a file, a relative path, `~`, or a path in quotes;
- a `file://`, `sftp://`, `smb://`, `ftp://`, `dav://`, `davs://` or
  `network://` address (lcmd asks for the password if needed);
- `trash:///`, or `admin:///` (opens as administrator);
- a place inside an archive, such as `lcmd '/a.zip!dir'`;
- a place of a plugin.

A file opens its folder with the cursor on the file. At a fresh start, the
first location opens in the left panel, the second in the right panel, and any
others as more tabs of the right panel.

If lcmd is already running, the locations open as new tabs of the active panel
of the last used window, and the window comes to the front. If a tab already
shows the folder, only the cursor moves. See
[Several windows](getting-started.md#several-windows). A start with
`--config-dir` is always a separate instance.

A location that cannot be used is skipped and reported on standard error. When
a running lcmd received it, the message is on that instance's standard error.
