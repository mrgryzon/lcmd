# Changelog

## Unreleased

- Fixed: in administrator mode, a folder that only the administrator may open
  could not be copied or moved to another folder or disk: each file was reported
  with "source and destination are the same". A file that would really be written
  over itself, through a link or a mounted folder, is now also found there.
- Fixed: in administrator mode, renaming a file to a name that was taken replaced
  the file that had it. It is now kept and the rename is reported as failed. A
  file that appears under a name while something is copied, moved, downloaded or
  renamed to it is no longer replaced unasked either; the usual question comes.
- Fixed: saving replaced a settings file that was a symbolic link, as dotfile
  managers make them, by a plain file. The file it leads to is now written.
- Fixed: restoring from the trash reported that an item could not be restored
  although it was back, when only its record in the trash could not be removed.
- Fixed: undoing a new folder made with several levels (`a/b/c`) left the upper
  ones, and a failed one could leave some of them behind. Both now take away all
  that was made. Undo no longer offers to remove a folder that was there already.
- Fixed: a paste of text or an image as a new file that was interrupted left a
  temporary file that stayed. The next start now removes it.
- Fixed: when a rename that only changes the case of a name failed half way on a
  drive such as a FAT stick, the message did not say that the item was left under
  a temporary name. It now does, and the next start gives the name back.
- Fixed: on Windows, a folder could not be renamed, moved or deleted while a
  panel showed a folder inside it through a junction or a symbolic link.
- Fixed: on leaving an archive or a folder, the focus frame, or the cursor
  itself, could show on the ".." row for a moment before it was back on the
  item just left; on a busy computer this was easy to see.
- Fixed: a panel scrolled with the wheel or the scroll bar jumped back to the
  cursor when files changed in the folder, and lost a turn of the wheel made
  right after an arrow key. It now stays where you scrolled it.
- Fixed: the cursor jumped to a new or renamed item that was listed late, also
  when you had moved the cursor in the meantime.
- Fixed: decoding a damaged file replaced a good file of the same name. The
  existing file now stays, and lcmd says so.
- Fixed: deleting a folder permanently also deleted what was in another folder
  mounted inside it (a bind mount). A folder with anything mounted in it is now
  left alone, and lcmd names the mount point. On btrfs, subvolumes inside a folder
  no longer stop its deletion.
- Fixed: a login to an SFTP server waited for ever when the SSH agent accepted
  the connection but never answered. lcmd now goes on without the agent after a
  few seconds, or after a minute and a half when the agent was to sign, as it may
  be asking you to confirm.
- Fixed: a copy or move replaced, without asking, a file that another program had
  made under the same name while the job ran. It is now a conflict like any
  other.
- Fixed: when the destination folder was unmounted, removed or replaced by a link
  during a copy or move, the rest of the files went to the wrong place. The job
  now stops and says so, and a move keeps its sources.
- Fixed: a font size changed in Preferences was lost while the font said "From
  the skin" or "System default". The size is now kept and applies to that font.
- Fixed: the menu of a tab, such as of a locked one, could be cut with a scroll
  bar when it was opened again.
- Fixed on Windows: "Save as type" was empty when saving a crash report or a
  file list.
- Fixed: a long message at the bottom of the window was cut off; it now wraps
  onto several lines.
- Fixed: a damaged session file replaced the copy kept of an earlier damaged one,
  and was written over when no copy could be made. Every copy now stays, and the
  file is left alone until there is one.
- Fixed: when the disk was full while settings of an older version were split
  into the new files, some settings were lost at the next start. The old file now
  counts until all the new ones are written.
- Fixed: file comments could be lost when something failed: all comments of a
  folder when `descript.ion` could not be replaced on a full or failing disk, and
  the comment of a moved file when it could not be written in the new folder. The
  old comments now stay, and lcmd says so. Cancelling a job no longer leaves the
  comments of the files already moved behind.
- Fixed: when restoring an item from the trash failed, an empty file or folder
  could be left in its old place, so that a second try found the name taken. A
  read-only folder could not be restored at all. Both now work as expected.
- Fixed: unpacking an archive, or packing into 7z volumes, replaced a file that
  another program had made under the same name while the job ran. That file now
  stays, and lcmd says so.
- Fixed: splitting and combining files replaced a file that another program had
  made under the same name in the meantime.
- Fixed: a multi-rename replaced a file that another program had made under one of
  the new names at that moment. It now stops and takes back what it renamed.
- Fixed: in administrator mode, a move to another disk removed the sources before
  the copies were on that disk, so a power cut could lose both. It now waits for
  them, as other moves do, and keeps a source that changed while it was moved.
- Fixed: on Windows, a move to another drive removed the sources before the copies
  were on that drive, so a power cut could lose both. It now waits for the data to
  be written.
- Fixed: a move to another disk of a folder with something mounted inside copied
  everything and then left the folder in place. It is now refused before anything
  is copied.
- Fixed on Windows: a folder could not be renamed when only the case of its name
  changed, such as `docs` to `Docs`.
- Fixed: moving thousands of selected files to another disk took minutes, while
  moving the folder they are in took seconds.

## 1.0.0-beta.1 - 2026-12-28

This is the first public version of lcmd, a keyboard-driven, dual-pane file
manager for Linux and Windows. It is a beta: please report what goes wrong in
[Issues](https://github.com/mrgryzon/lcmd/issues), and keep backups of anything
important.

- Two panels with tabs, history and several views; more windows if you want.
- Function keys, a command palette (Ctrl+Shift+P) and a shortcut you can change
  for every command.
- Copy, move and delete as jobs you can queue, with questions about existing
  files, checking of copies and Undo.
- ZIP, TAR, 7z and RAR archives open like folders; pack, unpack and test them.
- Disc, floppy and virtual disk images open like folders, also encrypted ones
  such as LUKS and BitLocker.
- Search by name, text, size and date; rename many files at once with a preview;
  compare and synchronize folders.
- Find duplicates, see what takes up disk space, check checksums.
- A viewer for text, hex, pictures, Markdown and file details, and Quick View in
  the other panel.
- A terminal and a command line that follow the folder of the panel.
- SFTP, FTP and FTPS, SMB and WebDAV on Linux, S3 and Azure storage.
- Skins, your own commands, custom columns and plugins.
- English and 18 translations, made by machine translation.

The [user manual](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/README.md) says how to
[install](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/installing.md) and use it.

### Known limits

- The Linux packages need glibc 2.41 or newer (Debian 13, Ubuntu 25.04). On
  older systems use the Flatpak, which has
  [limits of its own](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/installing.md#limits-of-the-sandbox):
  7z and RAR do not work in it, and its terminal does not see the programs of
  your system.
- 7z and RAR need 7-Zip or `unrar` installed, and RAR archives cannot be made.
  [Archives](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/archives.md)
- In disk images only FAT and exFAT volumes can be changed. HFS+ and APFS
  cannot be read.
  [Disk images](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/disk-images.md)
- Files in archives and on servers cannot be pasted or dragged into other
  programs; copy them to a local folder first.
- Search does not look into network places.
  [Search](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/search.md#things-search-does-not-do)
- FTP works in passive mode only, without proxies.
  [Network places](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/network.md)
- On Windows, SMB, WebDAV, NFS and AFP addresses do not work (use network drives
  or `\\server\share`), screen readers read only the window title, and the
  installer is not signed.
  [Windows](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.1/docs/guide/windows.md)
