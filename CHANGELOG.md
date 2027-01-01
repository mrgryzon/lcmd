# Changelog

## Unreleased

### New

- **Help > Donate with GitHub Sponsors** and **Donate with Ko-fi** open the pages
  where you can support lcmd. **About lcmd** has the same links under **Details**.

### Fixes

- On Linux, one mount with `#` in its name (a network share, for example) no
  longer hides all mounts from lcmd on newer kernels, where moving to the trash
  then failed for every file and Places missed drives.
- An SFTP or FTP connection to a server whose name takes too long to look up
  says that the name could not be looked up, not that the server did not answer.
- The columns for the sender, subject and date of e-mail messages, and those of
  plugins, no longer stay empty for some files now and then.
- A panel no longer misses files that were added, removed or changed when more
  happens in its folder at once than the system can report; Ctrl+R was needed
  before.
- After you cancel the opening of a folder, the panel also shows what was added,
  removed or changed meanwhile in the folder it goes back to; Ctrl+R was needed
  before.
- On Windows, a panel showing a folder on a network share updates by itself
  again after the share was away for a while.
- Flatpak: the terminal panel starts Bash, not `/bin/sh`, unless you chose a
  shell: the panel follows a `cd` typed there again, and a command that failed
  shows its output.
- Split, Combine, Encode, Decode and checksum files no longer let other people
  read what is made from a file that only you may read. On Linux, what they
  write has no more rights than its sources.
- A step of Undo that fails on an error, such as a full or failing disk, stays in
  the history, so that Ctrl+Z can try it again. If it fails a second time, it
  leaves the history, so that the older operations can be undone.
- Unpack no longer stops at the first file it cannot write. It asks as Copy does,
  with Retry, Skip and the same answer for all errors of that kind.
- A running **Disk usage** scan follows its tab when the tab moves to the other
  panel or to another window; its progress and result were lost before. Closing
  the tab now stops the scan.
- The tooltip of a tab with search results, duplicate files, a branch view, a
  Disk usage listing or the trash shows its title instead of an internal address.
- **Network locations** no longer says that a password is stored in the settings
  file after **Forget password** in the notice about it.
- An error of S3 or Azure storage says first what happened, with the long
  technical text of the service below it.
- **Saved locations** in **Connect to server** says what kind of place a plugin's
  location is instead of showing its internal address.
- The **Undo** button of an old message no longer says that the operation is
  undone already when it was not and can no longer be.
- Closing **Compare by content** while the files were still being read could end
  lcmd.
- A cloud connection with an endpoint of its own that you did not save keeps it
  across a restart: its tabs go to that server again, not to Amazon or Azure, and
  ask you to sign in.
- A saved cloud location with an endpoint of its own that is not connected yet is
  no longer reached at Amazon or Azure when you type its address as a target:
  lcmd says that the server is not connected.
- Panels no longer list the unfinished files and folders of a running copy, move
  or other job. On Windows they came and went under the cursor, and the next
  command could fail with "not found". What an ended lcmd left behind stays
  visible.
- Several operations at once on an FTP server that allows only one or two
  connections no longer fail with "accepts no more connections now" while the
  server still counts a connection that was just closed. They also no
  longer try a password that the server refuses each on their own.
- An operation on an FTP server with room for one connection no longer fails with
  "accepts no more connections now" when lcmd has just closed its own and the
  server has not noticed yet. It is tried again for up to three seconds.
- On Windows, a file unpacked over a read-only one is no longer marked as
  temporary, which some backup and synchronization programs leave out.
- Linux: `zbus` and `zgvariant`, libraries lcmd reads and saves passwords with,
  are updated to versions without the weaknesses RUSTSEC-2026-0751 and
  RUSTSEC-2026-0752. Neither affected lcmd.
- `THIRD_PARTY_LICENSES.txt`, the list of the libraries in lcmd with their
  licences, is now `THIRD_PARTY_NOTICES.txt`, and `LICENSE` holds only the text of
  the GPL, so that GitHub and other tools recognize the licence. The licence of
  lcmd is the same as before: GPL, version 3 or later.

## 1.0.0-beta.3 - 2026-12-30

The largest update since the first beta: e-mail messages and mailboxes open like
folders, plugins have forms and settings pages, and on Windows there are WSL
shells, the system's context menu and a notice of new releases. It also fixes a
security problem of the terminal on Windows. Your settings and tabs stay when you
update.

