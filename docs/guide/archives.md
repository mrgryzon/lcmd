# Archives

lcmd treats an archive like a folder: you browse it, view its files and copy
them out. Packing, unpacking and testing are commands with dialogs that run as
background jobs.

- [What is supported](#what-is-supported)
- [Browsing](#browsing)
- [Copying files out and changing archives](#copying-files-out-and-changing-archives)
- [Packing](#packing)
- [Unpacking](#unpacking) and [testing](#testing)
- [Passwords on archives you open](#passwords-on-archives-you-open)
- [RAR archives](#rar-archives) and [7z archives](#7z-archives)
- [Multipart and self-extracting archives](#multipart-and-self-extracting-archives)
- [SquashFS images, Snap packages and AppImages](#squashfs-images-snap-packages-and-appimages)
- [E-mail messages](#e-mail-messages)
- [Names and links in archives](#names-and-links-in-archives)
- [What lcmd refuses, and why](#what-lcmd-refuses-and-why)
- [Limits](#limits)
- [Notes by platform](#notes-by-platform)

## What is supported

| Format | Browse, copy out | Unpack | Pack | Change inside | Password | Outside program |
|---|---|---|---|---|---|---|
| ZIP (`.zip`) | yes | yes | yes | add, delete | yes | none |
| TAR, `.tar.gz` `.tgz`, `.tar.bz2`, `.tar.xz`, `.tar.zst` | yes | yes | yes | add, delete | no | none |
| One compressed file (`.gz`, `.bz2`, `.xz`, `.zst`) | yes | no (use F5) | no | no | no | none |
| 7z (`.7z`) | yes | yes | yes | no | yes | 7-Zip |
| RAR (`.rar`) | yes | yes | no | no | yes (needs 7-Zip) | 7-Zip or `unrar` |
| ISO and UDF discs, CUE/BIN CD images | yes | yes | no | no | no | 7-Zip for UDF-only discs |
| [Floppy and FAT volume images](disk-images.md#floppy-disk-images) | yes | yes | empty image only | yes | no | none |
| [Virtual disk images](disk-images.md#virtual-disk-images) | yes | yes | no | FAT and exFAT volumes | encrypted volumes and images | none |
| [SquashFS, Snap, AppImage](#squashfs-images-snap-packages-and-appimages) | yes | yes | no | no | no | none |
| [E-mail messages](#e-mail-messages) (`.eml`, `.msg`, `.oft`, files of a Maildir) | yes | yes | no | no | no | none |
| [Mailboxes in one file](#mailboxes-in-one-file) (mbox: `/var/mail/ann`, `.mbox`, `.mbx`, folders of Thunderbird) | yes | yes | no | no | no | none |
| Types of a [plugin](plugins.md) | yes | yes | if the plugin can | what the plugin can | | the plugin, turned on |

lcmd has no RAR or 7z decoder of its own. It uses the programs installed on
your system: `7zz`, `7z` or `7za` (packages `7zip` or `p7zip`), and for RAR
also `unrar`. `unrar` means RARLAB's program (on Debian the non-free `unrar`
package). `unrar-free` is not used, although it installs a command of the same
name. Without these programs the panel says "7z browsing needs 7-Zip
installed" or "RAR support needs unrar or 7-Zip installed".

## Browsing

- **Enter** on an archive opens it. **Ctrl+Page Down** always does, and so
  does the **Right** arrow in the Full view.
- [E-mail messages](#e-mail-messages) open with **Ctrl+Page Down** and
  **Right** only: **Enter** gives them to their application. A
  [mailbox](#mailboxes-in-one-file) that holds many messages opens with **Enter**, too.
- **Ctrl+Page Up**, the `..` row and the **Left** arrow lead out again, to the
  folder that holds the archive, with the cursor on it.
- Inside, the path reads `archive.zip!folder`.
- Archives inside archives can be opened. 7z and RAR work only as the
  outermost archive.
- [Disk images](disk-images.md) work the same way.

**Viewing files.** **F3** shows a file without unpacking the archive, in the
same viewer as for a local file (syntax colours, Formatted, Hex, Preview).
The quick view does the same. Only the start of a large file is read
(Preferences > Archives > "Maximum preview size", 10 MiB by default), and the
status line says so. lcmd reads it into a private temporary copy that is
removed when the viewer closes or shows another file.

**Compressed text files.** F3 on a single compressed file such as
`app.log.1.gz` shows the text in it. Press **4** for the details of the file
and **2** for its bytes. A file that needs more than 192 MiB of memory to
decompress is not shown.

**Dates and details.** Rows show the sizes and dates stored in the archive. A
ZIP archive stores a UTC time (which lcmd also writes into the archives it
creates) or only a DOS time without a time zone. lcmd shows a DOS time as your
local time, as 7-Zip and Windows do, so it can be shifted if the archive comes
from another time zone. RAR dates are read as UTC. Details such as the
compression method are available to
[custom columns](customization.md#custom-columns) as
`entry["archive.method"]`.

**Preferences > Archives:**

| Setting | What it does |
|---|---|
| Enable archive support | Off: archives are not browsed |
| Open archives and disk images with Enter | Off: Enter opens them in their default application; Right and Ctrl+Page Down still go inside |
| Ask before opening files from archives | Asks before Enter opens a file that does [not open at once](#opening-files-from-archives); off: asks only about programs, scripts and shortcuts. It is also asked for files that are [copied from a server](network.md#what-works-on-a-remote-location) to open them |
| Thumbnails inside archives and disk images | Previews of images in the Thumbnails view (up to 32 MiB each, never for encrypted files) |
| Maximum preview size | How much F3 and the quick view read |
| File names in old ZIP and RAR archives | The [code page](#old-file-names) |

## Opening files from archives

**Enter** on a file inside an archive or disk image unpacks it to a temporary
folder and opens that copy with your application for its type. Changes are not
saved back. An archive can come from anyone, so lcmd opens a file at once, and
says "Opened a copy. Changes are not saved back to the archive.", only when the
extension of its name and its first bytes agree on one of these:

| Kind | Extensions |
|---|---|
| Pictures | png, jpg, jpeg, gif, webp, bmp, tif, tiff, avif, heic, heif |
| Documents | pdf |
| Plain text | txt, log, md, markdown, csv, tsv, ini (up to 16 MiB, text all through) |
| Music and video | mp3, flac, ogg, oga, ogv, opus, wav, mp4, m4a, m4v, mov, mkv, webm, avi |

Everything else is asked about, for example office documents, web pages, SVG
pictures, unknown types, a file whose content is not what its name says, and
names with a second program extension (`setup.exe.txt`), a `:`, invisible
characters, or a dot or space at the end. **Do not ask again** turns these
questions off.

**Programs, scripts and shortcuts** are asked about every time, also when the
question is off, and without "Do not ask again". They are known by their name
(for example exe, bat, ps1, sh, py, jar, desktop, lnk, url, msi, AppImage, deb,
and on Windows everything in `PATHEXT`), by their content (a `#!` line, a native
program, a desktop entry, a Windows shortcut), or by a name made to hide its
ending (a right-to-left mark, a line break). Where only the content tells, the
question comes after unpacking. In it, and for programs, **Cancel** is the
default.

## Copying files out and changing archives

Mark files or folders in the open archive and press **F5** to copy them into
the other panel's folder, with the usual question when a file exists. Moving
(F6) out of an archive is refused.

What can be written depends on the format:

- **ZIP and TAR:** add files with **F5** from the other panel, paste or drag
  and drop. If a file of that name is there, lcmd asks before anything is
  written. Nothing is moved in.
- **ZIP and TAR:** **F8** deletes files and folders for good, after a question.
  Other files keep their stored names, times and owners. The whole archive is
  written anew and needs that much free space next to it.
- In a **TAR**, a hard link to a deleted file keeps its content. Nothing is
  deleted from a TAR with other data after its end, such as a second archive or
  a signature, as that would be lost. A compressed TAR is compressed again, at
  the normal level.
- **Floppy images and FAT or exFAT volumes of disk images** work like folders.
  See [Disk images](disk-images.md).
- **Everything else** is read-only. So are multipart, self-extracting and
  nested archives.

Commands that are not available (such as New folder or rename in a ZIP) are
greyed out with the reason as tooltip, or show it when you press their key.

## Packing

**Files > Pack archive** (**Alt+F5** or **Alt+Shift+F5**) packs the marked
files and folders (or the one under the cursor) into a new archive. The dialog proposes the other
panel's folder and a name: the item's name (a file without its extension), or
the current folder's name when you pack several.

| Field | Meaning |
|---|---|
| **Archive path** | Where to write the archive |
| **Format** | ZIP, tar, tar.gz, tar.bz2, tar.xz, tar.zst, 7z (if 7-Zip is installed) and types of plugins that can create archives |
| **Compression preset** | Store, Fastest, Normal, Maximum or Custom (a number) |
| **Extreme** | tar.xz only: slower and slightly smaller |
| **Encryption**, **Password**, **Confirm** | See below |
| **Encrypt file names** | 7z only: hides the list of files |
| **Compress all files as one block** | 7z only ("solid": smaller, but slower to open) |
| **Use multiple threads** | 7z only |
| **Split into volumes** | 7z only: parts of a given size in MiB, `name.7z.001`, `.002`, ... |

Only the options of the chosen format are shown.

| Format | Compression levels | Encryption |
|---|---|---|
| ZIP | 0 to 9 | None, ZipCrypto (old and weak; lcmd warns) or AES-256; 7-Zip not needed |
| tar | none | none |
| tar.gz, tar.bz2 | 1 to 9 | none |
| tar.xz | 0 to 9, and Extreme | none |
| tar.zst | 1 to 22 | none |
| 7z | 0 to 9 | AES-256, optionally with encrypted file names |

The password of a 7z archive goes to 7-Zip through its standard input, so it
does not show in the list of processes.

The name and the format follow each other: a name ending in `.zip`, `.7z`,
`.tar.gz`, `.tgz` and so on picks the format, and choosing a format changes
the ending. With another ending the dialog says what the file will be called
("The archive will be created as “backup.dat.zip”"). Tick **Keep the name as
typed** to use your name exactly.

The dialog refuses an archive that already exists, an empty password and
passwords that differ. lcmd remembers the last format and options, never
passwords.

**Names that are not packed.** The notice at the end says so, its **Details**
button lists them, and the files stay where they are:

- On Linux a name may contain a backslash (`q\x27.txt`). ZIP, tar and 7z keep
  such names. A name that would lead out of the destination folder on Windows
  (`..\x`, `\etc`, `C:\x`) is left out.
- Plugin archive types get no name with a backslash at all.
- A name that is not valid UTF-8 is left out. If only such files were chosen,
  no archive is written.

**Files that change while they are packed.** A file that gets shorter ends the
job, and no archive is written or changed. A file that grows is packed only as
long as it was at the start, and the job reports it.

**If something goes wrong.** An archive is written under a partial name,
`.lcmd-part-…`, and gets its name only when it is complete; so are the files
Unpack writes, and a file that is replaced stays until then. 7z volumes get
their names all or none. If another program writes an archive while lcmd adds
to it or deletes from it, the job fails and leaves that program's archive. If
lcmd is killed or the computer is switched off, a file or folder with a partial
name can stay behind; you can delete it. After deleting from a TAR, lcmd reads
the new archive before it replaces the old one. A file that 7-Zip or unrar did not
write, or not all of, is named in the job's errors, and whatever had that name
stays. So does a file that another program makes, while lcmd unpacks, under a name
that was free: the item from the archive is named in the errors and the rest is
unpacked, unless you chose to overwrite all.

## Unpacking

**Files > Unpack archive** (**Alt+F9** or **Ctrl+Shift+F9**) unpacks the marked
archives, or the one under the cursor; the right-click menu of an archive has
**Unpack…**. Files that are not archives are skipped
with a notice. Without any archive the command is greyed out in the command
palette. Inside an open archive it unpacks the marked entries ("Unpack
selected entries").

| Field | Meaning |
|---|---|
| **Unpack to** | The destination; it starts as the other panel's folder |
| **Put each archive in its own folder** | With one archive: "Put the contents in a folder of its own". Off at first; your last choice is remembered. Not offered inside an archive |
| **If files already exist** | Ask, Skip, Overwrite, Overwrite if newer, [Skip if same size and date](files.md#skipping-files-that-are-the-same), or Auto rename |

The line under the option shows where the files go. The question about an
existing file shows the size and time of both. "Overwrite if newer" leaves a
file alone, and reports it as skipped, if the archive has no time for it.

Press **Unpack**. **Show** in the notice leads to the result. For several
archives there is one notice at the end, such as "Unpacked 5 archives ·
1 failed · 1 left out". *Incomplete* archives were unpacked in part, *left
out* ones not at all (for example when you gave no password). **Show** then
lists what went wrong, archive by archive.

**If a file cannot be written** (a full or failing disk, no permission), lcmd
asks as Copy does: **Retry**, **Skip** (leaves out only that file, with no part
of it left) or **Abort**. "Apply to all errors of this kind" answers the later
ones too. The job then ends as partly done and names the files that were left
out. Retry is not offered once a file was written but could not be saved or
given its name. A damaged archive and a member that is refused for safety are
not asked about.

### A folder for each archive

The folder is named after the archive without its ending: `photos.zip`,
`photos.tar.gz`, `photos.part1.rar` and `photos.7z.001` all give `photos`.

- Two archives never share a folder: with `photos.zip` and `photos.7z` the
  second goes into `photos (2)`, also for names that differ only in case on a
  drive that ignores case.
- A folder that is already there is used; "If files already exist" decides
  about its files.
- A file or link of that name is left alone; the folder gets the next free
  name.
- If nothing can be unpacked (wrong password, damaged archive, Cancel), no
  empty folder stays.

## Testing

**Files > Test archive** (**Alt+Shift+F9**) reads every file of the archive and
checks the stored checksums, without writing anything. The result is shown
when the job ends.

## Passwords on archives you open

Encrypted ZIP, 7z and RAR archives open like others. When a password is needed
(to view, copy, unpack or test an encrypted file, or to open an archive with
encrypted file names), the **Password required** dialog names the archive.
Type it and press **Unlock** or Enter; the eye icon shows what you typed. A
wrong password keeps the dialog open with **Wrong password, or the archive is
damaged** (these formats cannot tell which). **Cancel** stops the operation
and the panel stays where it was.

- A password is kept in memory only, never in settings, session, history,
  logs or the keyring. It is used until lcmd closes, the archive file changes,
  or you run **Files > Forget archive passwords**.
- An archive inside an encrypted archive asks for its own password.
- When you unpack several archives, a password you typed is tried on the next
  ones first. **Skip this archive** leaves one out; with "Apply to all" every
  further locked one too.
- ZIP is decrypted by lcmd itself (ZipCrypto, AES-128, AES-192, AES-256). 7z
  and RAR need 7-Zip, which gets the password on its standard input, never on
  the command line. `unrar` cannot be given a password that way, so encrypted
  RAR files need 7-Zip.
- Nothing is shown or written before the file's checksum is verified, so a
  wrong password leaves no garbage and no partial file.

Encrypted disk images are covered in
[Disk images](disk-images.md#encrypted-volumes).

## RAR archives

RAR archives open like folders, with viewing, copying out, unpacking and
testing. They are recognised by their content or the `.rar` ending and are
read-only ("RAR archives are read-only").

- lcmd tries `7zz`, `7z` and then `unrar`. RAR5 needs 7-Zip 15 or newer
  (23 or newer is better).
- Some 7-Zip packages (Debian's `7zip` without `7zip-rar`) can list RAR files
  but not unpack them. lcmd then uses `unrar`; without it you see "this RAR
  archive needs unrar installed (this 7-Zip has no RAR module and cannot
  unpack it)".
- Multi-volume sets and self-extracting RAR archives work
  ([below](#multipart-and-self-extracting-archives)).
- Recovery records, authenticity records and comments are not listed as files.
- Cancelling a job or closing the preview stops the outside program.
- Old RAR archives (2.x and earlier) store names in a DOS code page. On Linux,
  7-Zip is needed for names with non-ASCII letters, and lcmd decodes them (see
  [Old file names](#old-file-names)); with only `unrar` such an archive is
  refused. On Windows the outside program decodes them with the system's code
  page, and the setting does not apply.

## 7z archives

7z archives open like folders, with viewing and copying out, and need 7-Zip.
You can create them (see [Packing](#packing)) and unpack them, but not change
them.

- File properties show the method, CRC-32 (checked when the file is read to
  its end), encryption and Unix permissions (never applied to copies). The
  compressed size is shown only for files compressed on their own. Times are
  UTC to the second.
- A 7z or RAR archive that holds links or special files cannot be browsed.
  Unpack it instead.

## Multipart and self-extracting archives

An archive cut into volumes is browsed, unpacked and tested as one. Open any
volume with **Enter** or **Ctrl+Page Down**.

| Set | Names | Read by |
|---|---|---|
| Split 7z | `name.7z.001`, ... | 7-Zip |
| RAR | `name.part1.rar`, ... or `name.rar`, `name.r00`, ... | 7-Zip or `unrar` |
| Spanned ZIP (`zip -s`, WinZip) | `name.z01`, ..., `name.zip` (shown as `name.zip`) | 7-Zip |
| Split ZIP | `name.zip.001`, ... | lcmd |
| Other archives in numbered parts | `name.tar.gz.001`, ... | lcmd |

- All volumes must be regular files (not links) in one folder, numbered without
  gaps, at most 1000 of them. A missing one is named: "Volume name.7z.002 of
  this multipart archive is missing".
- Multipart archives are read-only.

**Ctrl+Page Down** is the command **Browse inside** (Files menu, **Open with**
in a file's context menu, command palette; you can change the key). It opens any file as a folder
by its content, whatever its name. It also works on files inside archives and on
servers. A file that is not recognised says "Not an archive or disk image".

**Self-extracting archives** are programs (`.exe` or Linux programs) with a
7z, ZIP or RAR archive after them. **Enter** treats them as programs, so you
never browse one by surprise; **F3** and the quick view show them as files.
**Ctrl+Page Down** opens the archive, which is read-only.

- A RAR set whose first volume is a program (`name.part1.exe` or `name.exe`)
  also opens from any later volume with Enter.
- lcmd looks for the archive only in the first 4 MiB of the program (and the
  last 64 KiB for ZIP).
- Programs on network places or inside other archives are not searched.

## SquashFS images, Snap packages and AppImages

These open with **Enter** like archives, with F3, F5, Unpack and Test. lcmd
reads them itself and cannot change them.

| Kind | How to open |
|---|---|
| `.squashfs`, `.sqfs` | Enter |
| `.snap`, `.sfs` | Enter, if the content is SquashFS |
| Other names | Ctrl+Page Down |
| AppImage | **Ctrl+Page Down** (Enter starts the program) |

- SquashFS 4.0 is read, with every compressor (gzip, xz, lzma, zstd, lzo,
  lz4). Versions 1 to 3, big-endian images and unknown compressors are refused
  with a message that names them.
- Device files, FIFOs and sockets are listed, never created.
- AppImages of the old type 1 are ISO images and open as such, but files
  compressed inside them (zisofs) cannot be read. An AppImage with DwarFS or
  another content says that lcmd cannot read it.
- AppImages on network places or inside other archives are not searched.

## E-mail messages

**Enter** (or a double click) on an e-mail message opens it in its application, as
any file: your mail program, or what a [launch rule or file
association](files.md#opening-a-file-in-another-application) says. A message
inside an archive or another message opens as a
[temporary copy](#opening-files-from-archives).

**Ctrl+Page Down** opens a message like a folder, and so does the **Right** arrow in
the Full view. The command is **Browse inside** (Files menu, command palette, and
**Open with** in the context menu of a file on this computer). Nothing in it can be changed, and the message stays as it
is, also its "read" mark. Inside are:

| File | What it is |
|---|---|
| `headers.txt` | All header fields, with the letters they stand for |
| `message.txt`, `message.html` | The text, as plain text and as a web page |
| `message.rtf` | The text with its formatting, in some messages of Outlook |
| The attachments | Under their own names, also the pictures inside the text |
| Attached messages | `.eml` or `.msg` files, which open the same way |

Texts are converted to UTF-8 from the character set the message names, so F3 and
the search show the right letters. A second file of the same name gets a number:
`photo (2).jpg`. Characters that a file name cannot have become `_`. The files
have the date of the message. lcmd loads nothing from the internet for a message.

**Which files are messages.** Files named `.eml`, and the files a mail server such as
Dovecot keeps in a Maildir, which have no extension:
`1700000000.M1P2.host,S=1234:2,S`. A name without the size and marks at its end
(`1700000000.M1P2.host`) counts only in a folder called `cur` or `new`
(**Ctrl+Page Down** opens it anywhere). The file must also start like a message to
open like a folder. An archive or disk image named after a time
(`1700000000.backup.tar.gz`) is what it is, not a message.

With a [plugin](plugins.md) turned on that has an archive type for one of these
endings, **Enter** opens such files like a
folder, as for its other types.

**Messages saved by Outlook** are `.msg` files, and `.oft` for templates. They open
the same way, also inside an archive. Other programs use these endings, too: only a
file that is a message opens like a folder. A message that kept no header
gets a `headers.txt` with the sender, the recipients, the subject and the date. Some
attachments are only links to a file on a server: `omitted.txt` then names the file
and the link. **F3** on the message shows its header and text without opening it.

**Messages of Dovecot** that are compressed (gzip, bzip2, xz, Zstandard, LZ4) open
as well. Messages it stored encrypted (`mail_crypt`) cannot be read without the
server; lcmd says so.

**Sender, subject and date.** The file names of a Maildir say nothing, so the panel
can show three more columns: **Sender**, **Subject** and **Message date**. Add them
to the view you want them in with **Add column…** in Preferences > Panels and layout
> View modes. A click on a header sorts by it.

- The sender is the name, or the address when there is none.
- While the columns are shown, the start of each message in view is read in the
  background; the list is there at once. Sorting by one of them reads every message
  of the folder, and the spinner at the bottom of the panel turns until it is done.
  Folders with more than 100,000 files are not sorted by them. Without the columns,
  and not sorting by them, lcmd reads nothing.
- They work in folders on this computer, also in administrator mode, and on servers,
  where two messages are read at a time. They stay empty inside archives and disk
  images, and for messages Dovecot stored encrypted.
- In a narrow panel the other columns make room for these first.
- The values also work in [custom columns](customization.md#custom-columns) and
  [Multi-rename](../MULTI_RENAME.md) as `entry["mail.sender"]`,
  `entry["mail.subject"]` and `entry["mail.date"]`.

**To find text in messages,** turn on **Search inside archives** in the
[search](search.md). It looks into the decoded texts and attachments.

Of a damaged message you get what can be read. When the end of an attachment in a
`.msg` file is missing, copying it and **Test archive** report an error. At most 1000 parts are shown, and
20 levels of parts inside each other; `omitted.txt` then says how many are missing.
Outlook's mailboxes (`.pst`, `.ost`) and `winmail.dat` do not open.

## Mailboxes in one file

Many mail programs keep all messages of a mailbox in one file (mbox): a mail server in
`/var/mail/ann`, Thunderbird in files such as `Inbox` and `Sent`, and web mail services
in the `.mbox` file they export. **Enter** opens such a file like a folder with one
`.eml` file for each message:

```
2023-11-14 22.13.20 Ann Smith - Holiday pictures.eml
2023-11-15 08.00.00 bob@example.org - Re_ Holiday pictures.eml
```

**Ctrl+Page Down** or **Right** on a message opens it, too, with its text and
[attachments](#e-mail-messages). **F3** shows its source, **F5** copies it out, and
**Enter** opens a copy of it in your mail program. lcmd never changes or locks the
mailbox.

- **The name** starts with the time the message was sent, so sorting by name is sorting
  by time. It is in UTC, not in your time zone, to be the same everywhere. Without a
  date in the message it is the time it was stored. Messages with the same name are
  numbered: `… (2).eml`.
- **The content** is what the file holds, byte for byte, without the line `From …` that
  separates the messages. Programs that store a message put a `>` before each line of
  its text that starts with "From ". Nothing in the file says whether such a `>` was
  there from the start, so lcmd leaves it: you may see `>From` in a text.
- **Deleted messages.** Thunderbird only marks a message as deleted and keeps it in the
  file until the folder is compacted. lcmd shows such messages, with ` (deleted)` at
  the end of the name.
- The message in which Dovecot and Pine keep their own data ("DON'T DELETE THIS
  MESSAGE") is left out.
- The columns Sender, Subject and Message date stay empty here; the names say the same.

**Which files are mailboxes.** The content decides, and lcmd looks at it only when you
open the file, for these names: `.mbox` and `.mbx`, names without an ending (`Sent`), and
any name in a folder called `mail`, `Mail` or `Local Folders` or in a `.sbd` folder of
Thunderbird, unless it is one of an archive or disk image (`old.zip`, `Sent.001`). A text
that starts with the word "From" stays a text. **Ctrl+Page Down** opens a mailbox of any other name. A compressed mailbox (`2023.mbox.gz`) opens as a
[compressed file](#what-is-supported) with the mailbox in it. **Search inside archives**
looks into mailboxes on this computer; inside archives and on servers only into those
called `.mbox` or `.mbx`.

**Large mailboxes** are read once from start to end before the list appears, which takes a
while for several GB, and longer from a server; you can cancel it. At most 450,000 messages are
shown; `omitted.txt` then says how many are missing. When new mail arrives while a
mailbox is open, a message that is being read ends with an error rather than with a
piece of another one; refresh the panel to see the new mail.

## Names and links in archives

Names in an archive are never used as stored. When an archive is opened, every
name becomes a safe relative path, and only such paths are written under the
folder you chose.

| Stored name | What lcmd does |
|---|---|
| Leading `/` or a drive (`C:/`), `.` and empty parts | Dropped |
| `..` | Resolved inside the archive (`a/../b` is `b`) |
| `..` that climbs out (`../../etc/passwd`) | Shown in a folder "(outside the archive)" |
| `:` and `\` on Linux | Ordinary characters (`host:80.cnf`) |
| Characters Windows does not allow, on Windows | Look-alikes (`<>:"\|?*\` become `＜＞：＂｜？＊＼`; control characters `␁`...; a trailing space `␠`, a trailing dot `．`); `CON` becomes `CON_`, `nul.txt` `nul_.txt` |
| `\` in a ZIP made on MS-DOS, Windows or OS/2 | Separates folders (PowerShell's `Compress-Archive` writes such names) |
| Not UTF-8 | Kept on Linux (shown with `�`); on Windows each such byte shows as `%XX` |
| Two files of one name | Both kept, the later one as `report (2).txt`; a TAR file stored again replaces the earlier one |
| NUL character, or longer than 4096 bytes | That file is left out |

On Windows this also holds for Unpack and Test of 7z and RAR archives. An
archive with such names and with links as well is refused by Unpack; open it
and copy out what you need.

A notice says how many names were changed ("12 names in this archive were
changed to be safe"). Its **Details** button lists each, and the properties of
such a file show "Name in archive". The notice after Unpack also counts them
("3 names changed"), including names the destination refused, such as `?` on a
FAT stick.

Names that differ only in case (`a.txt`, `A.txt`) stay two files where the
destination keeps case apart. On NTFS, FAT or exFAT the second is a conflict
like any existing file. Folders merge; if a file and a folder collide, Unpack
reports the one it could not make and goes on. For RAR this needs 7-Zip.

### Old file names

ZIP archives from DOS and old Windows tools store names in a DOS code page
without saying which. lcmd reads a name as UTF-8 when the archive says so or
the bytes are valid UTF-8. Otherwise it uses the code page set in Preferences >
Archives > "File names in old ZIP and RAR archives"
(`archives.zip_name_encoding`):

- **Automatic** (default) follows the interface language: CP852 (Central
  European), CP866 (Cyrillic), CP737 (Greek), CP775 (Baltic), CP857 (Turkish),
  CP862 (Hebrew), CP850 (Western European), otherwise CP437.
- Or choose CP437, 737, 775, 850, 852, 855, 857, 860, 861, 862, 863, 865, 866
  or 869.

The properties show the stored bytes under "Name in archive". Spanned ZIP sets
are decoded by 7-Zip: this works with 7-Zip for Windows; 7-Zip for Linux does
not, so such names do not open there.

### Links and special files

Symbolic links of TAR, ZIP and disc images are listed with their target.

- A link to something inside the archive can be entered or opened, and F5
  copies what it leads to (at most 40 links in a row). While a folder is
  copied, a link in it that leads to a folder is skipped and reported.
- A link with an absolute target, one leading out of the archive, a loop or an
  unusable target is shown as broken and not copied.
- Links in volumes of disk images and in SquashFS images behave as if the
  volume were mounted at `/`: `/etc/alternatives/awk` opens, and no link
  reaches another partition, volume or snapshot.
- A TAR hard link to a file stored before it opens as that file. Other hard
  links, device files, FIFOs and other special entries are listed as special
  files; they cannot be opened or copied, and F5 on a folder reports them.
- A file that cannot be read (damaged, or a link to a device) is asked about on
  its own; **Skip** leaves out only that one.

## What lcmd refuses, and why

An archive can be built to damage files outside the folder you unpack into, or
to fill the disk. Unpack protects you like this:

| Case | Result |
|---|---|
| A link that leads outside the destination (symbolic or hard) | Left out, the rest is unpacked |
| Writing through a link that already exists in the destination | Refused |
| Device files, FIFOs, sockets | Never created; skipped and the job is reported as partial |
| 7z, RAR or UDF with names that would have to change (absolute, `..`), control characters or the same path twice | Unpack refuses the archive (browsing and F5 may still work) |
| RAR, 7z or UDF listing one stored name twice, or an ambiguous listing | The archive is refused |
| Too big when unpacked, implausible compression or too many entries (a "zip bomb") | Refused |
| Not enough free space for the unpacked files | Refused |

**Links left out.** The notice says how many ("Unpack incomplete: 2 unsafe
links left out (…)"), and **Details** lists each with its target (the first
1000). Archives of a Linux system often have such links, such as an absolute
`/etc/localtime`. Files stored below such a link go into an ordinary folder.
**Test archive** does not count these links as faults (for a disk image it
lists them). A TAR hard link becomes a copy of its file when this unpack wrote
that file (counted against the limits again); otherwise it is skipped.

**Permissions.** Only the read, write and execute bits are applied, reduced by
your umask. Setuid, setgid and sticky bits never are. You always have full
access to an unpacked folder. A folder that existed keeps its permissions and
time. A new folder is never open to more people than it will be at the end,
also while being filled or after Cancel; one that the archive only names in a
file's path is open to you alone until unpacking is done.

**Other limits of the formats.** ZIP is read with the "stored" and "deflate"
methods (and encryption as above), with a central directory of at most
256 MiB. Global PAX headers and sparse files in TAR are not supported. Sparse
files that GNU tar stored in its own format are left out; Unpack and **Test
archive** list them, and nothing can be added to or deleted from a TAR archive
that holds one in many pieces. Extension metadata of a file is limited to 64 KiB.

## Limits

These apply when an archive or disk image is opened:

| Setting in `[archives]` | Default | Meaning |
|---|---|---|
| `max_compression_ratio` | 1000 | Each file against its compressed size (or the archive), all files against the archive |
| `max_entries` | 1000000 | Number of entries |
| `max_nested_depth` | 8 | Archives inside archives |
| `max_entry_bytes` | 0 (none) | Optional cap on one file |
| `max_total_bytes` | 0 (none) | Optional cap on all files together |

- There is no size limit by default: a Windows installation image with a 4 GB
  `install.wim` opens like any other. Only the ratio bounds sizes. It never
  allows less than 1 GiB for one file and 4 GiB in all for disc and disk
  images, and 4 GiB in all for other archives.
- For `max_entry_bytes` and `max_total_bytes`, `0` means no cap. For disc and
  disk images a cap below the image size counts as the image size. For the
  other limits, `0` forbids the thing altogether.
- Unpack and Test always use a ratio of 1000 : 1 and at most a million entries.

The messages are "archive size or compression ratio limit exceeded", "archive
compression ratio limit exceeded" (all files), "archive entry limit exceeded",
or one that names the cap you set. Raise a limit only for archives you trust.

In `settings.toml`:

```toml
[archives]
enabled = true
enter_to_browse = true            # false: Enter uses the default application
confirm_open = true               # ask before opening a file from an archive
zip_name_encoding = "auto"
```

In `machine.toml`:

```toml
[archives]
max_preview_bytes = 10485760      # F3 preview size
max_entry_bytes = 0               # cap on one file (0: none)
max_total_bytes = 0               # cap on all files together (0: none)
max_compression_ratio = 1000
max_entries = 1000000
max_nested_depth = 8
```

## Notes by platform

- **Flatpak and AppImage** do not contain 7-Zip or `unrar`, and the Flatpak
  sandbox cannot see the programs of your system. 7z and RAR (and 7z packing)
  work only where the programs are available to lcmd. ZIP and TAR work
  everywhere. For RAR and 7z use the native package or the tarball.
- **Windows:** ZIP and TAR work; 7z and RAR need 7-Zip installed and on
  `PATH`. Without administrator rights or developer mode, symbolic links
  cannot be created; Unpack reports them as skipped and unpacks the rest.
