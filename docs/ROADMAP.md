# Roadmap

What is planned for lcmd, what may come later, and what is not planned. lcmd is
maintained by one person in their spare time, so there are no dates. Ideas and
votes are welcome as issues; what several people need comes first.

## Before version 1.0

lcmd is in beta. No new features until 1.0: the work goes into what the beta
shows.

- **Bugs that testers report,** above all anything that loses or damages a file.
- **More tests of failures:** copy, move, delete, synchronize, pack and unpack
  with a full disk, a lost connection, a killed program and a power cut.
- **The first five minutes:** what confuses someone new to lcmd.

## Later, maybe

Each of these waits until somebody needs it; an issue that says what for helps.

- **Archives and disc images:** deleting inside TAR archives; Nero, Alcohol 120%
  and CloneCD images.
- **Disk images:** HFS+ and APFS, more kinds of BitLocker and LUKS keys, rare
  variants of NTFS, ext and Btrfs. All read-only.
- **File system snapshots:** browse the Btrfs, Snapper or ZFS snapshots of a
  folder, see what changed and bring files back.
- **Copying files from servers and archives into other programs** with the
  clipboard or by dragging. Within lcmd this works.
- **Photo, music and video details as panel columns.** Multi-rename and
  Properties have them.
- **FTP and SFTP:** show a large folder while its list is still loading.
- **Plugins:** forms for their settings and questions.
- **An editor** inside lcmd, for small text files.
- **Preferences and the toolbar** in very narrow windows (360 px).
- **Packages:** ARM64 for Linux, smaller executables, a signed Windows
  installer.

## Not planned

- **Package repositories.** The packages are on
  [GitHub Releases](https://github.com/mrgryzon/lcmd/releases) only.
- **Disk images:** formatting, checking or repairing volumes, changing
  partitions, and writing to file systems other than FAT and exFAT. The reasons
  are in [DISK_IMAGES.md](DISK_IMAGES.md), "Scope".
- **FTP:** active mode, copying from server to server, proxies.
- **Attributes and permissions** in archives and in cloud storage.
- **Windows on ARM** and 32-bit systems.
