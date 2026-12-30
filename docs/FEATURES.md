# lcmd at a glance

lcmd is a file manager for Linux and Windows that always shows two folders side
by side, in the spirit of Total Commander and Midnight Commander. Almost
everything has a keyboard shortcut, and copying, packing, searching and
comparing folders are built in.

![lcmd with two panels: a file list with tabs and marked files, and photos as thumbnails](screenshots/main-light.png)

This page is a short tour. Each section links to the page of the
[user guide](guide/README.md) with the details.

## Two panels and tabs

Work in one panel and copy or move to the other one. **Tab** switches panels.
Each panel has tabs (**Ctrl+T**), and they are back the next time you start
lcmd. **Space** marks files. The row of buttons at the bottom shows what the
F-keys do.

[Getting started](guide/getting-started.md)

## Copying, moving and deleting

**F5** copies and **F6** moves the marked items to the other panel. **F8**
deletes, by default to the trash. When a file already exists, lcmd shows you
both and asks what to do. Jobs can run in the background.

![The copy dialog with the target folder and options](screenshots/copy-dialog.png)

[Copying and moving](guide/files.md#copying-and-moving)

## Command palette

**Ctrl+Shift+P** finds any command by name and shows its key. You can change
every shortcut in Preferences > Keyboard.

![The command palette listing the view commands](screenshots/command-palette.png)

[Keyboard shortcuts](guide/customization.md#keyboard-shortcuts)

## Views

Show a folder as a full table, a brief list (**Ctrl+F1**), thumbnails
(**Ctrl+Shift+F2**) or Miller columns (**Ctrl+Shift+F3**). **Ctrl+F2** goes back
to the full table.

![Thumbnails of photos in one panel](screenshots/view-thumbnails.png)

[Views](guide/getting-started.md#views)

## Custom columns

Add your own columns with a short template, such as the file type, the month of
the last change or the permissions, in **Preferences > Panels and layout**.
**Ctrl+Shift+F1** switches to a view of your own. **Add column…** also offers
ready-made ones, such as the sender and subject of e-mail messages.

![Panels with columns for type, month and permissions](screenshots/custom-columns.png)

[Custom columns](guide/customization.md#custom-columns)

## Quick View

**Ctrl+Q** turns the other panel into a preview of the file under the cursor:
text, pictures or the details of the file. Press it again to close.

![A picture in Quick View beside the file list](screenshots/quick-view.png)

[The viewer and Quick View](guide/viewer.md)

## Viewer and Markdown preview

**F3** opens the viewer: text, hex, pictures and details of a file, also inside
archives. In a Markdown file, press **3** to read it as a formatted document.
**F4** opens the file in your editor.

![A Markdown file shown as a formatted document](screenshots/markdown.png)

[The viewer and Quick View](guide/viewer.md#markdown-preview)

## Pictures and full screen

Press **F11** in the viewer to see only the picture. **N** and **P** step to the
next and previous file, which makes a slideshow by hand.

![A picture in full screen](screenshots/full-screen.png)

[Pictures](guide/viewer.md#pictures)

## Archives and disk images as folders

**Enter** opens an archive like a folder: view files, and copy them out with
**F5**. **Alt+F5** packs and **Alt+F9** unpacks. ZIP, TAR, 7z, RAR and more are
supported; 7z and RAR need 7-Zip (RAR also works with `unrar`). **F8** deletes
files inside ZIP and TAR archives. ISO, floppy and virtual disk images open the
same way, also encrypted LUKS and BitLocker volumes.

![The inside of a ZIP file in the right panel](screenshots/archive.png)

[Archives](guide/archives.md) and [disk images](guide/disk-images.md)

## E-mail messages

**Ctrl+Page Down** opens an e-mail message like a folder: the text, the headers,
the attachments and attached messages. This works for `.eml` files, messages
saved by Outlook (`.msg`, `.oft`) and the files of a mail server's Maildir. A
mailbox in one file (mbox) opens with one `.eml` file for each message. Nothing
is changed.

![An e-mail message opened like a folder in the right panel](screenshots/message.png)

[E-mail messages](guide/archives.md#e-mail-messages)

## Search

**Alt+F7** searches by name, text, size, date and attributes, also inside
archives. **Show in panel** turns the results into a list you can copy or
delete.

![Search results for PDF files](screenshots/search.png)

[Searching for files](guide/search.md)

## Multi-rename

**Ctrl+M** renames many files at once and shows the new names while you type.
The mask `Alps-[YYYY]-[C]` gives `Alps-2026-001.png`, `Alps-2026-002.png`, and
so on.

![Multi-rename with a preview of the new names](screenshots/multi-rename.png)

[Multi-rename](MULTI_RENAME.md)

## Synchronize folders

**Ctrl+Shift+Y** compares two folders and lists the differences. You choose what
to copy or delete; nothing happens until you press **Synchronize**.

![The differences between two folders](screenshots/synchronize.png)

[Synchronizing folders](guide/synchronize.md)

## More file tools

**Alt+Shift+F7** shows what takes the space in a folder. The Files menu also has
checksums, and you can find duplicates, split and join files, and compare them.

[File tools](guide/file-tools.md)

## Terminal

**Ctrl+E** goes to the command line under the panels. **Ctrl+`** opens a
terminal panel that follows the folder, and **Ctrl+O** shows it over the whole
window.

![The terminal below the two panels](screenshots/terminal.png)

[Command line and terminal](guide/terminal.md)

## User commands

Add your own commands that run a program or a script on the marked files.
Set them up in **Preferences > User commands** and give them a shortcut.

[User commands](guide/customization.md#user-commands)

## Plugins

Plugins add archive types, places, file fields, viewers and commands, and can
have settings pages and forms of their own. They are off until you turn them on
in **Preferences > Plugins**. A plugin runs with all your rights, so use only
those you trust.

![The Plugins page of Preferences with example plugins](screenshots/plugins.png)

[Plugins](guide/plugins.md)

## Network places and cloud storage

Open SFTP, FTP and FTPS servers like folders, with **Network > Connect to
server…** or by typing an address after **Ctrl+L**. lcmd has its own SFTP and
FTP clients for Windows, and for Linux systems that lack them. Amazon S3 (and
compatible services) and Azure storage work the same way. On Linux, GVfs also
gives you SMB, WebDAV and NFS.

![The Places menu with two saved servers](screenshots/places.png)

[Network places](guide/network.md) and [cloud storage](guide/cloud.md)

## Skins and settings

Pick a skin in **Preferences > Appearance > Skin**, or make your own. lcmd also
follows the light or dark style of your desktop. Open Preferences from the main
menu (**F9**).

![Four skins: Blossom, Ledger, Linen and Pixels](screenshots/skins.png)

[Skins](guide/skins.md) and [customizing lcmd](guide/customization.md)

## Languages

lcmd speaks 19 languages and follows the language of your system. Choose another
one with **Preferences > General > Language**.

![The main window in Polish](screenshots/main-pl.png)

The translations were made by machine and are not all reviewed by native
speakers. Corrections are welcome.

[Languages](guide/customization.md#languages)

## On Windows

The right-click menu also offers Explorer's own menu (**More > System menu**),
with the entries of other programs. A WSL distribution can be the shell of the
terminal panel, and lcmd tells you when there is a newer release.

[Windows](guide/windows.md)

## Installing

There are an AppImage, a tarball, a `.deb` package, a Flatpak, a PKGBUILD for
Arch Linux and a Windows installer. On Linux, lcmd needs GTK 4.18 and
libadwaita 1.7 or newer.

[Installing](guide/installing.md)

## Licence

lcmd is free software under the GNU General Public License, version 3 or later.
The source code is at <https://github.com/mrgryzon/lcmd>.