### Security

- Windows: text printed in the terminal panel, such as a file you show or the
  output of a server you are connected to, could make lcmd open a folder on another
  computer. Windows offers your sign-in to that computer then. The panel now
  follows the terminal only to folders on drive letters. Both earlier betas have
  this problem on Windows; Linux is not affected.
- Linux: `zbus`, the library lcmd reads and saves passwords with, is updated to a
  version without the weakness RUSTSEC-2026-0740. Another program of your session
  could make lcmd use much memory or lose its connection to the keyring.

### New

#### E-mail messages and mailboxes

- E-mail messages open like a folder with Ctrl+Page Down, and with Right in the
  Full view: `.eml` files, messages saved by Outlook (`.msg`, `.oft`) and the files
  of a mail server's Maildir, also those that Dovecot compressed. Inside are the
  text with the right letters, the headers, the attachments and attached messages.
  View them with F3, copy them out with F5, or search them with "Search inside
  archives". F3 on a message of Outlook shows its header and text. Nothing is
  changed. Enter opens a message in its application, as before.
- Mailboxes in one file (mbox) open like a folder with one `.eml` file for each
  message: those of a mail server (`/var/mail/ann`), of Thunderbird, and exported
  `.mbox` files. The names say when a message was sent, by whom and its subject.
  Each message opens again with its text and attachments. The mailbox is never
  changed.
- Columns for the sender, subject and date of e-mail messages. Add them to a view
  in Preferences > Panels and layout > View modes. Only the messages in view are
  read, or all of them when you sort by one of the columns.
- The viewer (F3) colours the source of an e-mail message: header names and
  values, quoted lines, the signature and the borders between parts.

#### Plugins

- Plugins have settings pages (**Preferences > Plugins**, the plugin,
  **Settings…**), and **Remove saved settings…** clears what was saved, also for
  plugins that are gone.
- A plugin's command can ask what to do in a form, and remembers your answers,
  except passwords.
- The connection forms of plugins can explain a field, choose a file or folder,
  show fields only when needed, fold rarely used ones under **Advanced**, take
  several passwords and mark the field that a server refused.
- New sample plugins: "Jupyter notebooks" shows notebooks (`.ipynb`) in the viewer
  and adds columns for their language and cells, also in Polish. "Resize
  pictures" makes smaller copies of the marked pictures; it needs Python with the
  Pillow library.
- The sample plugin for IMAP mailboxes searches on the server, asks about a
  certificate the system does not trust, sets the port by the security choice and
  has a settings page. Its own archive type for `.eml` files is gone: lcmd opens
  messages itself.
- The sample plugin "Folder places" can also change files. A place is read only
  until you untick "Read only" in its connection, and nothing outside the chosen
  folder is read or changed.
