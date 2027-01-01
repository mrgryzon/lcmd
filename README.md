# lcmd

[![CI](https://github.com/mrgryzon/lcmd/actions/workflows/ci.yml/badge.svg)](https://github.com/mrgryzon/lcmd/actions/workflows/ci.yml)

lcmd is a keyboard-driven, dual-pane file manager for Linux and Windows. Copy,
move and compare files side by side, open archives and disk images like
folders, search, rename many files at once, synchronize folders and connect to
servers. It is written in Rust with GTK4 and libadwaita.

**lcmd is in beta.** Version 1.0.0 is not out yet. Please report problems in
[Issues](https://github.com/mrgryzon/lcmd/issues).

**[Download lcmd for Windows or Linux](#download)**

![lcmd with two file panels: tabs and marked files on the left, photos as thumbnails on the right](docs/screenshots/main-light.png)

## Download

| Your system | Download | How to install |
|---|---|---|
| Windows 10 or later, 64-bit | [**Installer** (`.msi`)](https://github.com/mrgryzon/lcmd/releases/download/v1.0.0-beta.3/lcmd-1.0.0-beta.3-x86_64.msi) or [portable zip](https://github.com/mrgryzon/lcmd/releases/download/v1.0.0-beta.3/lcmd-1.0.0-beta.3-x86_64-windows-portable.zip) | [Windows](docs/guide/installing.md#windows) |
| Debian 13 or newer, Ubuntu 25.04 or newer | [**`.deb`**](https://github.com/mrgryzon/lcmd/releases/download/v1.0.0-beta.3/lcmd_1.0.0-beta.3-1_amd64.deb) | [Debian and Ubuntu](docs/guide/installing.md#debian-and-ubuntu) |
| Another x86_64 Linux with glibc 2.41 or newer | [**AppImage**](https://github.com/mrgryzon/lcmd/releases/download/v1.0.0-beta.3/lcmd-1.0.0-beta.3-x86_64.AppImage) or [tarball](https://github.com/mrgryzon/lcmd/releases/download/v1.0.0-beta.3/lcmd-1.0.0-beta.3-x86_64-linux.tar.gz) | [AppImage](docs/guide/installing.md#appimage), [tarball](docs/guide/installing.md#binary-tarball) |
| Ubuntu 24.04 LTS or another older system | [**Flatpak**](https://github.com/mrgryzon/lcmd/releases/download/v1.0.0-beta.3/lcmd-1.0.0-beta.3.flatpak) | [Flatpak](docs/guide/installing.md#flatpak) |
| Arch Linux | build it with the PKGBUILD | [Arch Linux](docs/guide/installing.md#arch-linux) |

Plugins, checksums and older versions are on the
[releases page](https://github.com/mrgryzon/lcmd/releases), the only official
source of lcmd packages. To update, download the new version and install it.
See [Installing](docs/guide/installing.md).

On Linux you need glibc 2.41 or newer, and for the `.deb` and tarball also GTK
4.18, libadwaita 1.7 and VTE 0.80 or newer. The Flatpak runs on older systems.

lcmd is a young project maintained by one person. It is tested carefully, but
it moves, overwrites and deletes files, so keep backups of anything important.

## Why lcmd

I made lcmd for my own everyday use. The existing file managers were always
missing something, or just weren't compatible with me. It turned out not too
bad, so I wanted to share it.

## Highlights

- **Two panels.** Each has its own tabs, history and views, and you can open
  more windows. [Getting started](docs/guide/getting-started.md)
- **Keyboard first.** Function keys, a command palette (Ctrl+Shift+P) and a
  shortcut you can change for every command.
  [Keyboard shortcuts](docs/guide/customization.md#keyboard-shortcuts)
- **Copying in the background.** Copy, move and delete run as jobs that you can
  queue. lcmd asks about files that already exist, can verify copies, and can
  undo. [Working with files](docs/guide/files.md)
- **Archives as folders.** ZIP, TAR, 7z, RAR, e-mail messages and mailboxes
  open like folders; pack, unpack and test. 7z and RAR need an outside program.
  [Archives](docs/guide/archives.md)
- **Disk images.** ISO files, floppy images and virtual hard disks open like
  folders, also encrypted volumes such as LUKS and BitLocker.
  [Disk images](docs/guide/disk-images.md)
- **Search and tools.** Search by name, text, size and date; rename many files
  with a preview; compare and synchronize two folders.
  [Search](docs/guide/search.md), [file tools](docs/guide/file-tools.md),
  [synchronize](docs/guide/synchronize.md)
- **Viewer.** F3 shows text, hex, pictures, Markdown and file details. Quick
  View (Ctrl+Q) shows them in the other panel. [Viewer](docs/guide/viewer.md)
- **Terminal.** A terminal and a command line inside the window, which follow
  the folder of the panel, also in WSL. [Terminal](docs/guide/terminal.md)
- **Servers and cloud.** SFTP and FTP/FTPS (also with clients built into lcmd),
  SMB and WebDAV on Linux, Windows shares on Windows, S3 and Azure storage.
  [Network places](docs/guide/network.md), [cloud storage](docs/guide/cloud.md)
- **Make it yours.** Skins, your own commands, custom columns and plugins.
  [Extending lcmd](docs/extending/README.md)
- **Languages.** English and 18 translations.
  [Languages](docs/guide/customization.md#languages)

| Multi-rename | Synchronize folders |
|---|---|
| ![Multi-rename with a preview of the new names](docs/screenshots/multi-rename.png) | ![The differences between two folders](docs/screenshots/synchronize.png) |
| **Terminal** | **Viewer** |
| ![The terminal below the two panels](docs/screenshots/terminal.png) | ![The viewer showing a text file](docs/screenshots/viewer.png) |

## First steps

| Key | What it does |
|---|---|
| **Tab** | Switch to the other panel |
| **Space** | Mark a file |
| **F3** | View the file; **Esc** returns |
| **F5** | Copy the marked files to the other panel |
| **Ctrl+Shift+P** | Find any command by its name |

**F1** opens the manual in your web browser.

## Documentation

- [User manual](docs/guide/README.md)
- [Features at a glance](docs/FEATURES.md)
- [Extending lcmd](docs/extending/README.md)
- [Building and testing](docs/BUILDING.md)
- [Contributing](CONTRIBUTING.md)
- [Security policy](SECURITY.md)
- [Changelog](CHANGELOG.md)
- [Roadmap](docs/ROADMAP.md)

## Use of AI

lcmd is a one-person project made in limited spare time, so AI was used
heavily to build it, including most of the code. The ideas are mostly human.
Changes are tested automatically by AI, and the maintainer then tries the app
by hand and reviews how it looks and behaves. The code itself is not
systematically reviewed by a human.

## Contributing

Bug reports and small fixes are welcome: [CONTRIBUTING.md](CONTRIBUTING.md)
says how to build, test and propose a change. After cloning, run
`tools/setup-git.sh` once to use the project's shared git settings.

## Licence

Copyright © 2026 lcmd contributors.

lcmd is free software under the GNU General Public License, version 3 or (at
your option) any later version; see [LICENSE](LICENSE).
[THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) lists the libraries and
crates it uses, with their licences; the About dialog shows it too. Every
release attaches the sources it was built from; see
[Releasing](docs/RELEASING.md).