- For plugin authors: manifests may declare `[settings]` and more kinds of
  fields, lcmd has a `form` method and passwords by field, and the Python and
  Rust helpers use them. The first two betas ignore most of this, but refuse a
  plugin whose connection form has several choices or a second password; see
  [Writing a plugin](https://github.com/mrgryzon/lcmd/blob/v1.0.0-beta.3/docs/PLUGINS.md#forms-settings-and-passwords).

#### Windows

- Each WSL distribution can be the shell of the terminal panel (Preferences >
  Terminal > Shell, such as "Ubuntu (WSL)"). The panel and its bash, zsh or fish
  follow each other, and `cd` and inserted names in the command line use the
  distribution's paths. Known limit: with bash in a distribution, the command that
  lcmd uses to change the folder can stay visible in the terminal after a
  background job has ended.
- The system's own context menu, with the entries of 7-Zip, Git and other
  programs, **Share**, **Restore previous versions** and so on. It opens from
  **System menu** in the right-click menu: under **More** for files and folders, at
  the end for the empty space of a panel. **Right click opens** (Preferences >
  Panels and layout) makes it the only menu or leaves the entry out; Shift+right
  click always opens lcmd's menu. The command "System menu" can be given a
  shortcut. A program of its own shows the menu, so an entry that crashes or hangs
  does not take lcmd with it.
- lcmd tells you when there is a newer release. About once a day it asks GitHub,
  sending nothing about you or your files, and announces a new version once, with a
  button that opens its download page; nothing is downloaded or installed by
  itself. **Help > Check for updates…** asks at any time. Preferences > General >
  Updates turns the automatic check off and chooses the Stable or Preview channel.

#### Columns

- A view lists only the columns it shows, plus Name, Ext, Size, Date and Attr.
  **Add column…** offers the others, with a short text for each and a search
  field: Owner, Comment, Git, the columns of e-mail messages and your custom
  columns. A button in the column's row removes it again, and a column the panels
  have no room for says so. Columns you had turned on stay as they are. The button
  for making a column of your own is now called **New custom column…**.

#### Files, servers and pictures

- **F8** deletes files and folders inside TAR archives, also compressed ones. The
  other files keep their names, times and owners, and hard links to a deleted
  file keep its content.
- A large folder on a server is shown while it loads, also with the built-in SFTP
  and FTP clients. A folder that could not be read to the end shows the error
  alone.
- Split, Combine and Encode offer earlier targets in their folder field, accept
  `~` and make a folder that does not exist yet. Decode now asks for the folder
  too, with the other panel's filled in.
- BMP and ICO pictures are shown on Windows too: in the viewer, Quick View and as
  thumbnails. On every system, icon files show their largest picture with its
  transparency, and cursor files (CUR) are shown as pictures.

### Faster

- lcmd starts faster with many tabs open: a tab is set up when it is first shown.
- Windows: lcmd starts faster, by about a third of a second.
- Copying several files out of a solid 7z or RAR archive (F5, drag, paste) is many
  times faster: the archive is unpacked once, not once for every file. A RAR
  archive with a password is the exception.
- Windows: a Recycle Bin with thousands of items shows the first ones at once and
  the rest while it is read, instead of after most of a minute. A recycled ZIP
  file is listed as a file, not as a folder.

### Fixes

- Undo could move the wrong file to the trash after a later operation had replaced
  what an earlier one left, for example when you copied a file, moved the original
  onto the copy with Overwrite and pressed Ctrl+Z. The earlier step now leaves the
  undo history.
- Packing, also in administrator mode, no longer replaces a file that appeared
  under the name of the archive or of one of its volumes while the job ran.
- Tabs: closing or moving the shown tab could leave an empty list, when the tab
  that took its place had not been shown since lcmd started. Files could be
  dragged out of a list only in the tabs that were shown when the window opened. A
  tab dragged to the other panel kept acting for the panel it came from: clicks,
  marks, opening a folder and the context menu.
- After Copy here (Shift+F5), a new file or folder or a rename, the list could
  stay where it was with the new item just below the visible part.
- In the Brief view, a file that changed while you were typing its new name
  could be renamed to what you had typed so far.
- **Browse inside** (Ctrl+Page Down) also works for files inside archives and on
  SFTP and FTP servers, where the command was off.
- Terminal panel: after changing folders several times in quick succession and
  going back to one of them, the panel could jump to a folder visited in
  between.
- Windows: `cd C:\Windows` in the command line works; a backslash separates
  folders there and no longer escapes, and a path with spaces needs no quotes.
- Windows: a folder or file can be renamed to another upper or lower case with
  Move (F6) too, not only with F2. A copy that would differ from its original
  only in case now says so.
- In a place of a plugin, a file or folder can be renamed to its own name in
  another case also where the folder behind the place ignores case, as a folder
  on Windows does. It said that the file already exists.
- A folder typed as the target of Copy, Move, Split, Combine, Encode or Decode
  may be on a server reached with a user name (`sftp://ann@host/folder`), also
  as a path relative to such a folder. Passwords in addresses are still refused.
- Split, Combine and Encode no longer answer "Enter a folder." to the folder they
  suggest themselves, when it is on a server reached with a user name or opened
  through `admin:///`.
- File comments, checksums, Split and Encode work on addresses without a host,
  such as `admin:///`. They failed with "unsupported operation".
- A server or cloud location that cannot be reached says why. A server whose name
  cannot be looked up is reported as such, with a note that the name may be wrong
  or that there may be no network connection; without a network, SFTP used to say
  that no SSH key was found, and cloud storage "The server did not answer in
  time."
- In **Connect to server**, the protocol follows a scheme typed in the address,
  such as `ftp://`, and an error no longer stays after you choose another
  protocol.
- The form of a network location no longer makes Tab stop at notes on which
  there is nothing to do, such as the warning that FTP is not encrypted. A screen
  reader says such a note with the field it is about.
- "Open with" opens a temporary copy of a file of cloud storage, of lcmd's own
  SFTP or FTP client or of a place of a plugin, as Enter does. The application
  used to get an address it could not read. Several marked files are asked about
  once and opened together. The right-click menu of such a file has **Open** and
  **Open with**.
- Enter on a file of a server mounted by the system (such as SFTP) whose name
  says nothing about its type opens "Open with" instead of reporting that no
  default application was found.
- The free space under a list in a place of a plugin, or on an SFTP server
  reached through an alias, names the place as the path bar does instead of
  showing an internal address.
- Where lcmd says that the places of a plugin are read-only, or cannot do
  something, it spells their name correctly ("mailboxes", not "mailboxs").
- While a column is dragged to another place in Preferences, the pointer shows
  the column's title, not its internal name.
- Windows: restoring from the Recycle Bin or deleting from it no longer leaves
  the item's record behind.
- Windows: the tooltip of a button that opens a file or folder chooser no longer
  stays on top of the chooser.
- On Windows, Multi-rename says with lcmd's own sentence that another program has a
  file or folder open when it finds that out while checking the new names.

## 1.0.0-beta.2 - 2026-12-29

Fixes for the first beta, above all for cases where a file could be lost or
replaced when something went wrong. There are no new features. Your settings and
tabs stay when you update.

### No file lost or replaced

- A copy, move, unpacking, split, combine or multi-rename no longer replaces a
  file that another program made under the same name while the job ran. A copy or
  move asks what to do; the others stop and say so.
- In administrator mode, a rename never replaces another file without asking.
- When the destination folder is unmounted, removed or replaced by a link during a
  copy or move, the job stops. The rest of the files used to go to the wrong
  place.
- A move to another drive on Windows, or to another disk in administrator mode,
  removes the originals only when the copies are on the disk. A power cut could
  lose both.
- Deleting a folder permanently leaves it alone when anything is mounted inside
  it, and names the mount point. It used to delete what was in there too. On btrfs,
  subvolumes inside a folder no longer stop its deletion.
- Moving a folder with something mounted inside to another disk is refused before
  anything is copied.
- Decoding a damaged file no longer replaces a good file of the same name.
- TAR archives with a sparse file in many pieces (`tar -S`): the files stored after
  it could be missing without a word when you browsed, unpacked or tested the
  archive, and adding a file lost them. Now they are all there, "Test archive" lists
  the sparse file as left out, and adding to such an archive is refused.
- File comments stay when `descript.ion` cannot be written, such as on a full
  disk, and lcmd says so. After a cancelled job, the comments of the files that
  were already moved are with them.
- Restoring from the trash: a failed try leaves no empty file or folder in the old
  place, read-only folders can be restored, and an item that is back is no longer
  reported as failed.
- Undo of a new folder with several levels (`a/b/c`) removes all of them, and
  never a folder that was there before.
- Settings: a file that is a symbolic link stays one, a full disk while older
  settings are converted loses nothing, and every damaged session file is kept as
  a copy.
- What an interrupted paste, or a failed change of upper and lower case on a
  drive such as a FAT stick, leaves behind is put right at the next start.

### Other fixes

- Administrator mode copies and moves folders that only the administrator may
  open. Each file in them used to be reported with "source and destination are the
  same".
- Moving thousands of selected files to another disk took minutes; now it takes
  seconds.
- A panel stays where you scrolled it when files change in the folder, and the
  cursor no longer jumps to an item that is listed late.
- On leaving an archive or a folder, the cursor no longer shows on ".." for a
  moment.
- A login to an SFTP server no longer waits for ever for an SSH agent that does
  not answer.
- A font size chosen in Preferences applies also with "From the skin" and "System
  default".
- Long messages wrap instead of being cut off, and the menu of a tab has no
  needless scroll bar.
- Windows: F2 can change only the case of a folder's name (`docs` to `Docs`), and a
  folder can be renamed also while a panel shows a folder inside it through a junction.
- Windows: "Save as type" is no longer empty when you save a file list or a crash
  report.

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
